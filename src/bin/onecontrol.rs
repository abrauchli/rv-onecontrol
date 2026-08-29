use std::collections::{BTreeMap, HashSet};
use std::io;
use std::process::ExitCode;
use std::time::Duration;

use clap::{Parser, Subcommand};

use rv_onecontrol::client::Client;
use rv_onecontrol::protocol::{self, device_by_name};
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
    #[arg(long, global = true)]
    src: Option<String>,

    /// Announce a CAN address claim before commanding, the way the app does.
    /// Off by default: on the test coach a broadcast claim reliably stops the
    /// RemoteControl session from opening, while quietly taking a free address
    /// works. See `resolve_src`.
    #[arg(long, global = true)]
    claim: bool,

    /// Proceed even if the gateway looks like the newer (MyRvLink) generation
    /// this tool can't command. By default such a gateway aborts the command
    /// with an explanation; `--force` sends the (likely-ignored) command anyway.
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
        #[arg(long)]
        kind: Option<String>,
    },
    /// Turn a device on (shortcut for `set <name> on`; RGB-aware).
    On { name: String },
    /// Turn a device off (shortcut for `set <name> off`; RGB-aware).
    Off { name: String },
    /// Move an awning in/out for N seconds; Ctrl-C stops immediately.
    ///
    /// Held command: runs only while the tool sends frames, so Ctrl-C (or the
    /// gateway's ~1 s dead-man watchdog) stops the motor. `in` (retract) is
    /// verified from a capture; `out` (extend) is inferred and needs `--yes`.
    ///   awning 0xf4 in 10        awning side in 8        awning 0xf4 out 5 --yes
    Awning {
        /// Device: awning|side|0xNN (the two patio awnings were 0xf4 and 0xe9).
        device: String,
        /// Direction: in (retract) or out (extend).
        direction: InOut,
        /// Seconds to run, e.g. 3.5 (clamped to 60).
        secs: f64,
        /// Override the movement code (0xNN); default in=0x04, out=0x02.
        #[arg(long)]
        code: Option<String>,
        /// Confirm an unverified `out` (extend) command.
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
    /// Print the frame(s) that would be sent, without connecting.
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
        /// Days quiet hours does NOT apply, e.g. `sat,sun` (default: every day).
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

/// The gateway serves a single client at a time; a connected app blocks us.
const SINGLE_CLIENT_NOTE: &str = "note:  the gateway serves one client at a time. If the OneControl app is\n       open on a phone/tablet (or another session is connected), close it and retry.";

fn main() -> ExitCode {
    match Cli::parse().run() {
        Ok(code) => code,
        Err(e) => {
            eprintln!("error: {e}");
            if matches!(
                e.kind(),
                io::ErrorKind::ConnectionRefused
                    | io::ErrorKind::TimedOut
                    | io::ErrorKind::ConnectionReset
            ) {
                eprintln!("{SINGLE_CLIENT_NOTE}");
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
            } => self.awning(device, *direction, *secs, code.as_deref(), *yes),
            Command::Set { device, action, kind } => match Action::parse(action) {
                Some(a) => self.apply(device, &a, kind.as_deref()),
                None => {
                    eprintln!("bad action '{action}' (expected on|off|rainbow|0-100|#RRGGBB)");
                    Ok(ExitCode::FAILURE)
                }
            },
            Command::Devices { secs } => {
                let addr = self.addr()?;
                eprintln!("enumerating on {addr} for {secs}s (passive; reading identity broadcasts)…");
                let mut c = Client::connect(&addr)?;
                if !self.check_generation(&mut c)? {
                    return Ok(ExitCode::FAILURE);
                }
                let mut devices = c.enumerate_devices(Duration::from_secs(*secs))?;
                if devices.is_empty() {
                    println!("No identified devices. Is this the coach's MyRV_* network, and is the");
                    println!("OneControl app fully closed? (the gateway serves one client at a time)");
                    return Ok(ExitCode::SUCCESS);
                }
                // Group movers/lights first by sorting on kind, then name.
                devices.sort_by_key(|a| a.name());
                println!("addr   {:<30} {:<24} mac", "name", "type");
                for d in &devices {
                    println!(
                        "0x{:02x}  {:<30} {:<24} {}",
                        d.address,
                        d.name(),
                        rv_onecontrol::descriptors::device_type_name(d.device_type.unwrap_or(0)),
                        mac_str(d.mac),
                    );
                }
                let movers: Vec<_> = devices
                    .iter()
                    .filter(|d| d.kind() == rv_onecontrol::descriptors::Kind::Movement)
                    .collect();
                if !movers.is_empty() {
                    eprintln!("\nmovement devices (awning/slide/jack) — target by address:");
                    for d in &movers {
                        eprintln!("  0x{:02x}  {}   e.g. `onecontrol awning 0x{:02x} in 3`", d.address, d.name(), d.address);
                    }
                }
                Ok(ExitCode::SUCCESS)
            }
            Command::Generator { action } => self.generator(action),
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
                let src = self.src.as_deref().and_then(parse_u8).unwrap_or(0x35);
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
                self.connect()?.send_payload(&payload)?;
                Ok(ExitCode::SUCCESS)
            }
            Command::Probe { secs } => {
                let addr = self.addr()?;
                eprintln!("probing {addr} for {secs}s (which protocol generation?)…");
                let mut c = Client::connect(&addr)?;
                let (gw, total, oldgen) = c.probe_generation(Duration::from_secs(*secs))?;
                if total == 0 {
                    println!("No data. The gateway serves ONE client — close the OneControl app, then retry.");
                    return Ok(ExitCode::SUCCESS);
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
                    None => {
                        println!("Generation: OLDER (IdsCan) — this tool's command grammar");
                        println!("  {oldgen}/{total} short status frames; no MyRvLink GatewayInformation seen.");
                        println!("\nCommands should apply. If they don't, the cause is a wrong device id");
                        println!("or the subscribe-burst precondition — not the protocol generation.");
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
                if *raw {
                    c.read_raw_for(dur, |b| println!("{}", hex(b)))?;
                } else if *commands {
                    // Only control traffic. Operate a device from the coach's
                    // switch while this runs; its COMMAND frames name its address
                    // (as the target) and the exact command bytes.
                    // Control traffic is *targeted*; status broadcasts go to the
                    // broadcast address (0). Filter on that — it doesn't depend
                    // on recognizing every message-type byte.
                    let mut targets: BTreeMap<u8, u32> = BTreeMap::new();
                    c.read_frames_for(dur, |f| {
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
                    })?;
                    eprintln!("\ndevices commanded (COMMAND targets — a moved awning/slide shows here):");
                    for (t, n) in &targets {
                        eprintln!("  0x{t:02x}  ({n} commands)");
                    }
                } else {
                    // Decode each frame and tally the source addresses seen —
                    // those are the live devices on this coach right now.
                    let mut sources: BTreeMap<u8, u32> = BTreeMap::new();
                    c.read_frames_for(dur, |f| {
                        *sources.entry(f.src).or_default() += 1;
                        println!(
                            "0x{:02x}->0x{:02x} {:<8} op=0x{:02x} {}",
                            f.src,
                            f.target,
                            msgtype_name(f.msg_type),
                            f.opcode,
                            hex(&f.data)
                        );
                    })?;
                    eprintln!("\nlive source addresses (candidate device ids):");
                    for (src, n) in &sources {
                        eprintln!("  0x{src:02x}  ({n} frames)");
                    }
                    eprintln!("to find a quiet device (awning/slide), operate it by hand while running");
                    eprintln!("`onecontrol monitor --commands` — it only shows control traffic.");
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
        Client::connect(self.addr()?)
    }

    /// Probe an open connection for the gateway's protocol generation and decide
    /// whether to go ahead. This tool commands the **older (IdsCan)** generation;
    /// a **newer (MyRvLink)** gateway announces itself with a `GatewayInformation`
    /// event on connect and silently ignores our command grammar. Returns `false`
    /// (caller should abort) when such a gateway is seen and `--force` is absent.
    ///
    /// A miss (short window, or a slot lingering from a previous session) just
    /// proceeds — same as before this check existed — so it never blocks a
    /// supported coach.
    fn check_generation(&self, c: &mut Client) -> io::Result<bool> {
        let (gw, _total, _oldgen) = c.probe_generation(GEN_PROBE)?;
        if let Some(info) = gw {
            warn_newer_generation(&info);
            if self.force {
                eprintln!("       --force: sending anyway (the command will very likely be ignored).");
            } else {
                eprintln!("       aborting. Re-run with --force to send the command regardless.");
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Resolve our source CAN address: the `--src` override, else claim one the
    /// way the app does (listen, pick a free address, broadcast a claim).
    /// Resolve our source CAN address, avoiding `known_used` — the addresses the
    /// caller saw while enumerating.
    ///
    /// **We do not broadcast an address claim by default.** Claiming is the
    /// app's own procedure and is implemented in `Client::claim_address`, but on
    /// the test coach broadcasting a claim reliably breaks the RemoteControl
    /// session that follows: the seed request goes unanswered, for every device
    /// and whichever address is claimed. Passing that *same* address via `--src`
    /// — which skips the claim — succeeds every time. Until that's understood,
    /// quietly taking a free address is what actually works; `--claim` opts back
    /// into the announced claim.
    fn resolve_src(&self, c: &mut Client, known_used: &HashSet<u8>) -> io::Result<u8> {
        if let Some(s) = self.src.as_deref().and_then(parse_u8) {
            eprintln!("src:   0x{s:02x} (--src override)");
            return Ok(s);
        }
        if self.claim {
            eprintln!("src:   claiming a CAN address (listening ~1s)…");
            let src = c.claim_address_avoiding(app_mac(), None, known_used)?;
            eprintln!("src:   0x{src:02x} (claimed)");
            return Ok(src);
        }
        let src = free_addr(known_used);
        eprintln!("src:   0x{src:02x} (free address, unclaimed)");
        Ok(src)
    }

    /// Apply an action to a device given by **name** (as shown by `devices`, e.g.
    /// "flood light") or `0xNN`. The device's real type is enumerated and the
    /// right command is chosen automatically (RGB → color, Dimmable → level,
    /// Switch → relay); `--kind` forces it. Opens a RemoteControl session, sends
    /// the COMMAND, then closes.
    fn apply(&self, device: &str, action: &Action, kind: Option<&str>) -> io::Result<ExitCode> {
        if let Some(k) = kind {
            if command_for_kind(k, action, [0, 0, 0]).is_none() {
                eprintln!("bad --kind '{k}' (expected relay|relay2|dimmable|rgb)");
                return Ok(ExitCode::FAILURE);
            }
        }
        let mut c = self.connect()?;
        if !self.check_generation(&mut c)? {
            return Ok(ExitCode::FAILURE);
        }

        // Fast path: explicit address + explicit --kind needs no enumeration.
        let (dev, colors, used) = if let (Some(addr), Some(_)) = (parse_u8(device), kind) {
            (
                rv_onecontrol::client::DeviceInfo::for_address(addr),
                std::collections::BTreeMap::new(),
                HashSet::new(),
            )
        } else {
            eprintln!("resolving '{device}' (enumerating ~3s)…");
            let devices = c.enumerate_devices(Duration::from_secs(3))?;
            let Some(dev) = resolve_one(device, &devices) else {
                return Ok(ExitCode::FAILURE);
            };
            eprintln!(
                "dev:   0x{:02x}  {}  ({})",
                dev.address,
                dev.name(),
                rv_onecontrol::descriptors::device_type_name(dev.device_type.unwrap_or(0))
            );
            // For RGB on/brightness, learn the current hue to preserve it.
            let colors = if action.needs_color()
                && kind.is_none()
                && dev.kind() == rv_onecontrol::descriptors::Kind::RgbLight
            {
                c.observe(Duration::from_millis(1200))?.1
            } else {
                std::collections::BTreeMap::new()
            };
            (dev, colors, used_addrs(&devices))
        };

        let rgb_cur = colors.get(&dev.address).copied().filter(nonzero).unwrap_or(WHITE);
        let (cmd, label) = if let Some(k) = kind {
            (
                command_for_kind(k, action, rgb_cur).unwrap(),
                format!("0x{:02x} -> {k} {action:?}", dev.address),
            )
        } else {
            match command_for_device(&dev, action, rgb_cur) {
                Some(cl) => cl,
                None => {
                    eprintln!(
                        "'{}' ({}) doesn't support {action:?} — for a mover use `awning`.",
                        dev.name(),
                        rv_onecontrol::descriptors::device_type_name(dev.device_type.unwrap_or(0))
                    );
                    return Ok(ExitCode::FAILURE);
                }
            }
        };

        let src = self.resolve_src(&mut c, &used)?;
        println!("{label}");
        let sess = rv_onecontrol::session::REMOTE_CONTROL;
        let opened = c.open_session(src, dev.address, sess)?;
        c.send_command(src, dev.address, &cmd)?;
        report_command(&mut c, dev.address, opened)?;
        c.close_session(src, dev.address, sess).ok();
        Ok(ExitCode::SUCCESS)
    }

    /// Move an awning in/out for `secs`, holding it with the gateway's
    /// dead-man's protocol and stopping on Ctrl-C or timeout.
    fn awning(
        &self,
        device: &str,
        direction: InOut,
        secs: f64,
        code_override: Option<&str>,
        yes: bool,
    ) -> io::Result<ExitCode> {
        // Movement code: explicit override, else the direction default.
        let (code, verified) = match code_override {
            Some(s) => match parse_u8(s) {
                Some(c) => (c, true), // user takes responsibility for an override
                None => {
                    eprintln!("bad --code '{s}' (expected 0xNN)");
                    return Ok(ExitCode::FAILURE);
                }
            },
            None => match direction {
                InOut::In => (protocol::MOVE_IN, true),
                InOut::Out => (protocol::MOVE_OUT, false),
            },
        };

        // `out` is inferred, not captured — gate it behind --yes.
        if matches!(direction, InOut::Out) && !verified && !yes {
            eprintln!("refusing: awning `out` (extend) is INFERRED (code 0x{code:02x}), not confirmed");
            eprintln!("       from any capture — extending could hit something. Re-run with --yes");
            eprintln!("       once you're clear, or pass --code 0xNN if you've captured the value.");
            return Ok(ExitCode::FAILURE);
        }

        let secs = secs.clamp(0.0, 60.0);
        let dir = match direction {
            InOut::In => "in",
            InOut::Out => "out",
        };

        let mut c = self.connect()?;
        if !self.check_generation(&mut c)? {
            return Ok(ExitCode::FAILURE);
        }

        // Resolve the mover by name (as shown by `devices`) or 0xNN.
        let (dev, used) = if let Some(addr) = parse_u8(device) {
            (addr, HashSet::new())
        } else {
            eprintln!("resolving '{device}' (enumerating ~3s)…");
            let devices = c.enumerate_devices(Duration::from_secs(3))?;
            let Some(d) = resolve_one(device, &devices) else {
                return Ok(ExitCode::FAILURE);
            };
            if d.device_type.is_some() && d.kind() != rv_onecontrol::descriptors::Kind::Movement {
                eprintln!(
                    "warn:  0x{:02x} '{}' is a {}, not a movement device — proceeding anyway.",
                    d.address,
                    d.name(),
                    rv_onecontrol::descriptors::device_type_name(d.device_type.unwrap_or(0))
                );
            } else {
                eprintln!("dev:   0x{:02x}  {}", d.address, d.name());
            }
            (d.address, used_addrs(&devices))
        };

        let src = self.resolve_src(&mut c, &used)?;

        // Ctrl-C flips the flag; run_movement_session sees it and stops cleanly.
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let s2 = stop.clone();
        ctrlc::set_handler(move || s2.store(true, std::sync::atomic::Ordering::SeqCst)).ok();

        eprintln!(
            "awning 0x{dev:02x} {dir} (code 0x{code:02x}) for {secs:.1}s — Ctrl-C to stop"
        );
        let (completed, opened) = c.run_movement_session(
            dev,
            code,
            Duration::from_secs_f64(secs),
            src,
            &stop,
        )?;
        if opened {
            eprintln!("ok:    session open (0x{dev:02x})");
        } else {
            eprintln!("warn:  no session opened at 0x{dev:02x} — movement REQUIRES a session,");
            eprintln!("       so nothing moved. That address likely isn't this awning. Run");
            eprintln!("       `onecontrol monitor` to see the live device addresses.");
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
    fn generator(&self, action: &GeneratorAction) -> io::Result<ExitCode> {
        use rv_onecontrol::descriptors::Kind;
        use rv_onecontrol::session;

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
        let auto = if let GeneratorAction::AutoStart { min_voltage, duration, off_time } = action {
            let lv = match min_voltage.as_deref() {
                None => None,
                Some(s) if s.eq_ignore_ascii_case("off") => Some(rv_onecontrol::client::LowVoltage::Disable),
                Some(s) => match s.parse::<f32>() {
                    Ok(v) if v > 0.0 && v < 30.0 => Some(rv_onecontrol::client::LowVoltage::Volts(v)),
                    _ => {
                        eprintln!("bad --min-voltage '{s}' (expected e.g. 12.0, or off)");
                        return Ok(ExitCode::FAILURE);
                    }
                },
            };
            if lv.is_none() && duration.is_none() && off_time.is_none() {
                eprintln!("nothing to set — pass --min-voltage, --duration, and/or --off-time");
                return Ok(ExitCode::FAILURE);
            }
            Some((lv, *duration, *off_time))
        } else {
            None
        };

        let mut c = self.connect()?;
        if !self.check_generation(&mut c)? {
            return Ok(ExitCode::FAILURE);
        }
        eprintln!("finding the generator (enumerating ~3s)…");
        let devices = c.enumerate_devices(Duration::from_secs(3))?;
        let gens: Vec<_> = devices.iter().filter(|d| d.kind() == Kind::Generator).cloned().collect();
        let dev = match gens.len() {
            0 => {
                eprintln!("no Generator Genie (device type 24) found on the bus.");
                return Ok(ExitCode::FAILURE);
            }
            1 => gens[0].clone(),
            _ => {
                eprintln!("multiple generators — target by address (`set 0xNN …`):");
                for d in &gens {
                    eprintln!("  0x{:02x}  {}", d.address, d.name());
                }
                return Ok(ExitCode::FAILURE);
            }
        };
        eprintln!("dev:   0x{:02x}  {}", dev.address, dev.name());
        let src = self.resolve_src(&mut c, &used_addrs(&devices))?;

        match action {
            GeneratorAction::On | GeneratorAction::Off => {
                let on = matches!(action, GeneratorAction::On);
                println!(
                    "0x{:02x} {} -> generator {}",
                    dev.address,
                    dev.name(),
                    if on { "ON (start)" } else { "OFF (stop)" }
                );
                let sess = session::REMOTE_CONTROL;
                let opened = c.open_session(src, dev.address, sess)?;
                c.send_command(src, dev.address, &command::generator(on))?;
                report_command(&mut c, dev.address, opened)?;
                c.close_session(src, dev.address, sess).ok();
            }
            GeneratorAction::QuietHours { .. } => {
                let (enabled, start_min, end_min, days_mask) = qh.unwrap();
                eprintln!(
                    "quiet hours: {}{}{}{}",
                    if enabled { "ENABLE" } else { "DISABLE" },
                    start_min.map(|m| format!(", start {:02}:{:02}", m / 60, m % 60)).unwrap_or_default(),
                    end_min.map(|m| format!(", end {:02}:{:02}", m / 60, m % 60)).unwrap_or_default(),
                    days_mask.map(|d| format!(", off-days 0x{d:02x}")).unwrap_or_default(),
                );
                let (opened, results) =
                    c.set_quiet_hours(src, dev.address, enabled, start_min, end_min, days_mask)?;
                if !opened {
                    eprintln!("warn:  could not open a Diagnostic session on 0x{:02x} — nothing written.", dev.address);
                    eprintln!("       (the generator may not grant Diagnostic sessions to us.)");
                    return Ok(ExitCode::FAILURE);
                }
                for (label, ok) in &results {
                    println!("  {label}: {}", if *ok { "ok" } else { "FAILED (no read-back)" });
                }
            }
            GeneratorAction::AutoStart { .. } => {
                let (lv, duration, off_time) = auto.unwrap();
                eprintln!(
                    "auto-start:{}{}{}",
                    match lv {
                        Some(rv_onecontrol::client::LowVoltage::Disable) => " low-voltage OFF".to_string(),
                        Some(rv_onecontrol::client::LowVoltage::Volts(v)) => format!(" low-voltage {v}V"),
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
                for (label, ok) in &results {
                    println!("  {label}: {}", if *ok { "ok" } else { "FAILED (no read-back)" });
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
        if !self.check_generation(&mut c)? {
            return Ok(ExitCode::FAILURE);
        }
        eprintln!("reading the coach clock (~3s)…");
        match c.read_network_time(Duration::from_secs(3))? {
            Some((e, tz)) => eprintln!("coach clock now: {} (tz byte 0x{tz:02x})", fmt_epoch_2000(e)),
            None => eprintln!("coach clock: no TIME broadcast seen (no clock authority active)."),
        }
        // We broadcast as clock authority, so a source address that collides
        // with a live device would be just as harmful here.
        let devices = c.enumerate_devices(Duration::from_secs(3))?;
        let src = self.resolve_src(&mut c, &used_addrs(&devices))?;
        c.broadcast_time(src, epoch, 0)?;
        println!("set coach clock -> {human}");
        Ok(ExitCode::SUCCESS)
    }

    fn snapshot(&self, secs: u64, names: &[String], list: bool, all: bool) -> io::Result<ExitCode> {
        let addr = self.addr()?;
        let mut c = Client::connect(&addr)?;
        if !self.check_generation(&mut c)? {
            return Ok(ExitCode::FAILURE);
        }

        // One pass, both jobs. Identity broadcasts (which name and categorise
        // every device) and telemetry arrive interleaved on the same stream,
        // and the gateway dumps a burst of state right after connect — so
        // enumerating in a separate earlier pass would swallow that burst and
        // leave the snapshot half empty.
        eprintln!("listening on {addr} for {secs}s…");
        let mut latest: BTreeMap<u8, Sample> = BTreeMap::new();
        let mut ident: BTreeMap<u8, rv_onecontrol::client::DeviceInfo> = BTreeMap::new();
        c.read_payloads_for(Duration::from_secs(secs), |p| {
            if let Some((id, s)) = status::parse(p) {
                latest.insert(id, s);
            }
            if let Some(f) = rv_onecontrol::session::parse_frame(p) {
                rv_onecontrol::client::absorb_identity(&mut ident, &f);
            }
        })?;
        let devices = rv_onecontrol::client::identified(ident);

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
        for (id, label) in config::load_names() {
            reg.name(id, &label);
        }
        for spec in names {
            if let Some((id, label)) = config::parse_line(spec) {
                reg.name(id, &label);
            } else {
                eprintln!("ignoring bad --name '{spec}' (expected 0xNN=Label)");
            }
        }

        if latest.is_empty() {
            println!("No device values seen. Is this the coach's MyRV_* network? (try `onecontrol monitor`)");
            return Ok(ExitCode::SUCCESS);
        }

        // Spare, unconfigured channels report like any other device but mean
        // nothing to a coach owner — a tank input with no sender reads 0 %, an
        // unwired relay reads OFF. The app hides them; so do we unless asked.
        let spare: std::collections::BTreeSet<u8> = devices
            .iter()
            .filter(|d| !d.is_configured())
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
        Ok(ExitCode::SUCCESS)
    }
}

/// Diagnose the network and scan for the gateway. Prints progress to stderr;
/// returns `host:port` if found. With `fix`, adds the link route (sudo) when
/// the gateway looks off-subnet, then re-probes.
fn discover_gateway(fix: bool) -> Option<String> {
    let ssid = discover::current_ssid();
    match &ssid {
        Some(s) if s.starts_with("MyRV") => eprintln!("WiFi:  \"{s}\" (MyRV network)"),
        Some(s) => {
            eprintln!("WiFi:  \"{s}\" — not a MyRV_ network.");
            let nets = discover::list_myrv_ssids();
            if !nets.is_empty() {
                eprintln!("       MyRV networks in range: {}", nets.join(", "));
                eprintln!("       connect: onecontrol wifi connect \"{}\"", nets[0]);
            }
        }
        None => eprintln!("WiFi:  (couldn't read SSID via nmcli)"),
    }

    let (ip, prefix, iface) = discover::local_ipv4()?;
    let o = ip.octets();
    let net = format!("{}.{}.{}", o[0], o[1], o[2]);
    eprintln!("Local: {ip}/{prefix} on {iface}");
    eprintln!(
        "Scan:  {net}.0/24 + {} on port {PORT}…",
        discover::CAPTURE_GATEWAY
    );

    let mut candidates = discover::subnet_hosts(ip);
    candidates.push(discover::CAPTURE_GATEWAY);
    let found = discover::scan(&candidates, Duration::from_millis(400));

    if let Some(&gw) = found.first() {
        eprintln!("Found: {gw}:{PORT}");
        if found.len() > 1 {
            let rest: Vec<_> = found[1..].iter().map(|a| a.to_string()).collect();
            eprintln!("       (also responding: {})", rest.join(", "));
        }
        return Some(format!("{gw}:{PORT}"));
    }

    eprintln!("Found: nothing listening on {PORT} in {net}.0/24.");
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
            let nets = discover::list_myrv_ssids();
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
            _ => {
                if let Ok(pct) = s.parse::<u8>() {
                    (pct <= 100).then_some(Action::Brightness(pct))
                } else {
                    parse_rgb(s).map(Action::Color)
                }
            }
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
fn resolve_one(
    query: &str,
    devices: &[rv_onecontrol::client::DeviceInfo],
) -> Option<rv_onecontrol::client::DeviceInfo> {
    if let Some(addr) = parse_u8(query) {
        return Some(
            devices
                .iter()
                .find(|d| d.address == addr)
                .cloned()
                .unwrap_or_else(|| rv_onecontrol::client::DeviceInfo::for_address(addr)),
        );
    }
    let q = query.to_ascii_lowercase();
    let exact: Vec<_> = devices.iter().filter(|d| d.name().to_ascii_lowercase() == q).collect();
    let matches: Vec<_> = if !exact.is_empty() {
        exact
    } else {
        devices.iter().filter(|d| d.name().to_ascii_lowercase().contains(&q)).collect()
    };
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

/// Auto-pick the command for a device from its enumerated `Kind`. Returns the
/// command and a human label, or `None` if the action doesn't fit the device.
/// Pick a source address nothing on the bus is using, without announcing it.
///
/// Starts high: enumeration shows real devices spread across the whole range,
/// but the upper end is the least populated on the coaches seen so far.
fn free_addr(known_used: &HashSet<u8>) -> u8 {
    (0xb0..=0xef)
        .chain(0x20..=0xaf)
        .find(|a| session::is_valid_device_address(*a) && !known_used.contains(a))
        .unwrap_or(0xb0)
}

/// Addresses currently owned by devices on the bus, so an address claim can
/// avoid them. Enumeration sees far more of the bus than the claim's own short
/// listen does.
fn used_addrs(devices: &[rv_onecontrol::client::DeviceInfo]) -> HashSet<u8> {
    devices.iter().map(|d| d.address).collect()
}

fn command_for_device(
    d: &rv_onecontrol::client::DeviceInfo,
    action: &Action,
    rgb: [u8; 3],
) -> Option<(command::Command, String)> {
    use rv_onecontrol::descriptors::Kind;
    let lbl = |s: String| format!("0x{:02x} {} -> {s}", d.address, d.name());
    Some(match (d.kind(), action) {
        (Kind::RgbLight, Action::On) => {
            let c = if nonzero(&rgb) { rgb } else { WHITE };
            (command::rgb_solid(c), lbl(format!("ON #{}", hexcolor(c))))
        }
        (Kind::RgbLight, Action::Off) => (command::rgb_off(), lbl("OFF".into())),
        (Kind::RgbLight, Action::Rainbow) => (command::rgb_rainbow(750), lbl("rainbow".into())),
        (Kind::RgbLight, Action::Color(c)) => (command::rgb_solid(*c), lbl(format!("#{}", hexcolor(*c)))),
        (Kind::RgbLight, Action::Brightness(p)) => {
            let s = scale(full_hue(rgb).unwrap_or(WHITE), *p);
            (command::rgb_solid(s), lbl(format!("{p}% #{}", hexcolor(s))))
        }
        (Kind::DimmableLight, Action::On) => (command::dimmable(255), lbl("ON".into())),
        (Kind::DimmableLight, Action::Off) => (command::dimmable(0), lbl("OFF".into())),
        (Kind::DimmableLight, Action::Brightness(p)) => {
            let level = ((*p as u16 * 255 + 50) / 100) as u8;
            (command::dimmable(level), lbl(format!("{p}%")))
        }
        (Kind::DimmableLight, _) => return None,
        (Kind::Switch, Action::On) => (command::relay_type1(true), lbl("ON".into())),
        (Kind::Switch, Action::Off) => (command::relay_type1(false), lbl("OFF".into())),
        (Kind::Switch, Action::Brightness(p)) => {
            (command::relay_type1(*p > 0), lbl(if *p > 0 { "ON" } else { "OFF" }.into()))
        }
        (Kind::Switch, _) => return None,
        (Kind::Movement, _) => return None, // use the `awning` command
        // Unknown/other type: best-effort on/off as a relay; reject color/level.
        (_, Action::On) => (command::relay_type1(true), lbl("ON (assumed switch)".into())),
        (_, Action::Off) => (command::relay_type1(false), lbl("OFF (assumed switch)".into())),
        (_, _) => return None,
    })
}

/// Build a command from an explicit `--kind` (bypassing auto-detection), so a
/// device's real type can be probed. `rgb` is the color to use for `on`/color.
fn command_for_kind(kind: &str, action: &Action, rgb: [u8; 3]) -> Option<command::Command> {
    let on = matches!(action, Action::On) || matches!(action, Action::Brightness(p) if *p > 0);
    match kind.to_ascii_lowercase().as_str() {
        "relay" | "switch" => Some(command::relay_type1(on)),
        "relay2" => Some(command::relay_type2(on)),
        "dimmable" | "dim" => Some(match action {
            Action::Off => command::dimmable(0),
            Action::Brightness(p) => command::dimmable(((*p as u16 * 255 + 50) / 100) as u8),
            _ => command::dimmable(255),
        }),
        "rgb" => Some(match action {
            Action::Off => command::rgb_off(),
            Action::Rainbow => command::rgb_rainbow(750),
            Action::Color(c) => command::rgb_solid(*c),
            _ => command::rgb_solid(rgb),
        }),
        _ => None,
    }
}

/// Report whether a command's session opened and the device responded. Reads
/// briefly for any frame from the target — a status echo is evidence the
/// command was received.
/// How long the pre-command generation check listens for a `GatewayInformation`
/// event. The newer gateway pushes it right on connect, so a short window
/// catches it; keep it small since it precedes every command.
const GEN_PROBE: Duration = Duration::from_millis(1500);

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

fn report_command(c: &mut Client, target: u8, session_opened: bool) -> io::Result<()> {
    if session_opened {
        eprintln!("ok:    session open (0x{target:02x})");
    } else {
        eprintln!("note:  no session ack from 0x{target:02x} — sent the command anyway");
        eprintln!("       (a latching relay may accept it sessionless; RGB/movement won't).");
    }
    let mut responded = false;
    c.read_frames_for(Duration::from_millis(800), |f| {
        if f.src == target {
            responded = true;
        }
    })?;
    if responded {
        eprintln!("ok:    device 0x{target:02x} responded (status update seen)");
    } else {
        eprintln!("warn:  no response from 0x{target:02x} — it may not have taken effect.");
        eprintln!("       Check the device id, or that the OneControl app is fully closed");
        eprintln!("       (the gateway serves one client at a time).");
    }
    Ok(())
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

fn parse_u8(s: &str) -> Option<u8> {
    let s = s.trim();
    if let Some(hex) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        u8::from_str_radix(hex, 16).ok()
    } else {
        s.parse::<u8>().ok()
    }
}

fn parse_rgb(s: &str) -> Option<[u8; 3]> {
    let s = s.trim().trim_start_matches('#');
    if s.len() != 6 {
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
        session::MSG_REQUEST => "REQUEST",
        session::MSG_RESPONSE => "RESPONSE",
        session::MSG_COMMAND => "COMMAND",
        131 => "EXT_STAT",
        _ => "?",
    }
}

fn parse_hex(s: &str) -> io::Result<Vec<u8>> {
    let s: String = s.chars().filter(|c| !c.is_whitespace()).collect();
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
