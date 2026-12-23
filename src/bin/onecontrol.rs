use std::collections::{BTreeMap, HashSet};
use std::io;
use std::ops::RangeInclusive;
use std::process::ExitCode;
use std::time::Duration;

use clap::{Parser, Subcommand};

use rv_onecontrol::client::{free_address, Client, DeviceInfo, LowVoltage, Survey};
use rv_onecontrol::descriptors::{device_type_name, Kind};
use rv_onecontrol::protocol::{self, device_by_name, parse_id};
use rv_onecontrol::status::{self, Registry, Sample};
use rv_onecontrol::{command, config, discover, discover::PORT, session};

/// Control and read a Lippert OneControl gateway over its local
/// WiFi (TCP 6969). Join the coach's `MyRV_*` network first.
#[derive(Parser)]
#[command(name = "onecontrol", version, about)]
struct Cli {
    /// Gateway address (`host[:port]`). Omit to auto-discover on the network.
    #[arg(long, global = true)]
    addr: Option<String>,

    /// Source CAN address (0xNN) to speak as. By default a free one is chosen
    /// from the enumerated bus; set this if a device won't answer (see
    /// `onecontrol devices` for the addresses already taken).
    #[arg(long, global = true, value_name = "0xNN", value_parser = parse_address)]
    src: Option<u8>,

    /// Announce a CAN address claim before commanding, the way the app does.
    /// Off by default: on the test coach a broadcast claim reliably stops the
    /// RemoteControl session from opening, while quietly taking a free address
    /// works. See `resolve_src`.
    #[arg(long, global = true)]
    claim: bool,

    /// Proceed even if the gateway looks like the newer (MyRvLink) generation
    /// this tool can't command. By default such a gateway aborts the command
    /// with an explanation; `--force` sends the (likely-ignored) command anyway.
    /// `awning --force` also drives a device that isn't known as a mover.
    #[arg(long, global = true)]
    force: bool,

    #[command(subcommand)]
    cmd: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Show a snapshot of tanks, battery and switches.
    Status {
        #[arg(long, default_value_t = 4)]
        secs: u64,
        /// Label a device id, repeatable: --name 0x46=Fuel
        #[arg(long = "name", value_name = "0xNN=Label")]
        names: Vec<String>,
        /// Also show unconfigured spare channels (the app hides these).
        #[arg(long)]
        all: bool,
    },
    /// List every device id seen, with its latest value (discovery aid).
    List {
        #[arg(long, default_value_t = 4)]
        secs: u64,
        #[arg(long = "name", value_name = "0xNN=Label")]
        names: Vec<String>,
        /// Also show unconfigured spare channels (the app hides these).
        #[arg(long)]
        all: bool,
    },
    /// Set a device: on|off|rainbow|<0-100 brightness>|#RRGGBB color.
    ///
    /// Target by the name shown in `onecontrol devices` (or `0xNN`); the type is
    /// auto-detected so lights dim, RGB colors, switches toggle:
    ///   set "flood light" on        set "accent light" rainbow
    ///   set "porch light" 40        set 0xa6 '#c882d2'
    Set {
        /// Device: a name from `onecontrol devices` (e.g. "flood light"), or 0xNN.
        device: String,
        /// Action: on|off|rainbow|<0-100>|#RRGGBB (or bare RRGGBB).
        action: String,
        /// Force the command type instead of auto-detecting: relay|relay2|
        /// dimmable|rgb. Use to find what a device wants, e.g. if `on` opens a
        /// session but nothing happens, try `--kind dimmable`.
        #[arg(long, ignore_case = true)]
        kind: Option<ForceKind>,
    },
    /// Turn a device on (shortcut for `set <name> on`; RGB-aware).
    On { name: String },
    /// Turn a device off (shortcut for `set <name> off`; RGB-aware).
    Off { name: String },
    /// Move an awning in/out for N seconds; Ctrl-C stops immediately.
    ///
    /// Held command: runs only while the tool sends frames, so Ctrl-C (or the
    /// gateway's ~1 s dead-man watchdog) stops the motor. `out` (extend) could hit
    /// something, so it needs `--yes`.
    ///   awning "patio awning" in 10        awning 0xf4 out 5 --yes
    Awning {
        /// Mover: a name from `onecontrol devices` (e.g. "patio awning"), or 0xNN.
        device: String,
        /// Direction: in (retract) or out (extend).
        direction: InOut,
        /// Seconds to run, e.g. 3.5 (at most 60).
        #[arg(value_parser = parse_secs)]
        secs: f64,
        /// Override the movement code (0xNN); default in=0x04, out=0x01.
        #[arg(long, value_name = "0xNN", value_parser = parse_byte)]
        code: Option<u8>,
        /// Confirm that nothing is in the way of `out` (extend).
        #[arg(long)]
        yes: bool,
    },
    /// Enumerate live devices with the app's own names (no manual naming).
    ///
    /// Passive: reads each node's 1 Hz identity broadcasts and shows its current
    /// address, friendly name, type, and MAC. This is how to find a device's
    /// real address (e.g. an awning) instead of guessing from an old capture.
    Devices {
        #[arg(long, default_value_t = 4)]
        secs: u64,
    },
    /// Control the generator (Generator Genie): on/off, or quiet-hours schedule.
    Generator {
        /// Which generator, if the coach has several: a name or 0xNN.
        #[arg(long, global = true)]
        device: Option<String>,
        #[command(subcommand)]
        action: GeneratorAction,
    },
    /// Set the coach's network clock (needed for generator quiet hours).
    ///
    /// Broadcasts a TIME message as the clock authority — all devices sync to it.
    /// With no argument, uses this computer's current local time; pass `HH:MM` to
    /// set today at that local time. Prints the coach's current clock first.
    SetTime {
        /// Local time to set as `HH:MM` (24-hour); default: this system's time.
        at: Option<String>,
    },
    /// Save a persistent label for a device id: `name 0x79 Fuel`.
    Name { id: String, label: String },
    /// Find the OneControl gateway on the current network.
    Discover {
        /// If the gateway is on an unreachable subnet, add the link route (sudo).
        #[arg(long)]
        fix: bool,
    },
    /// List MyRV WiFi networks, or connect to one: `wifi connect <ssid>`.
    Wifi {
        #[command(subcommand)]
        action: Option<WifiAction>,
    },
    /// Print the relay on/off frame(s) that would be sent, without connecting.
    ///
    /// Knows no names from your coach: give 0xNN, or `lights`, `pump` or `heater`
    /// for the ids of the reference capture.
    Dump { name: String, state: OnOff },
    /// COBS-frame and send a raw IDS-CAN payload given as hex.
    Raw { hex: String },
    /// Detect which protocol generation the gateway speaks.
    ///
    /// The newer generation (MyRvLink) pushes a 13-byte GatewayInformation event
    /// carrying a DeviceTableId; the older generation (IdsCan) — the one this
    /// tool's commands are built on — does not. Commands auto-run this check and
    /// abort on a newer gateway (override with --force); run it yourself anytime
    /// to see which grammar your coach expects.
    Probe {
        #[arg(long, default_value_t = 5)]
        secs: u64,
    },
    /// Print decoded payloads from the gateway (debug).
    Monitor {
        #[arg(long, default_value_t = 10)]
        secs: u64,
        /// Dump raw undecoded bytes instead (captures the device table too).
        #[arg(long)]
        raw: bool,
        /// Send the app's subscribe handshake first (experimental; may make the
        /// gateway stream the device table). Best paired with --raw.
        #[arg(long)]
        subscribe: bool,
        /// Show only control traffic (COMMAND/REQUEST frames), hiding the
        /// continuous status broadcasts. Run this while operating a device from
        /// the coach's own switch to see its address and exact command bytes —
        /// e.g. to find an awning that's invisible when idle.
        #[arg(long)]
        commands: bool,
    },
}

#[derive(Subcommand)]
enum WifiAction {
    /// Connect to a WiFi network by SSID.
    Connect { ssid: String },
}

#[derive(Subcommand)]
enum GeneratorAction {
    /// Start the generator.
    On,
    /// Stop the generator.
    Off,
    /// Set or clear the auto-start quiet-hours window (suppresses auto-start; it
    /// does not stop a generator that's already running).
    ///
    ///   generator quiet-hours --enable --start 22:00 --end 08:00
    ///   generator quiet-hours --enable --start 22:00 --end 08:00 --days sat,sun
    ///   generator quiet-hours --disable
    QuietHours {
        /// Enable quiet hours (requires --start and --end).
        #[arg(long)]
        enable: bool,
        /// Disable quiet hours.
        #[arg(long)]
        disable: bool,
        /// Window start, HH:MM (24-hour).
        #[arg(long)]
        start: Option<String>,
        /// Window end, HH:MM (24-hour).
        #[arg(long)]
        end: Option<String>,
        /// Days quiet hours does NOT apply, e.g. `sat,sun`. Without it, --enable
        /// makes quiet hours apply every day.
        #[arg(long)]
        days: Option<String>,
    },
    /// Configure auto-start. Set any of: low-voltage threshold, run duration,
    /// and minimum off-time between runs.
    ///
    ///   generator auto-start --min-voltage 12.0 --duration 60 --off-time 120
    ///   generator auto-start --min-voltage off
    AutoStart {
        /// Auto-start when the battery drops below this voltage (e.g. 12.0), or
        /// `off` to disable low-voltage auto-start.
        #[arg(long)]
        min_voltage: Option<String>,
        /// Auto-run duration in minutes (e.g. 60).
        #[arg(long)]
        duration: Option<u16>,
        /// Minimum off-time between auto-runs, in minutes (e.g. 120).
        #[arg(long = "off-time")]
        off_time: Option<u16>,
        /// Confirm a --min-voltage outside 10-13.5 V. On a 12 V coach, a higher one
        /// makes the generator start all the time and a lower one never.
        #[arg(long)]
        yes: bool,
    },
}

