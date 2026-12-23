//! Decoding gateway telemetry into human-readable device readings.
//!
//! Two report shapes were confirmed from the reference capture (and hold up
//! against the decompiled app's device model):
//!
//! - `01 03 <id> <val>` — a generic per-device value. Switches report `0`/`1`
//!   (off/on); tanks/sensors report a **percentage 0–100**. Both full tanks in
//!   the capture read `0x64` (100 %); an on light/pump/heater read `0x01`.
//! - `05 03 <id> 00 <hi> <lo> …` — an analog reading; `u16(hi,lo) / 256` volts.
//!   The battery read ≈ 13.2 V.
//!
//! A raw `01 03 <id> <val>` alone can't say whether `<id>` is a switch or a
//! tank (both use it), so [`Registry`] carries the device *kind*. Ids known
//! from the capture are built in; unknown ids fall back to a heuristic (a value
//! of 0/1 looks like a switch, 2–100 like a level) so a coach's own devices —
//! e.g. a fuel tank sitting at 22 % — still render sensibly.

use std::collections::BTreeMap;

/// What kind of thing a device id is, for display.
///
/// The groups mirror how the official app splits its screens: lights are their
/// own list, and the plumbing/utility relays (pump, water heaters) sit with the
/// tanks and battery on the Monitor Panel. A latching relay named "Step Light"
/// is electrically identical to one named "Water Pump", so the split has to come
/// from the device's *function*, not its type.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// Pump, water heaters, tank heater — Monitor Panel relays.
    Switch,
    Tank,
    Battery,
    /// Dimmable light, or a relay whose function name says "light".
    Light,
    /// Colour-capable fixture; its bytes are a real RGB triple.
    RgbLight,
    /// Awning / slide / jack / leveler.
    Movement,
    Unknown,
}

/// One decoded reading from a telemetry payload.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Sample {
    /// Raw byte from an `01 03 <id> <val>` report.
    Byte(u8),
    /// Volts from an `05 03 <id> …` analog report.
    Volts(f32),
    /// Light state from an `08 03 <id> <mode> <a> <b> <c>` report.
    ///
    /// `mode` 0 means off — which is the only way an off light is visible at
    /// all, since its record is otherwise all zeros. What `a b c` mean depends
    /// on the fixture: an RGB light sends a real colour, a dimmable sends its
    /// level duplicated as `<level> 00 <level>`. Only the device's
    /// [`crate::descriptors::Kind`] can tell them apart, so keep the bytes raw
    /// here and interpret at render time.
    Light { on: bool, v: [u8; 3] },
}

/// Parse a decoded IDS-CAN payload into `(device_id, sample)`, if recognized.
pub fn parse(payload: &[u8]) -> Option<(u8, Sample)> {
    if payload.len() == 4 && payload[0] == 0x01 && payload[1] == 0x03 {
        return Some((payload[2], Sample::Byte(payload[3])));
    }
    if payload.len() >= 6 && payload[0] == 0x05 && payload[1] == 0x03 {
        let raw = u16::from_be_bytes([payload[4], payload[5]]);
        return Some((payload[2], Sample::Volts(raw as f32 / 256.0)));
    }
    // Light state: 08 03 <id> <mode> <a> <b> <c>. The mode byte carries on/off,
    // so an off light (all-zero payload) is reported rather than dropped — the
    // earlier "≥2 non-zero colour bytes" test made every off light invisible,
    // and also rejected a legitimately single-channel colour like pure blue.
    // Other device types emit 8-byte records too, so rendering ignores this
    // sample unless the device is actually a light.
    if payload.len() >= 7 && payload[0] == 0x08 && payload[1] == 0x03 {
        return Some((
            payload[2],
            Sample::Light {
                on: payload[3] != 0,
                v: [payload[4], payload[5], payload[6]],
            },
        ));
    }
    None
}

