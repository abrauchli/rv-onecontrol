//! Device command values for the IDS-CAN backend, from the recovered
//! `OneControl.Devices` command classes (assembly 177; sources under
//! `.decompile/src/177_*/recovered/`).
//!
//! Each builder returns `(command_byte, data)`: the `command_byte` goes in the
//! CAN identifier's opcode slot and `data` becomes the frame payload — both are
//! then wrapped by [`crate::session::build_frame`] as a `COMMAND` (130) frame.
//!
//! These values reproduce the captured command bytes exactly (relay ON `0x83`,
//! RGB `[mode,R,G,B,…]`), confirming the payloads were never the problem — the
//! missing session was. See `docs/RE-STATUS.md`.

/// A command as it goes on the wire: the opcode byte and the payload.
pub type Command = (u8, Vec<u8>);

// ---------------------------------------------------------------------------
// Basic latching relay (switches). Two hardware generations exist; a device is
// one or the other (from its DeviceType/capability in the device table).

/// **Relay Type 1** (`LogicalDeviceRelayBasicCommandType1`): `command_byte = 0`,
/// `data[0]` is a bitfield — Latch(0x80) | Disconnect(0x02) | State(0x01). ON
/// therefore = `0x83`, OFF = `0x80`. This is the generation in our capture.
pub fn relay_type1(on: bool) -> Command {
    let mut b = 0x80u8; // LatchBit always set for a latching command
    if on {
        b |= 0x02 | 0x01; // DisconnectStateBit + CurrentCommandingStateBit
    }
    (0x00, vec![b])
}

/// **Relay Type 2** (`LogicalDeviceRelayBasicLatchingCommandType2`): the state
/// is the `command_byte` (On=1 / Off=0) with an empty payload.
pub fn relay_type2(on: bool) -> Command {
    (if on { 1 } else { 0 }, Vec::new())
}

// ---------------------------------------------------------------------------
// RGB accent lights (`LogicalDeviceLightRgbCommand`): command_byte = 0, an
// 8-byte payload `[mode, R, G, B, autoOff, intervalMSB, intervalLSB, 0]`.

pub const RGB_OFF: u8 = 0;
pub const RGB_ON: u8 = 1;
pub const RGB_BLINK: u8 = 2;
pub const RGB_JUMP3: u8 = 4;
pub const RGB_JUMP7: u8 = 5;
pub const RGB_FADE3: u8 = 6;
pub const RGB_FADE7: u8 = 7;
pub const RGB_RAINBOW: u8 = 8;
pub const RGB_RESTORE: u8 = 127;

fn rgb_frame(mode: u8, rgb: [u8; 3], auto_off: u8, interval: u16) -> Command {
    let iv = interval.to_be_bytes();
    (0x00, vec![mode, rgb[0], rgb[1], rgb[2], auto_off, iv[0], iv[1], 0])
}

/// RGB solid color (mode On=1). `auto_off` 0 = stay on.
pub fn rgb_solid(rgb: [u8; 3]) -> Command {
    rgb_frame(RGB_ON, rgb, 0, 0)
}

/// RGB off (mode 0).
pub fn rgb_off() -> Command {
    rgb_frame(RGB_OFF, [0, 0, 0], 0, 0)
}

/// RGB animated rainbow (mode 8) with a per-step `interval` in ms.
pub fn rgb_rainbow(interval_ms: u16) -> Command {
    rgb_frame(RGB_RAINBOW, [0, 0, 0], 0, interval_ms)
}

// ---------------------------------------------------------------------------
// Dimmable lights (`LogicalDeviceLightDimmableCommand`): command_byte = 0,
// payload `[cmd, maxBrightness, duration, cyc1MSB, cyc1LSB, cyc2MSB, cyc2LSB, 0]`.
// Brightness is a raw 0..255 `MaxBrightness`. On uses a default cycle time 220.

pub const DIM_OFF: u8 = 0;
pub const DIM_ON: u8 = 1;

/// Dimmable on at `brightness` (0..255). Off when `brightness == 0`.
pub fn dimmable(brightness: u8) -> Command {
    let cyc: u16 = 220; // DefaultCycleTime
    let c = cyc.to_be_bytes();
    if brightness == 0 {
        // The bare 1-byte [DIM_OFF] is accepted (the session opens and the
        // device answers) but does nothing on a real fixture; it needs the same
        // 8-byte shape as on, with the off code.
        return (0x00, vec![DIM_OFF, 0, 0, c[0], c[1], c[0], c[1], 0]);
    }
    (0x00, vec![DIM_ON, brightness, 0, c[0], c[1], c[0], c[1], 0])
}

// ---------------------------------------------------------------------------
// Generator Genie on/off (`LogicalDeviceGeneratorGenieCommand`, assembly 177):
// command_byte = 0, `data[0]` = 2 (on) / 1 (off).

pub fn generator(on: bool) -> Command {
    (0x00, vec![if on { 2 } else { 1 }])
}

/// The generator auto-start low-voltage threshold as the device's 16.16
/// fixed-point PID value (volts × 65536), per `GENERATOR_AUTO_START_LOW_VOLTAGE`
/// (PID 150, scale 1/65536).
pub fn volts_fixed(v: f32) -> u64 {
    (v as f64 * 65536.0).round() as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generator_on_off() {
        assert_eq!(generator(true), (0x00, vec![2]));
        assert_eq!(generator(false), (0x00, vec![1]));
    }

    #[test]
    fn low_voltage_fixed_point() {
        assert_eq!(volts_fixed(12.0), 786_432);
        assert_eq!(volts_fixed(11.5), 753_664);
        assert_eq!(volts_fixed(12.5), 819_200);
    }

    #[test]
    fn relay_type1_matches_capture() {
        assert_eq!(relay_type1(true), (0x00, vec![0x83]));
        assert_eq!(relay_type1(false), (0x00, vec![0x80]));
    }

    #[test]
    fn rgb_solid_matches_capture() {
        // Captured solid set of eb99f7 echoed `01 eb 99 f7 …`.
        assert_eq!(rgb_solid([0xeb, 0x99, 0xf7]), (0x00, vec![0x01, 0xeb, 0x99, 0xf7, 0, 0, 0, 0]));
        assert_eq!(rgb_off(), (0x00, vec![0x00, 0, 0, 0, 0, 0, 0, 0]));
    }

    #[test]
    fn relay_type2_uses_command_byte() {
        assert_eq!(relay_type2(true), (1, vec![]));
        assert_eq!(relay_type2(false), (0, vec![]));
    }
}
