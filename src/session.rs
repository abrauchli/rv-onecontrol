//! IDS-CAN session layer — the piece that was missing, recovered 2026-07-20.
//!
//! Everything this gateway speaks is a single **29-bit IDS-CAN frame** bridged
//! over the TCP/COBS transport. A device **ignores a `COMMAND` frame unless a
//! `RemoteControl` session to it is open**.
//!
//! This module holds the two things a session needs:
//!
//! 1. The **CAN-ID codec** — how `(message-type, source-addr, target-addr,
//!    opcode)` pack into the 4 wire bytes we had been mis-reading as
//!    `flag`/`bus`/`device`/`sub-index`. (`IDS.Portable.CAN` `TransmitRaw`;
//!    `CAN_ID → ID` at `091:2693`.)
//! 2. The **session-key algorithm** `SESSION_ID.Encrypt(seed)` — a TEA-variant
//!    challenge/response, independently reimplemented in Rust from the observed
//!    algorithm (a standard TEA variant) as needed for interoperability with the
//!    gateway. No vendor code is included in this crate.
//!
//! ## Session handshake (client → gateway), all `REQUEST` frames
//!
//! Traced from `SessionClient.TryOpenSession` / `OnAdapterRx` (`091:12657+`):
//!
//! 1. **open**  → `REQUEST` op [`SESSION_REQUEST_SEED`], payload `[SessionID u16 BE]`
//! 2. gateway   → `RESPONSE` op 66, payload `[SessionID u16 BE][seed u32 BE]`
//! 3. **key**   → `REQUEST` op [`SESSION_TRANSMIT_KEY`], payload
//!    `[SessionID u16 BE][Encrypt(seed) u32 BE]`
//! 4. gateway   → `RESPONSE` op 67, payload `[SessionID u16 BE]` ⇒ **session open**
//! 5. **hold**  → `REQUEST` op [`SESSION_HEARTBEAT`] every <500 ms (5 s timeout)
//! 6. **close** → `REQUEST` op [`SESSION_END`]
//!
//! This is exactly the frame sequence we had mislabelled as a "movement
//! transaction" (`0x42/0x43/0x44/0x45` = 66/67/68/69); the 4-byte "client token"
//! in the commit frame was the `Encrypt(seed)` key.
//!
//! Confirmed live: a real device opens a session for the keys `encrypt` computes
//! (`docs/RE-STATUS.md`). The reference vectors in the tests are self-computed
//! and only guard the algorithm against regression.

/// IDS-CAN message types (`091:2527`). Point-to-point types have bit 7 set.
pub const MSG_NETWORK: u8 = 0;
/// Identity and status broadcasts, sent by every node at about 1 Hz.
pub const MSG_CIRCUIT_ID: u8 = 1;
pub const MSG_DEVICE_ID: u8 = 2;
pub const MSG_DEVICE_STATUS: u8 = 3;
/// Network TIME broadcast (a device acting as clock authority, `091:2525`).
pub const MSG_TIME: u8 = 7;
pub const MSG_REQUEST: u8 = 128;
pub const MSG_RESPONSE: u8 = 129;
pub const MSG_COMMAND: u8 = 130;
pub const MSG_EXT_STATUS: u8 = 131;

/// Session sub-command opcodes carried in the CAN-ID's data byte (`091:3372`).
pub const SESSION_READ_LIST: u8 = 64;
pub const SESSION_READ_STATUS: u8 = 65;
pub const SESSION_REQUEST_SEED: u8 = 66;
pub const SESSION_TRANSMIT_KEY: u8 = 67;
pub const SESSION_HEARTBEAT: u8 = 68;
pub const SESSION_END: u8 = 69;

/// REQUEST opcode 2 — the in-motion-lockout disarm the app broadcasts before
/// moving a hazardous device (awning/slide/jack). Payload is the magic `0x55`
/// then `0xAA` (`IDS.Portable.LogicalDevice` `SendDisableInMotionLockoutCommand`,
/// 105:135). A no-op if the bus isn't in a lockout; lights are never gated by it.
pub const REQUEST_DISABLE_LOCKOUT: u8 = 2;

