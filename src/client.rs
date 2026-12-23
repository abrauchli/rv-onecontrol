//! Blocking TCP client for the OneControl gateway.

use std::collections::{BTreeMap, HashSet, VecDeque};
use std::io::{self, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::ops::ControlFlow;
use std::time::{Duration, Instant};

use crate::cobs::{self, Decoder};
use crate::command::Command;
use crate::protocol::{self, Device};
use crate::session;

/// Default gateway endpoint observed in the capture.
pub const DEFAULT_ADDR: &str = "192.168.1.1:6969";

/// Result of [`Client::observe`]: the session command bus id (if learned) and
/// the latest RGB color reported per device id, and the total number of
/// payloads seen (0 means the gateway sent nothing — usually the app is holding
/// the single-client session).
pub type Session = (Option<u8>, std::collections::BTreeMap<u8, [u8; 3]>, usize);

/// How long [`Client::connect`] waits for an answer, and a write for the
/// gateway to take the data.
const IO_TIMEOUT: Duration = Duration::from_secs(5);

/// How long after a command to look for a status broadcast that confirms it.
/// Devices broadcast their status at about 1 Hz, and the first one may predate
/// the change.
const READ_BACK: Duration = Duration::from_millis(2500);

/// How long to keep the session and the connection after a command that can't be
/// read back. See [`Client::settle`].
const SETTLE: Duration = Duration::from_millis(800);

pub struct Client {
    stream: TcpStream,
    decoder: Decoder,
    /// Payloads decoded but not handed out yet.
    pending: VecDeque<Vec<u8>>,
}

/// What one pass over the stream revealed; filled by [`Client::survey`].
///
/// Everything is collected in the same pass on purpose: the gateway dumps a
/// burst of state right after connect, and a separate earlier pass for one of
/// these would swallow the others.
#[derive(Debug, Default)]
#[non_exhaustive]
pub struct Survey {
    /// The `GatewayInformation` event, sent only by the newer MyRvLink
    /// generation.
    pub gateway_info: Option<Vec<u8>>,
    /// Payloads received. 0 usually means another client holds the gateway.
    pub total: usize,
    /// Short status frames, sent only by the older IdsCan generation.
    pub oldgen: usize,
    /// Every address heard, identified or not.
    pub devices: BTreeMap<u8, DeviceInfo>,
    /// The latest status of each address.
    pub samples: BTreeMap<u8, crate::status::Sample>,
    /// The coach clock, if a device broadcast it: `(epoch since 2000, tz byte)`.
    pub clock: Option<(u32, u8)>,
    /// Addresses announced in a claim, whose node may not have spoken yet.
    claimed: HashSet<u8>,
}

impl Survey {
    /// Take in one payload.
    pub fn absorb(&mut self, p: &[u8]) {
        self.total += 1;
        // GatewayInformation: 13-byte payload, EventType 0x01, and a plausible
        // (small) protocol-version-major in byte 1 to avoid a stray old-gen
        // frame that happens to start 0x01.
        if self.gateway_info.is_none() && p.len() >= 13 && p[0] == 0x01 && p[1] <= 0x10 {
            self.gateway_info = Some(p.to_vec());
        }
        // old-gen short status: <op> 03 <id> <val…>.
        if p.len() >= 4 && p[1] == 0x03 && matches!(p[0], 0x01 | 0x05 | 0x08) {
            self.oldgen += 1;
        }
        if let Some((id, s)) = crate::status::parse(p) {
            self.samples.insert(id, s);
        }
        if let Some(f) = session::parse_frame(p) {
            absorb_identity(&mut self.devices, &f);
            if let Some(a) = claimed_address(&f) {
                self.claimed.insert(a);
            }
            if let Some(t) = session::msg::parse_time_message(&f) {
                self.clock = Some(t);
            }
        }
    }

    /// The devices that identified themselves.
    pub fn identified(&self) -> Vec<DeviceInfo> {
        identified(self.devices.clone())
    }

    /// Every address that is taken, including nodes that were heard but did not
    /// identify themselves.
    pub fn used_addresses(&self) -> HashSet<u8> {
        self.devices.keys().chain(&self.claimed).copied().collect()
    }
}

/// Pick a source address nothing on the bus is using, without announcing it.
///
/// Starts high: enumeration shows real devices spread across the whole range,
/// but the upper end is the least populated on the coaches seen so far. A
/// session opened from a taken address is never acknowledged, so pass every
/// address heard ([`Survey::used_addresses`]) and the target's.
pub fn free_address(used: &HashSet<u8>) -> Option<u8> {
    (0xb0..=0xef)
        .chain(0x20..=0xaf)
        .find(|a| !used.contains(a))
}

/// The address a NETWORK frame claims. Only a claim comes from the broadcast
/// address; in a node's own NETWORK broadcast the first byte is its status.
fn claimed_address(f: &session::RxFrame) -> Option<u8> {
    (f.msg_type == session::MSG_NETWORK
        && f.src == session::ADDRESS_BROADCAST
        && f.data.len() >= 8)
        .then(|| f.data[0])
}

impl Client {
    /// Connect to the gateway.
    pub fn connect<A: ToSocketAddrs>(addr: A) -> io::Result<Self> {
        let mut last = io::Error::new(io::ErrorKind::InvalidInput, "no address to connect to");
        for a in addr.to_socket_addrs()? {
            match TcpStream::connect_timeout(&a, IO_TIMEOUT) {
                Ok(stream) => {
                    stream.set_nodelay(true).ok();
                    stream.set_write_timeout(Some(IO_TIMEOUT))?;
                    return Ok(Client {
                        stream,
                        decoder: Decoder::new(),
                        pending: VecDeque::new(),
                    });
                }
                Err(e) => last = e,
            }
        }
        Err(last)
    }

    fn send_wire(&mut self, wire: &[u8]) -> io::Result<()> {
        self.stream.write_all(wire).map_err(|e| match e.kind() {
            io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut => io::Error::new(
                io::ErrorKind::ConnectionAborted,
                "the gateway stopped accepting data",
            ),
            _ => e,
        })
    }

    /// Fill `buf` from the socket, waiting until `deadline` at most. `None` on a
    /// timeout; a connection closed by the gateway is an error, so that callers
    /// can tell it from a quiet bus.
    fn read_some(&mut self, buf: &mut [u8], deadline: Instant) -> io::Result<Option<usize>> {
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(None);
            }
            self.stream
                .set_read_timeout(Some(left.max(Duration::from_millis(1))))?;
            match self.stream.read(buf) {
                Ok(0) => {
                    return Err(io::Error::new(
                        io::ErrorKind::ConnectionAborted,
                        "the gateway closed the connection",
                    ))
                }
                Ok(n) => return Ok(Some(n)),
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::WouldBlock
                            | io::ErrorKind::TimedOut
                            | io::ErrorKind::Interrupted
                    ) => {}
                Err(e) => return Err(e),
            }
        }
    }

    /// The next CRC-valid payload, or `None` once `deadline` has passed.
    fn next_payload(&mut self, deadline: Instant) -> io::Result<Option<Vec<u8>>> {
        let mut buf = [0u8; 4096];
        loop {
            if let Some(p) = self.pending.pop_front() {
                return Ok(Some(p));
            }
            let Some(n) = self.read_some(&mut buf, deadline)? else {
                return Ok(None);
            };
            self.pending.extend(self.decoder.push(&buf[..n]));
        }
    }

    /// Send a raw IDS-CAN payload (without CRC/framing — this adds both).
    pub fn send_payload(&mut self, payload: &[u8]) -> io::Result<()> {
        self.send_wire(&cobs::encode(payload))
    }

    /// Keep reading for 0.8 s. Do this before dropping the client if nothing was
    /// read since the last frame was sent: closing a socket with unread data
    /// resets the connection, and the gateway may lose that frame.
    pub fn settle(&mut self) -> io::Result<()> {
        self.read_payloads_for(SETTLE, |_| {})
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
    ///
    /// Sends one command from a fixed source address without opening a session,
    /// which devices drop.
    #[deprecated(
        note = "opens no session, so devices ignore it; use `open_session` and `send_command`"
    )]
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
            // Only a lit fixture has a colour worth remembering; the mode byte
            // says so directly now, instead of inferring it from non-zero bytes.
            if let Some((id, crate::status::Sample::Light { on: true, v })) = crate::status::parse(p)
            {
                colors.insert(id, v);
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

    /// Probe which protocol generation the gateway speaks, by classifying the
    /// telemetry it pushes on connect.
    ///
    /// - **v2 (current app):** the gateway opens with a 13-byte
    ///   `GatewayInformation` event — payload `[0]=0x01` and, at `[4]`, the
    ///   `DeviceTableId` used to address every command. Its presence is
    ///   definitive.
    /// - **old-gen (our captures):** no such event; instead a stream of short
    ///   `<op> 03 <id> <val…>` status frames (`op` ∈ {01,05,08}).
    ///
    /// Returns `(gateway_information_payload, total_payloads, oldgen_status_frames)`.
    pub fn probe_generation(
        &mut self,
        dur: Duration,
    ) -> io::Result<(Option<Vec<u8>>, usize, usize)> {
        let mut s = Survey::default();
        self.read_payloads_for(dur, |p| s.absorb(p))?;
        Ok((s.gateway_info, s.total, s.oldgen))
    }

    /// Listen for `dur` and add everything heard to `survey`: the protocol
    /// generation, the devices, their status and the coach clock, in one pass.
    /// With `stop_on_newer` it returns as soon as the gateway turns out to be of
    /// the newer generation. `survey` keeps what was read before an error.
    pub fn survey(
        &mut self,
        survey: &mut Survey,
        dur: Duration,
        stop_on_newer: bool,
    ) -> io::Result<()> {
        self.read_payloads_until(dur, |p| {
            survey.absorb(p);
            if stop_on_newer && survey.gateway_info.is_some() {
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(())
            }
        })
    }

    /// Read raw socket bytes for `dur`, invoking `on_bytes` for each chunk.
    /// Unlike [`Self::read_payloads_for`] this does no COBS decoding, so it
    /// captures frames the decoder would drop (e.g. the device table).
    pub fn read_raw_for<F: FnMut(&[u8])>(
        &mut self,
        dur: Duration,
        mut on_bytes: F,
    ) -> io::Result<()> {
        let deadline = Instant::now() + dur;
        let mut buf = [0u8; 4096];
        while let Some(n) = self.read_some(&mut buf, deadline)? {
            on_bytes(&buf[..n]);
        }
        Ok(())
    }

    /// Read for `dur`, invoking `on_payload` for every complete, CRC-valid
    /// IDS-CAN payload received. Useful for `monitor` and for discovering
    /// device ids / the device table id. Fails with
    /// [`io::ErrorKind::ConnectionAborted`] if the gateway hangs up before `dur`
    /// is over; the payloads up to then have been handed to `on_payload`.
    pub fn read_payloads_for<F: FnMut(&[u8])>(
        &mut self,
        dur: Duration,
        mut on_payload: F,
    ) -> io::Result<()> {
        self.read_payloads_until(dur, |p| {
            on_payload(p);
            ControlFlow::Continue(())
        })
    }

    /// Like [`Self::read_payloads_for`], but `on_payload` can end it early.
    pub fn read_payloads_until<F: FnMut(&[u8]) -> ControlFlow<()>>(
        &mut self,
        dur: Duration,
        mut on_payload: F,
    ) -> io::Result<()> {
        let deadline = Instant::now() + dur;
        while let Some(p) = self.next_payload(deadline)? {
            if on_payload(&p).is_break() {
                break;
            }
        }
        Ok(())
    }

    /// Like [`Self::read_payloads_for`], but hands each payload to `on_frame`
    /// already decoded as an IDS-CAN [`session::RxFrame`].
    pub fn read_frames_for<F: FnMut(&session::RxFrame)>(
        &mut self,
        dur: Duration,
        mut on_frame: F,
    ) -> io::Result<()> {
        self.read_payloads_for(dur, |p| {
            if let Some(f) = session::parse_frame(p) {
                on_frame(&f);
            }
        })
    }
}

