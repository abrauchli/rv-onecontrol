//! Runs the `onecontrol` binary against a fake gateway on the loopback
//! interface and checks what it sends, says and exits with.

mod common;

use std::process::{Command, Output};
use std::time::{Duration, Instant};

use common::{node, Bus, FakeGateway};

const PUMP: u16 = 5;
const FLOOD_LIGHT: u16 = 8;
const PATIO_AWNING: u16 = 138;

fn run(gw: &FakeGateway, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_onecontrol"))
        .args(["--addr", &gw.addr])
        .args(args)
        // Never read or write the developer's own names file.
        .env("XDG_CONFIG_HOME", env!("CARGO_TARGET_TMPDIR"))
        .output()
        .unwrap()
}

fn text(o: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    )
}

#[test]
fn a_type_2_relay_gets_its_state_in_the_opcode() {
    let gw = FakeGateway::start(Bus::new(vec![node(0x40, 30, PUMP, &[0])]));
    let out = run(&gw, &["on", "water pump"]);
    assert_eq!(gw.commands(), vec![(0x40, 1, vec![])], "{}", text(&out));
    assert!(out.status.success(), "{}", text(&out));
}

#[test]
fn a_type_1_relay_is_switched_and_read_back() {
    let gw = FakeGateway::start(Bus::new(vec![node(0x40, 3, PUMP, &[0])]));
    let out = run(&gw, &["on", "pump"]);
    assert_eq!(gw.commands(), vec![(0x40, 0, vec![0x83])]);
    assert!(out.status.success() && text(&out).contains("confirmed"), "{}", text(&out));
}

#[test]
fn a_type_2_h_bridge_gets_its_direction_in_the_opcode() {
    for (dir, opcode) in [("in", 2), ("out", 1)] {
        let gw = FakeGateway::start(Bus::new(vec![node(0x40, 33, PATIO_AWNING, &[])]));
        let out = run(&gw, &["awning", "patio awning", dir, "0.5", "--yes"]);
        assert!(out.status.success(), "{}", text(&out));
        let cmds = gw.commands();
        assert_eq!(cmds.first(), Some(&(0x40, opcode, vec![])), "{dir}");
        assert_eq!(cmds.last(), Some(&(0x40, 0, vec![])), "{dir} must end with stop");
    }
}

#[test]
fn an_awning_given_by_address_does_not_collide_with_a_live_node() {
    // 0xb0 is the first address the tool would pick for itself; 0xb1 is heard
    // but never identifies itself.
    let mut quiet = node(0xb1, 3, PUMP, &[0]);
    quiet.anonymous = true;
    let gw = FakeGateway::start(Bus::new(vec![node(0xb0, 6, PATIO_AWNING, &[]), quiet]));
    let out = run(&gw, &["awning", "0xb0", "in", "0.5"]);
    assert!(out.status.success(), "{}", text(&out));
    assert!(!gw.received().is_empty());
    for f in gw.received() {
        assert!(![0xb0, 0xb1].contains(&f.src), "spoke as a live node: {f:?}");
    }
}

#[test]
fn a_command_without_a_session_fails() {
    let mut bus = Bus::new(vec![node(0x40, 3, PUMP, &[1]), node(0x41, 24, 0, &[])]);
    bus.sessions = false;
    bus.obey = false;
    let gw = FakeGateway::start(bus);
    for args in [&["off", "pump"][..], &["generator", "off"]] {
        let out = run(&gw, args);
        assert!(!out.status.success(), "{args:?}: {}", text(&out));
        assert!(!text(&out).contains("responded"), "{args:?}: {}", text(&out));
    }
}

#[test]
fn a_command_whose_ack_got_lost_is_judged_by_the_status() {
    let gw = |state| {
        let mut bus = Bus::new(vec![node(0x40, 3, PUMP, &[state]), node(0x7c, 24, 0, &[])]);
        bus.lose_acks = true;
        FakeGateway::start(bus)
    };
    let out = run(&gw(0), &["on", "pump"]);
    assert!(out.status.success() && text(&out).contains("confirmed"), "{}", text(&out));

    // The pump was on already, and the generator has no status: nothing shows
    // whether the command arrived.
    for (args, says) in [
        (&["on", "pump"][..], "nothing shows"),
        (&["generator", "on"], "may have worked"),
    ] {
        let gw = gw(1);
        let out = run(&gw, args);
        assert_eq!(gw.commands().len(), 1);
        assert!(!out.status.success(), "{args:?}: {}", text(&out));
        assert!(text(&out).contains(says), "{args:?}: {}", text(&out));
    }
}

