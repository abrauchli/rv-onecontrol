use std::collections::BTreeMap;
use std::process::ExitCode;
use std::time::Duration;

use clap::{Parser, Subcommand};

use rv_onecontrol::client::{Client, DEFAULT_ADDR};
use rv_onecontrol::protocol::{self, device_by_name};
use rv_onecontrol::status::{self, Registry, Sample};

/// Control and read a Lippert OneControl / MyRvLink gateway over its local
/// WiFi (TCP 6969). Join the coach's `MyRV_*` network first.
#[derive(Parser)]
#[command(name = "onecontrol", version, about)]
struct Cli {
    /// Gateway address (host:port).
    #[arg(long, default_value = DEFAULT_ADDR, global = true)]
    addr: String,

    #[command(subcommand)]
    cmd: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Show a snapshot of tanks, battery and switches.
    Status {
        /// Seconds to listen before printing (longer = more complete).
        #[arg(long, default_value_t = 4)]
        secs: u64,
        /// Label a device id, repeatable: --name 0x46=Fuel
        #[arg(long = "name", value_name = "0xNN=Label")]
        names: Vec<String>,
    },
    /// List every device id seen, with its latest value (discovery aid).
    List {
        #[arg(long, default_value_t = 4)]
        secs: u64,
        #[arg(long = "name", value_name = "0xNN=Label")]
        names: Vec<String>,
    },
    /// Turn a device on. NAME: lights|light1|light2|pump|heater|0xNN
    On { name: String },
    /// Turn a device off.
    Off { name: String },
    /// Print the frame(s) that would be sent, without connecting.
    Dump { name: String, state: OnOff },
    /// COBS-frame and send a raw MyRvLink payload given as hex.
    Raw { hex: String },
    /// Print decoded payloads from the gateway (debug).
    Monitor {
        #[arg(long, default_value_t = 10)]
        secs: u64,
    },
}

#[derive(Clone, Copy, clap::ValueEnum)]
enum OnOff {
    On,
    Off,
}

fn main() -> ExitCode {
    match Cli::parse().run() {
        Ok(code) => code,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}

impl Cli {
    fn run(&self) -> std::io::Result<ExitCode> {
        match &self.cmd {
            Command::On { name } => self.set(name, true),
            Command::Off { name } => self.set(name, false),
            Command::Dump { name, state } => {
                let on = matches!(state, OnOff::On);
                let Some(devices) = device_by_name(name) else {
                    eprintln!("unknown device '{name}'");
                    return Ok(ExitCode::FAILURE);
                };
                for d in devices {
                    println!(
                        "{:<13} {:<3} {}",
                        d.name,
                        if on { "on" } else { "off" },
                        hex(&protocol::set_state_wire(d, on))
                    );
                }
                Ok(ExitCode::SUCCESS)
            }
            Command::Raw { hex: h } => {
                let payload = parse_hex(h)?;
                Client::connect(&self.addr)?.send_payload(&payload)?;
                Ok(ExitCode::SUCCESS)
            }
            Command::Monitor { secs } => {
                let mut c = Client::connect(&self.addr)?;
                c.read_payloads_for(Duration::from_secs(*secs), |p| println!("{}", hex(p)))?;
                Ok(ExitCode::SUCCESS)
            }
            Command::Status { secs, names } => self.snapshot(*secs, names, false),
            Command::List { secs, names } => self.snapshot(*secs, names, true),
        }
    }

    fn set(&self, name: &str, on: bool) -> std::io::Result<ExitCode> {
        let Some(devices) = device_by_name(name) else {
            eprintln!("unknown device '{name}' (try: lights, pump, heater, or 0xNN)");
            return Ok(ExitCode::FAILURE);
        };
        let mut c = Client::connect(&self.addr)?;
        for d in devices {
            c.set_state(d, on)?;
            println!("{} -> {}", d.name, if on { "ON" } else { "OFF" });
        }
        Ok(ExitCode::SUCCESS)
    }

    fn snapshot(&self, secs: u64, names: &[String], list: bool) -> std::io::Result<ExitCode> {
        let mut reg = Registry::default();
        for spec in names {
            if let Some((id, label)) = parse_name_spec(spec) {
                reg.name(id, label);
            } else {
                eprintln!("ignoring bad --name '{spec}' (expected 0xNN=Label)");
            }
        }

        eprintln!("listening on {} for {secs}s…", self.addr);
        let mut latest: BTreeMap<u8, Sample> = BTreeMap::new();
        let mut c = Client::connect(&self.addr)?;
        c.read_payloads_for(Duration::from_secs(secs), |p| {
            if let Some((id, s)) = status::parse(p) {
                latest.insert(id, s);
            }
        })?;

        if latest.is_empty() {
            println!("No device values seen. Is this the coach's MyRV_* network?");
            return Ok(ExitCode::SUCCESS);
        }

        let readings: Vec<_> = latest
            .into_iter()
            .map(|(id, s)| reg.resolve(id, s))
            .collect();

        if list {
            print!("{}", status::render_list(&readings));
        } else {
            print!("{}", status::render_status(&readings));
        }
        Ok(ExitCode::SUCCESS)
    }
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn parse_hex(s: &str) -> std::io::Result<Vec<u8>> {
    let s: String = s.chars().filter(|c| !c.is_whitespace()).collect();
    if !s.len().is_multiple_of(2) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "odd number of hex digits",
        ));
    }
    (0..s.len())
        .step_by(2)
        .map(|i| {
            u8::from_str_radix(&s[i..i + 2], 16)
                .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidInput, e))
        })
        .collect()
}

/// Parse `0xNN=Label` (or `NN=Label`) into `(id, label)`.
fn parse_name_spec(spec: &str) -> Option<(u8, &str)> {
    let (id_s, label) = spec.split_once('=')?;
    let id_s = id_s.trim();
    let id = if let Some(h) = id_s.strip_prefix("0x").or_else(|| id_s.strip_prefix("0X")) {
        u8::from_str_radix(h, 16).ok()?
    } else {
        id_s.parse().ok()?
    };
    Some((id, label.trim()))
}