/// Fold one identity broadcast into an address → device map.
///
/// Exposed separately from [`Client::enumerate_devices`] so a caller can
/// enumerate **and** sample telemetry in a single pass over the stream. That
/// matters: the gateway dumps a burst of device state right after connect, so a
/// separate enumeration pass beforehand swallows it and the following snapshot
/// comes back half empty.
pub fn absorb_identity(map: &mut BTreeMap<u8, DeviceInfo>, f: &session::RxFrame) {
    // Identity broadcasts carry the real device address as the src; skip the
    // broadcast address (address-claim frames).
    if f.src == session::ADDRESS_BROADCAST {
        return;
    }
    let e = map.entry(f.src).or_insert_with(|| DeviceInfo::new(f.src));
    match f.msg_type {
        session::MSG_NETWORK if f.data.len() >= 8 => {
            // NETWORK: [status][protocolVersion][MAC48]
            e.status = Some(f.data[0]);
            e.mac = Some([f.data[2], f.data[3], f.data[4], f.data[5], f.data[6], f.data[7]]);
        }
        session::MSG_CIRCUIT_ID if f.data.len() >= 4 => {
            // CIRCUIT_ID: u32 BE
            e.circuit_id = Some(u32::from_be_bytes([f.data[0], f.data[1], f.data[2], f.data[3]]));
        }
        session::MSG_DEVICE_ID if f.data.len() >= 7 => {
            // DEVICE_ID: [ProductId u16][prodInst][DeviceType][FunctionName u16][devInst<<4|funcInst][caps?]
            e.product_id = Some(u16::from_be_bytes([f.data[0], f.data[1]]));
            e.device_type = Some(f.data[3]);
            e.function_name = Some(u16::from_be_bytes([f.data[4], f.data[5]]));
            e.device_instance = f.data[6] >> 4;
            e.function_instance = f.data[6] & 0x0F;
        }
        _ => {}
    }
}

