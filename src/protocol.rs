//! MyRvLink application-layer messages (device commands).
//!
//! The device on/off command, decoded from the capture and cross-checked
//! against the decompiled app, is a 6-byte payload that the COBS transport
//! ([`crate::cobs`]) frames onto the wire:
//!
//! ```text
//! 01 80 d6 <device-id> 00 <state>
//! │  │  │  │           │  └ 0x83 = ON, 0x80 = OFF  (low bit = on/off)
//! │  │  │  │           └ constant
//! │  │  │  └ device id (circuit id from the gateway's device table)
//! │  │  └ DeviceTableId — identifies the loaded device table (see below)
//! │  └ constant flag
//! └ message class
//! ```
//!
//! `crate::cobs::encode` then appends a CRC-8 and COBS-frames it, reproducing
//! the captured wire bytes exactly (see `tests/protocol.rs`).
//!
//! ## General command layout
//!
//! A second capture (leveler + RGB session) generalized the frame. Every
//! command is:
//!
//! ```text
//! <vlen> <flag> <bus> <device-id> 0x00 <value…>
//! │      │      │     │           │    └ vlen value bytes (state / color / …)
//! │      │      │     │           └ constant separator
//! │      │      │     └ device id (circuit id)
//! │      │      └ session **bus id** (byte 3) — see below
//! │      └ flag: 0x80 (reference) / 0x81 (leveler+RGB session)
//! └ number of value bytes that follow the separator
//! ```
//!
//! - on/off: one value byte → `vlen=01`, value `0x83`(on)/`0x80`(off).
//! - RGB:    eight value bytes → `vlen=08`, `<mode> <r> <g> <b> <trailing4>`.
//!
//! ## The bus id (byte 3) varies per session
//!
//! Byte 3 (the old "DeviceTableId") was `0xd6` in the first capture and `0x2a`
//! in the second — it is reassigned each session. Crucially, the gateway
//! **broadcasts device status in this same command format**, so a client can
//! learn the current value by watching the stream: any received frame whose
//! flag byte is `0x80`/`0x81` carries the live bus id in byte 3. See
//! [`crate::client::Client::discover_bus_id`].
//!
//! Everything here is capture-specific until confirmed live on your coach.
//! See the crate README and `docs/APP-INTERNALS.md`.

use crate::cobs;

/// Message-class / flag prefix seen on every device command (`01 80`).
pub const COMMAND_PREFIX: [u8; 2] = [0x01, 0x80];

/// Flag byte (byte 2). The reference on/off capture used `0x80`; the later
/// leveler/RGB session used `0x81`. The low bit looks like a protocol/sequence
/// flag; either is accepted in practice. `0x81` is what current firmware emits.
pub const FLAG_LEGACY: u8 = 0x80;
pub const FLAG: u8 = 0x81;

/// Session **bus id** (byte 3). Reassigned each session (see module docs);
/// discover the live value with [`crate::client::Client::discover_bus_id`].
/// `0xd6` was the value in the reference capture and is the fallback default.
pub const DEFAULT_DEVICE_TABLE_ID: u8 = 0xD6;

/// RGB light mode byte (first value byte of an RGB command / telemetry).
/// Mode `0x00` is the light's off state (confirmed live: an off accent light
/// reports `08 03 <id> 00 00 00 00 …`).
pub const RGB_MODE_OFF: u8 = 0x00;
pub const RGB_MODE_SOLID: u8 = 0x01;
pub const RGB_MODE_RAINBOW: u8 = 0x08;

/// Observed state byte values (low bit is the actual on/off).
pub const STATE_ON: u8 = 0x83;
pub const STATE_OFF: u8 = 0x80;

/// A controllable output, identified by its one-byte device id.
///
/// The named ids below are from the reference capture; your coach will differ —
/// discover ids with `monitor` and use [`Device::from_id`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Device {
    pub id: u8,
    pub name: &'static str,
}

impl Device {
    pub const fn from_id(id: u8) -> Self {
        Device { id, name: "custom" }
    }
}

/// Devices identified in the reference capture. Lighting was two channels.
pub const LIGHT_CH1: Device = Device {
    id: 0x67,
    name: "light-ch1",
};
pub const LIGHT_CH2: Device = Device {
    id: 0x70,
    name: "light-ch2",
};
pub const WATER_PUMP: Device = Device {
    id: 0xD4,
    name: "water-pump",
};
pub const WATER_HEATER: Device = Device {
    id: 0x4D,
    name: "water-heater",
};

