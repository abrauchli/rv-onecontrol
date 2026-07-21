//! Regression tests pinning the recovered transport + command to the exact
//! bytes observed in the reference packet capture
//! (`onecontrol_lights_onoff_waterpump_onoff_waterheater_onoff.pcapng`), and
//! cross-checked against the decompiled app (OneControl 6.6.2).

use rv_onecontrol::cobs::{self, Decoder};
use rv_onecontrol::crc::crc8;
use rv_onecontrol::protocol::{
    movement_begin_wire, movement_commit_wire, movement_keepalive_wire, movement_move_wire,
    set_rainbow_wire, set_rgb_wire, set_state_payload, set_state_wire, transaction_bus, Device,
    DEFAULT_DEVICE_TABLE_ID, LIGHT_CH1, LIGHT_CH2, MOVE_IN, MOVE_STOP, WATER_HEATER, WATER_PUMP,
};

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn unhex(s: &str) -> Vec<u8> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
        .collect()
}

/// Every device command captured: (device, on?, full COBS wire frame incl. the
/// 0x00 start/end delimiters).
const CAPTURED: &[(Device, bool, &str)] = &[
    (LIGHT_CH1, true, "00440180d66702838000"),
    (LIGHT_CH2, true, "00440180d6700283b000"),
    (LIGHT_CH1, false, "00440180d66702806200"),
    (LIGHT_CH2, false, "00440180d67002805200"),
    (WATER_PUMP, true, "00440180d6d40283d800"),
    (WATER_PUMP, false, "00440180d6d402803a00"),
    (WATER_HEATER, false, "00440180d64d02809c00"),
    (WATER_HEATER, true, "00440180d64d02837e00"),
];

#[test]
fn set_state_wire_matches_capture() {
    for (dev, on, wire) in CAPTURED {
        assert_eq!(
            hex(&set_state_wire(*dev, *on)),
            *wire,
            "{} {}",
            dev.name,
            if *on { "on" } else { "off" }
        );
    }
}

#[test]
fn payloads_decode_to_expected_shape() {
    // Payload is 01 80 <tableId> <devid> 00 <state>.
    let p = set_state_payload(DEFAULT_DEVICE_TABLE_ID, WATER_PUMP, true);
    assert_eq!(hex(&p), "0180d6d40083");
}

#[test]
fn cobs_round_trips_every_command() {
    for (dev, on, wire) in CAPTURED {
        let payload = set_state_payload(DEFAULT_DEVICE_TABLE_ID, *dev, *on);
        // encode == captured wire
        assert_eq!(hex(&cobs::encode(&payload)), *wire);
        // decode(wire) == payload
        let mut d = Decoder::new();
        let frames = d.push(&unhex(wire));
        assert_eq!(frames.len(), 1, "expected one frame from {wire}");
        assert_eq!(frames[0], payload);
    }
}

#[test]
fn rgb_commands_match_the_leveler_rgb_capture() {
    // From the second capture (session bus id 0x2a, accent light 0xa6):
    //   set solid #eb99f7  -> payload 08 81 2a a6 00 01 eb99f7 00000000
    //   enable rainbow     -> payload 08 81 2a a6 00 08 000000 0002ee00
    // Verify our COBS-framed wire decodes back to exactly those payloads.
    let mut d = Decoder::new();
    let frames = d.push(&set_rgb_wire(0x2a, 0xa6, [0xeb, 0x99, 0xf7]));
    assert_eq!(frames.len(), 1);
    assert_eq!(hex(&frames[0]), "08812aa60001eb99f700000000");

    let mut d = Decoder::new();
    let frames = d.push(&set_rainbow_wire(0x2a, 0xa6));
    assert_eq!(frames.len(), 1);
    assert_eq!(hex(&frames[0]), "08812aa600080000000002ee00");

    // A second observed solid color, amber #a15e00 (kept from rainbow), differs
    // only in the RGB triple — confirms the field layout, not a fluke match.
    let mut d = Decoder::new();
    let frames = d.push(&set_rgb_wire(0x2a, 0xa6, [0xa1, 0x5e, 0x00]));
    assert_eq!(hex(&frames[0]), "08812aa60001a15e0000000000");

    // Off is mode 0x00 (the state the gateway reports for an off light live),
    // not solid black.
    let mut d = Decoder::new();
    let frames = d.push(&rv_onecontrol::protocol::set_rgb_off_wire(0x2a, 0xa6));
    assert_eq!(hex(&frames[0]), "08812aa6000000000000000000");
}

#[test]
fn awning_movement_matches_the_retract_capture() {
    // Session command bus 0x2a -> transaction bus 0x28. Patio awning 0xf4,
    // retract code 0x04. Decode each framed wire back to the captured payload.
    let bus = 0x2a;
    let qbus = transaction_bus(bus);
    assert_eq!(qbus, 0x28);

    let cases: &[(Vec<u8>, &str)] = &[
        (movement_move_wire(bus, 0xf4, MOVE_IN), "01812af40004"), // move (retract)
        (movement_move_wire(bus, 0xf4, MOVE_STOP), "01812af40000"), // stop
        (movement_begin_wire(qbus, 0xf4, MOVE_IN), "028128f4420004"), // begin
        (
            movement_commit_wire(qbus, 0xf4, MOVE_IN, [0x62, 0x64, 0x80, 0x16]),
            "068128f443000462648016", // commit + token
        ),
        (movement_keepalive_wire(qbus, 0xf4, MOVE_IN), "028128f4440004"), // keepalive
    ];
    for (wire, expect) in cases {
        let mut d = Decoder::new();
        let frames = d.push(wire);
        assert_eq!(frames.len(), 1, "one frame from {expect}");
        assert_eq!(hex(&frames[0]), *expect);
    }
}

#[test]
fn crc8_seed_and_a_known_frame() {
    // CRC-8 seed is 0x55; empty buffer yields the seed.
    assert_eq!(crc8(&[]), 0x55);
    // Payload for "pump on" has CRC 0xd8 (the byte before the trailing delim).
    assert_eq!(crc8(&unhex("0180d6d40083")), 0xd8);
}

#[test]
fn decoder_handles_back_to_back_and_split_frames() {
    // Two commands concatenated, fed in awkward chunks.
    let mut stream = Vec::new();
    stream.extend(unhex("00440180d6d40283d800"));
    stream.extend(unhex("00440180d6d402803a00"));
    let mut d = Decoder::new();
    let mut got = Vec::new();
    for chunk in stream.chunks(3) {
        got.extend(d.push(chunk));
    }
    assert_eq!(got.len(), 2);
    assert_eq!(hex(&got[0]), "0180d6d40083"); // pump on
    assert_eq!(hex(&got[1]), "0180d6d40080"); // pump off
}

#[test]
fn new_can_frame_equals_old_captured_switch() {
    use rv_onecontrol::{session, command, protocol};
    // src 0x35 encodes to the captured "bus" byte 0xd6, so the new COMMAND frame
    // must equal the old set_state_wire (which the capture test pins).
    let (op, data) = command::relay_type1(true);
    let new = session::build_frame(session::MSG_COMMAND, 0x35, protocol::LIGHT_CH1.id, op, &data);
    let old = protocol::set_state_wire(protocol::LIGHT_CH1, true);
    assert_eq!(new, old, "new session frame must match the captured switch wire");
}
