//! Blocking TCP client for the OneControl / MyRvLink gateway.

use std::io::{self, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::Duration;

use crate::cobs::{self, Decoder};
use crate::protocol::{self, Device};

/// Default gateway endpoint observed in the capture.
pub const DEFAULT_ADDR: &str = "192.168.1.1:6969";

/// Result of [`Client::observe`]: the session command bus id (if learned) and
/// the latest RGB color reported per device id, and the total number of
/// payloads seen (0 means the gateway sent nothing — usually the app is holding
/// the single-client session).
pub type Session = (Option<u8>, std::collections::BTreeMap<u8, [u8; 3]>, usize);

pub struct Client {
    stream: TcpStream,
    decoder: Decoder,
}

impl Client {
    /// Connect to the gateway.
    pub fn connect<A: ToSocketAddrs>(addr: A) -> io::Result<Self> {
        let stream = TcpStream::connect(addr)?;
        stream.set_nodelay(true).ok();
        Ok(Client {
            stream,
            decoder: Decoder::new(),
        })
    }

    fn send_wire(&mut self, wire: &[u8]) -> io::Result<()> {
        self.stream.write_all(wire)?;
        self.stream.flush()
    }

    /// Send a raw MyRvLink payload (without CRC/framing — this adds both).
    pub fn send_payload(&mut self, payload: &[u8]) -> io::Result<()> {
        self.send_wire(&cobs::encode(payload))
    }

    /// Send the app's connect/subscribe handshake (see
    /// [`protocol::SUBSCRIBE_PAYLOADS`]) to make the gateway stream the device
    /// table. Experimental / capture-specific.
    pub fn subscribe(&mut self) -> io::Result<()> {
        for p in protocol::SUBSCRIBE_PAYLOADS {
            self.send_payload(p)?;
        }
        Ok(())
    }

    /// Set a device on or off (default device table id).
    pub fn set_state(&mut self, device: Device, on: bool) -> io::Result<()> {
        self.send_wire(&protocol::set_state_wire(device, on))
    }

    /// Set a device on/off against an explicit session bus id.
    pub fn set_state_bus(&mut self, bus: u8, device: Device, on: bool) -> io::Result<()> {
        self.send_wire(&protocol::set_state_payload_bus(bus, device, on))
    }

    /// Set an RGB light to a solid color (session bus id required).
    pub fn set_rgb(&mut self, bus: u8, device: u8, rgb: [u8; 3]) -> io::Result<()> {
        self.send_wire(&protocol::set_rgb_wire(bus, device, rgb))
    }

    /// Put an RGB light into animated rainbow mode.
    pub fn set_rainbow(&mut self, bus: u8, device: u8) -> io::Result<()> {
        self.send_wire(&protocol::set_rainbow_wire(bus, device))
    }

    /// Turn an RGB light off (mode `0x00`).
    pub fn set_rgb_off(&mut self, bus: u8, device: u8) -> io::Result<()> {
        self.send_wire(&protocol::set_rgb_off_wire(bus, device))
    }

    /// After sending a command, watch for the gateway's echo — a command-family
    /// frame (flag `0x80`/`0x81`) for one of `devices`. Its presence confirms
    /// the command landed; byte 2 is the live bus. Returns the echoed bus id, or
    /// `None` if nothing echoed within `dur`.
    pub fn confirm(&mut self, devices: &[u8], dur: Duration) -> io::Result<Option<u8>> {
        let mut bus = None;
        self.read_payloads_for(dur, |p| {
            if bus.is_none()
                && p.len() >= 4
                && (p[1] == protocol::FLAG || p[1] == protocol::FLAG_LEGACY)
                && devices.contains(&p[3])
            {
                bus = Some(p[2]);
            }
        })?;
        Ok(bus)
    }

    /// Drive a movement device (awning/slide/jack) for `dur`, holding it with
    /// begin→commit, then keepalive+move each tick, and always finishing with
    /// stop→end. Returns early (still stopping cleanly) as soon as `stop`
    /// becomes true — wire a Ctrl-C handler to it. `code` is the direction
    /// ([`protocol::MOVE_IN`] etc.); `token` is a client-chosen 4-byte id.
    ///
    /// Even an abrupt kill is safe: the gateway halts the motor within ~1 s of
    /// the frames stopping (dead-man's switch). Sending stop just makes it
    /// immediate.
    pub fn run_movement(
        &mut self,
        bus: u8,
        dev: u8,
        code: u8,
        dur: Duration,
        token: [u8; 4],
        stop: &std::sync::atomic::AtomicBool,
    ) -> io::Result<bool> {
        use std::sync::atomic::Ordering::Relaxed;
        let qbus = protocol::transaction_bus(bus);
        let interrupted = |s: &std::sync::atomic::AtomicBool| s.load(Relaxed);

        self.send_wire(&protocol::movement_begin_wire(qbus, dev, code))?;
        self.send_wire(&protocol::movement_commit_wire(qbus, dev, code, token))?;

        let tick = Duration::from_millis(400);
        let deadline = std::time::Instant::now() + dur;
        let mut hit_deadline = false;
        while !interrupted(stop) {
            if std::time::Instant::now() >= deadline {
                hit_deadline = true;
                break;
            }
            self.send_wire(&protocol::movement_keepalive_wire(qbus, dev, code))?;
            self.send_wire(&protocol::movement_move_wire(bus, dev, code))?;
            // Sleep in small steps so a stop/deadline is acted on promptly.
            let step = Duration::from_millis(50);
            let until = (std::time::Instant::now() + tick).min(deadline);
            while std::time::Instant::now() < until && !interrupted(stop) {
                std::thread::sleep(step.min(until.saturating_duration_since(std::time::Instant::now())));
            }
        }

        // Always stop, whatever the reason we left the loop.
        self.send_wire(&protocol::movement_move_wire(bus, dev, protocol::MOVE_STOP))?;
        self.send_wire(&protocol::movement_end_wire(qbus, dev, code))?;
        Ok(hit_deadline)
    }

    /// One pass over the stream that captures both the session command **bus
    /// id** (see [`Self::discover_bus_id`]) and the latest RGB color reported
    /// for each device (`08 03 <id> <mode> <r> <g> <b>`). Used to prime a
    /// command: we need the bus to address it, and the current color to
    /// implement on/off/brightness on an RGB light.
    pub fn observe(&mut self, dur: Duration) -> io::Result<Session> {
        let mut counts: std::collections::HashMap<u8, u32> = std::collections::HashMap::new();
        let mut colors: std::collections::BTreeMap<u8, [u8; 3]> = std::collections::BTreeMap::new();
        let mut seen = 0usize;
        self.read_payloads_for(dur, |p| {
            seen += 1;
            if p.len() >= 6
                && (p[1] == protocol::FLAG || p[1] == protocol::FLAG_LEGACY)
                && p[3] != 0x4a
                && p[3] != 0x35
                && (p[4] == 0x11 || p[4] == 0x31)
            {
                *counts.entry(p[2]).or_default() += 1;
            }
            if let Some((id, crate::status::Sample::Rgb(rgb))) = crate::status::parse(p) {
                colors.insert(id, rgb);
            }
        })?;
        let bus = counts
            .into_iter()
            .max_by_key(|&(_, n)| n)
            .map(|(status_bus, _)| status_bus.wrapping_add(2));
        Ok((bus, colors, seen))
    }

    /// Learn the current session's command **bus id** (command byte 3) by
    /// watching the gateway's own status broadcasts.
    ///
    /// The gateway pushes per-device status in the frame family
    /// `<len> <0x80|0x81> <status-bus> <device> <0x11|0x31> 0x00 …`, where
    /// `status-bus` is a session-assigned value. Verified across two captures,
    /// the value used to **address commands** is exactly `status-bus + 2`
    /// (`0xd4→0xd6`, `0x28→0x2a`). We tally the status-bus over `dur` and return
    /// `most_common + 2`. Returns `None` if no status frame arrives in time.
    pub fn discover_bus_id(&mut self, dur: Duration) -> io::Result<Option<u8>> {
        let mut counts: std::collections::HashMap<u8, u32> = std::collections::HashMap::new();
        self.read_payloads_for(dur, |p| {
            if p.len() >= 6
                && (p[1] == protocol::FLAG || p[1] == protocol::FLAG_LEGACY)
                && p[3] != 0x4a // skip the metadata/analog channel families
                && p[3] != 0x35
                && (p[4] == 0x11 || p[4] == 0x31)
            {
                *counts.entry(p[2]).or_default() += 1;
            }
        })?;
        Ok(counts
            .into_iter()
            .max_by_key(|&(_, n)| n)
            .map(|(status_bus, _)| status_bus.wrapping_add(2)))
    }

    /// Read raw socket bytes for `dur`, invoking `on_bytes` for each chunk.
    /// Unlike [`Self::read_payloads_for`] this does no COBS decoding, so it
    /// captures frames the decoder would drop (e.g. the device table).
    pub fn read_raw_for<F: FnMut(&[u8])>(
        &mut self,
        dur: Duration,
        mut on_bytes: F,
    ) -> io::Result<()> {
        self.stream
            .set_read_timeout(Some(Duration::from_millis(250)))?;
        let deadline = std::time::Instant::now() + dur;
        let mut buf = [0u8; 4096];
        while std::time::Instant::now() < deadline {
            match self.stream.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => on_bytes(&buf[..n]),
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => continue,
                Err(e) if e.kind() == io::ErrorKind::TimedOut => continue,
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }

    /// Read for `dur`, invoking `on_payload` for every complete, CRC-valid
    /// MyRvLink payload received. Useful for `monitor` and for discovering
    /// device ids / the device table id.
    pub fn read_payloads_for<F: FnMut(&[u8])>(
        &mut self,
        dur: Duration,
        mut on_payload: F,
    ) -> io::Result<()> {
        self.stream
            .set_read_timeout(Some(Duration::from_millis(250)))?;
        let deadline = std::time::Instant::now() + dur;
        let mut buf = [0u8; 4096];
        while std::time::Instant::now() < deadline {
            match self.stream.read(&mut buf) {
                Ok(0) => break, // connection closed
                Ok(n) => {
                    for p in self.decoder.push(&buf[..n]) {
                        on_payload(&p);
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => continue,
                Err(e) if e.kind() == io::ErrorKind::TimedOut => continue,
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }
}
