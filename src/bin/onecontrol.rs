use std::collections::BTreeMap;
use std::io;
use std::process::ExitCode;
use std::time::Duration;

use clap::{Parser, Subcommand};

use rv_onecontrol::client::Client;
use rv_onecontrol::protocol::{self, device_by_name};
use rv_onecontrol::status::{self, Registry, Sample};
use rv_onecontrol::{command, config, discover, discover::PORT, session};

/// Control and read a Lippert OneControl / MyRvLink gateway over its local
/// WiFi (TCP 6969). Join the coach's `MyRV_*` network first.
#[derive(Parser)]
#[command(name = "onecontrol", version, about)]
struct Cli {
    /// Gateway address (host[:port]). Omit to auto-discover on the network.
    #[arg(long, global = true)]
    addr: Option<String>,

    /// Source CAN address (0xNN) to use instead of claiming one. Skips the
    /// address-claim step; handy if claiming is flaky or you know a free address.
    #[arg(long, global = true)]
    src: Option<String>,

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
    },
    /// List every device id seen, with its latest value (discovery aid).
    List {
        #[arg(long, default_value_t = 4)]
        secs: u64,
        #[arg(long = "name", value_name = "0xNN=Label")]
        names: Vec<String>,
    },
    /// Set a device: on|off|rainbow|<0-100 brightness>|#RRGGBB color.
    ///
    /// Works for plain switches (on|off) and RGB lights (all of them):
    ///   set lights on            set 0xa6 rainbow
    ///   set 0xa6 off             set 0xa6 75          set 0xa6 '#c882d2'
    Set {
        /// Device: lights|light1|light2|pump|heater|0xNN.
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
    /// COBS-frame and send a raw MyRvLink payload given as hex.
    Raw { hex: String },
    /// Detect which MyRvLink protocol generation the gateway speaks.
    ///
    /// The current app uses "v2" (gateway pushes a 13-byte GatewayInformation
    /// event carrying the DeviceTableId); older firmware uses the "old-gen"
    /// protocol this tool's commands are built on. If your commands are silently
    /// ignored, run this first — it tells you which grammar the coach expects.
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
    },
}