/// Look up a device by CLI-friendly name. Also accepts `0xNN` / decimal ids.
pub fn device_by_name(name: &str) -> Option<Vec<Device>> {
    match name.to_ascii_lowercase().as_str() {
        "lights" | "light" => Some(vec![LIGHT_CH1, LIGHT_CH2]),
        "light-ch1" | "light1" => Some(vec![LIGHT_CH1]),
        "light-ch2" | "light2" => Some(vec![LIGHT_CH2]),
        "pump" | "water-pump" | "waterpump" => Some(vec![WATER_PUMP]),
        "heater" | "water-heater" | "waterheater" => Some(vec![WATER_HEATER]),
        other => parse_id(other).map(|id| vec![Device::from_id(id)]),
    }
}

fn parse_id(s: &str) -> Option<u8> {
    if let Some(hex) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        u8::from_str_radix(hex, 16).ok()
    } else {
        s.parse::<u8>().ok()
    }
}

/// Build the raw 6-byte set-state payload (before COBS framing).
pub fn set_state_payload(table_id: u8, device: Device, on: bool) -> Vec<u8> {
    vec![
        COMMAND_PREFIX[0],
        COMMAND_PREFIX[1],
        table_id,
        device.id,
        0x00,
        if on { STATE_ON } else { STATE_OFF },
    ]
}

/// Build the on-the-wire, COBS+CRC-framed bytes for a set-state command using
/// the default device table id.
pub fn set_state_wire(device: Device, on: bool) -> Vec<u8> {
    cobs::encode(&set_state_payload(DEFAULT_DEVICE_TABLE_ID, device, on))
}

/// Build a generic command payload: `<vlen> <flag> <bus> <device> 0x00 <value…>`
/// (before COBS framing). This is the shape every command shares.
pub fn command_payload(flag: u8, bus: u8, device: u8, value: &[u8]) -> Vec<u8> {
    let mut p = Vec::with_capacity(5 + value.len());
    p.push(value.len() as u8);
    p.push(flag);
    p.push(bus);
    p.push(device);
    p.push(0x00);
    p.extend_from_slice(value);
    p
}

/// Set-state payload against an explicit session bus id (flag `0x81`).
pub fn set_state_payload_bus(bus: u8, device: Device, on: bool) -> Vec<u8> {
    command_payload(FLAG, bus, device.id, &[if on { STATE_ON } else { STATE_OFF }])
}

/// The 8 value bytes of an RGB command: `<mode> <r> <g> <b> <trailing4>`.
/// `trailing` carries animation state; a clean solid set uses all-zero, which
/// is exactly what the app sent for a fresh color (verified: setting `eb99f7`
/// echoed back `08 03 <id> 01 eb 99 f7 …` in telemetry).
fn rgb_value(mode: u8, rgb: [u8; 3], trailing: [u8; 4]) -> [u8; 8] {
    [
        mode, rgb[0], rgb[1], rgb[2], trailing[0], trailing[1], trailing[2], trailing[3],
    ]
}

/// Wire bytes to set an RGB light to a solid color.
pub fn set_rgb_wire(bus: u8, device: u8, rgb: [u8; 3]) -> Vec<u8> {
    let value = rgb_value(RGB_MODE_SOLID, rgb, [0, 0, 0, 0]);
    cobs::encode(&command_payload(FLAG, bus, device, &value))
}

/// Wire bytes to turn an RGB light off (mode `0x00`), the state the gateway
/// itself reports for an off light.
pub fn set_rgb_off_wire(bus: u8, device: u8) -> Vec<u8> {
    let value = rgb_value(RGB_MODE_OFF, [0, 0, 0], [0, 0, 0, 0]);
    cobs::encode(&command_payload(FLAG, bus, device, &value))
}

/// Wire bytes to put an RGB light into animated rainbow mode. The trailing
/// `00 02 ee 00` is the animation-config the app sent when enabling rainbow.
pub fn set_rainbow_wire(bus: u8, device: u8) -> Vec<u8> {
    let value = rgb_value(RGB_MODE_RAINBOW, [0, 0, 0], [0x00, 0x02, 0xee, 0x00]);
    cobs::encode(&command_payload(FLAG, bus, device, &value))
}