/// REQUEST opcode 17 — PID read/write (`PID_READ_WRITE`, 091:3346). A write is a
/// REQUEST(128) with this opcode and payload `[PID u16 BE][value 48-bit BE]`;
/// the device replies RESPONSE(129)/17 echoing `[PID][new value]`. Requires a
/// **Diagnostic** session (id 2) on the target.
pub const REQUEST_PID_READ_WRITE: u8 = 17;

/// A `SESSION_ID`: its 16-bit id and the secret `Cypher` that seeds `encrypt`
/// (`IDS.Core.IDS_CAN.SESSION_ID`, assembly 092). Device commands use
/// [`REMOTE_CONTROL`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SessionId {
    pub value: u16,
    pub cypher: u32,
    pub name: &'static str,
}

pub const MANUFACTURING: SessionId = SessionId { value: 1, cypher: 2_976_620_821, name: "MANUFACTURING" };
pub const DIAGNOSTIC: SessionId = SessionId { value: 2, cypher: 3_133_065_982, name: "DIAGNOSTIC" };
pub const REPROGRAMMING: SessionId = SessionId { value: 3, cypher: 3_735_928_559, name: "REPROGRAMMING" };
/// The session type the app opens before any device on/off, dimmable, or RGB
/// command (`LogicalDeviceCommandRunnerIdsCan.SendCommandAsync`, `105:1415`).
pub const REMOTE_CONTROL: SessionId = SessionId { value: 4, cypher: 2_976_579_765, name: "REMOTE_CONTROL" };
pub const DAQ: SessionId = SessionId { value: 5, cypher: 184_594_741, name: "DAQ" };

impl SessionId {
    /// The challenge/response key for a gateway-issued `seed`. An independent
    /// reimplementation of the gateway's `SESSION_ID.Encrypt` (a 32-round TEA
    /// variant), written for interoperability; all math wraps mod 2^32.
    pub const fn encrypt(&self, seed: u32) -> u32 {
        let mut seed = seed;
        let mut num = self.cypher;
        let mut rounds = 32i32;
        let mut delta = 2_654_435_769u32; // 0x9E3779B9
        loop {
            seed = seed.wrapping_add(
                (num.wrapping_shl(4).wrapping_add(1_131_376_761))
                    ^ num.wrapping_add(delta)
                    ^ ((num >> 5).wrapping_add(1_919_510_376)),
            );
            rounds -= 1;
            if rounds <= 0 {
                break;
            }
            num = num.wrapping_add(
                (seed.wrapping_shl(4).wrapping_add(1_948_272_964))
                    ^ seed.wrapping_add(delta)
                    ^ ((seed >> 5).wrapping_add(1_400_073_827)),
            );
            delta = delta.wrapping_add(2_654_435_769);
        }
        seed
    }
}

/// Pack a point-to-point IDS-CAN identifier into the 4 wire bytes that follow
/// the length byte (big-endian, extended-id bit `0x80` set on the MSB). This is
/// the app's `TransmitRaw` serialization of `CAN_ID → ID` (`091:2693`).
///
/// The result is exactly the `<flag> <bus> <device> <sub>` bytes we used to
/// treat as opaque: `flag = 0x80 | (msg_type & 0x1C) | (src >> 6)`,
/// `bus = ((src & 0x3F) << 2) | (msg_type & 3)`, then target and opcode.
pub fn can_id_wire(msg_type: u8, src: u8, target: u8, opcode: u8) -> [u8; 4] {
    let id: u32 = (((msg_type & 0x1C) as u32) << 24)
        | ((src as u32) << 18)
        | (((msg_type & 0x03) as u32) << 16)
        | ((target as u32) << 8)
        | (opcode as u32);
    (id | 0x8000_0000).to_be_bytes()
}