/// Keep only the addresses that produced a `DEVICE_ID` (a fully-identified
/// device), dropping partial records.
pub fn identified(map: std::collections::BTreeMap<u8, DeviceInfo>) -> Vec<DeviceInfo> {
    map.into_values().filter(|d| d.device_type.is_some()).collect()
}

/// One enumerated device, assembled from its 1 Hz identity broadcasts. The
/// `address` is its current CAN node address (volatile); the stable identity is
/// `mac` + `device_type` + `device_instance` (the app's unique key).
#[derive(Debug, Clone)]
pub struct DeviceInfo {
    pub address: u8,
    pub device_type: Option<u8>,
    pub function_name: Option<u16>,
    pub function_instance: u8,
    pub device_instance: u8,
    pub product_id: Option<u16>,
    pub mac: Option<[u8; 6]>,
    pub circuit_id: Option<u32>,
    pub status: Option<u8>,
}

impl DeviceInfo {
    /// A bare record for an address we couldn't enumerate (unknown type/name).
    pub fn for_address(address: u8) -> Self {
        DeviceInfo::new(address)
    }

    fn new(address: u8) -> Self {
        DeviceInfo {
            address,
            device_type: None,
            function_name: None,
            function_instance: 0,
            device_instance: 0,
            product_id: None,
            mac: None,
            circuit_id: None,
            status: None,
        }
    }