#[derive(Clone, Copy, clap::ValueEnum)]
enum OnOff {
    On,
    Off,
}

#[derive(Clone, Copy, clap::ValueEnum)]
enum InOut {
    In,
    Out,
}

/// The command type given with `--kind`.
#[derive(Clone, Copy, Debug, clap::ValueEnum)]
enum ForceKind {
    #[value(alias = "switch")]
    Relay,
    Relay2,
    #[value(alias = "dim")]
    Dimmable,
    Rgb,
}

/// The gateway serves a single client at a time; a connected app blocks us.
const SINGLE_CLIENT_NOTE: &str = "note:  the gateway serves one client at a time. If the OneControl app is\n       open on a phone/tablet (or another session is connected), close it and retry.";

fn main() -> ExitCode {
    match Cli::parse().run() {
        Ok(code) => code,
        Err(e) => {
            eprintln!("error: {e}");
            match e.kind() {
                io::ErrorKind::ConnectionRefused
                | io::ErrorKind::ConnectionReset
                | io::ErrorKind::ConnectionAborted
                | io::ErrorKind::BrokenPipe
                | io::ErrorKind::UnexpectedEof => eprintln!("{SINGLE_CLIENT_NOTE}"),
                io::ErrorKind::TimedOut
                | io::ErrorKind::HostUnreachable
                | io::ErrorKind::NetworkUnreachable => {
                    eprintln!("note:  nothing answers at that address. Are you on the coach's MyRV_* network?");
                    eprintln!("       (`onecontrol wifi`; `onecontrol discover` finds the gateway's address.)");
                }
                _ => {}
            }
            ExitCode::FAILURE
        }
    }
}

impl Cli {
    fn run(&self) -> io::Result<ExitCode> {
        match &self.cmd {
            Command::On { name } => self.apply(name, &Action::On, None),
            Command::Off { name } => self.apply(name, &Action::Off, None),
            Command::Awning {
                device,
                direction,
                secs,
                code,
                yes,
            } => self.awning(device, *direction, *secs, *code, *yes),
            Command::Set { device, action, kind } => match Action::parse(action) {
                Some(a) => self.apply(device, &a, *kind),
                None => {
                    eprintln!("bad action '{action}' (expected on|off|rainbow|0-100|#RRGGBB)");
                    Ok(ExitCode::FAILURE)
                }
            },
            Command::Devices { secs } => {
                let mut c = self.connect()?;
                eprintln!("enumerating for {secs}s (passive; reading identity broadcasts)…");
                let Some(s) = self.survey(&mut c, Duration::from_secs(*secs))? else {
                    return Ok(ExitCode::FAILURE);
                };
                let mut devices = s.identified();
                if devices.is_empty() {
                    eprintln!("{} messages, but no device identified itself. Try a longer --secs.", s.total);
                    return Ok(ExitCode::FAILURE);
                }
                devices.sort_by_key(|a| a.name());
                println!("addr   {:<30} {:<24} mac", "name", "type");
                for d in &devices {
                    println!(
                        "0x{:02x}  {:<30} {:<24} {}",
                        d.address,
                        d.name(),
                        type_name(d),
                        mac_str(d.mac),
                    );
                }
                let movers: Vec<_> = devices.iter().filter(|d| d.kind() == Kind::Movement).collect();
                if !movers.is_empty() {
                    eprintln!("\nmovement devices (awning/slide/jack):");
                    for d in &movers {
                        // Addresses can change between sessions, so show the
                        // name unless it's ambiguous.
                        let name = d.name();
                        let target = if movers.iter().filter(|m| m.name() == name).count() > 1 {
                            format!("0x{:02x}", d.address)
                        } else {
                            format!("\"{name}\"")
                        };
                        eprintln!("  0x{:02x}  {name}   e.g. `onecontrol awning {target} in 3`", d.address);
                    }
                }
                Ok(ExitCode::SUCCESS)
            }
            Command::Generator { device, action } => self.generator(device.as_deref(), action),
            Command::SetTime { at } => self.set_time(at.as_deref()),
            Command::Name { id, label } => {
                let Some((id, _)) = config::parse_line(&format!("{id}={label}")) else {
                    eprintln!("bad id '{id}' (expected 0xNN or decimal)");
                    return Ok(ExitCode::FAILURE);
                };
                let path = config::save_name(id, label)?;
                println!("saved 0x{id:02x} = \"{label}\"  ({})", path.display());
                Ok(ExitCode::SUCCESS)
            }
            Command::Status { secs, names, all } => self.snapshot(*secs, names, false, *all),
            Command::List { secs, names, all } => self.snapshot(*secs, names, true, *all),
            Command::Discover { fix } => {
                match discover_gateway(*fix) {
                    Some(addr) => println!("\nUse it:  onecontrol --addr {addr} status"),
                    None => return Ok(ExitCode::FAILURE),
                }
                Ok(ExitCode::SUCCESS)
            }
            Command::Wifi { action } => wifi(action),
            Command::Dump { name, state } => {
                let on = matches!(state, OnOff::On);
                let Some(devices) = device_by_name(name) else {
                    eprintln!("unknown device '{name}'");
                    return Ok(ExitCode::FAILURE);
                };
                // Show the COMMAND frame the new session path would send, using
                // an illustrative source address (a real run claims one).
                let src = self.src.unwrap_or(0x35);
                let (opcode, data) = command::relay_type1(on);
                for d in devices {
                    let wire = session::build_frame(session::MSG_COMMAND, src, d.id, opcode, &data);
                    println!(
                        "{:<13} {:<3} src=0x{src:02x} {}",
                        d.name,
                        if on { "on" } else { "off" },
                        hex(&wire)
                    );
                }
                Ok(ExitCode::SUCCESS)
            }
            Command::Raw { hex: h } => {
                let payload = parse_hex(h)?;
                let mut c = self.connect()?;
                c.send_payload(&payload)?;
                c.settle()?;
                Ok(ExitCode::SUCCESS)
            }
            Command::Probe { secs } => {
                let mut c = self.connect()?;
                eprintln!("listening for {secs}s (which protocol generation?)…");
                let (gw, total, oldgen) = c.probe_generation(Duration::from_secs(*secs))?;
                if total == 0 {
                    report_silence();
                    return Ok(ExitCode::FAILURE);
                }
                match gw {
                    Some(p) => {
                        let table_id = p[4];
                        println!("Generation: NEWER (MyRvLink) — NOT commanded by this tool");
                        println!("  GatewayInformation: {}", hex(&p));
                        println!("  DeviceTableId: 0x{table_id:02x}  ProtoVerMajor: 0x{:02x}  DeviceCount: {}", p[1], p[3]);
                        println!("\nThis coach speaks the newer MyRvLink grammar (DeviceTableId 0x{table_id:02x} +");
                        println!("device id; state 0x00/0x01). This tool implements the OLDER IdsCan");
                        println!("generation, so its `set`/`awning`/`generator` commands will be ignored");
                        println!("here (they abort with this warning unless you pass --force). MyRvLink");
                        println!("command support isn't built yet.");
                    }
                    None if oldgen > 0 => {
                        println!("Generation: OLDER (IdsCan) — this tool's command grammar");
                        println!("  {oldgen}/{total} short status frames; no MyRvLink GatewayInformation seen.");
                        println!("\nCommands should apply. If they don't, check the device with");
                        println!("`onecontrol devices` — it's not the protocol generation.");
                    }
                    None => {
                        println!("Generation: UNKNOWN");
                        println!("  {total} messages, but none that is typical of either generation.");
                        println!("\nRun it again: a newer gateway tells its generation only once, right");
                        println!("after connecting.");
                        return Ok(ExitCode::FAILURE);
                    }
                }
                Ok(ExitCode::SUCCESS)
            }
            Command::Monitor {
                secs,
                raw,
                subscribe,
                commands,
            } => {
                let mut c = self.connect()?;
                if *subscribe {
                    c.subscribe()?;
                }
                let dur = Duration::from_secs(*secs);
                let mut silent = true;
                if *raw {
                    c.read_raw_for(dur, |b| {
                        silent = false;
                        println!("{}", hex(b));
                    })?;
                } else if *commands {
                    // Only control traffic. Operate a device from the coach's
                    // switch while this runs; its COMMAND frames name its address
                    // (as the target) and the exact command bytes.
                    // Control traffic is *targeted*; status broadcasts go to the
                    // broadcast address (0). Filter on that — it doesn't depend
                    // on recognizing every message-type byte.
                    let mut targets: BTreeMap<u8, u32> = BTreeMap::new();
                    let end = c.read_payloads_for(dur, |p| {
                        silent = false;
                        let Some(f) = session::parse_frame(p) else { return };
                        if f.target != session::ADDRESS_BROADCAST {
                            *targets.entry(f.target).or_default() += 1;
                            println!(
                                "0x{:02x}->0x{:02x} {:<8} op=0x{:02x} {}",
                                f.src,
                                f.target,
                                msgtype_name(f.msg_type),
                                f.opcode,
                                hex(&f.data)
                            );
                        }
                    });
                    eprintln!("\ndevices commanded (COMMAND targets — a moved awning/slide shows here):");
                    for (t, n) in &targets {
                        eprintln!("  0x{t:02x}  ({n} commands)");
                    }
                    end?;
                } else {
                    // Decode each frame and tally the source addresses seen —
                    // those are the live devices on this coach right now.
                    let mut sources: BTreeMap<u8, u32> = BTreeMap::new();
                    let end = c.read_payloads_for(dur, |p| {
                        silent = false;
                        let Some(f) = session::parse_frame(p) else { return };
                        *sources.entry(f.src).or_default() += 1;
                        println!(
                            "0x{:02x}->0x{:02x} {:<8} op=0x{:02x} {}",
                            f.src,
                            f.target,
                            msgtype_name(f.msg_type),
                            f.opcode,
                            hex(&f.data)
                        );
                    });
                    eprintln!("\nlive source addresses (candidate device ids):");
                    for (src, n) in &sources {
                        eprintln!("  0x{src:02x}  ({n} frames)");
                    }
                    eprintln!("to find a quiet device (awning/slide), operate it by hand while running");
                    eprintln!("`onecontrol monitor --commands` — it only shows control traffic.");
                    end?;
                }
                if silent {
                    report_silence();
                    return Ok(ExitCode::FAILURE);
                }
                Ok(ExitCode::SUCCESS)
            }
        }
    }