/// Inverse of [`can_id_wire`]: decode the 4 CAN-ID bytes into
/// `(msg_type, src, target, opcode)`. Returns `None` if the extended-id bit is
/// not set. Used to reinterpret both our own frames and the gateway's telemetry.
pub fn decode_can_id(b: &[u8]) -> Option<(u8, u8, u8, u8)> {
    if b.len() < 4 || b[0] & 0x80 == 0 {
        return None;
    }
    let msg_type = 0x80 | (b[0] & 0x1C) | (b[1] & 0x03);
    let src = ((b[0] & 0x03) << 6) | (b[1] >> 2);
    Some((msg_type, src, b[2], b[3]))
}

/// The reserved broadcast address (`ADDRESS.BROADCAST`, `091:1914`).
pub const ADDRESS_BROADCAST: u8 = 0;

/// A valid device address is any non-zero value (`ADDRESS.IsValidDeviceAddress`,
/// `091:2432`).
pub fn is_valid_device_address(a: u8) -> bool {
    a != 0
}

/// Point-to-point message types have bit 7 set (`MESSAGE_TYPE.IsPointToPoint`,
/// `091:2553`); they serialize with the 4-byte extended CAN-ID. Everything else
/// (NETWORK, status broadcasts) uses the short 2-byte id.
pub fn is_point_to_point(msg_type: u8) -> bool {
    msg_type & 0x80 != 0
}

/// Build one wire frame — the length byte, the CAN identifier, then the data —
/// ready for [`crate::cobs::encode`] to add the CRC-8 and COBS framing. Mirrors
/// `CanAdapter.TransmitRaw` (`098:1864`): point-to-point types get the 4-byte
/// extended id (MSB `0x80`); NETWORK/short types get the 2-byte id.
pub fn build_frame(msg_type: u8, src: u8, target: u8, opcode: u8, data: &[u8]) -> Vec<u8> {
    let mut p = Vec::with_capacity(5 + data.len());
    p.push(data.len() as u8);
    if is_point_to_point(msg_type) {
        p.extend_from_slice(&can_id_wire(msg_type, src, target, opcode));
    } else {
        let idv = (((msg_type & 0x07) as u16) << 8) | src as u16;
        p.extend_from_slice(&idv.to_be_bytes());
    }
    p.extend_from_slice(data);
    crate::cobs::encode(&p)
}

/// A parsed, COBS-decoded IDS-CAN frame (the length byte stripped, id decoded).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RxFrame {
    pub msg_type: u8,
    pub src: u8,
    pub target: u8,
    pub opcode: u8,
    pub data: Vec<u8>,
}

/// Decode a COBS payload (`[len][can-id][data…]`) into an [`RxFrame`]. The length
/// byte's `0x10` bit is the adapter's echo/loopback flag (`098:1922`) and is
/// masked off. Returns `None` if the buffer is too short to hold the id.
pub fn parse_frame(payload: &[u8]) -> Option<RxFrame> {
    if payload.len() < 3 {
        return None;
    }
    let len = (payload[0] & 0x0F) as usize; // data length is 0..8
    let extended = payload[1] & 0x80 != 0;
    if extended {
        let (msg_type, src, target, opcode) = decode_can_id(&payload[1..])?;
        let data = payload.get(5..5 + len).unwrap_or(&[]).to_vec();
        Some(RxFrame { msg_type, src, target, opcode, data })
    } else {
        let idv = u16::from_be_bytes([payload[1], payload[2]]);
        let msg_type = ((idv >> 8) & 0x07) as u8;
        let src = (idv & 0xFF) as u8;
        let data = payload.get(3..3 + len).unwrap_or(&[]).to_vec();
        Some(RxFrame { msg_type, src, target: ADDRESS_BROADCAST, opcode: 0, data })
    }
}

/// Session-layer message payloads (the `data` after the CAN-id), big-endian per
/// `PAYLOAD.Append` (`090:864`).
pub mod msg {
    use super::*;

    /// `SESSION_REQUEST_SEED` data: the 2-byte session id (`091:12676`).
    pub fn request_seed(session: SessionId) -> Vec<u8> {
        session.value.to_be_bytes().to_vec()
    }