    /// The user-facing name, exactly as the app derives it (or the device-type
    /// name if the FunctionName is unknown/absent).
    ///
    /// `FunctionName == 0` is the app's own `UNKNOWN` sentinel and means an
    /// **unpopulated channel**: an output on a multi-channel module that was
    /// never assigned a function (a spare tank input, an unwired H-bridge).
    /// Those still power up and broadcast, so we treat them like an absent name
    /// and fall back to the device type — real information, where `UNKNOWN`
    /// reads like a decoding failure. The official app hides them outright.
    pub fn name(&self) -> String {
        match self.function_name {
            Some(0) | None => {
                crate::descriptors::device_type_name(self.device_type.unwrap_or(0)).to_string()
            }
            Some(fnr) => crate::descriptors::friendly_name(fnr, self.function_instance),
        }
    }

    /// Whether this device announced a real function, i.e. it is a configured
    /// channel rather than a spare output. See [`DeviceInfo::name`].
    pub fn is_configured(&self) -> bool {
        !matches!(self.function_name, Some(0) | None)
    }

    /// The device category, from its `DeviceType`.
    pub fn kind(&self) -> crate::descriptors::Kind {
        crate::descriptors::kind(self.device_type.unwrap_or(0))
    }
}

/// Generator auto-start low-voltage setting for [`Client::set_auto_start`].
#[derive(Debug, Clone, Copy)]
pub enum LowVoltage {
    /// Disable low-voltage auto-start (writes the enable PID off).
    Disable,
    /// Enable and auto-start when the battery drops below this many volts.
    Volts(f32),
}

/// Result of a high-level [`Client::control`] call, for reporting to the user.
#[derive(Debug, Clone)]
pub struct ControlOutcome {
    /// The CAN source address we picked (or were given) for this session.
    pub src: u8,
    /// Whether the `RemoteControl` seed/key handshake completed.
    pub session_opened: bool,
    /// Whether the target broadcast a status that matches the command after it
    /// was sent. Stays `false` for commands whose effect the status doesn't
    /// show, see [`crate::command::confirmed_by`].
    pub device_responded: bool,
}

// ---------------------------------------------------------------------------
// IDS-CAN session layer: address claim → RemoteControl session → COMMAND.
// See `src/session.rs` and `docs/RE-STATUS.md` (2026-07-20). Timings are the
// app's: BUS_LISTEN_TIME 1 s, ADDRESS_CLAIM_TIMEOUT 1 s, MESSAGE_RETRY_TIME
// 500 ms, SESSION_TIMEOUT 5 s.

impl Client {
    /// Claim a CAN source address the way the app does (`AddressClaimManager`,
    /// `091:6985`): listen ~1 s to see which addresses are in use, pick a free
    /// one, broadcast a NETWORK address-claim `[addr, protoVer, MAC48]`, wait
    /// the claim timeout, and commit if no lower-MAC node contests it.
    ///
    /// `mac` is our node identity (use a locally-administered value); a numeric-
    /// ally lower MAC wins contention. `preferred`, if free, is tried first.
    pub fn claim_address(&mut self, mac: [u8; 6], preferred: Option<u8>) -> io::Result<u8> {
        self.claim_address_avoiding(mac, preferred, &HashSet::new())
    }

