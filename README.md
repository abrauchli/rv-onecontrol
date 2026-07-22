# rv-onecontrol

A reverse-engineered client for the Lippert **OneControl** / **MyRV** RV
automation gateway, letting you control lights, the water pump, the water
heater, etc. from a PC instead of the phone app.

> ⚠️ **Experimental, derived from packet captures — not vendor documentation.**
> It reproduces one captured session exactly (see tests), but device ids and the
> control handle may differ on your coach. Read *Confidence & caveats* before
> flipping anything that matters. There is no affiliation with Lippert.

## How it works

Modern OneControl / older MyRV coaches expose a **WiFi access point** named
`MyRV_<serial>`. The app joins that network and opens a **single long-lived TCP
connection to the gateway on port 6969** (in the captured coach the gateway was
`192.168.1.1`). Over that socket it streams short `0x00`-delimited frames — a
CAN/RV-C-style vehicle bus bridged onto TCP. There is **no cloud and no
Bluetooth** in this path; it's all local.

This crate implements:

- the COBS transport framing (`cobs`),
- the CRC-8 frame trailer (`crc`),
- the device on/off command (`protocol`),
- a blocking TCP client (`client`),
- a small CLI, `onecontrol`.

### The command frame

A device set-state command is a 6-byte MyRvLink payload:

```
01 80 d6 <device-id> 00 <state>       state: 0x83 = ON, 0x80 = OFF (low bit)
│  │  │                                (0xd6 = DeviceTableId, from the gateway's
└──┴──┴─ message class / flag / table   loaded device table)
```

The transport (`src/cobs.rs`) then appends a CRC-8 (seed `0x55`, `src/crc.rs`)
and wraps it in a custom **COBS** frame delimited by `0x00`, producing the
on-the-wire bytes (e.g. pump-on → `00 44 01 80 d6 d4 02 83 d8 00`). Both the
transport and CRC were ported from the decompiled official app; see
`docs/APP-INTERNALS.md`.

Device ids seen in the reference capture:

| id     | device        | notes                                    |
|--------|---------------|------------------------------------------|
| `0x67` | light channel | interior lights, toggled with `0x70`     |
| `0x70` | light channel | toggled together with `0x67` as "lights" |
| `0xd4` | water pump    |                                          |
| `0x4d` | water heater  |                                          |

These eight command frames — lights on/off, pump on/off, heater off/on — are
pinned byte-for-byte in `tests/protocol.rs`: the library's COBS encoder
regenerates each captured wire frame exactly, and its decoder round-trips them
back to the payload.

## Compatibility (which coaches this works on)

The OneControl app talks to gateways through **two different protocol
generations**, and this tool implements **one** of them:

- **IdsCan** (IDS-CAN bridged over TCP) — the **older/direct generation** this
  crate speaks. Reconstructed from a ~2019 coach.
- **MyRvLink** — a **newer generation** (the app *rejects gateways below v5* on
  this path). Different command grammar, addressing, and framing. **Not
  implemented here yet.**

Generation tracks the **gateway firmware**, not the model year, so a newer coach
*may* still be IdsCan — you have to check. The tool checks for you: every command
(`status`, `set`, `on`/`off`, `awning`, `generator`, `set-time`) runs a quick
probe on connect and, if it sees a newer (MyRvLink) gateway, **aborts with an
explanation instead of silently doing nothing**. Pass **`--force`** to send the
(likely-ignored) command anyway. To check without sending anything:

```sh
onecontrol probe        # -> "Generation: OLDER (IdsCan)"  = supported
                        #    "Generation: NEWER (MyRvLink)" = not commanded yet
```

If yours is MyRvLink and you'd like it supported, an IdsCan→MyRvLink capture is
what's needed — see `docs/RE-STATUS.md`.

## Install / build

```sh
cargo build --release
# binary at target/release/onecontrol
```

## CLI usage

### Connect / discover