#[test]
fn an_awning_without_a_session_fails_at_once_and_sends_no_movement() {
    let mut bus = Bus::new(vec![node(0x40, 6, PATIO_AWNING, &[])]);
    bus.sessions = false;
    let gw = FakeGateway::start(bus);
    let started = Instant::now();
    let out = run(&gw, &["awning", "patio awning", "in", "20"]);
    assert!(!out.status.success(), "{}", text(&out));
    assert!(!text(&out).contains("done"), "{}", text(&out));
    assert!(started.elapsed() < Duration::from_secs(15));
    assert_eq!(gw.commands(), vec![]);
}

#[test]
fn a_command_the_device_ignores_is_not_reported_as_done() {
    let mut bus = Bus::new(vec![node(0x40, 20, FLOOD_LIGHT, &[0; 8])]);
    bus.obey = false;
    let gw = FakeGateway::start(bus);
    let out = run(&gw, &["on", "flood light"]);
    assert!(!out.status.success(), "{}", text(&out));
    assert!(text(&out).contains("still"), "{}", text(&out));
}

#[test]
fn a_generator_gets_generator_codes_from_on_off_and_set() {
    let gw = FakeGateway::start(Bus::new(vec![node(0x7c, 24, 0, &[])]));
    let on = run(&gw, &["on", "0x7c"]);
    let off = run(&gw, &["set", "0x7c", "off"]);
    assert_eq!(gw.commands(), vec![(0x7c, 0, vec![2]), (0x7c, 0, vec![1])]);
    assert!(on.status.success() && off.status.success(), "{}{}", text(&on), text(&off));
}

#[test]
fn a_leveler_or_a_sensor_is_refused() {
    let gw = FakeGateway::start(Bus::new(vec![node(0x9c, 7, 0, &[]), node(0x27, 10, 68, &[50])]));
    for target in ["0x9c", "0x27"] {
        let out = run(&gw, &["on", target]);
        assert!(!out.status.success(), "{target}: {}", text(&out));
    }
    assert_eq!(gw.commands(), vec![]);
}

#[test]
fn an_awning_name_that_only_matches_a_light_is_refused() {
    let gw = FakeGateway::start(Bus::new(vec![node(0x40, 3, 49, &[0])])); // "Awning Light"
    let out = run(&gw, &["awning", "awning", "in", "0.5"]);
    assert!(!out.status.success(), "{}", text(&out));
    assert_eq!(gw.commands(), vec![]);
}

#[test]
fn an_awning_address_that_did_not_identify_itself_needs_force() {
    let mut quiet = node(0x40, 3, PUMP, &[0]);
    quiet.anonymous = true;
    let gw = FakeGateway::start(Bus::new(vec![quiet]));
    let out = run(&gw, &["awning", "0x40", "in", "0.5"]);
    assert!(!out.status.success(), "{}", text(&out));
    assert!(text(&out).contains("did not identify itself"), "{}", text(&out));
    assert_eq!(gw.commands(), vec![]);
    let out = run(&gw, &["awning", "0x40", "in", "0.5", "--force"]);
    assert!(out.status.success(), "{}", text(&out));
    assert!(!gw.commands().is_empty());
}

#[test]
fn a_raw_payload_arrives_before_the_connection_closes() {
    let mut bus = Bus::new(vec![node(0x40, 3, PUMP, &[0])]);
    bus.read_delay = Duration::from_millis(20);
    let gw = FakeGateway::start(bus);
    let out = run(&gw, &["raw", "0181284000"]);
    assert!(out.status.success(), "{}", text(&out));
    assert_eq!(gw.received().len(), 1);
}

#[test]
fn a_silent_gateway_names_the_other_client_as_the_cause() {
    let gw = FakeGateway::start(Bus::new(Vec::new()));
    for args in [
        &["on", "pump"][..],
        &["status", "--secs", "1"],
        &["devices", "--secs", "1"],
        &["probe", "--secs", "1"],
        &["monitor", "--secs", "1"],
        &["monitor", "--secs", "1", "--commands"],
        &["monitor", "--secs", "1", "--raw"],
    ] {
        let out = run(&gw, args);
        assert!(!out.status.success(), "{args:?}: {}", text(&out));
        assert!(text(&out).contains("one client at a time"), "{args:?}: {}", text(&out));
        assert!(!text(&out).contains("no device matches"), "{args:?}: {}", text(&out));
    }
}

