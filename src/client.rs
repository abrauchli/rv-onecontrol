//! Blocking TCP client for the OneControl gateway.

use std::io::{self, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::Duration;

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

    /// Send a raw IDS-CAN payload (without CRC/framing — this adds both).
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
        let mut gw_info: Option<Vec<u8>> = None;
        let mut total = 0usize;
        let mut oldgen = 0usize;
        self.read_payloads_for(dur, |p| {
            total += 1;
            // v2 GatewayInformation: 13-byte payload, EventType 0x01, and a
            // plausible (small) protocol-version-major in byte 1 to avoid a
            // stray old-gen frame that happens to start 0x01.
            if gw_info.is_none() && p.len() >= 13 && p[0] == 0x01 && p[1] <= 0x10 {
                gw_info = Some(p.to_vec());
            }
            // old-gen short status: <op> 03 <id> <val…>.
            if p.len() >= 4 && p[1] == 0x03 && matches!(p[0], 0x01 | 0x05 | 0x08) {
                oldgen += 1;
            }
        })?;
        Ok((gw_info, total, oldgen))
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
    /// IDS-CAN payload received. Useful for `monitor` and for discovering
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
pub fn absorb_identity(map: &mut std::collections::BTreeMap<u8, DeviceInfo>, f: &session::RxFrame) {
    // Identity broadcasts carry the real device address as the src; skip the
    // broadcast address (address-claim frames).
    if f.src == session::ADDRESS_BROADCAST {
        return;
    }
    let e = map.entry(f.src).or_insert_with(|| DeviceInfo::new(f.src));
    match f.msg_type {
        0 if f.data.len() >= 8 => {
            // NETWORK: [status][protocolVersion][MAC48]
            e.status = Some(f.data[0]);
            e.mac = Some([f.data[2], f.data[3], f.data[4], f.data[5], f.data[6], f.data[7]]);
        }
        1 if f.data.len() >= 4 => {
            // CIRCUIT_ID: u32 BE
            e.circuit_id = Some(u32::from_be_bytes([f.data[0], f.data[1], f.data[2], f.data[3]]));
        }
        2 if f.data.len() >= 7 => {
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
    /// The CAN source address we claimed (or were given) for this session.
    pub src: u8,
    /// Whether the `RemoteControl` seed/key handshake completed.
    pub session_opened: bool,
    /// Whether the target device emitted any frame after the command (an echo /
    /// status update — evidence the command was received).
    pub device_responded: bool,
}

// ---------------------------------------------------------------------------
// IDS-CAN session layer: address claim → RemoteControl session → COMMAND.
// See `src/session.rs` and `docs/RE-STATUS.md` (2026-07-20). Timings are the
// app's: BUS_LISTEN_TIME 1 s, ADDRESS_CLAIM_TIMEOUT 1 s, MESSAGE_RETRY_TIME
// 500 ms, SESSION_TIMEOUT 5 s.

impl Client {
    fn send_frame(&mut self, wire: &[u8]) -> io::Result<()> {
        self.stream.write_all(wire)?;
        self.stream.flush()
    }

    /// Claim a CAN source address the way the app does (`AddressClaimManager`,
    /// `091:6985`): listen ~1 s to see which addresses are in use, pick a free
    /// one, broadcast a NETWORK address-claim `[addr, protoVer, MAC48]`, wait
    /// the claim timeout, and commit if no lower-MAC node contests it.
    ///
    /// `mac` is our node identity (use a locally-administered value); a numeric-
    /// ally lower MAC wins contention. `preferred`, if free, is tried first.
    pub fn claim_address(&mut self, mac: [u8; 6], preferred: Option<u8>) -> io::Result<u8> {
        self.claim_address_avoiding(mac, preferred, &std::collections::HashSet::new())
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
        known_used: &std::collections::HashSet<u8>,
    ) -> io::Result<u8> {
        // 1. Listen to learn addresses currently on the bus.
        let mut used = known_used.clone();
        self.read_frames_for(Duration::from_millis(1100), |f| {
            if session::is_valid_device_address(f.src) {
                used.insert(f.src);
            }
            // A NETWORK claim advertises the claimed address in data[0].
            if f.msg_type == session::MSG_NETWORK && !f.data.is_empty() {
                used.insert(f.data[0]);
            }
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
            self.send_frame(&claim)?;

            // 3. Wait the claim timeout; a competing claim for the same address
            //    from a lower MAC means we lose and must pick another.
            let mut lost = false;
            self.read_frames_for(Duration::from_millis(1100), |f| {
                if f.msg_type == session::MSG_NETWORK
                    && f.data.len() >= 8
                    && f.data[0] == addr
                    && f.data[2..8] < mac[..]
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
        self.stream.set_read_timeout(Some(Duration::from_millis(200)))?;
        let seed_req = session::build_frame(
            session::MSG_REQUEST,
            src,
            target,
            session::SESSION_REQUEST_SEED,
            &session::msg::request_seed(session),
        );
        self.send_frame(&seed_req)?;
        let mut last_tx = std::time::Instant::now();
        let mut sent_key = false;
        let deadline = std::time::Instant::now() + Duration::from_millis(2500);
        let mut buf = [0u8; 4096];

        while std::time::Instant::now() < deadline {
            let payloads = match self.stream.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => self.decoder.push(&buf[..n]),
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => Vec::new(),
                Err(e) if e.kind() == io::ErrorKind::TimedOut => Vec::new(),
                Err(e) => return Err(e),
            };
            for p in &payloads {
                let Some(f) = session::parse_frame(p) else { continue };
                if f.src != target {
                    continue;
                }
                if !sent_key {
                    if let Some(seed) = session::msg::parse_seed_response(session, &f) {
                        let key = session::build_frame(
                            session::MSG_REQUEST,
                            src,
                            target,
                            session::SESSION_TRANSMIT_KEY,
                            &session::msg::transmit_key(session, seed),
                        );
                        self.stream.write_all(&key)?;
                        self.stream.flush()?;
                        sent_key = true;
                    }
                } else if session::msg::is_session_open_ack(session, &f) {
                    return Ok(true);
                }
            }
            if !sent_key && last_tx.elapsed() > Duration::from_millis(500) {
                self.send_frame(&seed_req)?;
                last_tx = std::time::Instant::now();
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
        self.send_frame(&f)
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
        self.send_frame(&f)
    }

    /// Passively enumerate the devices on the bus, exactly as the app does — no
    /// request is sent. Every powered IDS-CAN node broadcasts its identity at
    /// 1 Hz using short (11-bit) CAN ids: `NETWORK` (type 0 → status + MAC),
    /// `CIRCUIT_ID` (type 1), `DEVICE_ID` (type 2 → DeviceType + FunctionName +
    /// instances + ProductId), `DEVICE_STATUS` (type 3). We accumulate them per
    /// source address over `dur` (~3 s captures the full 1 Hz set) and keep the
    /// addresses that produced a `DEVICE_ID` (a fully-identified device). All
    /// multi-byte fields are big-endian. See `docs/RE-STATUS.md`.
    pub fn enumerate_devices(&mut self, dur: Duration) -> io::Result<Vec<DeviceInfo>> {
        let mut map: std::collections::BTreeMap<u8, DeviceInfo> = std::collections::BTreeMap::new();
        self.read_frames_for(dur, |f| absorb_identity(&mut map, f))?;
        Ok(identified(map))
    }

    /// Send one device `COMMAND` (opcode + data from [`crate::command`]).
    pub fn send_command(&mut self, src: u8, target: u8, cmd: &Command) -> io::Result<()> {
        let (opcode, data) = cmd;
        self.send_frame(&session::build_frame(session::MSG_COMMAND, src, target, *opcode, data))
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
            self.send_frame(&f)?;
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
            self.send_frame(&frame)?;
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
            self.send_frame(&frame)?;
            let mut ok = false;
            self.read_frames_for(Duration::from_millis(400), |f| {
                if f.src == target && session::msg::parse_pid_response(pid, f) == Some(value) {
                    ok = true;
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
        let mut writes: Vec<(&'static str, u16, u64)> = vec![("enabled", 155, enabled as u64)];
        if let Some(s) = start_min {
            writes.push(("start", 148, s as u64));
        }
        if let Some(e) = end_min {
            writes.push(("end", 149, e as u64));
        }
        if let Some(d) = disabled_days {
            writes.push(("days", 447, d as u64));
        }
        for (label, pid, value) in writes {
            self.session_heartbeat(src, target, sess)?;
            results.push((label, self.pid_write(src, target, pid, value)?));
        }
        self.close_session(src, target, sess).ok();
        Ok((true, results))
    }

    /// Set the generator auto-start settings via PID writes under one held
    /// Diagnostic session. Each is optional (only provided ones are written):
    /// low-voltage threshold (disable, or a voltage → PID 150 + enable PID 446),
    /// auto-run duration minutes (PID 152), and minimum off-time minutes (PID
    /// 153). Matches the app's `PerformCommand(AutoStart*Mode)` (assembly 177).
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
        let mut write = |c: &mut Self, label, pid, value| -> io::Result<()> {
            c.session_heartbeat(src, target, sess)?;
            let ok = c.pid_write(src, target, pid, value)?;
            results.push((label, ok));
            Ok(())
        };
        match low_voltage {
            Some(LowVoltage::Disable) => write(self, "low-voltage-enabled", 446, 0)?,
            Some(LowVoltage::Volts(v)) => {
                write(self, "low-voltage", 150, crate::command::volts_fixed(v))?;
                write(self, "low-voltage-enabled", 446, 1)?;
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

    /// High-level one-shot: claim an address (unless `src_override` is set), open
    /// a `RemoteControl` session to `target`, send `cmd`, note any device
    /// response, then close the session. This is the full, faithful path the app
    /// uses for switches / RGB / dimmable commands.
    pub fn control(
        &mut self,
        target: u8,
        cmd: Command,
        mac: [u8; 6],
        src_override: Option<u8>,
    ) -> io::Result<ControlOutcome> {
        let sess = session::REMOTE_CONTROL;
        let src = match src_override {
            Some(s) => s,
            None => self.claim_address(mac, None)?,
        };
        let session_opened = self.open_session(src, target, sess)?;
        self.send_command(src, target, &cmd)?;

        // Watch briefly for any frame from the target — its status echo.
        let mut device_responded = false;
        self.read_frames_for(Duration::from_millis(800), |f| {
            if f.src == target {
                device_responded = true;
            }
        })?;

        self.close_session(src, target, sess).ok();
        Ok(ControlOutcome { src, session_opened, device_responded })
    }

    /// Drive a movement device (awning/slide/jack) under a live session. Opens a
    /// `RemoteControl` session, then each ~400 ms tick sends a heartbeat plus a
    /// `COMMAND` carrying the movement `code`, until `dur` elapses or `stop` is
    /// set. Always finishes with a stop (`code` 0) and closes the session. The
    /// gateway also halts the motor within ~1 s of frames ceasing (dead-man).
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
        use std::sync::atomic::Ordering::Relaxed;
        let sess = session::REMOTE_CONTROL;
        let session_opened = self.open_session(src, target, sess)?;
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
            self.send_command(src, target, &(0x00, vec![code]))?;
            let until = (std::time::Instant::now() + tick).min(deadline);
            while std::time::Instant::now() < until && !stop.load(Relaxed) {
                std::thread::sleep(Duration::from_millis(40));
            }
        }
        // Stop, then end the session.
        self.send_command(src, target, &(0x00, vec![protocol::MOVE_STOP]))?;
        self.close_session(src, target, sess).ok();
        Ok((hit_deadline, session_opened))
    }
}