The gateway's address isn't fixed across coaches, so commands **auto-discover**
it when you omit `--addr`: they check your WiFi SSID, then TCP-scan the local
`/24` for port 6969.

```sh
onecontrol discover           # diagnose + find the gateway
onecontrol wifi               # list MyRV_* networks in range
onecontrol wifi connect "MyRV_20218F1191800116"
onecontrol status             # auto-discovers, then reads
onecontrol --addr 192.168.0.42 status   # or pin it (port 6969 assumed)
```

`discover` output:
```
WiFi:  "MyRV_20218F1191800116" (MyRV network)
Local: 192.168.0.102/24 on wlan0
Scan:  192.168.0.0/24 + 192.168.1.1 on port 6969…
Found: 192.168.0.42:6969
```

If nothing's found on your subnet, the gateway is usually a **separate device on
the same WiFi but a different IP subnet** (the reference coach: the phone got
`192.168.0.106/24`-ish but the gateway was a distinct device at `192.168.1.1`,
which the app reaches by ARPing for it directly — the phone's netmask is wide
enough to treat it as on-link). Your `/24` DHCP lease can't reach it, so add a
**link route** (it's on-link, *not* behind your router):

```sh
sudo ip route add 192.168.1.0/24 dev wlan0    # your WiFi interface
onecontrol --addr 192.168.1.1:6969 status
# or let the tool do it:
onecontrol discover --fix                      # adds the route (sudo), re-probes
```

Needs `nmcli`/`ip` (NetworkManager) for the WiFi and subnet bits.

> **One client at a time.** The gateway serves a single connection — if the
> OneControl app is open on a phone/tablet (or another session is connected), it
> won't answer, and `discover`/`status` will fail to connect. Close the app and
> retry. The gateway does accept a fresh connection once the previous one drops.

### Read status

```sh
onecontrol status
```
```
Tanks
  Grey tank         [##########] 100%
  Black tank 2      [##########] 100%
  Fuel              [##........]  22%
  Fresh tank        [..........]   0%

Power
  Battery           13.2 V

Switches
  Water pump        OFF
  Water heater      ON
  Light 1           OFF
```

Ids are coach-specific. `list` shows every id seen with its raw value — the
discovery aid for mapping your own devices. Label them once and it sticks
(saved to `~/.config/onecontrol/names.conf`):

```sh
onecontrol list                       # what's out there; find the tank reading ~22
onecontrol name 0x79 Fuel             # persists the label
onecontrol name 0x27 "Grey tank"
onecontrol status                     # now shows named devices
onecontrol status --name 0x2a="Fresh tank"   # one-off override
```

A label that mentions a tank/fuel/battery is also classified as that **kind**,
so `name 0x79 Fuel` makes an otherwise-ambiguous `0`-valued reading show up
under Tanks (at 0 %) instead of as an off switch.

### Trigger actions

One `set` command covers every device — plain switches take `on`/`off`, RGB
lights take all of it:

```sh
onecontrol set <device> on|off|rainbow|<0-100>|#RRGGBB
```

```sh
onecontrol set pump on
onecontrol set heater off
onecontrol set lights on               # both light channels
onecontrol set 0xa6 '#c882d2'          # solid purple (leading # optional)
onecontrol set 0xa6 rainbow            # animated rainbow
onecontrol set 0xa6 75                 # 75% brightness
onecontrol set 0xa6 on                 # on (restores its color)
onecontrol set 0xa6 off                # off
```

`on`/`off` also exist as shortcuts: `onecontrol on lights`, `onecontrol off 0xa6`.

The tool figures out whether a device is a colorable light (from the live stream
or the built-in registry) and routes accordingly:

- **switch** → `on`/`off` send the on/off command; color/brightness don't apply.
- **RGB light** → `#RRGGBB` sets a solid color and `rainbow` animates (both
  verified against telemetry echoes, see `docs/PROTOCOL.md`); `on` re-asserts the
  current color, `off` sets it black.
- **brightness `0-100`** on an RGB light scales its color. There is no separate
  brightness command in the protocol (dimming an RGB strip *is* scaling its
  output), so the level is applied hue-preserving and absolute — `100` is the
  shown hue at full, `0` is off. This part is inferred, not yet confirmed live.

### Awnings (held movement)

Awnings run only while the tool holds them, matching the app's dead-man's-switch
protocol — so **Ctrl-C stops immediately**, and even an abrupt kill halts the
motor within ~1 s (the gateway stops when the frames cease):

```sh
onecontrol awning 0xf4 in 10           # retract for 10 s (main awning)
onecontrol awning side in 8            # side awning (0xe9) in for 8 s
onecontrol awning 0xf4 out 5 --yes     # extend for 5 s (see caveat)
```

`in` (retract) is verified from the capture. **`out` (extend) is inferred, not
captured** — the tool refuses it without `--yes`, since extending into something
is the risky direction. If `0x02` turns out wrong, capture yourself extending
(`onecontrol monitor --raw`) and pass the real code via `--code 0xNN`. The two
patio awnings on the reference coach were `0xf4` (main) and `0xe9` (side);
duration is clamped to 60 s. Retracting both took ~10 s each.

> **Bus id, reliability, and confirmation.** Commands carry a byte (the old
> "DeviceTableId") that the gateway can reassign per session (`0xd6` in one
> capture, `0x2a` in another). On some gateways it isn't in the passive stream,
> so the tool defaults to `0xd6` — pass **`--bus 0xNN`** to override. After every
> command the tool waits for the gateway's **echo** and prints `ok: gateway
> confirmed` (or warns if nothing echoed, which usually means a wrong bus or the
> app is still connected). The gateway serves **one client at a time** and its
> slot can linger from a previous run, so a connect sometimes gets silence for a
> few seconds; the tool now **retries automatically** (`wait: gateway silent …
> retrying`) until it's streaming.

### Other

```sh
onecontrol dump pump on               # show the wire bytes, don't connect
onecontrol raw 0180d6d40083           # send a raw payload (CRC+COBS added)
onecontrol monitor --secs 20          # dump decoded payloads (debug)
```

Device names: `lights`, `light1`, `light2`, `pump`, `heater`, or any `0xNN` /
decimal id. See the layout offline with `cargo run --example demo_status`.

> **Status decoding** is derived from the reference capture (tank % via
> `01 03 <id> <val>`, battery via `05 03 …`) and validated in tests, but it has
> **not been run against a live coach yet** — the network in the capture had no
> internet, so field-testing is on the owner. A value like the fuel tank's 22 %
> shows up clearly; switch vs. tank for unknown ids is a heuristic you can pin
> down with `--name`.

## Library usage

```rust
use rv_onecontrol::{client::Client, protocol::{WATER_PUMP, LIGHT_CH1}};

let mut c = Client::connect("192.168.1.1:6969")?;
c.set_state(WATER_PUMP, true)?;    // pump on
c.set_state(LIGHT_CH1, false)?;    // one light channel off
# Ok::<(), std::io::Error>(())
```

## Discovering your coach's devices

Ids above are from one specific coach and **will likely differ from yours**. To
map your own:

1. Join your `MyRV_*` WiFi.
2. Run `onecontrol devices` — every powered node broadcasts its identity at 1 Hz,
   so this passively enumerates the bus with the app's own names and types (no
   toggling needed). Target anything it lists by name or `0xNN` address.
3. To watch commands as you drive them from the app, run `onecontrol monitor
   --secs 60` and toggle things; it tallies the live source addresses (the real
   device ids) and decodes each command frame. The gateway assigns the CAN source
   address per session — the tool discovers it automatically, so there's no
   table-id to set by hand.

The `analysis/` directory has the pure-Python scripts used to do exactly this
against a decrypted capture (`cobs_decode.py` is the transport decoder).

## Confidence & caveats

| Piece                                        | Confidence | Basis |
|----------------------------------------------|-----------|-------|
| Transport = TCP 6969 on the MyRV AP          | High      | Capture |
| COBS framing + CRC-8 (seed `0x55`)           | High      | Ported from decompiled app; decodes 901/901 payloads, reproduces every frame |
| Command layout `<vlen> <flag> <bus> <id> 00 <value>` | High | Two captures; on/off + RGB frames map exactly to app actions |
| RGB solid/rainbow (`08 …` value)             | High      | Set colors echoed back byte-for-byte in telemetry |
| Bus id (byte 3) is per-session = status-bus + 2 | High   | Verified on both captures (`d4→d6`, `28→2a`); auto-detected |
| Device ids `0x67/0x70/0xd4/0x4d/0xa6`        | Medium    | Correct for the captured coach; yours may differ |
| No auth/pairing needed before commands       | Medium    | The captured app just opened TCP and talked |

If synthesized commands are ignored by your gateway, first rule out a **protocol
generation** mismatch — a newer (MyRvLink) gateway ignores this tool's grammar
entirely (see [Compatibility](#compatibility-which-coaches-this-works-on); the
tool now aborts with a warning when it detects one). On a supported (IdsCan)
gateway, the next suspect is the **device address/type** — enumerate with
`onecontrol devices` and target by the app's own name rather than a guessed id.
Slides, jacks, and HVAC aren't ported yet — the command types exist in the app
(see `docs/APP-INTERNALS.md`); RGB, awning, leveler, and dimming are understood
(see `docs/PROTOCOL.md`).

**Safety:** this can actuate real RV hardware (pumps, heaters, slides on other
ids). Test with a harmless load (a light) first, and never actuate motorized
gear you can't see.

## Reverse-engineering status

`docs/PROTOCOL.md` is the reference spec; `docs/RE-STATUS.md` is the living
handoff — what's confirmed, what's still open, and the next steps to unblock
status/telemetry decoding. `docs/APP-INTERNALS.md` covers what the official app
revealed: the protocol is **IDS-CAN / MyRvLink**, and devices are enumerated as
a structured table keyed by a `FunctionName` enum (the friendly-label source).
Start with `RE-STATUS.md` when resuming this work.

## Prior art

- [rperciaccante/HomeAssistant_OneControl_Discovery](https://github.com/rperciaccante/HomeAssistant_OneControl_Discovery)
  — Node-RED flows for the *cloud-bridge* generation of gateways (the bridge ran
  OpenHAB). Different transport from the local-WiFi model this crate targets.

## Legal & trademarks

This is an **independent, unofficial** project with **no affiliation with,
endorsement by, or support from Lippert Components, Inc.** "OneControl", "MyRV",
and "Lippert" are trademarks of Lippert Components, Inc.; they are used here
purely nominatively, to describe the hardware this software interoperates with.

The protocol implementation was developed for **interoperability**: it was
reconstructed from observed network behavior (the author's own packet captures)
and static analysis of the official app. Any algorithm described as recovered
from the app (e.g. the session-key routine) is an **independent Rust
reimplementation written to interoperate with the gateway** — **no vendor code,
binaries, or decompiled assemblies are included in this repository or the
published crate.** Reverse engineering for interoperability is permitted in many
jurisdictions (e.g. 17 U.S.C. §1201(f) in the US); your local law and any
applicable terms of service are your responsibility.

Provided "as is", without warranty, under the license below. See the safety note
above — this actuates real RV hardware; use it at your own risk.

## License

Licensed under either of

- MIT license ([LICENSE-MIT](LICENSE-MIT) or <https://opensource.org/licenses/MIT>)
- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE) or
  <https://www.apache.org/licenses/LICENSE-2.0>)

at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted
for inclusion in this crate by you, as defined in the Apache-2.0 license, shall
be dual-licensed as above, without any additional terms or conditions.