    /// Resolve the gateway address: explicit `--addr`, or auto-discovery.
    fn addr(&self) -> io::Result<String> {
        if let Some(a) = &self.addr {
            return Ok(if a.contains(':') {
                a.clone()
            } else {
                format!("{a}:{PORT}")
            });
        }
        discover_gateway(false).ok_or_else(|| {
            io::Error::other("could not find a gateway; run `onecontrol discover` for details")
        })
    }

    fn connect(&self) -> io::Result<Client> {
        let addr = self.addr()?;
        eprintln!("connecting to {addr}…");
        Client::connect(&addr)
    }

    /// Listen for `dur` and return what was heard, or `None` if the caller should
    /// give up; the reason has been printed then. That is:
    ///
    /// - The gateway is of the **newer (MyRvLink)** generation and `--force` is
    ///   absent. It announces itself with a `GatewayInformation` event on connect
    ///   and silently ignores our command grammar.
    /// - The gateway sent nothing at all, which means that another client holds
    ///   it. It gets some extra time first, because the slot can linger from an
    ///   earlier session or from the discovery scan.
    fn survey(&self, c: &mut Client, dur: Duration) -> io::Result<Option<Survey>> {
        let mut s = Survey::default();
        let end = self.survey_into(c, &mut s, dur);
        if !self.usable(&s, &end) {
            return Ok(None);
        }
        end.map(|()| Some(s))
    }

    fn survey_into(&self, c: &mut Client, s: &mut Survey, dur: Duration) -> io::Result<()> {
        c.survey(s, dur.max(GEN_PROBE), !self.force)?;
        if s.total == 0 {
            c.survey(s, GEN_PROBE, !self.force)?;
        }
        Ok(())
    }

    /// Whether to go on after a survey; prints why not. See [`Self::survey`].
    fn usable(&self, s: &Survey, end: &io::Result<()>) -> bool {
        if let Some(info) = &s.gateway_info {
            warn_newer_generation(info);
            if !self.force {
                eprintln!("       aborting. Re-run with --force to send the command regardless.");
                return false;
            }
            eprintln!("       --force: sending anyway (the command will very likely be ignored).");
        }
        if s.total == 0 && end.is_ok() {
            report_silence();
            return false;
        }
        true
    }

    /// Resolve our source CAN address: the `--src` override, else one that nobody
    /// was heard on and that isn't the `target`'s.
    ///
    /// **We do not broadcast an address claim by default.** Claiming is the
    /// app's own procedure and is implemented in `Client::claim_address`, but on
    /// the test coach broadcasting a claim reliably breaks the RemoteControl
    /// session that follows: the seed request goes unanswered, for every device
    /// and whichever address is claimed. Passing that *same* address via `--src`
    /// — which skips the claim — succeeds every time. Until that's understood,
    /// quietly taking a free address is what actually works; `--claim` opts back
    /// into the announced claim.
    fn resolve_src(&self, c: &mut Client, heard: &Survey, target: Option<u8>) -> io::Result<u8> {
        if let Some(s) = self.src {
            eprintln!("src:   0x{s:02x} (--src override)");
            return Ok(s);
        }
        let mut used: HashSet<u8> = heard.used_addresses();
        used.extend(target);
        if self.claim {
            eprintln!("src:   claiming a CAN address (listening ~1s)…");
            let src = c.claim_address_avoiding(app_mac(), None, &used)?;
            eprintln!("src:   0x{src:02x} (claimed)");
            return Ok(src);
        }
        let src = free_address(&used)
            .ok_or_else(|| io::Error::other("no free CAN address; pick one with --src"))?;
        eprintln!("src:   0x{src:02x} (free address, unclaimed)");
        Ok(src)
    }

    /// Apply an action to a device given by **name** (as shown by `devices`, e.g.
    /// "flood light") or `0xNN`. The device's real type is enumerated and the
    /// right command is chosen automatically (RGB → color, Dimmable → level,
    /// Switch → relay); `--kind` forces it. Opens a RemoteControl session, sends
    /// the COMMAND, then closes.
    fn apply(&self, device: &str, action: &Action, kind: Option<ForceKind>) -> io::Result<ExitCode> {
        if let Some(k) = kind {
            if command_for_kind(k, action, WHITE).is_none() {
                eprintln!("--kind {k:?} doesn't support {action:?}");
                return Ok(ExitCode::FAILURE);
            }
        }
        let mut c = self.connect()?;

        // An explicit address with an explicit --kind needs no enumeration, only
        // a short listen for the addresses in use.
        let addressed = parse_id(device).filter(|_| kind.is_some());
        let listen = if addressed.is_some() { GEN_PROBE } else { ENUMERATE };
        eprintln!("resolving '{device}' (listening ~{:.1}s)…", listen.as_secs_f32());
        let Some(heard) = self.survey(&mut c, listen)? else {
            return Ok(ExitCode::FAILURE);
        };
        let dev = match addressed {
            Some(addr) => DeviceInfo::for_address(addr),
            None => match resolve_one(device, &heard.identified()) {
                Some(dev) => dev,
                None => return Ok(ExitCode::FAILURE),
            },
        };
        eprintln!("dev:   0x{:02x}  {}  ({})", dev.address, dev.name(), type_name(&dev));

        // For RGB on/brightness, learn the current hue to preserve it.
        let rgb = matches!(kind, Some(ForceKind::Rgb))
            || (kind.is_none() && dev.kind() == Kind::RgbLight);
        let mut color = match heard.samples.get(&dev.address) {
            Some(Sample::Light { on: true, v }) => Some(*v),
            _ => None,
        };
        if rgb && action.needs_color() && !heard.samples.contains_key(&dev.address) {
            color = c.observe(Duration::from_millis(1200))?.1.get(&dev.address).copied();
        }
        let color = color.filter(nonzero).unwrap_or(WHITE);

        let built = match kind {
            Some(k) => command_for_kind(k, action, color)
                .map(|cmd| (cmd, format!("0x{:02x} -> {k:?} {action:?}", dev.address)))
                .ok_or_else(|| "the action doesn't fit --kind".to_string()),
            None => command_for_device(&dev, action, color),
        };
        let (cmd, label) = match built {
            Ok(b) => b,
            Err(why) => {
                eprintln!("'{}' ({}): {why}.", dev.name(), type_name(&dev));
                return Ok(ExitCode::FAILURE);
            }
        };

        let src = self.resolve_src(&mut c, &heard, Some(dev.address))?;
        println!("{label}");
        send_and_report(&mut c, src, dev.address, &cmd, heard.samples.get(&dev.address))
    }

    /// Move an awning in/out for `secs`, holding it with the gateway's
    /// dead-man's protocol and stopping on Ctrl-C or timeout.
    fn awning(
        &self,
        device: &str,
        direction: InOut,
        secs: f64,
        code: Option<u8>,
        yes: bool,
    ) -> io::Result<ExitCode> {
        if matches!(direction, InOut::Out) && !yes {
            eprintln!("refusing: awning `out` (extend) could hit something. Re-run with --yes once");
            eprintln!("       you're sure that nothing is in the way, and watch it move.");
            return Ok(ExitCode::FAILURE);
        }
        let dir = match direction {
            InOut::In => "in",
            InOut::Out => "out",
        };

        let mut c = self.connect()?;
        // Also with an address: the bus tells whether it is a mover, which
        // generation of commands it takes, and which addresses are free.
        eprintln!("resolving '{device}' (listening ~{}s)…", ENUMERATE.as_secs());
        let Some(heard) = self.survey(&mut c, ENUMERATE)? else {
            return Ok(ExitCode::FAILURE);
        };
        let Some(d) = resolve_mover(device, &heard, self.force) else {
            return Ok(ExitCode::FAILURE);
        };
        let (go, halt) = match movement_commands(d.device_type, direction, code) {
            Ok(cmds) => cmds,
            Err(why) => {
                eprintln!("'{}' ({}): {why}.", d.name(), type_name(&d));
                return Ok(ExitCode::FAILURE);
            }
        };
        let dev = d.address;
        eprintln!("dev:   0x{dev:02x}  {}", d.name());

        let src = self.resolve_src(&mut c, &heard, Some(dev))?;

        // Ctrl-C flips the flag; the movement loop sees it and stops cleanly.
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let s2 = stop.clone();
        ctrlc::set_handler(move || s2.store(true, std::sync::atomic::Ordering::SeqCst)).ok();

        eprintln!("awning 0x{dev:02x} {dir} for {secs:.1}s — Ctrl-C to stop");
        let (completed, opened) =
            c.run_movement_commands(dev, &go, &halt, Duration::from_secs_f64(secs), src, &stop)?;
        if !opened {
            eprintln!("error: no session opened at 0x{dev:02x} — movement REQUIRES a session, so nothing");
            eprintln!("       moved. Check the device with `onecontrol devices`, or try another --src.");
            return Ok(ExitCode::FAILURE);
        }
        if completed {
            println!("0x{dev:02x} {dir}: done ({secs:.1}s), stopped");
        } else {
            println!("0x{dev:02x} {dir}: stopped (interrupted)");
        }
        Ok(ExitCode::SUCCESS)
    }