    /// Like [`Self::claim_address`], but also avoids addresses the caller
    /// already knows are taken.
    ///
    /// The ~1 s listen is **not** sufficient on its own. Identity broadcasts
    /// rotate slowly enough that a short listen hears only part of the bus, so a
    /// live device's address can look free and get claimed. Nothing reports the
    /// conflict: sessions opened from a colliding source are simply never
    /// acknowledged, which is indistinguishable from an unresponsive device.
    /// Callers that have already enumerated should pass what they found.
    pub fn claim_address_avoiding(
        &mut self,
        mac: [u8; 6],
        preferred: Option<u8>,
        known_used: &HashSet<u8>,
    ) -> io::Result<u8> {
        // 1. Listen to learn addresses currently on the bus.
        let mut used = known_used.clone();
        self.read_frames_for(Duration::from_millis(1100), |f| {
            if session::is_valid_device_address(f.src) {
                used.insert(f.src);
            }
            used.extend(claimed_address(f));
        })?;

        // 2. Candidate addresses: the caller's preference, then a mid-range sweep
        //    (real devices tend to sit low; we avoid 0 and 0xFF).
        let candidates = preferred
            .into_iter()
            .chain(0x20..=0xEF)
            .filter(|a| session::is_valid_device_address(*a));

        for addr in candidates {
            if used.contains(&addr) {
                continue;
            }
            let claim = session::build_frame(
                session::MSG_NETWORK,
                session::ADDRESS_BROADCAST,
                0,
                0,
                &session::msg::address_claim(addr, mac),
            );
            self.send_wire(&claim)?;

            // 3. Wait the claim timeout. A node already talking from this
            //    address, or a competing claim for it from a lower MAC, means we
            //    lose and must pick another.
            let mut lost = false;
            self.read_frames_for(Duration::from_millis(1100), |f| {
                if f.src == addr
                    || (claimed_address(f) == Some(addr) && f.data[2..8] < mac[..])
                {
                    lost = true;
                }
            })?;
            if !lost {
                return Ok(addr);
            }
            used.insert(addr);
        }
        Err(io::Error::new(
            io::ErrorKind::AddrNotAvailable,
            "no free CAN address to claim",
        ))
    }

    /// Open a `RemoteControl` session to `target` from our claimed `src`: send
    /// `SESSION_REQUEST_SEED`, wait for the gateway's seed, reply with
    /// `Encrypt(seed)`, and wait for the open acknowledgement. Resends the seed
    /// request every 500 ms. Returns `true` once the session is open, `false` on
    /// timeout (e.g. a device that doesn't gate this command behind a session).
    pub fn open_session(&mut self, src: u8, target: u8, session: session::SessionId) -> io::Result<bool> {
        let seed_req = session::build_frame(
            session::MSG_REQUEST,
            src,
            target,
            session::SESSION_REQUEST_SEED,
            &session::msg::request_seed(session),
        );
        self.send_wire(&seed_req)?;
        let mut last_tx = Instant::now();
        let mut sent_key = false;
        let deadline = Instant::now() + Duration::from_millis(2500);

        while Instant::now() < deadline {
            let tick = deadline.min(Instant::now() + Duration::from_millis(200));
            let frame = self.next_payload(tick)?.and_then(|p| session::parse_frame(&p));
            if let Some(f) = frame.filter(|f| f.src == target) {
                if !sent_key {
                    if let Some(seed) = session::msg::parse_seed_response(session, &f) {
                        let key = session::build_frame(
                            session::MSG_REQUEST,
                            src,
                            target,
                            session::SESSION_TRANSMIT_KEY,
                            &session::msg::transmit_key(session, seed),
                        );
                        self.send_wire(&key)?;
                        sent_key = true;
                    }
                } else if session::msg::is_session_open_ack(session, &f) {
                    return Ok(true);
                }
            }
            if !sent_key && last_tx.elapsed() > Duration::from_millis(500) {
                self.send_wire(&seed_req)?;
                last_tx = Instant::now();
            }
        }
        Ok(false)
    }

    /// Send one `SESSION_HEARTBEAT` (keeps a session alive; must recur <500 ms).
    pub fn session_heartbeat(&mut self, src: u8, target: u8, session: session::SessionId) -> io::Result<()> {
        let f = session::build_frame(
            session::MSG_REQUEST,
            src,
            target,
            session::SESSION_HEARTBEAT,
            &session::msg::session_id_only(session),
        );
        self.send_wire(&f)
    }

    /// End a session (`SESSION_END`).
    pub fn close_session(&mut self, src: u8, target: u8, session: session::SessionId) -> io::Result<()> {
        let f = session::build_frame(
            session::MSG_REQUEST,
            src,
            target,
            session::SESSION_END,
            &session::msg::session_id_only(session),
        );
        self.send_wire(&f)
    }

