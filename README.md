# rv-onecontrol

Control your RV from your laptop. `rv-onecontrol` talks to the Lippert
**OneControl** / **MyRV** gateway over the coach's own WiFi — turn lights, the
water pump, and the water heater on and off, set RGB accent colors, run awnings,
and start the generator, all from the command line instead of the phone app. No
cloud, no account: it connects straight to the coach.

> ⚠️ **Experimental and unofficial.** It was reverse-engineered from network
> traffic, not built from vendor documentation, and it's confirmed on one coach
> (a ~2019 model). It actuates real hardware. Read
> [Will it work on my coach?](#will-it-work-on-my-coach) and the safety notes
> before using it on anything that matters. Not affiliated with Lippert.

## Will it work on my coach?

Two things need to line up:

1. **A local `MyRV_*` WiFi network.** Your coach must broadcast a WiFi network
   named `MyRV_<serial>` — that's the local connection this tool (and the app)
   uses.
2. **The right gateway generation.** There are two, and this tool speaks the
   **older (IdsCan)** one, found on ~2019-era coaches. Newer coaches may use the
   **MyRvLink** generation, which isn't supported yet. It depends on the gateway
   firmware, not the model year, so check yours:

   ```sh
   onecontrol probe
   #   "Generation: OLDER (IdsCan)"   -> supported
   #   "Generation: NEWER (MyRvLink)" -> not supported yet
   #   "Generation: UNKNOWN"          -> run it again
   ```

You don't have to run `probe` yourself — every command checks automatically and,
on an unsupported gateway, stops with a clear message rather than doing nothing.
(Add `--force` to send the command anyway.)

If yours is MyRvLink and you'd like it supported, see
[Technical details](#technical-details).

## Install

With a [Rust toolchain](https://rustup.rs) installed:

```sh
cargo install rv-onecontrol   # the released version
cargo install --path .        # or from a checkout of this repo
```

This puts an `onecontrol` binary on your `PATH`.

## Getting started

**1. Join your coach's WiFi** (`MyRV_<serial>`). The tool can list and connect
to it for you:

```sh
onecontrol wifi                       # list MyRV_* networks in range
onecontrol wifi connect "MyRV_20218F1191800116"
```

It asks for the network's password if your laptop doesn't know it yet; it's the
one you gave the phone app.

**2. Find the gateway.** Its address differs between coaches, so every command
**auto-discovers** it — you normally don't pass an address at all. To see what it
finds:

```sh
onecontrol discover
```

If it can't reach the gateway, see [Troubleshooting](#troubleshooting).

**3. List your devices — by name.** This is the one to run first. It shows every
device on your coach using **the same names the OneControl app shows**, along
with its type:

```sh
onecontrol devices
```
```
addr   name                           type
0x27   Grey Tank                      Tank Sensor
0xd4   Water Pump                     Switch
0x4d   Water Heater                   Switch
0xa6   Accent Light                   RGB Light
0xf4   Main Awning                    Momentary H-Bridge
0xe9   Side Awning                    Momentary H-Bridge
```

Use those names (in quotes) in the commands below. Any part of a name that only
one device has is enough (`pump`), and a raw `0xNN` address works too.

## Everyday use

### Check status

```sh
onecontrol status
```
```
Tanks
  Fuel Tank              [..........]   0%
  Black Tank 2           [#######...]  66%
  Fresh Tank             [##########] 100%
  Grey Tank              [##########] 100%

Power
  Generator (0x7c)       12.9 V

Lights
  Hutch Light             14%
  Accent Light        #7a7a7a
  Kitchen Ceiling Light   OFF
  Awning Light            OFF

Monitor Panel
  Water Tank Heater      OFF
  Electric Water Heater  OFF
  Water Pump             ON

Movement
  Bed Slide              idle
  Main Slide             idle

(8 unconfigured spare channels hidden — see them with --all)
```

**Names come from your coach, not from you.** Every device broadcasts its own
identity, so `status` labels and groups itself — no setup, no cloud, no account.
The sections mirror the app's own screens (lights separate from the Monitor
Panel's pump and heaters).

Three things you may see:

- **Hidden spare channels.** Multi-channel modules expose outputs your coach
  never wired up — a tank input with no sender, an unused relay. They still
  report (as `0%` or `OFF`) and would be pure noise, so they're hidden like the
  app does. `--all` shows them, useful if you ever wire something new.
- **An address after a name**, like `Generator (0x7c)`, whenever two devices
  share a name.
- **A name you'd rather change.** Override it once and it sticks (saved to
  `~/.config/onecontrol/names.conf`); your label always wins over the bus:

```sh
onecontrol list                       # every reading with its raw value
onecontrol status --all               # include spare channels
onecontrol name 0x7c Battery          # e.g. if your battery volts read as "Generator"
```

### Turn things on and off

```sh
onecontrol on pump                    # any unique part of a name will do
onecontrol off "electric water heater"
onecontrol on "awning light"
onecontrol set "water pump" on        # the same as `on`
```

The tool reads the state back and tells you whether the device confirms it. If
the device doesn't answer or stays as it was, the exit status is not 0, so
scripts can tell.

### Colors and dimming (RGB lights)

```sh
onecontrol set "accent light" '#c882d2'   # solid purple (the # is optional)
onecontrol set "accent light" rainbow     # animated rainbow
onecontrol set "accent light" 75          # 75% brightness
onecontrol set "accent light" off
onecontrol set "accent light" on          # full white if it was off, see below
```

A light that is off doesn't report its last color, so `on` and a brightness then
start from white. Name the color to get it back.

### Awnings

Awnings move **only while the tool is running**, matching the app's dead-man's
switch — so **Ctrl-C stops the motor immediately**, and even closing the tool
halts it within about a second.

```sh
onecontrol awning "main awning" in 10        # retract for 10 seconds
onecontrol awning "side awning" in 8         # retract for 8 seconds
onecontrol awning "main awning" out 5 --yes  # extend for 5 seconds (see note)
```

Both directions are confirmed on one coach. Extending (`out`) into an obstacle is
the risky one, so the tool requires `--yes` for it. Never run awnings, slides, or
jacks you can't see moving. (Names come from `onecontrol devices`; a raw `0xNN`
address also works. Only movers are accepted, unless you add `--force`.)

### Generator

```sh
onecontrol generator on
onecontrol generator off
onecontrol set-time                                 # set the coach clock from this computer
onecontrol generator quiet-hours --enable --start 22:00 --end 08:00
onecontrol generator auto-start --min-voltage 12.0 --duration 60
```

Quiet hours keep the generator from starting **by itself**, and they go by the
coach's own clock: if that is unset or wrong, it can start in the middle of the
night. They apply every day unless you exempt some with `--days sat,sun`.

## Troubleshooting

**"Close the OneControl app first."** The gateway serves **one client at a
time**. If the app is open on a phone or tablet, this tool can't connect — fully
close it and try again. (It also can't reach the gateway if another `onecontrol`
session is still connected.)

**A command does nothing / "gateway silent."** First rule out an unsupported
gateway with `onecontrol probe` (see [above](#will-it-work-on-my-coach)). On a
supported coach, make sure you're targeting a real device from
`onecontrol devices` — device addresses can change between sessions, so prefer
the names it lists over a hard-coded `0xNN`.

**"no session ack" from a device that's clearly alive.** The
tool picks an unused CAN address for itself instead of announcing a claim,
because announcing one stops the device session from ever opening (why is still
unknown). If you hit this anyway, name an address yourself:

```sh
onecontrol --src 0xb0 off "hutch light"    # any address no device is using
onecontrol devices                         # the addresses already taken
```

`--claim` re-enables the announced claim if you want to experiment with it.

**A command is acknowledged but nothing happens.** `ok: session open` only means
that the device talks to the tool; a wrong command shape is accepted and ignored.
`ok: confirmed` means that the device's own status shows the new state, and
`still reports` that it doesn't. Generators, movers and animations have no status
the tool can read: check those by eye.

**Can't find the gateway.** On some coaches the gateway sits on a different IP
subnet than the one your laptop is given, so it isn't directly reachable. The
tool can add the needed network route for you:

```sh
onecontrol discover --fix     # adds an on-link route (asks for sudo), re-probes
```

This needs NetworkManager (`nmcli` / `ip`), i.e. a typical Linux desktop.

**You want to stay on Starlink (or another router) instead of joining `MyRV_*`.**
If your coach router is wired behind a second router, you can keep your laptop on
that network — internet and all — and still reach the coach. It takes a routing
change on both machines, scripted here:

```sh
./scripts/rv-lan-access.sh up             # apply; re-run after a coach-router reboot
./scripts/rv-lan-access.sh install-hook   # survive WiFi reconnects
./scripts/rv-lan-access.sh status         # check both halves
./scripts/rv-lan-access.sh down           # revert
./scripts/rv-lan-access.sh uninstall-hook # if you installed the hook
```

Expect to edit the addresses at the top of the script (or
`~/.config/onecontrol/lan-access.conf`) — it was worked out against one specific
coach router. **[docs/NETWORKING.md](docs/NETWORKING.md)** explains why the
obvious fixes don't work, what to change, and how to diagnose your own setup.
Read it before running the script: it touches your coach router's LAN settings,
and it can also explain why the phone app stops working when the other router is
powered on.

## Use as a library

The crate is usable from Rust directly (`Client::connect`, `open_session`,
`send_command`, …). See
the API docs on [docs.rs](https://docs.rs/rv-onecontrol) and
[Technical details](#technical-details).

## Technical details

How the protocol works, the transport, what's confirmed versus inferred, and how
to extend it (more devices, or the MyRvLink generation) live in
**[docs/TECHNICAL.md](docs/TECHNICAL.md)**.

Reaching the gateway from a different network — the `192.168.1.1` collision, and
the routing that resolves it — is in
**[docs/NETWORKING.md](docs/NETWORKING.md)**.

## Prior art

- [rperciaccante/HomeAssistant_OneControl_Discovery](https://github.com/rperciaccante/HomeAssistant_OneControl_Discovery)
  — Node-RED flows for the *cloud-bridge* generation of gateways (the bridge ran
  OpenHAB). A different transport from the local-WiFi model this crate targets.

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

Provided "as is", without warranty, under the license below. This actuates real
RV hardware; use it at your own risk.

## License

Licensed under either of

- MIT license ([LICENSE-MIT](LICENSE-MIT) or <https://opensource.org/licenses/MIT>)
- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE) or
  <https://www.apache.org/licenses/LICENSE-2.0>)

at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted
for inclusion in this crate by you, as defined in the Apache-2.0 license, shall
be dual-licensed as above, without any additional terms or conditions.