    /// Generator on/off (a COMMAND) or quiet-hours (PID writes under a Diagnostic
    /// session). Finds the Generator Genie (device type 24) by enumeration.
    fn generator(&self, device: Option<&str>, action: &GeneratorAction) -> io::Result<ExitCode> {

        // Validate/parse quiet-hours args up front (fail before connecting).
        let qh = if let GeneratorAction::QuietHours { enable, disable, start, end, days } = action {
            if enable == disable {
                eprintln!("specify exactly one of --enable / --disable");
                return Ok(ExitCode::FAILURE);
            }
            let start_min = match start.as_deref().map(parse_hhmm) {
                Some(Some(m)) => Some(m),
                Some(None) => {
                    eprintln!("bad --start (expected HH:MM, 24-hour)");
                    return Ok(ExitCode::FAILURE);
                }
                None => None,
            };
            let end_min = match end.as_deref().map(parse_hhmm) {
                Some(Some(m)) => Some(m),
                Some(None) => {
                    eprintln!("bad --end (expected HH:MM, 24-hour)");
                    return Ok(ExitCode::FAILURE);
                }
                None => None,
            };
            let days_mask = match days.as_deref().map(parse_days) {
                Some(Some(m)) => Some(m),
                Some(None) => {
                    eprintln!("bad --days (expected e.g. sat,sun)");
                    return Ok(ExitCode::FAILURE);
                }
                // Otherwise a mask stored earlier would stay in force.
                None if *enable => Some(0),
                None => None,
            };
            if *enable && (start_min.is_none() || end_min.is_none()) {
                eprintln!("--enable requires --start HH:MM and --end HH:MM");
                return Ok(ExitCode::FAILURE);
            }
            Some((*enable, start_min, end_min, days_mask))
        } else {
            None
        };

        // Pre-parse auto-start args (fail before connecting).
        let auto = if let GeneratorAction::AutoStart { min_voltage, duration, off_time, yes } = action {
            let lv = match min_voltage.as_deref() {
                None => None,
                Some(s) if s.eq_ignore_ascii_case("off") => Some(LowVoltage::Disable),
                Some(s) => match s.parse::<f32>() {
                    Ok(v) if v > 0.0 && v < 30.0 => Some(LowVoltage::Volts(v)),
                    _ => {
                        eprintln!("bad --min-voltage '{s}' (expected e.g. 12.0, or off)");
                        return Ok(ExitCode::FAILURE);
                    }
                },
            };
            if let Some(LowVoltage::Volts(v)) = lv {
                if !USUAL_VOLTAGE.contains(&v) && !yes {
                    eprintln!("refusing: {v} V is an unusual threshold for a 12 V coach: too high, and the");
                    eprintln!("       generator starts all the time. Re-run with --yes if you mean it.");
                    return Ok(ExitCode::FAILURE);
                }
            }
            if lv.is_none() && duration.is_none() && off_time.is_none() {
                eprintln!("nothing to set — pass --min-voltage, --duration, and/or --off-time");
                return Ok(ExitCode::FAILURE);
            }
            Some((lv, *duration, *off_time))
        } else {
            None
        };

        let mut c = self.connect()?;
        eprintln!("finding the generator (listening ~{}s)…", ENUMERATE.as_secs());
        let Some(heard) = self.survey(&mut c, ENUMERATE)? else {
            return Ok(ExitCode::FAILURE);
        };
        let gens: Vec<_> =
            heard.identified().into_iter().filter(|d| d.kind() == Kind::Generator).collect();
        if gens.is_empty() {
            eprintln!("no Generator Genie (device type 24) found on the bus.");
            return Ok(ExitCode::FAILURE);
        }
        let dev = match device {
            Some(query) => match resolve_one(query, &gens) {
                Some(d) if d.kind() == Kind::Generator => d,
                Some(d) => {
                    eprintln!("0x{:02x} is not a generator.", d.address);
                    return Ok(ExitCode::FAILURE);
                }
                None => return Ok(ExitCode::FAILURE),
            },
            None if gens.len() == 1 => gens[0].clone(),
            None => {
                eprintln!("multiple generators — pick one with `--device 0xNN`:");
                for d in &gens {
                    eprintln!("  0x{:02x}  {}", d.address, d.name());
                }
                return Ok(ExitCode::FAILURE);
            }
        };
        eprintln!("dev:   0x{:02x}  {}", dev.address, dev.name());
        let src = self.resolve_src(&mut c, &heard, Some(dev.address))?;

        match action {
            GeneratorAction::On | GeneratorAction::Off => {
                let on = matches!(action, GeneratorAction::On);
                println!(
                    "0x{:02x} {} -> generator {}",
                    dev.address,
                    dev.name(),
                    if on { "ON (start)" } else { "OFF (stop)" }
                );
                let before = heard.samples.get(&dev.address);
                return send_and_report(&mut c, src, dev.address, &command::generator(on), before);
            }
            GeneratorAction::QuietHours { days, .. } => {
                let (enabled, start_min, end_min, days_mask) = qh.unwrap();
                eprintln!(
                    "quiet hours: {}{}{}{}",
                    if enabled { "ENABLE" } else { "DISABLE" },
                    start_min.map(|m| format!(", start {:02}:{:02}", m / 60, m % 60)).unwrap_or_default(),
                    end_min.map(|m| format!(", end {:02}:{:02}", m / 60, m % 60)).unwrap_or_default(),
                    match days_mask {
                        Some(0) => ", every day".to_string(),
                        Some(d) => format!(", except on days 0x{d:02x}"),
                        None => String::new(),
                    },
                );
                if enabled {
                    match heard.clock {
                        Some((e, _)) => eprintln!("coach clock: {}", fmt_epoch_2000(e)),
                        None => eprintln!("coach clock: not seen. Quiet hours need it: `onecontrol set-time`."),
                    }
                }
                let (opened, results) =
                    c.set_quiet_hours(src, dev.address, enabled, start_min, end_min, days_mask)?;
                if !opened {
                    eprintln!("warn:  could not open a Diagnostic session on 0x{:02x} — nothing written.", dev.address);
                    eprintln!("       (the generator may not grant Diagnostic sessions to us.)");
                    return Ok(ExitCode::FAILURE);
                }
                if !report_pids(&results) {
                    // The enable flag comes last, so only the days can be missing.
                    if enabled && results.contains(&("enabled", true)) {
                        eprintln!("warn:  quiet hours are on, but the days were not confirmed. If days were");
                        eprintln!("       exempted before, they may still be.");
                        if days.is_none() {
                            return Ok(ExitCode::SUCCESS);
                        }
                    } else {
                        eprintln!("error: not everything was stored; the writes after the failed one were skipped.");
                    }
                    return Ok(ExitCode::FAILURE);
                }
            }
            GeneratorAction::AutoStart { .. } => {
                let (lv, duration, off_time) = auto.unwrap();
                eprintln!(
                    "auto-start:{}{}{}",
                    match lv {
                        Some(LowVoltage::Disable) => " low-voltage OFF".to_string(),
                        Some(LowVoltage::Volts(v)) => format!(" low-voltage {v}V"),
                        None => String::new(),
                    },
                    duration.map(|d| format!(", duration {d}m")).unwrap_or_default(),
                    off_time.map(|o| format!(", off-time {o}m")).unwrap_or_default(),
                );
                let (opened, results) = c.set_auto_start(src, dev.address, lv, duration, off_time)?;
                if !opened {
                    eprintln!("warn:  could not open a Diagnostic session on 0x{:02x} — nothing written.", dev.address);
                    return Ok(ExitCode::FAILURE);
                }
                if !report_pids(&results) {
                    if results.contains(&("low-voltage", false)) {
                        eprintln!("error: low-voltage auto-start was not enabled, since its threshold wasn't stored.");
                    } else {
                        eprintln!("error: not everything was stored.");
                    }
                    return Ok(ExitCode::FAILURE);
                }
            }
        }
        Ok(ExitCode::SUCCESS)
    }

    /// Set the coach network clock by broadcasting a TIME message.
    fn set_time(&self, at: Option<&str>) -> io::Result<ExitCode> {
        let (epoch, human) = match compute_epoch_2000(at) {
            Some(v) => v,
            None => {
                eprintln!("bad time (expected HH:MM, 24-hour), or `date` unavailable");
                return Ok(ExitCode::FAILURE);
            }
        };
        let mut c = self.connect()?;
        eprintln!("reading the coach clock (listening ~{}s)…", ENUMERATE.as_secs());
        let Some(heard) = self.survey(&mut c, ENUMERATE)? else {
            return Ok(ExitCode::FAILURE);
        };
        match heard.clock {
            Some((e, tz)) => eprintln!("coach clock now: {} (tz byte 0x{tz:02x})", fmt_epoch_2000(e)),
            None => eprintln!("coach clock: no TIME broadcast seen (no clock authority active)."),
        }
        // We broadcast as clock authority, so a source address that collides
        // with a live device would be just as harmful here.
        let src = self.resolve_src(&mut c, &heard, None)?;
        c.broadcast_time(src, epoch, 0)?;
        println!("set coach clock -> {human}");
        Ok(ExitCode::SUCCESS)
    }