    /// Passively enumerate the devices on the bus, exactly as the app does — no
    /// request is sent. Every powered IDS-CAN node broadcasts its identity at
    /// 1 Hz using short (11-bit) CAN ids: `NETWORK` (type 0 → status + MAC),
    /// `CIRCUIT_ID` (type 1), `DEVICE_ID` (type 2 → DeviceType + FunctionName +
    /// instances + ProductId), `DEVICE_STATUS` (type 3). We accumulate them per
    /// source address over `dur` (~3 s captures the full 1 Hz set) and keep the
    /// addresses that produced a `DEVICE_ID` (a fully-identified device). To
    /// pick a free source address, use [`Self::survey`] instead: it also knows
    /// the addresses that were heard but not identified. All
    /// multi-byte fields are big-endian. See `docs/RE-STATUS.md`.
    pub fn enumerate_devices(&mut self, dur: Duration) -> io::Result<Vec<DeviceInfo>> {
        let mut map: BTreeMap<u8, DeviceInfo> = BTreeMap::new();
        self.read_frames_for(dur, |f| absorb_identity(&mut map, f))?;
        Ok(identified(map))
    }

    /// Send one device `COMMAND` (opcode + data from [`crate::command`]).
    pub fn send_command(&mut self, src: u8, target: u8, cmd: &Command) -> io::Result<()> {
        let (opcode, data) = cmd;
        self.send_wire(&session::build_frame(session::MSG_COMMAND, src, target, *opcode, data))
    }

    /// Broadcast the in-motion-lockout disarm the app sends before moving a
    /// hazardous device (awning/slide/jack): two `REQUEST` frames to the
    /// broadcast address carrying `0x55` then `0xAA`. A no-op when the bus isn't
    /// in a lockout; lights/relays are never gated by it. Refresh every ≤5 s
    /// while moving (the app throttles it to once per 5 s).
    pub fn disable_in_motion_lockout(&mut self, src: u8) -> io::Result<()> {
        for magic in [0x55u8, 0xAA] {
            let f = session::build_frame(
                session::MSG_REQUEST,
                src,
                session::ADDRESS_BROADCAST,
                session::REQUEST_DISABLE_LOCKOUT,
                &[magic],
            );
            self.send_wire(&f)?;
        }
        Ok(())
    }

    /// Passively read the coach's current network time, if some device is
    /// broadcasting it (`MESSAGE_TYPE 7`). Returns `(epoch since 2000, tz byte)`.
    pub fn read_network_time(&mut self, dur: Duration) -> io::Result<Option<(u32, u8)>> {
        let mut found = None;
        self.read_frames_for(dur, |f| {
            if found.is_none() {
                found = session::msg::parse_time_message(f);
            }
        })?;
        Ok(found)
    }

    /// Broadcast a network `TIME` message from `src` as the clock authority —
    /// how the app sets time for the whole bus (generator quiet hours included).
    /// `epoch` is seconds since 2000-01-01; sent a few times for reliability.
    pub fn broadcast_time(&mut self, src: u8, epoch: u32, tz: u8) -> io::Result<()> {
        let frame = session::build_frame(
            session::MSG_TIME,
            src,
            session::ADDRESS_BROADCAST,
            0,
            &session::msg::time_message(epoch, 0, tz),
        );
        for i in 0..3 {
            self.send_wire(&frame)?;
            if i < 2 {
                std::thread::sleep(Duration::from_millis(150));
            }
        }
        Ok(())
    }