/// A resolved reading ready to render.
#[derive(Debug, Clone)]
pub struct Reading {
    pub id: u8,
    pub name: String,
    pub kind: Kind,
    pub sample: Sample,
}

/// Device id → name and kind. Seeded with ids identified in the reference
/// capture; extend it for your coach with [`Registry::name`].
pub struct Registry {
    map: BTreeMap<u8, Entry>,
}

#[derive(Clone)]
struct Entry {
    name: String,
    kind: Kind,
    /// The device told its type itself, so nothing needs to be guessed.
    identified: bool,
    /// It told that it is a relay: a light or a utility, by its name only.
    relay: bool,
}

impl Default for Registry {
    fn default() -> Self {
        let mut map = BTreeMap::new();
        // Confirmed in the reference capture. Yours may differ — override with
        // `--name 0xNN=Label`, and discover ids via `onecontrol list`.
        for (id, name, kind) in [
            (0x67u8, "Light 1", Kind::Switch),
            (0x70, "Light 2", Kind::Switch),
            (0xd4, "Water pump", Kind::Switch),
            (0x4d, "Water heater", Kind::Switch),
            (0x27, "Tank (0x27)", Kind::Tank),
            (0x60, "Tank (0x60)", Kind::Tank),
            (0x7c, "Battery", Kind::Battery),
            (0xa6, "Accent light", Kind::RgbLight),
            (0x9c, "Leveler", Kind::Unknown),
            (0xe1, "Leveler tilt", Kind::Unknown),
            (0xf4, "Awning", Kind::Unknown),
            (0xe9, "Side awning", Kind::Unknown),
        ] {
            let name = name.to_string();
            map.insert(id, Entry { name, kind, identified: false, relay: false });
        }
        Registry { map }
    }
}

impl Registry {
    /// A registry with no assumptions, for when the coach can name itself.
    ///
    /// Prefer this over [`Registry::default`] whenever enumeration succeeded:
    /// the defaults are ids observed on **one** reference coach, and node
    /// addresses differ per coach, so a stale entry that happens to collide
    /// mislabels a real device rather than merely missing it.
    pub fn empty() -> Self {
        Registry { map: BTreeMap::new() }
    }

    /// Record a device learned from the bus's own identity broadcasts.
    ///
    /// This is what makes `status` self-labelling: the same `DEVICE_ID` frames
    /// that `onecontrol devices` reads carry a `DeviceType`, which gives the
    /// category outright. Guessing it from the sample shape cannot work —
    /// an empty tank and an off switch are both the byte `0`.
    pub fn learn(&mut self, id: u8, label: &str, kind: crate::descriptors::Kind) {
        use crate::descriptors::Kind as D;
        let relay = kind == D::Switch;
        let kind = match kind {
            D::TankSensor => Kind::Tank,
            D::BatteryMonitor => Kind::Battery,
            D::RgbLight => Kind::RgbLight,
            D::DimmableLight => Kind::Light,
            // A latching relay can be either a light or a Monitor Panel utility
            // — "Step Light" and "Water Pump" are the same device type — so the
            // function name is the only thing that separates them.
            D::Switch if is_light_name(label) => Kind::Light,
            D::Switch => Kind::Switch,
            D::Movement | D::Leveler => Kind::Movement,
            // Hvac, Generator, Other: no group of their own. `resolve` doesn't
            // guess one either, since these are known not to be a light or tank.
            _ => Kind::Unknown,
        };
        let name = label.to_string();
        self.map.insert(id, Entry { name, kind, identified: true, relay });
    }

    /// Add or override a device's name. The label also decides the kind (if it
    /// looks like a tank, a battery, …), but only as far as the device didn't
    /// tell its type itself; see [`Registry::learn`].
    pub fn name(&mut self, id: u8, label: &str) {
        let (known, identified, relay) = self
            .map
            .get(&id)
            .map_or((Kind::Unknown, false, false), |e| (e.kind, e.identified, e.relay));
        let kind = match (known, infer_kind(label)) {
            (Kind::RgbLight, Some(Kind::Light)) => Kind::RgbLight,
            (_, Some(Kind::Light)) if relay => Kind::Light,
            (_, Some(_)) if relay => Kind::Switch,
            (Kind::Unknown, Some(guess)) => guess,
            (_, Some(guess)) if !identified => guess,
            _ => known,
        };
        let name = label.to_string();
        self.map.insert(id, Entry { name, kind, identified, relay });
    }

