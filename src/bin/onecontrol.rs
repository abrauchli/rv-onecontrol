use std::process::ExitCode;
use std::time::Duration;

use clap::{Parser, Subcommand};

use rv_onecontrol::client::{Client, DEFAULT_ADDR};
use rv_onecontrol::cobs;
use rv_onecontrol::protocol::{self, device_by_name};

/// Control a Lippert OneControl / MyRvLink gateway over its local WiFi (TCP 6969).
#[derive(Parser)]
#[command(name = "onecontrol", version, about)]
struct Cli {
    /// Gateway address (host:port).
    #[arg(long, default_value = DEFAULT_ADDR, global = true)]
    addr: String,

    /// Print the frame(s) that would be sent instead of connecting.
    #[arg(long, global = true)]
    dry_run: bool,

    #[command(subcommand)]
    cmd: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Turn a device on. NAME: lights|light1|light2|pump|heater|0xNN
    On { name: String },
    /// Turn a device off.
    Off { name: String },
    /// COBS-frame and send a raw MyRvLink payload given as hex (no CRC needed).
    Raw { hex: String },
    /// Connect and print decoded MyRvLink payloads from the gateway for a while.
    Monitor {
        /// Seconds to listen.
        #[arg(long, default_value_t = 10)]
        secs: u64,
    },
}

fn hex(b: &[u8]) -> String {
    let mut s = String::with_capacity(b.len() * 2);
    for &x in b {
        s.push_str(&format!("{x:02x}"));
    }
    s
}

fn set(cli: &Cli, name: &str, on: bool) -> ExitCode {
    let devices = match device_by_name(name) {
        Some(d) => d,
        None => {
            eprintln!("unknown device '{name}' (try: lights, pump, heater, or 0xNN)");
            return ExitCode::FAILURE;
        }
    };

    if cli.dry_run {
        for d in &devices {
            let wire = protocol::set_state_wire(*d, on);
            println!(
                "{} {} -> {}",
                d.name,
                if on { "on" } else { "off" },
                hex(&wire)
            );
        }
        return ExitCode::SUCCESS;
    }

    let mut client = match Client::connect(&cli.addr) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("connect {}: {e}", cli.addr);
            return ExitCode::FAILURE;
        }
    };
    for d in &devices {
        if let Err(e) = client.set_state(*d, on) {
            eprintln!("send {}: {e}", d.name);
            return ExitCode::FAILURE;
        }
        println!("{} -> {}", d.name, if on { "on" } else { "off" });
    }
    ExitCode::SUCCESS
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match &cli.cmd {
        Command::On { name } => set(&cli, name, true),
        Command::Off { name } => set(&cli, name, false),
        Command::Raw { hex: h } => {
            let payload = match decode_hex(h) {
                Ok(b) => b,
                Err(e) => {
                    eprintln!("bad hex: {e}");
                    return ExitCode::FAILURE;
                }
            };
            if cli.dry_run {
                println!("{}", hex(&cobs::encode(&payload)));
                return ExitCode::SUCCESS;
            }
            match Client::connect(&cli.addr).and_then(|mut c| c.send_payload(&payload)) {
                Ok(()) => ExitCode::SUCCESS,
                Err(e) => {
                    eprintln!("{e}");
                    ExitCode::FAILURE
                }
            }
        }
        Command::Monitor { secs } => {
            let mut client = match Client::connect(&cli.addr) {
                Ok(c) => c,
                Err(e) => {
                    eprintln!("connect {}: {e}", cli.addr);
                    return ExitCode::FAILURE;
                }
            };
            let r = client.read_payloads_for(Duration::from_secs(*secs), |p| {
                println!("{}", hex(p));
            });
            if let Err(e) = r {
                eprintln!("read: {e}");
                return ExitCode::FAILURE;
            }
            ExitCode::SUCCESS
        }
    }
}

fn decode_hex(s: &str) -> Result<Vec<u8>, String> {
    let s: String = s.chars().filter(|c| !c.is_whitespace()).collect();
    if !s.len().is_multiple_of(2) {
        return Err("odd number of hex digits".into());
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).map_err(|e| e.to_string()))
        .collect()
}
