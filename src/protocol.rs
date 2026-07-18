//! OneControl application-layer messages.
//!
//! Everything here was derived from a single decrypted packet capture of the
//! iOS/Android app driving a `MyRV_*` gateway. Treat device ids and the
//! control handle as **capture-specific** until confirmed live on your coach —
//! see the crate README.

use crate::crc::crc8;
use crate::frame::{self, FrameError};

/// Opcode of a device set-state command.
pub const OP_SET: u8 = 0x44;
pub const OP_SET_SUB: u8 = 0x01;

/// The two-byte control handle seen in every command frame (`80 d6`).
///
/// This *may* be assigned per session during the device-discovery exchange the
/// app performs on connect. If synthesized commands are ignored, capture your
/// own session with `onecontrol monitor` and check the handle in the `4401`
/// frames.
pub const CONTROL_HANDLE: [u8; 2] = [0x80, 0xD6];

/// Observed payload state values.
pub const STATE_ON: u8 = 0x83;
pub const STATE_OFF: u8 = 0x80;

/// A controllable output, identified by its one-byte device id.
///
/// The named ids below are the ones observed in the reference capture. Your
/// coach will almost certainly differ — use [`Device::from_id`] with ids you
/// discover via `monitor`, or the named ones as a starting point.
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

/// Devices identified in the reference capture. Lighting was toggled as two
/// channels together; `LIGHTS` is a convenience covering both.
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

/// Build the raw (undelimited) command frame:
/// `44 01 80 d6 <id> 02 <state> <crc8>`.
pub fn set_state_frame(device: Device, on: bool) -> Vec<u8> {
    let state = if on { STATE_ON } else { STATE_OFF };
    let mut f = vec![
        OP_SET,
        OP_SET_SUB,
        CONTROL_HANDLE[0],
        CONTROL_HANDLE[1],
        device.id,
        0x02,
        state,
    ];
    let c = crc8(&f);
    f.push(c);
    f
}

/// Build the on-the-wire, `0x00`-delimited bytes for a set-state command.
pub fn set_state_wire(device: Device, on: bool) -> Result<Vec<u8>, FrameError> {
    frame::encode(&set_state_frame(device, on))
}

/// The connect/keepalive frames the app repeats every few seconds. Replaying
/// these keeps the session subscribed to status updates. They are not required
/// merely to send a command, but a real client should send them periodically.
pub const KEEPALIVE_FRAMES: &[&[u8]] = &[
    &[0x43, 0x01, 0x06, 0x35, 0x01, 0xD5],
    &[
        0x41, 0x08, 0x41, 0x35, 0x08, 0x1C, 0x46, 0xE3, 0x34, 0x40, 0x75, 0x47, 0x89,
    ],
    &[
        0x43, 0x08, 0x02, 0x35, 0x43, 0x2E, 0x35, 0x16, 0x81, 0x02, 0x01, 0x63,
    ],
    &[0xC3, 0x04, 0x01, 0x35, 0x40, 0x01, 0x60],
    &[0x40, 0x03, 0x03, 0x35, 0x9A],
];
