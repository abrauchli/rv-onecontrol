use std::collections::BTreeMap;
use std::io;
use std::process::ExitCode;
use std::time::Duration;

use clap::{Parser, Subcommand};

use rv_onecontrol::client::Client;
use rv_onecontrol::protocol::{self, device_by_name};
use rv_onecontrol::status::{self, Registry, Sample};
use rv_onecontrol::{config, discover, discover::PORT};

/// Control and read a Lippert OneControl / MyRvLink gateway over its local
/// WiFi (TCP 6969). Join the coach's `MyRV_*` network first.
#[derive(Parser)]
#[command(name = "onecontrol", version, about)]
struct Cli {
    /// Gateway address (host[:port]). Omit to auto-discover on the network.
    #[arg(long, global = true)]
    addr: Option<String>,

    /// Command bus id (0xNN). Overrides auto-detection; use if the tool can't
    /// see the gateway's status stream. Find it via `onecontrol monitor`.
    #[arg(long, global = true)]
    bus: Option<String>,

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

/// Connected but silent: the gateway took our TCP connection but streamed no
/// telemetry — almost always because the app holds the single-client session.
const GATEWAY_SILENT_NOTE: &str = "       The gateway serves ONE client at a time and it went silent, which\n       almost always means the OneControl app is open on your phone/tablet.\n       Close it completely, then retry. (Commands sent now are ignored, and\n       the bus can't be auto-detected without the status stream.)";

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
            Command::On { name } => self.apply(name, &Action::On),
            Command::Off { name } => self.apply(name, &Action::Off),
            Command::Awning {
                device,
                direction,
                secs,
                code,
                yes,
            } => self.awning(device, *direction, *secs, code.as_deref(), *yes),
            Command::Set { device, action } => match Action::parse(action) {
                Some(a) => self.apply(device, &a),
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
                self.connect()?.send_payload(&payload)?;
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
                    c.read_payloads_for(dur, |p| println!("{}", hex(p)))?;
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

    /// Connect and get a session that's actually streaming to us, then resolve
    /// the command bus id and current colors.
    ///
    /// The gateway serves one client at a time and its slot can linger from a
    /// previous connection, so a fresh connect sometimes gets silence for a few
    /// seconds. We retry until it's streaming (or `--bus` makes detection moot).
    /// The bus itself isn't in the passive stream on this gateway, so it comes
    /// from `--bus`, else the reference default; the post-command echo confirms
    /// it (see [`Client::confirm`]).
    fn connect_active(
        &self,
    ) -> io::Result<(Client, u8, std::collections::BTreeMap<u8, [u8; 3]>)> {
        let override_bus = self.bus.as_deref().and_then(parse_u8);
        let attempts = if override_bus.is_some() { 1 } else { 4 };
        let d = protocol::DEFAULT_DEVICE_TABLE_ID;
        for attempt in 1..=attempts {
            let mut c = self.connect()?;
            let (observed, colors, seen) = c.observe(Duration::from_millis(2000))?;
            let last = attempt == attempts;
            if seen > 0 || override_bus.is_some() || last {
                let bus = override_bus.or(observed).unwrap_or(d);
                if override_bus.is_some() {
                    eprintln!("bus:   0x{bus:02x} (--bus override)");
                } else if let Some(b) = observed {
                    eprintln!("bus:   0x{b:02x} (discovered)");
                } else if seen > 0 {
                    eprintln!("bus:   0x{bus:02x} (default; gateway streaming, {seen} frames)");
                } else {
                    eprintln!("bus:   0x{bus:02x} (default) — the gateway sent no data.");
                    eprintln!("{GATEWAY_SILENT_NOTE}");
                }
                return Ok((c, bus, colors));
            }
            drop(c);
            eprintln!("wait:  gateway silent (attempt {attempt}/{attempts}); retrying in 1.2s…");
            std::thread::sleep(Duration::from_millis(1200));
        }
        unreachable!("loop returns on the last attempt")
    }

    /// Apply an action to a device (name or `0xNN`). Colorable lights get
    /// on/off/brightness/color/rainbow; plain switches get on/off.
    fn apply(&self, device: &str, action: &Action) -> io::Result<ExitCode> {
        let Some(devices) = device_by_name(device) else {
            eprintln!("unknown device '{device}' (try: lights, pump, heater, or 0xNN)");
            return Ok(ExitCode::FAILURE);
        };
        // Connect, wait for a live session, and learn the bus and current color
        // (to drive on/off/brightness on an RGB light).
        let (mut c, bus, colors) = self.connect_active()?;
        let reg = Registry::default();
        let mut acted: Vec<u8> = Vec::new();
        for d in devices {
            let is_rgb = colors.contains_key(&d.id) || reg.is_light(d.id);
            match action {
                Action::On if is_rgb => {
                    // Re-assert the current color (or white if off/unknown) so
                    // the exact hue is preserved — "on" shouldn't recolor it.
                    let rgb = colors.get(&d.id).copied().filter(nonzero).unwrap_or(WHITE);
                    c.set_rgb(bus, d.id, rgb)?;
                    println!("0x{:02x} -> ON #{}", d.id, hexcolor(rgb));
                }
                Action::Off if is_rgb => {
                    c.set_rgb_off(bus, d.id)?;
                    println!("0x{:02x} -> OFF", d.id);
                }
                Action::On => {
                    c.set_state_bus(bus, d, true)?;
                    println!("{} -> ON", d.name);
                }
                Action::Off => {
                    c.set_state_bus(bus, d, false)?;
                    println!("{} -> OFF", d.name);
                }
                Action::Rainbow => {
                    c.set_rainbow(bus, d.id)?;
                    println!("0x{:02x} -> rainbow", d.id);
                }
                Action::Color(rgb) => {
                    c.set_rgb(bus, d.id, *rgb)?;
                    println!("0x{:02x} -> #{}", d.id, hexcolor(*rgb));
                }
                Action::Brightness(pct) => {
                    // No absolute-brightness command was ever captured; for a
                    // colorable light, brightness *is* scaling its RGB output.
                    // Take the current hue at full brightness and scale it, so
                    // 0-100 is absolute and hue-preserving.
                    let base = colors
                        .get(&d.id)
                        .copied()
                        .and_then(full_hue)
                        .unwrap_or(WHITE);
                    let rgb = scale(base, *pct);
                    c.set_rgb(bus, d.id, rgb)?;
                    println!("0x{:02x} -> {pct}% #{}", d.id, hexcolor(rgb));
                }
            }
            acted.push(d.id);
        }
        // Wait for the gateway to echo the command back — proof it landed.
        report_confirmation(&mut c, &acted, bus)?;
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

        let (mut c, bus, _) = self.connect_active()?;

        // Ctrl-C flips the flag; run_movement sees it and stops cleanly.
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let s2 = stop.clone();
        ctrlc::set_handler(move || s2.store(true, std::sync::atomic::Ordering::SeqCst)).ok();

        // Client-chosen 4-byte token (content isn't validated by the gateway).
        let token = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.subsec_nanos().max(1))
            .unwrap_or(1)
            .to_le_bytes();

        eprintln!(
            "awning 0x{dev:02x} {dir} (code 0x{code:02x}) for {secs:.1}s — Ctrl-C to stop"
        );
        let completed = c.run_movement(
            bus,
            dev,
            code,
            Duration::from_secs_f64(secs),
            token,
            &stop,
        )?;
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
            if discover::reachable(discover::CAPTURE_GATEWAY, Duration::from_millis(800)) {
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

/// Read briefly for the gateway's echo of a just-sent command and report
/// whether it landed. The echo also carries the live bus (byte 2), so a
/// mismatch with the bus we used explains a silent no-op.
fn report_confirmation(c: &mut Client, devices: &[u8], bus_used: u8) -> io::Result<()> {
    match c.confirm(devices, Duration::from_millis(1000))? {
        Some(bus) if bus == bus_used => eprintln!("ok:    gateway confirmed (echo on bus 0x{bus:02x})"),
        Some(bus) => {
            eprintln!("note:  gateway echoed on bus 0x{bus:02x}, not the 0x{bus_used:02x} used —");
            eprintln!("       re-run with `--bus 0x{bus:02x}` so the command takes effect.");
        }
        None => {
            eprintln!("warn:  no echo from the gateway — the command may not have taken effect.");
            eprintln!("       If nothing changed, the bus is likely wrong; try `--bus 0xNN`");
            eprintln!("       (or make sure the OneControl app is fully closed).");
        }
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