    fn snapshot(&self, secs: u64, names: &[String], list: bool, all: bool) -> io::Result<ExitCode> {
        let mut c = self.connect()?;
        // One pass for everything. The generation, identity broadcasts (which
        // name and categorise every device) and telemetry arrive interleaved on
        // the same stream, and the gateway dumps a burst of state right after
        // connect — so an earlier pass for one of them would swallow that burst
        // and leave the snapshot half empty.
        eprintln!("listening for {secs}s…");
        let mut heard = Survey::default();
        // If the gateway hangs up, still show what it sent before.
        let end = self.survey_into(&mut c, &mut heard, Duration::from_secs(secs));
        if !self.usable(&heard, &end) {
            return Ok(ExitCode::FAILURE);
        }
        let devices = heard.identified();
        let latest = heard.samples;

        // Let the coach name itself; only fall back to the reference-capture
        // defaults if nothing identified itself.
        let mut reg = if devices.is_empty() {
            Registry::default()
        } else {
            Registry::empty()
        };
        // Names are not unique: spare channels all fall back to the same
        // device-type name ("Tank Sensor" x4), and a module can expose two
        // functions under one name (the generator's hour meter and its Genie).
        // Tag anything ambiguous with its address so the rows stay tellable
        // apart — and tag unconfigured channels always, since a device-type
        // name isn't really a name.
        let mut seen: BTreeMap<String, usize> = BTreeMap::new();
        for d in &devices {
            *seen.entry(d.name()).or_default() += 1;
        }
        for d in &devices {
            let base = d.name();
            let label = if !d.is_configured() || seen.get(&base).copied().unwrap_or(0) > 1 {
                format!("{base} (0x{:02x})", d.address)
            } else {
                base
            };
            reg.learn(d.address, &label, d.kind());
        }

        // User labels win over what the bus reports.
        let mut labeled: HashSet<u8> = HashSet::new();
        for (id, label) in config::load_names() {
            reg.name(id, &label);
            labeled.insert(id);
        }
        for spec in names {
            if let Some((id, label)) = config::parse_line(spec) {
                reg.name(id, &label);
                labeled.insert(id);
            } else {
                eprintln!("ignoring bad --name '{spec}' (expected 0xNN=Label)");
            }
        }

        if latest.is_empty() {
            end?;
            eprintln!("No device values seen. Is this the coach's MyRV_* network? (try `onecontrol monitor`)");
            return Ok(ExitCode::FAILURE);
        }

        // Spare, unconfigured channels report like any other device but mean
        // nothing to a coach owner — a tank input with no sender reads 0 %, an
        // unwired relay reads OFF. The app hides them; so do we unless asked, or
        // unless the owner gave the channel a name.
        let spare: std::collections::BTreeSet<u8> = devices
            .iter()
            .filter(|d| !d.is_configured() && !labeled.contains(&d.address))
            .map(|d| d.address)
            .collect();
        let hidden = if all {
            0
        } else {
            latest.keys().filter(|id| spare.contains(id)).count()
        };
        let readings: Vec<_> = latest
            .into_iter()
            .filter(|(id, _)| all || !spare.contains(id))
            .map(|(id, s)| reg.resolve(id, s))
            .collect();
        print!(
            "{}",
            if list {
                status::render_list(&readings)
            } else {
                status::render_status(&readings)
            }
        );
        if hidden > 0 {
            println!("\n({hidden} unconfigured spare channels hidden — see them with --all)");
        }
        end.map(|()| ExitCode::SUCCESS)
    }
}

/// Diagnose the network and scan for the gateway. Prints progress to stderr;
/// returns `host:port` if found. With `fix`, adds the link route (sudo) when
/// the gateway looks off-subnet, then re-probes.
fn discover_gateway(fix: bool) -> Option<String> {
    let wifi = discover::wifi_ssid();
    match &wifi {
        Ok(Some(s)) if s.starts_with("MyRV") => eprintln!("WiFi:  \"{s}\" (MyRV network)"),
        Ok(Some(s)) => eprintln!("WiFi:  \"{s}\" — not a MyRV_ network."),
        Ok(None) => eprintln!("WiFi:  not connected"),
        Err(e) => eprintln!("WiFi:  (couldn't read the SSID: {e})"),
    }
    let ssid = wifi.ok().flatten();

    let Some((ip, prefix, iface)) = discover::local_ipv4() else {
        eprintln!("Local: no IPv4 address found (this needs the `ip` command). Join the coach's");
        eprintln!("       MyRV_* WiFi (`onecontrol wifi`), or pass the gateway with --addr.");
        return None;
    };
    let o = ip.octets();
    let net = format!("{}.{}.{}", o[0], o[1], o[2]);
    eprintln!("Local: {ip}/{prefix} on {iface}");

    // The usual address first: it saves the scan, and a second connection to a
    // gateway that serves one client at a time.
    let usual = discover::CAPTURE_GATEWAY;
    if ip != usual && discover::reachable(usual, Duration::from_millis(400)) {
        eprintln!("Found: {usual}:{PORT}");
        return Some(format!("{usual}:{PORT}"));
    }
    eprintln!("Scan:  {net}.0/24 on port {PORT}…");
    let mut candidates = discover::subnet_hosts(ip);
    candidates.retain(|&h| h != usual);
    let found = discover::scan(&candidates, Duration::from_millis(400));

    if let Some(&gw) = found.first() {
        eprintln!("Found: {gw}:{PORT}");
        if found.len() > 1 {
            let rest: Vec<_> = found[1..].iter().map(|a| a.to_string()).collect();
            eprintln!("       (also responding: {})", rest.join(", "));
        }
        return Some(format!("{gw}:{PORT}"));
    }

    eprintln!("Found: nothing listening on {PORT} at {usual} or in {net}.0/24.");
    if !ssid.as_deref().is_some_and(|s| s.starts_with("MyRV")) {
        let nets = discover::list_myrv_ssids();
        if !nets.is_empty() {
            eprintln!("WiFi:  MyRV networks in range: {}", nets.join(", "));
            eprintln!("       connect: onecontrol wifi connect \"{}\"", nets[0]);
        }
    }
    let cap = discover::CAPTURE_GATEWAY.octets();
    let cap_net = format!("{}.{}.{}", cap[0], cap[1], cap[2]);
    if o[..3] != cap[..3] {
        // The gateway is typically a *separate* device on the same WiFi (same
        // L2) but a different IP subnet — the app's phone reaches it by ARPing
        // for it directly (wide netmask). A link-scoped route does the same.
        eprintln!(
            "Hint:  the gateway is likely a separate device at {} on this same WiFi,",
            discover::CAPTURE_GATEWAY
        );
        eprintln!("       in subnet {cap_net}.0/24 which your /{prefix} lease can't reach.");
        if fix {
            eprintln!("Fix:   adding link route {cap_net}.0/24 dev {iface} (sudo)…");
            if let Err(e) = discover::add_link_route(&cap_net, &iface) {
                eprintln!("       {e}");
                return None;
            }
            // A just-added on-link route has no ARP entry yet, so the first
            // connect can race resolution and fail. Prime ARP, then re-probe a
            // few times before giving up.
            eprintln!("       priming ARP for {}…", discover::CAPTURE_GATEWAY);
            discover::prime_arp(discover::CAPTURE_GATEWAY);
            let reached = (0..5).any(|i| {
                if i > 0 {
                    std::thread::sleep(Duration::from_millis(400));
                }
                discover::reachable(discover::CAPTURE_GATEWAY, Duration::from_millis(800))
            });
            if reached {
                eprintln!(
                    "Found: {}:{PORT} (via new route)",
                    discover::CAPTURE_GATEWAY
                );
                if let Some(s) = &ssid {
                    eprintln!("Tip:   the route is temporary; persist it across reconnects with:");
                    eprintln!(
                        "         sudo nmcli connection modify \"{s}\" +ipv4.routes \"{cap_net}.0/24\""
                    );
                }
                return Some(format!("{}:{PORT}", discover::CAPTURE_GATEWAY));
            }
            eprintln!(
                "       route added but {}:{PORT} still not answering.",
                discover::CAPTURE_GATEWAY
            );
            return None;
        }
        let conn = ssid.as_deref().unwrap_or("<SSID>");
        eprintln!("       Add a route on this interface (it's on-link, NOT behind your router):");
        eprintln!("         temporary:  sudo ip route add {cap_net}.0/24 dev {iface}");
        eprintln!("         permanent:  sudo nmcli connection modify \"{conn}\" +ipv4.routes \"{cap_net}.0/24\"");
        eprintln!("                     (then reconnect, or: sudo nmcli connection up \"{conn}\")");
        eprintln!(
            "       then: onecontrol --addr {}:{PORT} status",
            discover::CAPTURE_GATEWAY
        );
        eprintln!("       (or `onecontrol discover --fix` to add the temporary route for you.)");
    }
    eprintln!("{SINGLE_CLIENT_NOTE}");
    None
}

fn wifi(action: &Option<WifiAction>) -> io::Result<ExitCode> {
    match action {
        Some(WifiAction::Connect { ssid }) => {
            discover::connect_ssid(ssid)?;
            println!("connected to \"{ssid}\"");
            Ok(ExitCode::SUCCESS)
        }
        None => {
            let nets = discover::scan_myrv_ssids()?;
            if nets.is_empty() {
                println!("No MyRV networks found in range.");
            } else {
                println!("MyRV networks in range:");
                for n in nets {
                    println!("  {n}");
                }
                println!("\nconnect: onecontrol wifi connect \"<ssid>\"");
            }
            Ok(ExitCode::SUCCESS)
        }
    }
}