#[test]
fn a_bus_without_control_traffic_is_not_silence() {
    let gw = FakeGateway::start(Bus::new(vec![node(0x40, 3, PUMP, &[0])]));
    let out = run(&gw, &["monitor", "--secs", "1", "--commands"]);
    assert!(out.status.success(), "{}", text(&out));
}

#[test]
fn a_hangup_keeps_what_was_read_but_fails() {
    let mut bus = Bus::new(vec![node(0x40, 3, PUMP, &[1])]);
    bus.hang_up_after = Some(Duration::from_millis(700));
    let gw = FakeGateway::start(bus);
    let out = run(&gw, &["status"]);
    assert!(text(&out).contains("Water Pump"), "{}", text(&out));
    assert!(!out.status.success(), "{}", text(&out));
}

#[test]
fn status_shows_what_is_sent_only_right_after_connect() {
    let mut bus = Bus::new(vec![node(0x40, 3, PUMP, &[])]);
    bus.greeting = vec![vec![0x01, 0x03, 0x40, 0x01]];
    let gw = FakeGateway::start(bus);
    let out = run(&gw, &["status", "--secs", "2"]);
    assert!(text(&out).contains("Water Pump"), "{}", text(&out));
}

#[test]
fn quiet_hours_are_enabled_last_and_for_every_day_by_default() {
    let gw = FakeGateway::start(Bus::new(vec![node(0x7c, 24, 0, &[])]));
    let args = ["generator", "quiet-hours", "--enable", "--start", "22:00", "--end", "08:00"];
    let out = run(&gw, &args);
    assert!(out.status.success(), "{}", text(&out));
    assert_eq!(gw.pids_written(), vec![148, 149, 447, 155]);
}

#[test]
fn an_unconfirmed_pid_write_fails_and_does_not_enable_anything() {
    let mut bus = Bus::new(vec![node(0x7c, 24, 0, &[])]);
    bus.dead_pids = vec![149, 150];
    let gw = FakeGateway::start(bus);
    let quiet = ["generator", "quiet-hours", "--enable", "--start", "22:00", "--end", "08:00"];
    for args in [&quiet[..], &["generator", "auto-start", "--min-voltage", "12"]] {
        let out = run(&gw, args);
        assert!(!out.status.success(), "{args:?}: {}", text(&out));
    }
    assert_eq!(gw.pids_written(), vec![148, 149, 150]);
}

#[test]
fn quiet_hours_do_not_need_the_days_unless_they_were_given() {
    let mut bus = Bus::new(vec![node(0x7c, 24, 0, &[])]);
    bus.dead_pids = vec![447];
    let args = ["generator", "quiet-hours", "--enable", "--start", "22:00", "--end", "08:00"];

    let gw = FakeGateway::start(bus.clone());
    let out = run(&gw, &args);
    assert_eq!(gw.pids_written(), vec![148, 149, 447, 155]);
    assert!(out.status.success(), "{}", text(&out));
    assert!(text(&out).contains("warn:"), "{}", text(&out));

    let gw = FakeGateway::start(bus);
    let out = run(&gw, &[&args[..], &["--days", "sat"]].concat());
    assert_eq!(gw.pids_written(), vec![148, 149, 447]);
    assert!(!out.status.success(), "{}", text(&out));
}

#[test]
fn bad_options_are_rejected_before_connecting() {
    let gw = FakeGateway::start(Bus::new(vec![node(0x40, 3, PUMP, &[0])]));
    for args in [
        &["--src", "b0", "on", "pump"][..],
        &["--src", "0", "on", "pump"],
        &["set", "pump", "aébcd"],
        &["set", "0x40", "rainbow", "--kind", "relay"],
        &["set", "0x40", "on", "--kind", "nope"],
        &["awning", "0x40", "in", "nan"],
        &["raw", "aéa"],
    ] {
        let out = run(&gw, args);
        assert!(!out.status.success(), "{args:?}: {}", text(&out));
        assert!(!text(&out).contains("panicked"), "{args:?}: {}", text(&out));
    }
    assert_eq!(gw.received(), vec![]);
}
