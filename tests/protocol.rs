//! Regression tests pinning the recovered protocol to the exact bytes observed
//! in the reference packet capture
//! (`onecontrol_lights_onoff_waterpump_onoff_waterheater_onoff.pcapng`).

use rv_onecontrol::crc::crc8;
use rv_onecontrol::frame::{self, Decoder};
use rv_onecontrol::protocol::{
    set_state_frame, Device, LIGHT_CH1, LIGHT_CH2, WATER_HEATER, WATER_PUMP,
};

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// Every `44 01` command frame captured, with the action it produced.
/// (device, on?, full frame incl. checksum)
const CAPTURED: &[(Device, bool, &str)] = &[
    (LIGHT_CH1, true, "440180d667028380"),     // lights on
    (LIGHT_CH2, true, "440180d6700283b0"),     // lights on
    (LIGHT_CH1, false, "440180d667028062"),    // lights off
    (LIGHT_CH2, false, "440180d670028052"),    // lights off
    (WATER_PUMP, true, "440180d6d40283d8"),    // pump on
    (WATER_PUMP, false, "440180d6d402803a"),   // pump off
    (WATER_HEATER, false, "440180d64d02809c"), // heater off
    (WATER_HEATER, true, "440180d64d02837e"),  // heater on
];

#[test]
fn synthesized_commands_match_capture() {
    for (dev, on, expected) in CAPTURED {
        let frame = set_state_frame(*dev, *on);
        assert_eq!(
            hex(&frame),
            *expected,
            "mismatch for {} {}",
            dev.name,
            if *on { "on" } else { "off" }
        );
    }
}

#[test]
fn crc_reproduces_capture_trailers() {
    for (_, _, expected) in CAPTURED {
        let bytes = hexdecode(expected);
        let (body, trailer) = bytes.split_at(bytes.len() - 1);
        assert_eq!(crc8(body), trailer[0], "crc for {expected}");
    }
}

#[test]
fn wire_framing_brackets_with_delimiter() {
    let wire = frame::encode(&hexdecode("440180d667028380")).unwrap();
    assert_eq!(hex(&wire), "00440180d66702838000");
}

#[test]
fn decoder_reassembles_split_stream() {
    // A real capture segment carrying five keepalive frames back to back.
    let seg = hexdecode(
        "004301063501d5000041084135081c46e33440754789000043080235432e3516810201630000c30401354001600000400303359a00",
    );
    let mut d = Decoder::new();
    // Feed it in two arbitrary chunks to exercise buffering.
    let mut frames = d.push(&seg[..30]);
    frames.extend(d.push(&seg[30..]));
    let got: Vec<String> = frames.iter().map(|f| hex(f)).collect();
    assert_eq!(
        got,
        vec![
            "4301063501d5",
            "41084135081c46e33440754789",
            "43080235432e351681020163",
            "c3040135400160",
            "400303359a",
        ]
    );
}

fn hexdecode(s: &str) -> Vec<u8> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
        .collect()
}