/// What to do to a device. `on|off` apply to any device; the rest need an RGB
/// light. Parsed from the `set` action argument.
#[derive(Debug)]
enum Action {
    On,
    Off,
    Rainbow,
    /// Brightness percentage 0-100.
    Brightness(u8),
    /// Solid RGB color.
    Color([u8; 3]),
}

impl Action {
    fn parse(s: &str) -> Option<Action> {
        let s = s.trim();
        match s.to_ascii_lowercase().as_str() {
            "on" => Some(Action::On),
            "off" => Some(Action::Off),
            "rainbow" => Some(Action::Rainbow),
            // Color first: `000080` is navy, not 80 %.
            _ => parse_rgb(s).map(Action::Color).or_else(|| {
                let pct = s.parse::<u8>().ok()?;
                (pct <= 100).then_some(Action::Brightness(pct))
            }),
        }
    }

    /// What the action asks of a device that can only be on or off.
    fn on_or_off(&self) -> Option<bool> {
        match self {
            Action::On => Some(true),
            Action::Off => Some(false),
            Action::Brightness(p) => Some(*p > 0),
            Action::Rainbow | Action::Color(_) => None,
        }
    }

    /// Whether applying this action needs the device's current color (to
    /// preserve hue): RGB "on" and brightness scaling do.
    fn needs_color(&self) -> bool {
        matches!(self, Action::On | Action::Brightness(_))
    }
}

const WHITE: [u8; 3] = [0xff, 0xff, 0xff];

fn nonzero(rgb: &[u8; 3]) -> bool {
    rgb.iter().any(|&c| c != 0)
}

fn hexcolor(rgb: [u8; 3]) -> String {
    format!("{:02x}{:02x}{:02x}", rgb[0], rgb[1], rgb[2])
}

/// Normalize a color to full brightness (scale so the brightest channel is
/// 255), preserving hue. Returns `None` for black. Used so brightness is an
/// absolute 0-100 of the shown hue rather than compounding.
fn full_hue(rgb: [u8; 3]) -> Option<[u8; 3]> {
    let max = *rgb.iter().max().unwrap();
    if max == 0 {
        return None;
    }
    Some(rgb.map(|c| ((c as u16 * 255 + max as u16 / 2) / max as u16) as u8))
}

fn scale(rgb: [u8; 3], pct: u8) -> [u8; 3] {
    rgb.map(|c| ((c as u16 * pct as u16 + 50) / 100) as u8)
}

/// A fixed, locally-administered MAC for our node's address claim (the `0x02`
/// low bit marks it locally-administered). Low-ish so we tend to win contention.
fn app_mac() -> [u8; 6] {
    [0x02, 0x00, 0x4f, 0x43, 0x31, 0x01]
}

/// Resolve a device query — `0xNN`/decimal address, or a name as shown by
/// `devices` (exact match preferred, else unique case-insensitive substring) —
/// against an enumerated device list. Prints a helpful message and returns
/// `None` on no-match or ambiguity.
fn resolve_one(query: &str, devices: &[DeviceInfo]) -> Option<DeviceInfo> {
    if let Some(addr) = parse_id(query) {
        return Some(
            devices
                .iter()
                .find(|d| d.address == addr)
                .cloned()
                .unwrap_or_else(|| DeviceInfo::for_address(addr)),
        );
    }
    let matches = matching(query, devices);
    match matches.len() {
        0 => {
            eprintln!("no device matches '{query}'. Run `onecontrol devices` to list them.");
            None
        }
        1 => Some(matches[0].clone()),
        _ => {
            eprintln!("'{query}' is ambiguous — matches:");
            for d in &matches {
                eprintln!("  0x{:02x}  {}", d.address, d.name());
            }
            eprintln!("use the address (0xNN) or a more specific name.");
            None
        }
    }
}

/// The devices a name query matches: exactly, else as a part of the name.
fn matching<'a>(query: &str, devices: &'a [DeviceInfo]) -> Vec<&'a DeviceInfo> {
    let q = query.to_ascii_lowercase();
    let by = |test: &dyn Fn(&str) -> bool| -> Vec<&DeviceInfo> {
        devices.iter().filter(|d| test(&d.name().to_ascii_lowercase())).collect()
    };
    let exact = by(&|name| name == q);
    if exact.is_empty() {
        by(&|name| name.contains(&q))
    } else {
        exact
    }
}

/// Like [`resolve_one`], for `awning`: only movers are candidates, so that a name
/// like "side" can't pick "Side Awning Light". With `force`, any device is. An
/// address that wasn't heard is taken for a mover, as an idle one may be silent.
fn resolve_mover(query: &str, heard: &Survey, force: bool) -> Option<DeviceInfo> {
    let devices = &heard.identified();
    let not_a_mover = |d: &DeviceInfo| {
        eprintln!("0x{:02x} '{}' is a {}, not a mover.", d.address, d.name(), type_name(d));
    };
    let movers: Vec<_> = devices.iter().filter(|d| d.kind() == Kind::Movement).cloned().collect();
    if parse_id(query).is_none() && matching(query, &movers).is_empty() {
        let others = matching(query, devices);
        if !others.is_empty() && !force {
            others.into_iter().for_each(not_a_mover);
            eprintln!("The mover may not have been heard: try again, or send anyway with --force.");
            return None;
        }
        return resolve_one(query, devices);
    }
    let candidates = if parse_id(query).is_some() { devices } else { &movers };
    let d = resolve_one(query, candidates)?;
    if d.device_type.is_none() && heard.devices.contains_key(&d.address) {
        eprintln!("warn:  0x{:02x} was heard, but did not identify itself.", d.address);
        if !force {
            eprintln!("It may not be a mover: try again, or send anyway with --force.");
            return None;
        }
    } else if d.device_type.is_none() {
        eprintln!("warn:  0x{:02x} was not heard, so its type is unknown. Assuming a mover.", d.address);
    } else if d.kind() != Kind::Movement {
        not_a_mover(&d);
        if !force {
            eprintln!("Send anyway with --force.");
            return None;
        }
    }
    Some(d)
}

/// The commands that move and stop a mover, or why there are none. `code` is the
/// user's own relay byte for `move`.
fn movement_commands(
    device_type: Option<u8>,
    direction: InOut,
    code: Option<u8>,
) -> Result<(command::Command, command::Command), &'static str> {
    use command::{hbridge_type1, hbridge_type2};
    match (device_type, direction) {
        (Some(32), _) => Err("the commands of a latching H-bridge (type 2) are not known"),
        (Some(33), _) if code.is_some() => Err("--code is for type 1 H-bridges only"),
        (Some(33), dir) => {
            let go = match dir {
                InOut::In => command::HBRIDGE2_REVERSE,
                InOut::Out => command::HBRIDGE2_FORWARD,
            };
            Ok((hbridge_type2(go), hbridge_type2(command::HBRIDGE2_STOP)))
        }
        (_, dir) => {
            let go = code.unwrap_or(match dir {
                InOut::In => protocol::MOVE_IN,
                InOut::Out => protocol::MOVE_OUT,
            });
            Ok((hbridge_type1(go), hbridge_type1(protocol::MOVE_STOP)))
        }
    }
}

fn type_name(d: &DeviceInfo) -> &'static str {
    device_type_name(d.device_type.unwrap_or(0))
}

/// Pick the command for a device from its enumerated `Kind`. Returns the command
/// and a human label, or why the action doesn't fit the device.
fn command_for_device(
    d: &DeviceInfo,
    action: &Action,
    rgb: [u8; 3],
) -> Result<(command::Command, String), String> {
    let lbl = |s: &str| format!("0x{:02x} {} -> {s}", d.address, d.name());
    let on_off = |on: bool| if on { "ON" } else { "OFF" };
    let unsupported = || format!("doesn't support {action:?}");
    Ok(match (d.kind(), action) {
        (Kind::RgbLight, _) => {
            let cmd = rgb_command(action, rgb);
            let what = match action {
                Action::On => format!("ON #{}", hexcolor(rgb)),
                Action::Off => "OFF".into(),
                Action::Rainbow => "rainbow".into(),
                Action::Color(c) => format!("#{}", hexcolor(*c)),
                Action::Brightness(p) => format!("{p}% #{}", hexcolor(dimmed(rgb, *p))),
            };
            (cmd, lbl(&what))
        }
        (Kind::DimmableLight, Action::On) => (command::dimmable(255), lbl("ON")),
        (Kind::DimmableLight, Action::Off) => (command::dimmable(0), lbl("OFF")),
        (Kind::DimmableLight, Action::Brightness(p)) => {
            (command::dimmable(command::level_from_percent(*p)), lbl(&format!("{p}%")))
        }
        (Kind::Switch, _) => {
            let on = action.on_or_off().ok_or_else(unsupported)?;
            let cmd = match d.device_type {
                Some(30) => command::relay_type2(on),
                Some(31) => {
                    return Err("the commands of a momentary relay (type 2) are not known; \
                                try `--kind relay2`"
                        .into())
                }
                _ => command::relay_type1(on),
            };
            (cmd, lbl(on_off(on)))
        }
        (Kind::Generator, Action::On | Action::Off) => {
            let on = matches!(action, Action::On);
            (command::generator(on), lbl(on_off(on)))
        }
        (Kind::Movement, _) => return Err("use `onecontrol awning` for a mover".into()),
        (Kind::Leveler | Kind::Hvac, _) => return Err("can't be commanded yet".into()),
        (Kind::TankSensor | Kind::BatteryMonitor, _) => {
            return Err("is a sensor, there is nothing to switch".into())
        }
        // Unknown/other type: best-effort on/off as a relay; reject color/level.
        (Kind::Other, Action::On | Action::Off) => {
            let on = matches!(action, Action::On);
            (command::relay_type1(on), lbl(&format!("{} (assumed switch)", on_off(on))))
        }
        _ => return Err(unsupported()),
    })
}