// ---------------------------------------------------------------------------
// Movement (awnings / slides / jacks) — held, momentary commands.
//
// A movement runs only while the phone keeps sending frames (a dead-man's
// switch: the gateway stops the motor within ~1 s of the frames ceasing). Each
// tick the app sends two frames: a "move" on the command bus and a keepalive on
// the transaction bus. Captured (both patio awnings retracting):
//
//   move       01 81 2a <dev> 00 04         (04 = the movement code)
//   stop       01 81 2a <dev> 00 00
//   begin      02 81 28 <dev> 42 00 04      (transaction bus = command bus - 2)
//   commit     06 81 28 <dev> 43 00 04 <4-byte client token>
//   keepalive  02 81 28 <dev> 44 00 04      (repeated each tick with "move")
//   end        02 81 28 <dev> 45 00 04
//
// The movement code is the app's RvLinkMovementCommand enum, also seen on the
// leveler: Stop=0, Forward=2, Reverse=3, HomeReset=4, AutoForward=5. Awning
// retract used HomeReset (0x04) — verified. Extend was **not** captured.

/// Movement data byte for a **Type1 H-bridge** mover (awning/slide/jack): the
/// value is a relay-energize bitfield in `data[0]` of a `COMMAND` (opcode 0),
/// per the recovered `LogicalDeviceRelayHBridgeMomentaryCommandType1` (assembly
/// 177): `Relay1=0x01`, `Relay2=0x04`. For an awning, Relay1=Forward=**extend**,
/// Relay2=Reverse=**retract**. Retract (`0x04`) matches the capture; extend
/// (`0x01`) is from the decompile and still unconfirmed live.
pub const MOVE_STOP: u8 = 0x00;
pub const MOVE_OUT: u8 = 0x01; // Relay1 / Forward — extend
pub const MOVE_IN: u8 = 0x04; // Relay2 / Reverse — verified awning retract

/// Transaction sub-opcodes on the op-`28` bus.
const TXN_BEGIN: u8 = 0x42;
const TXN_COMMIT: u8 = 0x43;
const TXN_KEEPALIVE: u8 = 0x44;
const TXN_END: u8 = 0x45;

/// The command-bus "move"/"stop" frame: `01 81 <bus> <dev> 00 <code>`.
pub fn movement_move_wire(bus: u8, dev: u8, code: u8) -> Vec<u8> {
    cobs::encode(&command_payload(FLAG, bus, dev, &[code]))
}

/// Transaction-bus frame: `<vlen> 81 <qbus> <dev> <sub> 00 <code> [token]`,
/// where `qbus` is the transaction bus (`bus - 2`).
fn txn_wire(qbus: u8, dev: u8, sub: u8, code: u8, token: &[u8]) -> Vec<u8> {
    let mut p = Vec::with_capacity(7 + token.len());
    p.push((2 + token.len()) as u8); // value length: 00, code, then token
    p.push(FLAG);
    p.push(qbus);
    p.push(dev);
    p.push(sub);
    p.push(0x00);
    p.push(code);
    p.extend_from_slice(token);
    cobs::encode(&p)
}

/// Transaction bus for movement handshakes: the command bus minus 2.
pub fn transaction_bus(bus: u8) -> u8 {
    bus.wrapping_sub(2)
}

pub fn movement_begin_wire(qbus: u8, dev: u8, code: u8) -> Vec<u8> {
    txn_wire(qbus, dev, TXN_BEGIN, code, &[])
}
pub fn movement_commit_wire(qbus: u8, dev: u8, code: u8, token: [u8; 4]) -> Vec<u8> {
    txn_wire(qbus, dev, TXN_COMMIT, code, &token)
}
pub fn movement_keepalive_wire(qbus: u8, dev: u8, code: u8) -> Vec<u8> {
    txn_wire(qbus, dev, TXN_KEEPALIVE, code, &[])
}
pub fn movement_end_wire(qbus: u8, dev: u8, code: u8) -> Vec<u8> {
    txn_wire(qbus, dev, TXN_END, code, &[])
}

/// The connect/subscribe payloads the official app sends right after opening the
/// TCP connection. The gateway streams the **device table** (id → part number /
/// function) in response to these; a bare listening socket never gets it.
///
/// **Capture-specific / experimental:** these were lifted verbatim from a
/// session with one coach and embed that gateway's identity bytes, so they're
/// only expected to work on that same gateway. This is a stepping stone toward
/// a proper handshake, not a general solution.
pub const SUBSCRIBE_PAYLOADS: &[&[u8]] = &[
    &[0x01, 0x06, 0x35, 0x00],
    &[
        0x08, 0x00, 0x35, 0x00, 0x1c, 0x46, 0xe3, 0x34, 0x40, 0x75, 0x47,
    ],
    &[
        0x08, 0x02, 0x35, 0x00, 0x2e, 0x35, 0x16, 0x00, 0x02, 0x00, 0x00,
    ],
    &[0x04, 0x01, 0x35, 0x00, 0x00, 0x00, 0x00],
    &[0x00, 0x03, 0x35],
];