    /// Whether this id is a known light, of any type.
    pub fn is_light(&self, id: u8) -> bool {
        matches!(self.map.get(&id).map(|e| e.kind), Some(Kind::Light | Kind::RgbLight))
    }

    fn lookup(&self, id: u8) -> Entry {
        self.map.get(&id).cloned().unwrap_or_else(|| Entry {
            name: format!("device 0x{id:02x}"),
            kind: Kind::Unknown,
            identified: false,
            relay: false,
        })
    }

    /// Resolve a raw sample into a named [`Reading`].
    pub fn resolve(&self, id: u8, sample: Sample) -> Reading {
        let Entry { name, mut kind, identified, .. } = self.lookup(id);
        // Devices that never identified themselves: guess a kind from the
        // sample shape.
        if kind == Kind::Unknown && !identified {
            kind = match sample {
                Sample::Byte(v) if v <= 1 => Kind::Switch,
                Sample::Byte(_) => Kind::Tank,
                Sample::Volts(_) => Kind::Battery,
                Sample::Light { .. } => Kind::Light,
            };
        }
        Reading {
            id,
            name,
            kind,
            sample,
        }
    }
}

/// The width of the name column: that of the longest name actually present. Real
/// coach names ("Kitchen Under Cabinet Light") overflow any fixed width and run
/// into the value.
fn name_width(readings: &[Reading]) -> usize {
    let longest = readings.iter().map(|r| r.name.chars().count()).max();
    longest.unwrap_or(0).max(16) + 2
}

/// Render readings as a grouped, human-friendly snapshot (Tanks / Power /
/// Switches).
pub fn render_status(readings: &[Reading]) -> String {
    let mut tanks = Vec::new();
    let mut power = Vec::new();
    let mut lights = Vec::new();
    let mut switches = Vec::new();
    let mut movement = Vec::new();
    let w = name_width(readings);
    for r in readings {
        match (r.kind, r.sample) {
            (Kind::Tank, Sample::Byte(v)) => {
                let pct = v.min(100);
                tanks.push(format!("{:<w$}{} {:>3}%", r.name, bar(pct), pct));
            }
            (Kind::Battery, Sample::Volts(v)) => power.push(format!("{:<w$}{v:.1} V", r.name)),
            (Kind::Battery, Sample::Byte(v)) => power.push(format!("{:<w$}{v}", r.name)),
            // A colour fixture shows its colour; a dimmable's bytes are a
            // repeated level, so show a percentage instead of a fake colour.
            (Kind::RgbLight, Sample::Light { on, v }) => lights.push(if on {
                format!("{:<w$}#{:02x}{:02x}{:02x}", r.name, v[0], v[1], v[2])
            } else {
                format!("{:<w$}OFF", r.name)
            }),
            (Kind::Light, Sample::Light { on, v }) => lights.push(if on {
                format!("{:<w$}{:>3}%", r.name, pct_of_255(v[0]))
            } else {
                format!("{:<w$}OFF", r.name)
            }),
            // Non-light devices also emit 8-byte records; they mean something
            // else entirely, so don't invent a reading for them.
            (_, Sample::Light { .. }) => {}
            (Kind::Light, Sample::Byte(v)) => lights.push(format!(
                "{:<w$}{}",
                r.name,
                if v != 0 { "ON" } else { "OFF" }
            )),
            (Kind::Movement, Sample::Byte(v)) => movement.push(format!(
                "{:<w$}{}",
                r.name,
                if v != 0 { "MOVING" } else { "idle" }
            )),
            (_, Sample::Byte(v)) => switches.push(format!(
                "{:<w$}{}",
                r.name,
                if v != 0 { "ON" } else { "OFF" }
            )),
            (_, Sample::Volts(v)) => power.push(format!("{:<w$}{v:.1} V", r.name)),
        }
    }
    let mut out = String::new();
    for (title, rows) in [
        ("Tanks", tanks),
        ("Power", power),
        ("Lights", lights),
        ("Monitor Panel", switches),
        ("Movement", movement),
    ] {
        if !rows.is_empty() {
            out.push_str(&format!("\n{title}\n"));
            for row in rows {
                out.push_str(&format!("  {row}\n"));
            }
        }
    }
    out
}