    /// `SESSION_TRANSMIT_KEY` data: session id then `Encrypt(seed)` (`091:12712`).
    pub fn transmit_key(session: SessionId, seed: u32) -> Vec<u8> {
        let mut d = session.value.to_be_bytes().to_vec();
        d.extend_from_slice(&session.encrypt(seed).to_be_bytes());
        d
    }

    /// `SESSION_HEARTBEAT` / `SESSION_END` data: the 2-byte session id.
    pub fn session_id_only(session: SessionId) -> Vec<u8> {
        session.value.to_be_bytes().to_vec()
    }

    /// Extract the gateway's seed from a `SESSION_REQUEST_SEED` response
    /// (`RESPONSE`, opcode 66, data = `[session u16 BE][seed u32 BE]`, `091:12707`).
    pub fn parse_seed_response(session: SessionId, f: &RxFrame) -> Option<u32> {
        if f.msg_type == MSG_RESPONSE
            && f.opcode == SESSION_REQUEST_SEED
            && f.data.len() >= 6
            && u16::from_be_bytes([f.data[0], f.data[1]]) == session.value
        {
            Some(u32::from_be_bytes([f.data[2], f.data[3], f.data[4], f.data[5]]))
        } else {
            None
        }
    }

    /// True if this frame is the gateway confirming the key (`RESPONSE`, opcode
    /// 67, data = `[session u16 BE]`, `091:12715`) → the session is now open.
    pub fn is_session_open_ack(session: SessionId, f: &RxFrame) -> bool {
        f.msg_type == MSG_RESPONSE
            && f.opcode == SESSION_TRANSMIT_KEY
            && f.data.len() >= 2
            && u16::from_be_bytes([f.data[0], f.data[1]]) == session.value
    }

    /// The NETWORK address-claim data: `[addr, protocolVersion, MAC48 BE]`
    /// (`091:7159`). `IDS_CAN_VERSION_NUMBER` — we announce the latest (1.6 = 7).
    pub const PROTOCOL_VERSION: u8 = 7;
    pub fn address_claim(addr: u8, mac: [u8; 6]) -> Vec<u8> {
        let mut d = vec![addr, PROTOCOL_VERSION];
        d.extend_from_slice(&mac);
        d
    }

    /// A PID-write `PID_READ_WRITE` payload: `[PID u16 BE][value 48-bit BE]`.
    /// The value is always the full 48 bits, left-zero-padded (`RequestWrite`,
    /// 091:10541); a `UINT8`/`UINT16` PID just uses the low byte(s).
    pub fn pid_write(pid: u16, value: u64) -> Vec<u8> {
        let mut d = pid.to_be_bytes().to_vec();
        d.extend_from_slice(&value.to_be_bytes()[2..8]); // low 48 bits, big-endian
        d
    }

    /// A network `TIME` broadcast payload (8 bytes): `[epoch u32 BE]
    /// [timeSinceClockSet u16 BE][timeZone u8][0]` (`TIME_MESSAGE_PAYLOAD`,
    /// 091:9952). `epoch` = seconds since 2000-01-01. `time_since_clock_set` = 0
    /// means "just set" (most authoritative); the top 2 bits are a unit scale.
    pub fn time_message(epoch: u32, time_since_clock_set: u16, time_zone: u8) -> Vec<u8> {
        let mut d = epoch.to_be_bytes().to_vec();
        d.extend_from_slice(&time_since_clock_set.to_be_bytes());
        d.push(time_zone);
        d.push(0);
        d
    }

    /// Decode a `TIME` broadcast → `(epoch since 2000, timeZone byte)`.
    pub fn parse_time_message(f: &RxFrame) -> Option<(u32, u8)> {
        if f.msg_type == MSG_TIME && f.data.len() >= 7 {
            let epoch = u32::from_be_bytes([f.data[0], f.data[1], f.data[2], f.data[3]]);
            Some((epoch, f.data[6]))
        } else {
            None
        }
    }