    /// Write one PID to `target` (must already have an open Diagnostic session):
    /// send a `PID_READ_WRITE` REQUEST and confirm via the echoed read-back
    /// (`readback == value`). Retransmits a few times (the app retries at 250 ms,
    /// 6 s timeout). Returns whether the write was confirmed.
    pub fn pid_write(&mut self, src: u8, target: u8, pid: u16, value: u64) -> io::Result<bool> {
        let frame = session::build_frame(
            session::MSG_REQUEST,
            src,
            target,
            session::REQUEST_PID_READ_WRITE,
            &session::msg::pid_write(pid, value),
        );
        for _ in 0..6 {
            self.send_wire(&frame)?;
            let mut ok = false;
            self.read_payloads_until(Duration::from_millis(400), |p| {
                ok = session::parse_frame(p).is_some_and(|f| {
                    f.src == target && session::msg::parse_pid_response(pid, &f) == Some(value)
                });
                if ok {
                    ControlFlow::Break(())
                } else {
                    ControlFlow::Continue(())
                }
            })?;
            if ok {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Set the generator's quiet-hours schedule via PID writes under one held
    /// Diagnostic session. Writes `GENERATOR_QUIET_HOURS_ENABLED` (155) plus, when
    /// provided, start (148) / end (149) minutes-since-midnight and the
    /// disabled-days mask (447). Returns `(session_opened, [(pid_label, ok)…])`.
    ///
    /// The enable flag is written last when enabling and first when disabling,
    /// and the first unconfirmed write ends the batch, so quiet hours are never
    /// enabled with a window that wasn't stored. Writes not attempted are absent
    /// from the result. An unconfirmed mask of 0 (no exceptions) doesn't end the
    /// batch: quiet hours that an older mask may still suspend on some days are
    /// better than none.
    pub fn set_quiet_hours(
        &mut self,
        src: u8,
        target: u8,
        enabled: bool,
        start_min: Option<u16>,
        end_min: Option<u16>,
        disabled_days: Option<u8>,
    ) -> io::Result<(bool, Vec<(&'static str, bool)>)> {
        let sess = session::DIAGNOSTIC;
        let opened = self.open_session(src, target, sess)?;
        if !opened {
            return Ok((false, Vec::new()));
        }
        let mut results: Vec<(&'static str, bool)> = Vec::new();
        // Heartbeat before each write so the session never lapses mid-batch.
        let mut writes: Vec<(&'static str, u16, u64)> = Vec::new();
        if let Some(s) = start_min {
            writes.push(("start", 148, s as u64));
        }
        if let Some(e) = end_min {
            writes.push(("end", 149, e as u64));
        }
        if let Some(d) = disabled_days {
            writes.push(("days", 447, d as u64));
        }
        let at = if enabled { writes.len() } else { 0 };
        writes.insert(at, ("enabled", 155, enabled as u64));
        for (label, pid, value) in writes {
            self.session_heartbeat(src, target, sess)?;
            let ok = self.pid_write(src, target, pid, value)?;
            results.push((label, ok));
            if !ok && (pid, value) != (447, 0) {
                break;
            }
        }
        self.close_session(src, target, sess).ok();
        Ok((true, results))
    }

    /// Set the generator auto-start settings via PID writes under one held
    /// Diagnostic session. Each is optional (only provided ones are written):
    /// low-voltage threshold (disable, or a voltage → PID 150 + enable PID 446),
    /// auto-run duration minutes (PID 152), and minimum off-time minutes (PID
    /// 153). Matches the app's `PerformCommand(AutoStart*Mode)` (assembly 177).
    ///
    /// Low-voltage auto-start is not enabled (and `low-voltage-enabled` absent
    /// from the result) if the threshold wasn't confirmed: the generator could
    /// start by itself at whatever threshold was stored before.
    pub fn set_auto_start(
        &mut self,
        src: u8,
        target: u8,
        low_voltage: Option<LowVoltage>,
        duration_min: Option<u16>,
        off_time_min: Option<u16>,
    ) -> io::Result<(bool, Vec<(&'static str, bool)>)> {
        let sess = session::DIAGNOSTIC;
        let opened = self.open_session(src, target, sess)?;
        if !opened {
            return Ok((false, Vec::new()));
        }
        let mut results: Vec<(&'static str, bool)> = Vec::new();
        let mut write = |c: &mut Self, label, pid, value| -> io::Result<bool> {
            c.session_heartbeat(src, target, sess)?;
            let ok = c.pid_write(src, target, pid, value)?;
            results.push((label, ok));
            Ok(ok)
        };
        match low_voltage {
            Some(LowVoltage::Disable) => {
                write(self, "low-voltage-enabled", 446, 0)?;
            }
            Some(LowVoltage::Volts(v)) => {
                let stored = write(self, "low-voltage", 150, crate::command::volts_fixed(v))?;
                if stored {
                    write(self, "low-voltage-enabled", 446, 1)?;
                }
            }
            None => {}
        }
        if let Some(d) = duration_min {
            write(self, "duration", 152, d as u64)?;
        }
        if let Some(o) = off_time_min {
            write(self, "off-time", 153, o as u64)?;
        }
        self.close_session(src, target, sess).ok();
        Ok((true, results))
    }

    /// Send `cmd` and watch the target's status broadcasts for up to 2.5 s, until
    /// one matches the command. `None` if no status said anything about it (see
    /// [`crate::command::confirmed_by`]), else whether the last one matched and
    /// the state it reported.
    pub fn send_command_confirmed(
        &mut self,
        src: u8,
        target: u8,
        cmd: &Command,
    ) -> io::Result<Option<(bool, crate::status::Sample)>> {
        self.send_command(src, target, cmd)?;
        let mut last = None;
        let listen = if crate::command::is_confirmable(cmd) { READ_BACK } else { SETTLE };
        self.read_payloads_until(listen, |p| {
            if let Some((_, s)) = crate::status::parse(p).filter(|(id, _)| *id == target) {
                if let Some(ok) = crate::command::confirmed_by(cmd, s) {
                    last = Some((ok, s));
                    if ok {
                        return ControlFlow::Break(());
                    }
                }
            }
            ControlFlow::Continue(())
        })?;
        Ok(last)
    }

    /// High-level one-shot: open a `RemoteControl` session to `target`, send
    /// `cmd`, read the state back, then close the session.
    ///
    /// Without `src_override` it listens for 3 s and takes a source address that
    /// nothing uses. It does not announce a claim, since devices open no session
    /// after one (see `docs/TECHNICAL.md`); `_mac` is no longer used.
    pub fn control(
        &mut self,
        target: u8,
        cmd: Command,
        _mac: [u8; 6],
        src_override: Option<u8>,
    ) -> io::Result<ControlOutcome> {
        let sess = session::REMOTE_CONTROL;
        let src = match src_override {
            Some(s) => s,
            None => {
                let mut s = Survey::default();
                self.survey(&mut s, Duration::from_secs(3), false)?;
                let mut used = s.used_addresses();
                used.insert(target);
                free_address(&used).ok_or_else(|| {
                    io::Error::new(io::ErrorKind::AddrNotAvailable, "no free CAN address")
                })?
            }
        };
        let session_opened = self.open_session(src, target, sess)?;
        let state = self.send_command_confirmed(src, target, &cmd)?;
        let device_responded = matches!(state, Some((true, _)));
        self.close_session(src, target, sess).ok();
        Ok(ControlOutcome { src, session_opened, device_responded })
    }

    /// Drive a movement device (awning/slide/jack) under a live session. Opens a
    /// `RemoteControl` session, then each ~400 ms tick sends a heartbeat plus a
    /// `COMMAND` carrying the movement `code`, until `dur` elapses or `stop` is
    /// set. Always finishes with a stop (`code` 0) and closes the session. The
    /// gateway also halts the motor within ~1 s of frames ceasing (dead-man).
    ///
    /// `code` is the relay byte of a **Type 1** H-bridge; use
    /// [`Self::run_movement_commands`] for other movers.
    ///
    /// Returns `(hit_deadline, session_opened)`. A movement device that never
    /// opens a session almost certainly isn't at `target` — the address is wrong.
    pub fn run_movement_session(
        &mut self,
        target: u8,
        code: u8,
        dur: Duration,
        src: u8,
        stop: &std::sync::atomic::AtomicBool,
    ) -> io::Result<(bool, bool)> {
        use crate::command::hbridge_type1;
        let (go, halt) = (hbridge_type1(code), hbridge_type1(protocol::MOVE_STOP));
        self.run_movement_commands(target, &go, &halt, dur, src, stop)
    }

    /// Like [`Self::run_movement_session`], but repeats `go` while moving and
    /// ends with `halt`, so that it fits every H-bridge generation. Without a
    /// session nothing would move, so it then returns `(false, false)` at once.
    pub fn run_movement_commands(
        &mut self,
        target: u8,
        go: &Command,
        halt: &Command,
        dur: Duration,
        src: u8,
        stop: &std::sync::atomic::AtomicBool,
    ) -> io::Result<(bool, bool)> {
        use std::sync::atomic::Ordering::Relaxed;
        let sess = session::REMOTE_CONTROL;
        if !self.open_session(src, target, sess)? {
            // Only the acknowledgement may have been lost.
            self.close_session(src, target, sess).ok();
            return Ok((false, false));
        }
        // Unlock hazardous-mover gating before commanding the relay.
        self.disable_in_motion_lockout(src)?;
        let mut last_disarm = std::time::Instant::now();

        let tick = Duration::from_millis(400);
        let deadline = std::time::Instant::now() + dur;
        let mut hit_deadline = false;
        while !stop.load(Relaxed) {
            if std::time::Instant::now() >= deadline {
                hit_deadline = true;
                break;
            }
            if last_disarm.elapsed() > Duration::from_secs(4) {
                self.disable_in_motion_lockout(src)?;
                last_disarm = std::time::Instant::now();
            }
            self.session_heartbeat(src, target, sess)?;
            self.send_command(src, target, go)?;
            let until = (std::time::Instant::now() + tick).min(deadline);
            while std::time::Instant::now() < until && !stop.load(Relaxed) {
                std::thread::sleep(Duration::from_millis(40));
            }
        }
        // Stop, then end the session.
        self.send_command(src, target, halt)?;
        self.close_session(src, target, sess).ok();
        self.settle().ok();
        Ok((hit_deadline, true))
    }
}