#[derive(Subcommand)]
enum WifiAction {
    /// Connect to a WiFi network by SSID.
    Connect { ssid: String },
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
            Command::Name { id, label } => {
                let Some((id, _)) = config::parse_line(&format!("{id}={label}")) else {
                    eprintln!("bad id '{id}' (expected 0xNN or decimal)");
                    return Ok(ExitCode::FAILURE);
                };
                let path = config::save_name(id, label)?;
                println!("saved 0x{id:02x} = \"{label}\"  ({})", path.display());
                Ok(ExitCode::SUCCESS)
            }
            Command::Status { secs, names } => self.snapshot(*secs, names, false),
            Command::List { secs, names } => self.snapshot(*secs, names, true),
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
                        println!("Generation: v2 (current app protocol)");
                        println!("  GatewayInformation: {}", hex(&p));
                        println!("  DeviceTableId: 0x{table_id:02x}  ProtoVerMajor: 0x{:02x}  DeviceCount: {}", p[1], p[3]);
                        println!("\nThis coach speaks v2 — this tool's `set`/`awning` commands use the");
                        println!("OLDER grammar and will be ignored. v2 command support is needed");
                        println!("(addressing is DeviceTableId 0x{table_id:02x} + device id; state 0x00/0x01).");
                    }
                    None => {
                        println!("Generation: old-gen (this tool's command grammar)");
                        println!("  {oldgen}/{total} short status frames; no v2 GatewayInformation seen.");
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
            } => {
                let mut c = self.connect()?;
                if *subscribe {
                    c.subscribe()?;
                }
                let dur = Duration::from_secs(*secs);
                if *raw {
                    c.read_raw_for(dur, |b| println!("{}", hex(b)))?;
                } else {
                    // Decode each frame and tally the source addresses seen —
                    // those are the live devices on this coach right now.
                    let mut sources: BTreeMap<u8, u32> = BTreeMap::new();
                    c.read_frames_for(dur, |f| {
                        *sources.entry(f.src).or_default() += 1;
                        println!(
                            "{:>3}->{:<3} {:<8} op=0x{:02x} {}",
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
                    eprintln!("target one with e.g. `onecontrol set 0x{:02x} on --kind dimmable`",
                        sources.keys().next().copied().unwrap_or(0));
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

    /// Resolve our source CAN address: the `--src` override, else claim one the
    /// way the app does (listen, pick a free address, broadcast a claim).
    fn resolve_src(&self, c: &mut Client) -> io::Result<u8> {
        if let Some(s) = self.src.as_deref().and_then(parse_u8) {
            eprintln!("src:   0x{s:02x} (--src override)");
            return Ok(s);
        }
        eprintln!("src:   claiming a CAN address (listening ~1s)…");
        let src = c.claim_address(app_mac(), None)?;
        eprintln!("src:   0x{src:02x} (claimed)");
        Ok(src)
    }

    /// Apply an action to a device (name or `0xNN`). Colorable lights get
    /// on/off/brightness/color/rainbow; plain switches get on/off. Each command
    /// opens a RemoteControl session to the device first (the step that was
    /// missing), then sends the IDS-CAN COMMAND frame.
    fn apply(&self, device: &str, action: &Action, kind: Option<&str>) -> io::Result<ExitCode> {
        let Some(devices) = device_by_name(device) else {
            eprintln!("unknown device '{device}' (try: lights, pump, heater, or 0xNN)");
            return Ok(ExitCode::FAILURE);
        };
        if let Some(k) = kind {
            if command_for_kind(k, action, [0, 0, 0]).is_none() {
                eprintln!("bad --kind '{k}' (expected relay|relay2|dimmable|rgb)");
                return Ok(ExitCode::FAILURE);
            }
        }
        let mut c = self.connect()?;

        // For RGB on/brightness we re-assert the current hue, so learn colors
        // first when the action needs them.
        let colors = if action.needs_color() && kind.is_none() {
            c.observe(Duration::from_millis(1500))?.1
        } else {
            std::collections::BTreeMap::new()
        };

        let src = self.resolve_src(&mut c)?;
        let reg = Registry::default();
        for d in devices {
            // An explicit --kind overrides auto-detection (for RE / probing).
            let forced = kind.and_then(|k| {
                let rgb = colors.get(&d.id).copied().filter(nonzero).unwrap_or(WHITE);
                command_for_kind(k, action, rgb).map(|cmd| (cmd, format!("0x{:02x} -> {k} {action:?}", d.id)))
            });
            let is_rgb = colors.contains_key(&d.id) || reg.is_light(d.id);
            let (cmd, label) = if let Some(fc) = forced { fc } else { match action {
                Action::On if is_rgb => {
                    let rgb = colors.get(&d.id).copied().filter(nonzero).unwrap_or(WHITE);
                    (command::rgb_solid(rgb), format!("0x{:02x} -> ON #{}", d.id, hexcolor(rgb)))
                }
                Action::Off if is_rgb => (command::rgb_off(), format!("0x{:02x} -> OFF", d.id)),
                Action::On => (command::relay_type1(true), format!("{} -> ON", d.name)),
                Action::Off => (command::relay_type1(false), format!("{} -> OFF", d.name)),
                Action::Rainbow => (command::rgb_rainbow(750), format!("0x{:02x} -> rainbow", d.id)),
                Action::Color(rgb) => {
                    (command::rgb_solid(*rgb), format!("0x{:02x} -> #{}", d.id, hexcolor(*rgb)))
                }
                Action::Brightness(pct) => {
                    let base = colors.get(&d.id).copied().and_then(full_hue).unwrap_or(WHITE);
                    let rgb = scale(base, *pct);
                    (command::rgb_solid(rgb), format!("0x{:02x} -> {pct}% #{}", d.id, hexcolor(rgb)))
                }
            }};
            println!("{label}");
            let sess = rv_onecontrol::session::REMOTE_CONTROL;
            let opened = c.open_session(src, d.id, sess)?;
            c.send_command(src, d.id, &cmd)?;
            report_command(&mut c, d.id, opened)?;
            c.close_session(src, d.id, sess).ok();
        }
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
        // Resolve the device: 0xNN, or the reference coach's two patio awnings.
        let Some(dev) = (match device.to_ascii_lowercase().as_str() {
            "awning" | "patio" => Some(0xf4),
            "side" | "awning2" | "side-awning" => Some(0xe9),
            other => parse_u8(other),
        }) else {
            eprintln!("bad awning device '{device}' (try: awning, side, or 0xNN)");
            return Ok(ExitCode::FAILURE);
        };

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
        let src = self.resolve_src(&mut c)?;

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

    fn snapshot(&self, secs: u64, names: &[String], list: bool) -> io::Result<ExitCode> {
        let mut reg = Registry::default();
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

        let addr = self.addr()?;
        eprintln!("listening on {addr} for {secs}s…");
        let mut latest: BTreeMap<u8, Sample> = BTreeMap::new();
        let mut c = Client::connect(&addr)?;
        c.read_payloads_for(Duration::from_secs(secs), |p| {
            if let Some((id, s)) = status::parse(p) {
                latest.insert(id, s);
            }
        })?;

        if latest.is_empty() {
            println!("No device values seen. Is this the coach's MyRV_* network? (try `onecontrol monitor`)");
            return Ok(ExitCode::SUCCESS);
        }

        let readings: Vec<_> = latest
            .into_iter()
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