/// Build a command from an explicit `--kind` (bypassing auto-detection), so a
/// device's real type can be probed. `rgb` is the light's current color. `None`
/// if the action makes no sense for that kind.
fn command_for_kind(kind: ForceKind, action: &Action, rgb: [u8; 3]) -> Option<command::Command> {
    Some(match (kind, action) {
        (ForceKind::Relay, _) => command::relay_type1(action.on_or_off()?),
        (ForceKind::Relay2, _) => command::relay_type2(action.on_or_off()?),
        (ForceKind::Dimmable, Action::On) => command::dimmable(255),
        (ForceKind::Dimmable, Action::Off) => command::dimmable(0),
        (ForceKind::Dimmable, Action::Brightness(p)) => {
            command::dimmable(command::level_from_percent(*p))
        }
        (ForceKind::Dimmable, _) => return None,
        (ForceKind::Rgb, _) => rgb_command(action, rgb),
    })
}

/// The command for an RGB light that currently shows `rgb`.
fn rgb_command(action: &Action, rgb: [u8; 3]) -> command::Command {
    match action {
        Action::On => command::rgb_solid(rgb),
        Action::Off => command::rgb_off(),
        Action::Rainbow => command::rgb_rainbow(750),
        Action::Color(c) => command::rgb_solid(*c),
        Action::Brightness(p) => command::rgb_solid(dimmed(rgb, *p)),
    }
}

/// `rgb` at `pct` percent of its full brightness.
fn dimmed(rgb: [u8; 3], pct: u8) -> [u8; 3] {
    scale(full_hue(rgb).unwrap_or(WHITE), pct)
}

/// How long the generation check listens at least for a `GatewayInformation`
/// event. The newer gateway pushes it right on connect, so a short window
/// catches it.
const GEN_PROBE: Duration = Duration::from_millis(1500);

/// How long to listen for the bus: every node identifies itself at about 1 Hz.
const ENUMERATE: Duration = Duration::from_secs(3);

/// Auto-start thresholds that make sense for a 12 V battery.
const USUAL_VOLTAGE: RangeInclusive<f32> = 10.0..=13.5;

/// Warn (on stderr) that this gateway speaks the newer **MyRvLink** generation,
/// which this tool doesn't command — it implements the older **IdsCan** grammar.
/// `info` is the raw `GatewayInformation` payload (`[1]`=ProtoVerMajor,
/// `[4]`=DeviceTableId). Shared by the pre-command check and `probe`.
fn warn_newer_generation(info: &[u8]) {
    let proto = info.get(1).copied().unwrap_or(0);
    let table_id = info.get(4).copied().unwrap_or(0);
    eprintln!("warn:  this gateway speaks the NEWER (MyRvLink) generation — it opened with a");
    eprintln!("       GatewayInformation event (protocol major 0x{proto:02x}, DeviceTableId 0x{table_id:02x}).");
    eprintln!("       This tool commands the OLDER (IdsCan) generation, so `set`/`awning`/");
    eprintln!("       `generator`/`status` here won't be honored. MyRvLink support isn't built yet.");
}

/// Send one command in a RemoteControl session of its own and report whether the
/// device's own status confirms it. An acknowledged session alone doesn't: a
/// wrong command shape is accepted and ignored. A missing acknowledgement proves
/// nothing either, as it may have been lost; then the status has to change from
/// what it was `before`.
fn send_and_report(
    c: &mut Client,
    src: u8,
    target: u8,
    cmd: &command::Command,
    before: Option<&Sample>,
) -> io::Result<ExitCode> {
    let sess = session::REMOTE_CONTROL;
    let opened = c.open_session(src, target, sess)?;
    if opened {
        eprintln!("ok:    session open (0x{target:02x})");
    } else {
        eprintln!("warn:  no session ack from 0x{target:02x}. Sending anyway, in case only the ack was lost.");
    }
    let state = c.send_command_confirmed(src, target, cmd)?;
    c.close_session(src, target, sess).ok();
    let differed = before.and_then(|&s| command::confirmed_by(cmd, s)) == Some(false);
    match state {
        Some((true, s)) if opened || differed => {
            eprintln!("ok:    confirmed, 0x{target:02x} reports {}", describe(s));
            return Ok(ExitCode::SUCCESS);
        }
        Some((true, s)) => {
            eprintln!("error: 0x{target:02x} reports {}, but nothing shows that this command did it.", describe(s));
        }
        Some((false, s)) => {
            eprintln!("error: 0x{target:02x} still reports {} — the command had no effect.", describe(s));
        }
        None if opened => {
            eprintln!("note:  sent, but its effect can't be read back from this device. Check it by eye");
            eprintln!("       or with `onecontrol status`.");
            return Ok(ExitCode::SUCCESS);
        }
        None => {
            eprintln!("error: devices ignore a command without a session, but if only the ack was lost, it");
            eprintln!("       may have worked. Check 0x{target:02x} by eye.");
        }
    }
    if !opened {
        eprintln!("       See `onecontrol devices` for its address, or try another --src.");
    }
    Ok(ExitCode::FAILURE)
}

/// A reported state in words. A light's bytes are a color or a level, depending on
/// its type, so show them raw.
fn describe(s: Sample) -> String {
    match s {
        Sample::Byte(0) | Sample::Light { on: false, .. } => "OFF".into(),
        Sample::Byte(_) => "ON".into(),
        Sample::Light { v, .. } => format!("ON ({})", hex(&v)),
        Sample::Volts(v) => format!("{v:.1} V"),
    }
}

/// Report that the gateway sent nothing, and the likely cause.
fn report_silence() {
    eprintln!("error: the gateway sent nothing.\n{SINGLE_CLIENT_NOTE}");
}