    /// Read back the value from a `PID_READ_WRITE` response (`RESPONSE`, opcode
    /// 17, data `[PID u16 BE][value…BE]`); success is `readback == written`.
    pub fn parse_pid_response(pid: u16, f: &RxFrame) -> Option<u64> {
        if f.msg_type == MSG_RESPONSE
            && f.opcode == REQUEST_PID_READ_WRITE
            && f.data.len() >= 2
            && u16::from_be_bytes([f.data[0], f.data[1]]) == pid
        {
            Some(f.data[2..].iter().fold(0u64, |acc, &b| (acc << 8) | b as u64))
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Reference vectors for the recovered TEA-variant. These are self-computed
    // (no device-captured seed→key pair exists yet), so they guard against
    // regression, not against a wrong reading of the device.
    #[test]
    fn encrypt_remote_control_reference() {
        assert_eq!(REMOTE_CONTROL.encrypt(0x0000_0000), 0xa935_f52d);
        assert_eq!(REMOTE_CONTROL.encrypt(0x0000_0001), 0xd6ab_88ad);
        assert_eq!(REMOTE_CONTROL.encrypt(0x1122_3344), 0x0513_30ef);
    }

    // The CAN-ID codec must reproduce the bytes we captured (and previously
    // mis-modelled as flag/bus/device/sub-index).
    #[test]
    fn captured_switch_command_is_a_can_frame() {
        // Reference capture: `01 80 d6 <dev> 00 83` — the 4 id bytes are 80 d6 <dev> 00.
        let dev = 0x67;
        assert_eq!(can_id_wire(MSG_COMMAND, 0x35, dev, 0x00), [0x80, 0xd6, dev, 0x00]);
        assert_eq!(decode_can_id(&[0x80, 0xd6, dev, 0x00]), Some((MSG_COMMAND, 0x35, dev, 0x00)));
    }

    #[test]
    fn captured_rgb_and_session_frames_decode() {
        // Second capture used source address 0x4a → flag 0x81.
        let dev = 0xa6;
        // RGB solid: `08 81 2a <dev> 00 …` → COMMAND, src 0x4a, opcode 0.
        assert_eq!(can_id_wire(MSG_COMMAND, 0x4a, dev, 0x00), [0x81, 0x2a, dev, 0x00]);
        // "movement begin" `02 81 28 <dev> 42 …` is really SESSION_REQUEST_SEED.
        assert_eq!(
            can_id_wire(MSG_REQUEST, 0x4a, dev, SESSION_REQUEST_SEED),
            [0x81, 0x28, dev, 0x42]
        );
        assert_eq!(
            decode_can_id(&[0x81, 0x28, dev, 0x43]),
            Some((MSG_REQUEST, 0x4a, dev, SESSION_TRANSMIT_KEY))
        );
    }

    #[test]
    fn build_and_parse_switch_command_roundtrips() {
        // Pre-COBS frame for the captured switch ON: `01 80 d6 67 00 83`.
        let mut raw = vec![1u8];
        raw.extend_from_slice(&can_id_wire(MSG_COMMAND, 0x35, 0x67, 0x00));
        raw.push(0x83);
        assert_eq!(raw, vec![0x01, 0x80, 0xd6, 0x67, 0x00, 0x83]);

        let f = parse_frame(&raw).unwrap();
        assert_eq!(
            f,
            RxFrame { msg_type: MSG_COMMAND, src: 0x35, target: 0x67, opcode: 0, data: vec![0x83] }
        );
        // The framed wire equals the COBS encoding of that payload.
        assert_eq!(build_frame(MSG_COMMAND, 0x35, 0x67, 0x00, &[0x83]), crate::cobs::encode(&raw));
    }

    #[test]
    fn seed_key_handshake_payloads() {
        let s = REMOTE_CONTROL;
        assert_eq!(msg::request_seed(s), vec![0x00, 0x04]); // session id 4, BE
        let mut expect = vec![0x00, 0x04];
        expect.extend_from_slice(&s.encrypt(0x1122_3344).to_be_bytes());
        assert_eq!(msg::transmit_key(s, 0x1122_3344), expect);

        let resp = RxFrame {
            msg_type: MSG_RESPONSE,
            src: 0x67,
            target: 0x2a,
            opcode: SESSION_REQUEST_SEED,
            data: vec![0x00, 0x04, 0x11, 0x22, 0x33, 0x44],
        };
        assert_eq!(msg::parse_seed_response(s, &resp), Some(0x1122_3344));
    }

    #[test]
    fn pid_write_payloads() {
        // Quiet-hours sample writes (payload = [PID u16 BE][value 48-bit BE]).
        assert_eq!(msg::pid_write(155, 1), vec![0x00, 0x9b, 0, 0, 0, 0, 0, 0x01]);
        assert_eq!(msg::pid_write(148, 1320), vec![0x00, 0x94, 0, 0, 0, 0, 0x05, 0x28]);
        assert_eq!(msg::pid_write(149, 480), vec![0x00, 0x95, 0, 0, 0, 0, 0x01, 0xe0]);
        assert_eq!(msg::pid_write(447, 0), vec![0x01, 0xbf, 0, 0, 0, 0, 0, 0]);
        // Round-trips as a REQUEST opcode-17 frame, and the response reads back.
        let resp = RxFrame {
            msg_type: MSG_RESPONSE,
            src: 0x7c,
            target: 0x20,
            opcode: REQUEST_PID_READ_WRITE,
            data: vec![0x00, 0x94, 0x05, 0x28],
        };
        assert_eq!(msg::parse_pid_response(148, &resp), Some(1320));
    }

    #[test]
    fn identity_broadcasts_decode() {
        // DEVICE_ID (type 2) from device 0xad, seen live: `0006c403003100`.
        // Pre-COBS payload: [len=7][id 02 ad][data…].
        let did = [0x07, 0x02, 0xad, 0x00, 0x06, 0xc4, 0x03, 0x00, 0x31, 0x00];
        let f = parse_frame(&did).unwrap();
        assert_eq!((f.msg_type, f.src), (2, 0xad));
        assert_eq!(f.data, vec![0x00, 0x06, 0xc4, 0x03, 0x00, 0x31, 0x00]);
        // -> ProductId 6, DeviceType 3 (latching relay), FunctionName 0x31=49.
        assert_eq!(u16::from_be_bytes([f.data[4], f.data[5]]), 49);
        assert_eq!(crate::descriptors::friendly_name(49, f.data[6] & 0x0F), "Awning Light");

        // NETWORK (type 0) from device 0x27: `000b0000000568d6` — note the id's
        // high byte is 0x00 (the COBS transport carries it).
        let net = [0x08, 0x00, 0x27, 0x00, 0x0b, 0x00, 0x00, 0x00, 0x05, 0x68, 0xd6];
        let f = parse_frame(&net).unwrap();
        assert_eq!((f.msg_type, f.src), (0, 0x27));
        assert_eq!(&f.data[2..8], &[0x00, 0x00, 0x00, 0x05, 0x68, 0xd6]); // MAC
    }

    #[test]
    fn address_claim_is_a_short_network_frame() {
        // NETWORK (msg 0) from broadcast src, data = [addr, ver, mac48].
        let mac = [0x02, 0x00, 0x00, 0x11, 0x22, 0x33];
        let raw_expected = {
            let mut p = vec![8u8, 0x00, 0x00]; // len=8, short id 0x0000
            p.extend_from_slice(&msg::address_claim(0x1e, mac));
            p
        };
        assert_eq!(
            build_frame(MSG_NETWORK, ADDRESS_BROADCAST, 0, 0, &msg::address_claim(0x1e, mac)),
            crate::cobs::encode(&raw_expected)
        );
        // Round-trips through the short-id parser.
        let f = parse_frame(&raw_expected).unwrap();
        assert_eq!(f.msg_type, MSG_NETWORK);
        assert_eq!(f.data[0], 0x1e);
    }
}
