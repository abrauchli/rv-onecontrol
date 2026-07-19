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
//! Everything here is capture-specific until confirmed live on your coach — the
//! device ids and especially the `DeviceTableId` come from the gateway's device
//! enumeration. See the crate README and `docs/APP-INTERNALS.md`.

use crate::cobs;

/// Message-class / flag prefix seen on every device command (`01 80`).
pub const COMMAND_PREFIX: [u8; 2] = [0x01, 0x80];

/// `DeviceTableId` — identifies the device table the gateway loaded this
/// session. Constant within a table, but reassigned when the table reloads, so
/// discover yours with `onecontrol monitor` if commands are rejected. `0xd6`
/// was the value in the reference capture.
pub const DEFAULT_DEVICE_TABLE_ID: u8 = 0xD6;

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