/// Print the outcome of PID writes; returns whether all were confirmed.
fn report_pids(results: &[(&'static str, bool)]) -> bool {
    for (label, ok) in results {
        println!("  {label}: {}", if *ok { "ok" } else { "FAILED (no read-back)" });
    }
    results.iter().all(|(_, ok)| *ok)
}

/// Seconds between the Unix epoch (1970) and the IDS-CAN epoch base (2000).
const UNIX_2000: i64 = 946_684_800;

fn sh(cmd: &str) -> Option<String> {
    let out = std::process::Command::new("sh").arg("-c").arg(cmd).output().ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Parse a `date +%z` offset (`±HHMM`) into seconds east of UTC.
fn parse_tz_offset(z: &str) -> Option<i64> {
    let z = z.trim();
    let sign: i64 = match z.as_bytes().first()? {
        b'+' => 1,
        b'-' => -1,
        _ => return None,
    };
    let d = z.get(1..5)?;
    let h: i64 = d.get(0..2)?.parse().ok()?;
    let m: i64 = d.get(2..4)?.parse().ok()?;
    Some(sign * (h * 3600 + m * 60))
}

/// Compute the IDS-CAN epoch (seconds since 2000, encoded so the coach's local
/// wall clock matches ours with timezone byte 0) and a human string. `at` is an
/// optional `HH:MM` (today, local); default is now. Uses the system `date`.
fn compute_epoch_2000(at: Option<&str>) -> Option<(u32, String)> {
    let spec = match at {
        Some(s) => {
            let m = parse_hhmm(s)?; // validate, then rebuild (no shell injection)
            format!("{:02}:{:02}", m / 60, m % 60)
        }
        None => "now".to_string(),
    };
    let target_unix: i64 = sh(&format!("date -d '{spec}' +%s"))?.parse().ok()?;
    let offset = parse_tz_offset(&sh("date +%z")?)?;
    let epoch = (target_unix + offset - UNIX_2000).max(0) as u32;
    let human = sh(&format!("date -d '{spec}' +'%a %Y-%m-%d %H:%M %Z'"))?;
    Some((epoch, human))
}

/// Render an IDS-CAN epoch (secs since 2000, local-wall encoding) as a string.
fn fmt_epoch_2000(epoch: u32) -> String {
    let unix = epoch as i64 + UNIX_2000;
    sh(&format!("date -u -d '@{unix}' +'%a %Y-%m-%d %H:%M'"))
        .unwrap_or_else(|| format!("epoch2000={epoch}"))
}

/// Parse `HH:MM` (24-hour) into minutes-since-midnight (0..1439).
fn parse_hhmm(s: &str) -> Option<u16> {
    let (h, m) = s.trim().split_once(':')?;
    let h: u16 = h.trim().parse().ok()?;
    let m: u16 = m.trim().parse().ok()?;
    (h <= 23 && m <= 59).then_some(h * 60 + m)
}

/// Parse a day list (e.g. `sat,sun`) into the `QuietHoursDisabledDayFlag` mask
/// (Sun=1, Mon=2, Tue=4, Wed=8, Thu=0x10, Fri=0x20, Sat=0x40).
fn parse_days(s: &str) -> Option<u8> {
    let mut mask = 0u8;
    for part in s.split(',') {
        let p = part.trim().to_ascii_lowercase();
        if p.is_empty() {
            continue;
        }
        mask |= match p.as_str() {
            "sun" | "sunday" => 0x01,
            "mon" | "monday" => 0x02,
            "tue" | "tues" | "tuesday" => 0x04,
            "wed" | "wednesday" => 0x08,
            "thu" | "thur" | "thurs" | "thursday" => 0x10,
            "fri" | "friday" => 0x20,
            "sat" | "saturday" => 0x40,
            _ => return None,
        };
    }
    Some(mask)
}

/// clap parser for a byte: `0xNN` or decimal.
fn parse_byte(s: &str) -> Result<u8, String> {
    parse_id(s).ok_or_else(|| "expected 0xNN or 0-255".into())
}

/// clap parser for a CAN address; 0 is the broadcast address.
fn parse_address(s: &str) -> Result<u8, String> {
    parse_byte(s).and_then(|a| match a {
        0 => Err("0 is the broadcast address".into()),
        a => Ok(a),
    })
}

/// clap parser for a run time in seconds, capped at 60.
fn parse_secs(s: &str) -> Result<f64, String> {
    match s.parse::<f64>() {
        Ok(v) if v > 0.0 => Ok(v.min(60.0)),
        _ => Err("expected a number of seconds above 0".into()),
    }
}

fn parse_rgb(s: &str) -> Option<[u8; 3]> {
    let s = s.trim().trim_start_matches('#');
    if s.len() != 6 || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    Some([
        u8::from_str_radix(&s[0..2], 16).ok()?,
        u8::from_str_radix(&s[2..4], 16).ok()?,
        u8::from_str_radix(&s[4..6], 16).ok()?,
    ])
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn mac_str(mac: Option<[u8; 6]>) -> String {
    match mac {
        Some(m) => m.iter().map(|b| format!("{b:02x}")).collect::<Vec<_>>().join(":"),
        None => "—".to_string(),
    }
}

fn msgtype_name(t: u8) -> &'static str {
    match t {
        session::MSG_NETWORK => "NETWORK",
        session::MSG_CIRCUIT_ID => "CIRCUIT",
        session::MSG_DEVICE_ID => "DEV_ID",
        session::MSG_DEVICE_STATUS => "STATUS",
        session::MSG_TIME => "TIME",
        session::MSG_REQUEST => "REQUEST",
        session::MSG_RESPONSE => "RESPONSE",
        session::MSG_COMMAND => "COMMAND",
        session::MSG_EXT_STATUS => "EXT_STAT",
        _ => "?",
    }
}

fn parse_hex(s: &str) -> io::Result<Vec<u8>> {
    let s: String = s.chars().filter(|c| !c.is_whitespace()).collect();
    if !s.is_ascii() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "not a hex string"));
    }
    if !s.len().is_multiple_of(2) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "odd number of hex digits",
        ));
    }
    (0..s.len())
        .step_by(2)
        .map(|i| {
            u8::from_str_radix(&s[i..i + 2], 16)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_actions() {
        assert!(matches!(Action::parse("on"), Some(Action::On)));
        assert!(matches!(Action::parse("OFF"), Some(Action::Off)));
        assert!(matches!(Action::parse("rainbow"), Some(Action::Rainbow)));
        assert!(matches!(Action::parse("75"), Some(Action::Brightness(75))));
        assert!(matches!(Action::parse("0"), Some(Action::Brightness(0))));
        assert!(matches!(Action::parse("100"), Some(Action::Brightness(100))));
        assert!(matches!(Action::parse("c882d2"), Some(Action::Color([0xc8, 0x82, 0xd2]))));
        assert!(matches!(Action::parse("#c882d2"), Some(Action::Color([0xc8, 0x82, 0xd2]))));
        // 101 is out of brightness range and not a color -> rejected.
        assert!(Action::parse("101").is_none());
        assert!(Action::parse("nope").is_none());
        // Six digits are a color, whatever they look like.
        assert!(matches!(Action::parse("000080"), Some(Action::Color([0, 0, 0x80]))));
        assert!(matches!(Action::parse("000000"), Some(Action::Color([0, 0, 0]))));
        // Six bytes, but not on character boundaries.
        assert!(Action::parse("aébcd").is_none());
        assert!(Action::parse("+1+2+3").is_none());
    }

    fn device(address: u8, device_type: u8, function_name: u16) -> DeviceInfo {
        let mut d = DeviceInfo::for_address(address);
        d.device_type = Some(device_type);
        d.function_name = Some(function_name);
        d
    }

    #[test]
    fn each_device_type_gets_its_own_command() {
        let cmd = |t, a: Action| command_for_device(&device(1, t, 5), &a, WHITE).map(|c| c.0);
        for t in [3, 4, 8] {
            assert_eq!(cmd(t, Action::On), Ok(command::relay_type1(true)));
            assert_eq!(cmd(t, Action::Brightness(0)), Ok(command::relay_type1(false)));
        }
        assert_eq!(cmd(30, Action::On), Ok(command::relay_type2(true)));
        assert_eq!(cmd(30, Action::Off), Ok(command::relay_type2(false)));
        assert_eq!(cmd(20, Action::On), Ok(command::dimmable(255)));
        assert_eq!(cmd(13, Action::Off), Ok(command::rgb_off()));
        assert_eq!(cmd(24, Action::On), Ok(command::generator(true)));
        assert_eq!(cmd(24, Action::Off), Ok(command::generator(false)));
        for t in [31, 6, 33, 7, 16, 10, 49] {
            assert!(cmd(t, Action::On).is_err(), "type {t}");
            assert!(cmd(t, Action::Off).is_err(), "type {t}");
        }
        assert!(cmd(3, Action::Rainbow).is_err());
        assert!(cmd(24, Action::Brightness(50)).is_err());
        assert!(cmd(20, Action::Color(WHITE)).is_err());
        // Never heard, so nothing is known about it.
        let unknown = command_for_device(&DeviceInfo::for_address(1), &Action::On, WHITE);
        assert_eq!(unknown.unwrap().0, command::relay_type1(true));
    }

    #[test]
    fn each_h_bridge_generation_gets_its_own_commands() {
        let cmds = |t, dir, code| movement_commands(t, dir, code);
        for t in [None, Some(5), Some(6)] {
            assert_eq!(cmds(t, InOut::In, None), Ok(((0, vec![4]), (0, vec![0]))));
            assert_eq!(cmds(t, InOut::Out, None), Ok(((0, vec![1]), (0, vec![0]))));
            assert_eq!(cmds(t, InOut::Out, Some(9)), Ok(((0, vec![9]), (0, vec![0]))));
        }
        assert_eq!(cmds(Some(33), InOut::In, None), Ok(((2, vec![]), (0, vec![]))));
        assert_eq!(cmds(Some(33), InOut::Out, None), Ok(((1, vec![]), (0, vec![]))));
        assert!(cmds(Some(33), InOut::Out, Some(1)).is_err());
        assert!(cmds(Some(32), InOut::In, None).is_err());
    }

    #[test]
    fn forced_kinds_reject_actions_they_do_not_have() {
        let red = [0x80, 0, 0];
        for k in [ForceKind::Relay, ForceKind::Relay2, ForceKind::Dimmable] {
            assert_eq!(command_for_kind(k, &Action::Rainbow, red), None, "{k:?}");
            assert_eq!(command_for_kind(k, &Action::Color(red), red), None, "{k:?}");
        }
        let half = command_for_kind(ForceKind::Rgb, &Action::Brightness(50), red);
        assert_eq!(half, Some(command::rgb_solid([0x80, 0, 0])));
        let one = command_for_kind(ForceKind::Relay, &Action::Brightness(1), red);
        assert_eq!(one, Some(command::relay_type1(true)));
    }

    #[test]
    fn awning_picks_movers_only() {
        let mut bus = Survey::default();
        for d in [device(1, 6, 140), device(2, 3, 49), device(3, 6, 138), DeviceInfo::for_address(4)] {
            bus.devices.insert(d.address, d);
        }
        assert_eq!(bus.devices[&1].name(), "Side Awning");
        let find = |q, force| resolve_mover(q, &bus, force).map(|d| d.address);
        assert_eq!(find("side", false), Some(1));
        assert_eq!(find("patio awning", false), Some(3));
        assert_eq!(find("awning light", false), None);
        assert_eq!(find("awning light", true), Some(2));
        assert_eq!(find("0x02", false), None);
        assert_eq!(find("0x04", false), None); // heard, but of unknown type
        assert_eq!(find("0x04", true), Some(4));
        assert_eq!(find("0x09", false), Some(9)); // not heard: maybe idle
        assert_eq!(find("nope", false), None);
    }

    #[test]
    fn clap_definitions_are_consistent() {
        use clap::CommandFactory;
        Cli::command().debug_assert();
    }

    #[test]
    fn parses_times_and_days() {
        assert_eq!(parse_hhmm("22:30"), Some(1350));
        assert_eq!(parse_hhmm("24:00"), None);
        assert_eq!(parse_days("sat, sun"), Some(0x41));
        assert_eq!(parse_days("someday"), None);
    }

    #[test]
    fn brightness_is_absolute_and_hue_preserving() {
        // c882d2 at full hue is its brightest-channel-normalized form.
        let base = full_hue([0xc8, 0x82, 0xd2]).unwrap();
        assert_eq!(base, [0xf3, 0x9e, 0xff]); // blue channel (d2) maxed to ff
        // 100% of the hue == the hue; 0% == black; 50% halves each channel.
        assert_eq!(scale(base, 100), base);
        assert_eq!(scale(base, 0), [0, 0, 0]);
        assert_eq!(scale(base, 50), [0x7a, 0x4f, 0x80]);
        // Re-normalizing an already-scaled color recovers the same hue (within
        // rounding): proves brightness doesn't compound across successive calls.
        let recovered = full_hue(scale(base, 50)).unwrap();
        for i in 0..3 {
            assert!(
                (recovered[i] as i16 - base[i] as i16).abs() <= 1,
                "channel {i}: {recovered:?} vs {base:?}"
            );
        }
        // Black has no hue to preserve.
        assert_eq!(full_hue([0, 0, 0]), None);
    }
}
