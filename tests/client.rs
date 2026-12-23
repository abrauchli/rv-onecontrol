//! Client tests against a fake gateway on the loopback interface.

mod common;

use std::collections::HashSet;
use std::io::ErrorKind;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use common::{node, Bus, FakeGateway};
use rv_onecontrol::client::{free_address, Client, Survey};
use rv_onecontrol::{command, session};

const MAC: [u8; 6] = [0x02, 0, 0, 0, 0, 1];

#[test]
fn control_works_without_a_source_address_and_announces_no_claim() {
    let gw = FakeGateway::start(Bus::new(vec![node(0xb0, 3, 5, &[0])]));
    let mut c = Client::connect(&gw.addr).unwrap();
    let out = c.control(0xb0, command::relay_type1(true), MAC, None).unwrap();
    assert!(out.session_opened && out.device_responded, "{out:?}");
    assert_ne!(out.src, 0xb0);
    assert!(gw.received().iter().all(|f| f.msg_type != session::MSG_NETWORK));
}

#[test]
fn routine_broadcasts_are_no_response() {
    let mut bus = Bus::new(vec![node(0x40, 3, 5, &[0])]);
    bus.sessions = false;
    bus.obey = false;
    let gw = FakeGateway::start(bus);
    let mut c = Client::connect(&gw.addr).unwrap();
    let out = c.control(0x40, command::relay_type1(true), MAC, Some(0x20)).unwrap();
    assert!(!out.session_opened && !out.device_responded, "{out:?}");
}

#[test]
fn a_movement_without_a_session_returns_at_once() {
    let mut bus = Bus::new(vec![node(0x40, 6, 138, &[])]);
    bus.sessions = false;
    let gw = FakeGateway::start(bus);
    let mut c = Client::connect(&gw.addr).unwrap();
    let started = Instant::now();
    let stop = AtomicBool::new(false);
    let r = c.run_movement_session(0x40, 4, Duration::from_secs(30), 0x20, &stop);
    assert_eq!(r.unwrap(), (false, false));
    assert!(started.elapsed() < Duration::from_secs(5));
    assert_eq!(gw.commands(), vec![]);
}

#[test]
fn a_movement_ends_with_a_stop_that_arrives() {
    let mut bus = Bus::new(vec![node(0x40, 6, 138, &[])]);
    bus.read_delay = Duration::from_millis(20);
    let gw = FakeGateway::start(bus);
    let mut c = Client::connect(&gw.addr).unwrap();
    let stop = AtomicBool::new(false);
    let r = c.run_movement_session(0x40, 4, Duration::from_millis(600), 0x20, &stop);
    assert_eq!(r.unwrap(), (true, true));
    drop(c);
    assert_eq!(gw.commands().last(), Some(&(0x40, 0, vec![0])));
}

#[test]
fn a_survey_knows_the_addresses_of_unidentified_nodes() {
    let mut quiet = node(0xb0, 3, 5, &[0]);
    quiet.anonymous = true;
    let mut bus = Bus::new(vec![quiet, node(0xb1, 3, 5, &[1])]);
    // Someone claims 0xb2, and the coach clock is broadcast once.
    bus.greeting = vec![
        [&[8, 0, 0][..], &session::msg::address_claim(0xb2, MAC)].concat(),
        [&[8, session::MSG_TIME, 0xb1][..], &session::msg::time_message(1000, 0, 0)].concat(),
    ];
    let gw = FakeGateway::start(bus);
    let mut c = Client::connect(&gw.addr).unwrap();
    let mut s = Survey::default();
    c.survey(&mut s, Duration::from_millis(600), true).unwrap();
    assert_eq!(s.identified().len(), 1);
    assert_eq!(s.used_addresses(), HashSet::from([0xb0, 0xb1, 0xb2]));
    assert_eq!(free_address(&s.used_addresses()), Some(0xb3));
    assert_eq!(s.clock, Some((1000, 0)));
}

#[test]
fn a_survey_stops_at_a_newer_gateway() {
    let mut bus = Bus::new(Vec::new());
    bus.greeting = vec![vec![1, 5, 0, 3, 9, 0, 0, 0, 0, 0, 0, 0, 1]];
    let gw = FakeGateway::start(bus);
    let mut c = Client::connect(&gw.addr).unwrap();
    let mut s = Survey::default();
    let started = Instant::now();
    c.survey(&mut s, Duration::from_secs(20), true).unwrap();
    assert!(s.gateway_info.is_some());
    assert!(started.elapsed() < Duration::from_secs(10));
}

#[test]
fn a_hangup_is_not_silence() {
    let mut bus = Bus::new(vec![node(0x40, 3, 5, &[0])]);
    bus.hang_up_after = Some(Duration::from_millis(300));
    let gw = FakeGateway::start(bus);
    let mut c = Client::connect(&gw.addr).unwrap();
    let mut n = 0;
    let err = c.read_payloads_for(Duration::from_secs(10), |_| n += 1).unwrap_err();
    assert_eq!(err.kind(), ErrorKind::ConnectionAborted);
    assert!(n > 0);
}

#[test]
fn a_claim_reads_only_claims_as_claimed_addresses() {
    // The node's status byte (data[0] of its NETWORK broadcast) is 0x20, the
    // first candidate; that doesn't make 0x20 taken.
    let mut bus = Bus::new(Vec::new());
    bus.greeting = vec![vec![8, 0, 0x50, 0x20, 7, 0, 0, 0, 0, 0, 1]];
    let gw = FakeGateway::start(bus);
    let mut c = Client::connect(&gw.addr).unwrap();
    assert_eq!(c.claim_address(MAC, None).unwrap(), 0x20);
}

#[test]
fn a_confirmed_pid_write_does_not_wait_out_its_window() {
    let gw = FakeGateway::start(Bus::new(Vec::new()));
    let mut c = Client::connect(&gw.addr).unwrap();
    let started = Instant::now();
    assert!(c.pid_write(0x20, 0x7c, 155, 1).unwrap());
    assert!(started.elapsed() < Duration::from_millis(350));
}