/// Render readings as a compact id/kind/name/value table (discovery aid).
pub fn render_list(readings: &[Reading]) -> String {
    let w = name_width(readings);
    let mut out = format!("{:<7}{:<10}{:<w$}value\n", "id", "kind", "name");
    for r in readings {
        let val = match r.sample {
            Sample::Byte(v) => format!("0x{v:02x} ({v})"),
            Sample::Volts(v) => format!("{v:.2} V"),
            Sample::Light { on, v } => format!(
                "{} {:02x}{:02x}{:02x}",
                if on { "on" } else { "off" },
                v[0], v[1], v[2]
            ),
        };
        out.push_str(&format!(
            "0x{:02x}   {:<10}{:<w$}{}\n",
            r.id,
            format!("{:?}", r.kind).to_lowercase(),
            r.name,
            val
        ));
    }
    out
}

/// A 10-cell bar for a 0–100 percentage.
pub fn bar(pct: u8) -> String {
    let filled = (pct as usize * 10 + 50) / 100;
    let mut s = String::from("[");
    for i in 0..10 {
        s.push(if i < filled { '#' } else { '.' });
    }
    s.push(']');
    s
}

/// A dimmable's level byte as a percentage.
///
/// The level is 0–255, not 0–100: a lit fixture was observed at `0x87` (135),
/// which cannot be a percentage.
fn pct_of_255(v: u8) -> u8 {
    ((v as u16 * 100 + 127) / 255) as u8
}

/// Whether a function name denotes a light. Latching relays drive both lights
/// and utilities, so the name is the only thing that separates "Step Light"
/// from "Water Pump".
fn is_light_name(label: &str) -> bool {
    label.to_ascii_lowercase().contains("light")
}

