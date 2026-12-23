//! A fake IdsCan gateway on the loopback interface, for tests of the client and
//! the CLI. It never touches the LAN.

// Each test binary uses its own subset of these helpers.
#![allow(dead_code)]

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rv_onecontrol::cobs::Decoder;
use rv_onecontrol::session::{self, RxFrame};

/// One simulated bus node.
#[derive(Clone)]
pub struct Node {
    pub address: u8,
    pub device_type: u8,
    pub function_name: u16,
    /// `DEVICE_STATUS` data, broadcast with the identity frames (empty: none).
    pub status: Vec<u8>,
    /// Leave out the `DEVICE_ID`, so that the node is heard but not identified.
    pub anonymous: bool,
}

pub fn node(address: u8, device_type: u8, function_name: u16, status: &[u8]) -> Node {
    Node {
        address,
        device_type,
        function_name,
        status: status.to_vec(),
        anonymous: false,
    }
}

#[derive(Clone)]
pub struct Bus {
    pub nodes: Vec<Node>,
    /// Answer the seed/key handshake.
    pub sessions: bool,
    /// Open sessions, but lose the acknowledgement on the way.
    pub lose_acks: bool,
    /// Devices act on commands (their status follows).
    pub obey: bool,
    /// PIDs whose writes are never read back.
    pub dead_pids: Vec<u16>,
    /// Hang up after this long.
    pub hang_up_after: Option<Duration>,
    /// Wait this long before each read.
    pub read_delay: Duration,
    /// Extra raw payloads to push once, right after connect.
    pub greeting: Vec<Vec<u8>>,
}

impl Bus {
    pub fn new(nodes: Vec<Node>) -> Self {
        Bus {
            nodes,
            sessions: true,
            lose_acks: false,
            obey: true,
            dead_pids: Vec::new(),
            hang_up_after: None,
            read_delay: Duration::ZERO,
            greeting: Vec::new(),
        }
    }
}

pub struct FakeGateway {
    pub addr: String,
    received: Arc<Mutex<Vec<RxFrame>>>,
}

impl FakeGateway {
    pub fn start(bus: Bus) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let received = Arc::new(Mutex::new(Vec::new()));
        let log = received.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                serve(stream, bus.clone(), &log);
            }
        });
        FakeGateway { addr, received }
    }

    /// Every frame the client sent so far.
    pub fn received(&self) -> Vec<RxFrame> {
        self.received.lock().unwrap().clone()
    }

    /// The `COMMAND` frames the client sent, as `(target, opcode, data)`.
    pub fn commands(&self) -> Vec<(u8, u8, Vec<u8>)> {
        self.received()
            .into_iter()
            .filter(|f| f.msg_type == session::MSG_COMMAND)
            .map(|f| (f.target, f.opcode, f.data))
            .collect()
    }

    /// The PID numbers the client wrote, in order.
    pub fn pids_written(&self) -> Vec<u16> {
        let mut pids: Vec<u16> = self
            .received()
            .into_iter()
            .filter(|f| {
                f.msg_type == session::MSG_REQUEST && f.opcode == session::REQUEST_PID_READ_WRITE
            })
            .map(|f| u16::from_be_bytes([f.data[0], f.data[1]]))
            .collect();
        pids.dedup();
        pids
    }
}

fn serve(mut s: TcpStream, mut bus: Bus, log: &Mutex<Vec<RxFrame>>) {
    s.set_read_timeout(Some(Duration::from_millis(20))).unwrap();
    let started = Instant::now();
    let mut decoder = Decoder::new();
    let mut last_broadcast: Option<Instant> = None;
    let mut buf = [0u8; 4096];
    for p in &bus.greeting {
        if s.write_all(&rv_onecontrol::cobs::encode(p)).is_err() {
            return;
        }
    }
    loop {
        if bus.hang_up_after.is_some_and(|d| started.elapsed() >= d) {
            return;
        }
        // Faster than the real 1 Hz, to keep the tests short.
        if last_broadcast.is_none_or(|t| t.elapsed() > Duration::from_millis(200)) {
            last_broadcast = Some(Instant::now());
            for n in &bus.nodes {
                if broadcast(&mut s, n).is_err() {
                    return;
                }
            }
        }
        std::thread::sleep(bus.read_delay);
        let n = match s.read(&mut buf) {
            Ok(0) => return,
            Ok(n) => n,
            Err(_) => continue,
        };
        for p in decoder.push(&buf[..n]) {
            let Some(f) = session::parse_frame(&p) else { continue };
            log.lock().unwrap().push(f.clone());
            if answer(&mut s, &mut bus, &f).is_err() {
                return;
            }
        }
    }
}

fn broadcast(s: &mut TcpStream, n: &Node) -> std::io::Result<()> {
    let mac = [0, 0, 0, 0, 0x10, n.address];
    let mut network = vec![0u8, 7];
    network.extend_from_slice(&mac);
    s.write_all(&session::build_frame(0, n.address, 0, 0, &network))?;
    if !n.anonymous {
        let f = n.function_name.to_be_bytes();
        let id = [0, 6, 1, n.device_type, f[0], f[1], 0, 0];
        s.write_all(&session::build_frame(2, n.address, 0, 0, &id))?;
    }
    if !n.status.is_empty() {
        s.write_all(&session::build_frame(3, n.address, 0, 0, &n.status))?;
    }
    Ok(())
}

fn answer(s: &mut TcpStream, bus: &mut Bus, f: &RxFrame) -> std::io::Result<()> {
    let mut respond = |opcode: u8, data: &[u8]| {
        s.write_all(&session::build_frame(
            session::MSG_RESPONSE,
            f.target,
            f.src,
            opcode,
            data,
        ))
    };
    match (f.msg_type, f.opcode) {
        (session::MSG_REQUEST, session::SESSION_REQUEST_SEED) if bus.sessions => {
            let mut d = f.data.clone();
            d.extend_from_slice(&[0x11, 0x22, 0x33, 0x44]);
            respond(session::SESSION_REQUEST_SEED, &d)?;
        }
        (session::MSG_REQUEST, session::SESSION_TRANSMIT_KEY) if bus.sessions && !bus.lose_acks => {
            respond(session::SESSION_TRANSMIT_KEY, &f.data[..2])?;
        }
        (session::MSG_REQUEST, session::REQUEST_PID_READ_WRITE) => {
            let pid = u16::from_be_bytes([f.data[0], f.data[1]]);
            if !bus.dead_pids.contains(&pid) {
                respond(session::REQUEST_PID_READ_WRITE, &f.data)?;
            }
        }
        (session::MSG_COMMAND, _) if bus.obey => {
            if let Some(n) = bus.nodes.iter_mut().find(|n| n.address == f.target) {
                match (n.device_type, f.data.as_slice()) {
                    (3, [b]) => n.status = vec![b & 1],
                    (30, []) => n.status = vec![f.opcode],
                    (20, [on, level, ..]) => n.status = vec![*on, *level, 0, *level, 0, 0, 0, 0],
                    (13, [mode, r, g, b, ..]) => n.status = vec![*mode, *r, *g, *b, 0, 0, 0, 0],
                    _ => {}
                }
            }
        }
        _ => {}
    }
    Ok(())
}