fn infer_kind(label: &str) -> Option<Kind> {
    let l = label.to_ascii_lowercase();
    // Short words also occur inside others ("Help", "Infant"), so match them
    // whole, but for a number ("LP1").
    let word = |w: &str| {
        l.split(|c: char| !c.is_ascii_alphabetic())
            .any(|part| part == w)
    };
    // Order matters: "Water Tank Heater" is a heater, not a tank, and
    // "Awning Light" is a light, not movement.
    if is_light_name(&l) {
        Some(Kind::Light)
    } else if l.contains("pump") || l.contains("heater") || word("fan") || word("fans") {
        Some(Kind::Switch)
    } else if l.contains("tank")
        || l.contains("fresh")
        || l.contains("grey")
        || l.contains("gray")
        || l.contains("black")
        || l.contains("fuel")
        || l.contains("waste")
        || word("lp")
        || word("lpg")
    {
        Some(Kind::Tank)
    } else if l.contains("batt") || l.contains("volt") {
        Some(Kind::Battery)
    } else if l.contains("awning")
        || l.contains("slide")
        || l.contains("jack")
        || l.contains("leveler")
        || l.contains("h-bridge")
    {
        Some(Kind::Movement)
    } else if l.contains("switch") {
        Some(Kind::Switch)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unhex(s: &str) -> Vec<u8> {
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect()
    }

    #[test]
    fn parses_capture_telemetry() {
        // Tank at 100% (captured), a switch on, and the battery.
        assert_eq!(parse(&unhex("01032764")), Some((0x27, Sample::Byte(0x64))));
        assert_eq!(parse(&unhex("0103d401")), Some((0xd4, Sample::Byte(1))));
        match parse(&unhex("05037c000d388000")) {
            Some((0x7c, Sample::Volts(v))) => assert!((v - 13.22).abs() < 0.05, "v={v}"),
            other => panic!("battery parse: {other:?}"),
        }
    }

    #[test]
    fn fuel_tank_at_22_percent_reads_as_a_level() {
        // An unknown id reporting 22 (0x16) should render as a 22% level, not a
        // switch — this is the user's fuel-tank test case.
        let reg = Registry::default();
        let r = reg.resolve(0x46, Sample::Byte(22));
        assert_eq!(r.kind, Kind::Tank);
        let out = render_status(&[r]);
        assert!(out.contains("22%"), "{out}");
        assert!(out.contains("Tanks"), "{out}");
    }

    #[test]
    fn named_fuel_tank_renders_with_bar() {
        let mut reg = Registry::default();
        reg.name(0x46, "Fuel");
        let out = render_status(&[reg.resolve(0x46, Sample::Byte(22))]);
        assert!(out.contains("Fuel"));
        assert!(out.contains("[##........]"), "{out}"); // 22% -> 2 cells
    }

    #[test]
    fn rgb_accent_light_from_capture() {
        // 08 03 a6 01 c8 82 d2 … -> the purple accent light (0xa6).
        assert_eq!(
            parse(&unhex("0803a601c882d200000000")),
            Some((
                0xa6,
                Sample::Light {
                    on: true,
                    v: [0xc8, 0x82, 0xd2]
                }
            ))
        );
        let mut reg = Registry::empty();
        reg.learn(0xa6, "Accent light", crate::descriptors::Kind::RgbLight);
        let out = render_status(&[reg.resolve(
            0xa6,
            Sample::Light {
                on: true,
                v: [0xc8, 0x82, 0xd2],
            },
        )]);
        assert!(out.contains("Lights") && out.contains("#c882d2"), "{out}");
    }

    #[test]
    fn an_off_light_is_reported_not_dropped() {
        // An off fixture's record is all zeros. It used to parse as None, which
        // is why every off light vanished from `status` entirely.
        assert_eq!(
            parse(&unhex("080303000000000000000000")),
            Some((
                0x03,
                Sample::Light {
                    on: false,
                    v: [0, 0, 0]
                }
            ))
        );
        let mut reg = Registry::empty();
        reg.learn(0x03, "Hutch Light", crate::descriptors::Kind::DimmableLight);
        let out = render_status(&[reg.resolve(
            0x03,
            Sample::Light {
                on: false,
                v: [0, 0, 0],
            },
        )]);
        assert!(out.contains("Hutch Light") && out.contains("OFF"), "{out}");
    }

    #[test]
    fn a_dimmable_reports_a_level_not_a_colour() {
        // Live from the coach: hutch light on at 0x23, sent as <level> 00 <level>.
        // Read as RGB that renders "#230023" — a colour the fixture cannot show.
        let (id, s) = parse(&unhex("0803030123002300000000")).unwrap();
        assert_eq!(id, 0x03);
        let mut reg = Registry::empty();
        reg.learn(0x03, "Hutch Light", crate::descriptors::Kind::DimmableLight);
        let out = render_status(&[reg.resolve(id, s)]);
        assert!(!out.contains('#'), "dimmable rendered as a colour: {out}");
        assert!(out.contains("14%"), "{out}"); // 0x23 = 35/255
    }

    #[test]
    fn a_label_does_not_override_the_type_a_device_told() {
        use crate::descriptors::Kind as D;
        let mut reg = Registry::empty();
        reg.learn(0xa6, "RGB Light", D::RgbLight);
        reg.name(0xa6, "Accent light");
        let purple = Sample::Light { on: true, v: [0xc8, 0x82, 0xd2] };
        let out = render_status(&[reg.resolve(0xa6, purple)]);
        assert!(out.contains("#c882d2"), "{out}");
        assert!(reg.is_light(0xa6));

        reg.learn(0xd4, "Water Pump", D::Switch);
        reg.name(0xd4, "Fresh water");
        assert_eq!(reg.resolve(0xd4, Sample::Byte(0)).kind, Kind::Switch);
        // A relay's name is all that tells a light from a utility.
        reg.name(0xd4, "Reading light");
        assert_eq!(reg.resolve(0xd4, Sample::Byte(0)).kind, Kind::Light);
        // Both ways, but it stays a relay.
        reg.learn(0xd5, "Exterior Light", D::Switch);
        for (label, kind) in [
            ("Porch", Kind::Light),
            ("Water Pump", Kind::Switch),
            ("Porch light", Kind::Light),
            ("Fresh water", Kind::Switch),
        ] {
            reg.name(0xd5, label);
            assert_eq!(reg.resolve(0xd5, Sample::Byte(0)).kind, kind, "{label}");
        }
        reg.learn(0x03, "Hutch Light", D::DimmableLight);
        reg.name(0x03, "Bath fan");
        assert_eq!(reg.resolve(0x03, Sample::Byte(0)).kind, Kind::Light);
        // README: `name 0x7c Battery`, for a generator that reports volts.
        reg.learn(0x7c, "Generator", D::Generator);
        reg.name(0x7c, "Battery");
        assert_eq!(reg.resolve(0x7c, Sample::Volts(12.9)).kind, Kind::Battery);
    }

    #[test]
    fn the_seeded_accent_light_shows_its_color() {
        let mut reg = Registry::default();
        reg.name(0xa6, "Accent light");
        let purple = Sample::Light { on: true, v: [0xc8, 0x82, 0xd2] };
        assert!(render_status(&[reg.resolve(0xa6, purple)]).contains("#c882d2"));
    }

    #[test]
    fn a_device_of_another_type_is_not_guessed_to_be_a_light_or_tank() {
        let mut reg = Registry::empty();
        reg.learn(0x50, "Climate Zone", crate::descriptors::Kind::Hvac);
        let light = Sample::Light { on: true, v: [200, 0, 200] };
        assert_eq!(render_status(&[reg.resolve(0x50, light)]), "");
        let out = render_status(&[reg.resolve(0x50, Sample::Byte(5))]);
        assert!(!out.contains("Tanks"), "{out}");
        let out = render_status(&[reg.resolve(0x50, Sample::Volts(12.9))]);
        assert!(out.contains("Power") && out.contains("12.9 V"), "{out}");
    }

    #[test]
    fn short_words_are_matched_whole() {
        assert_eq!(infer_kind("LP1"), Some(Kind::Tank));
        assert_eq!(infer_kind("LPG"), Some(Kind::Tank));
        assert_eq!(infer_kind("Bath Fan"), Some(Kind::Switch));
        assert_eq!(infer_kind("Help"), None);
        assert_eq!(infer_kind("Infant room"), None);
    }

    #[test]
    fn long_names_do_not_run_into_the_value() {
        let mut reg = Registry::empty();
        let name = "Kitchen Under Cabinet Light";
        reg.learn(1, name, crate::descriptors::Kind::Switch);
        let out = render_list(&[reg.resolve(1, Sample::Byte(1))]);
        assert!(out.contains(&format!("{name}  0x01 (1)")), "{out}");
    }

    #[test]
    fn switch_and_battery_render() {
        let reg = Registry::default();
        let out = render_status(&[
            reg.resolve(0xd4, Sample::Byte(1)), // pump on
            reg.resolve(0x7c, Sample::Volts(13.2)),
        ]);
        assert!(out.contains("Water pump") && out.contains("ON"));
        assert!(out.contains("13.2 V"));
    }
}
