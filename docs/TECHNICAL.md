# Technical overview

The developer- and reverse-engineering-facing companion to the
[README](../README.md): how `rv-onecontrol` talks to the gateway, what's
implemented, and how much of it is confirmed. The full, dated protocol write-ups
live alongside this file:

- [`PROTOCOL.md`](PROTOCOL.md) — capture-derived reference spec.
- [`APP-INTERNALS.md`](APP-INTERNALS.md) — what static analysis of the official
  app revealed (IDS-CAN / MyRvLink, the device model).
- [`RE-STATUS.md`](RE-STATUS.md) — what's confirmed, what's open, and the command
  layouts. **Start here** when picking the work back up.
- [`MYRVLINK.md`](MYRVLINK.md) — message layouts of the newer gateway generation,
  which this crate doesn't command yet.
- [`NETWORKING.md`](NETWORKING.md) — reaching the gateway without joining
  `MyRV_*`: the `192.168.1.1` collision when the coach router sits behind another
  router, and the routing that resolves it.

## Transport

OneControl / MyRV coaches expose a WiFi access point named `MyRV_<serial>`. The
app joins it and opens a **single long-lived TCP connection to the gateway on
port 6969** (the reference coach's gateway was at `192.168.1.1`). Commands and
telemetry both ride that one socket — there is **no cloud and no Bluetooth** on
this path; it's all local.

On the wire the stream is a sequence of `0x00`-delimited frames using a custom
**COBS** variant with a **CRC-8** trailer (seed `0x55`). This crate implements
that transport in the [`cobs`] and [`crc`] modules; it decodes the reference
capture's **901 payloads at 100% CRC-valid** and re-encodes them byte-for-byte
(pinned in `tests/protocol.rs`).

## Protocol model (IdsCan)

The supported gateway generation speaks **IDS-CAN bridged over TCP**. Each
message is a single 29-bit CAN frame — `[len][4-byte big-endian CAN-id][data]` —
whose CAN-id packs the message type, our claimed source address, the target
device's address, and an opcode ([`session`] has the codec).

Commanding a device requires opening a short **RemoteControl session** to it
first (a seed→key challenge/response handshake); a command sent without an open
session is silently dropped. The session layer, CAN-id codec, and per-device
command values live in [`session`], [`command`], and [`client`].

Devices identify themselves **passively**: every powered node broadcasts its
identity — address, device type, the app's own friendly name, and MAC — at ~1 Hz.
That is what `onecontrol devices` reads (the [`descriptors`] tables +
`Client::enumerate_devices`), so targeting works by the app's names with no
manual mapping. Addresses can be reassigned between sessions, which is why
targeting by name/MAC is more robust than a fixed id.

**Names are never transmitted.** A device broadcasts a `CanFunctionName`
*ordinal*, and the app resolves it against a bundled table — the 460 entries
transcribed into `descriptors::FUNCTION_NAMES`. Confirmed twice: the reference
capture found no friendly names on the bus (the app made 36 DNS lookups for
`oc-api-p01.lci1.com`, never connected, and still displayed names), and a live
30 s `--raw --subscribe` capture contained no name strings at all. So naming is
fully offline and needs no per-coach configuration.

**`FunctionName == 0` means an unpopulated channel.** Ordinal 0 is the app's own
`UNKNOWN` sentinel: an output on a multi-channel module that was never assigned
a function — a spare tank input, an unwired H-bridge. They still power up and
broadcast. `DeviceInfo::name` therefore treats 0 like an absent name and falls
back to the device type (`DeviceInfo::is_configured` distinguishes them); the
official app hides them outright. Group a coach's devices by MAC and they line
up as the unused outputs of modules whose other channels are named.

**Light state is `08 03 <id> <mode> <a> <b> <c>`.** `mode` is on/off; an off
fixture sends an otherwise all-zero record, so on/off has to be read from that
byte — testing for non-zero colour bytes instead makes every off light vanish
from `status` and also rejects a legitimately single-channel colour like pure
blue. What `a b c` mean depends on the fixture, and only `DeviceType` says
which: an RGB light sends a real triple (`01 7a 7a 7a` = grey), while a
**dimmable repeats its level** as `<level> 00 <level>` (`01 87 00 87`) — read as
colour that renders a magenta the fixture cannot produce. The level is 0–255,
not 0–100 (a lit fixture was observed at `0x87` = 135).

**Telemetry categories come from `DeviceType`, not from the value.** A tank at 0 %
and an off switch are both the byte `0`, so shape-guessing silently files empty
tanks under "Switches". `status` seeds its `Registry` from the live enumeration
(`Registry::learn`) for this reason; the ids in `Registry::default` are from one
reference coach and are only a last resort when enumeration returns nothing.

## Commanding gotchas

Two things silently stop commands from working, both confirmed live:

**Don't broadcast an address claim.** `Client::claim_address` implements the
app's `AddressClaimManager` procedure, but announcing a claim reliably prevents
the RemoteControl session that follows from opening — the seed request is never
answered, for every device, whichever address is claimed. Supplying that *same*
address via `--src`, which skips the claim, succeeds every time. The CLI
therefore takes a free address quietly by default (`--claim` opts back in). The
symptom is indistinguishable from a dead device: "no session ack", while the
target is visibly still broadcasting. Root cause not yet
established — a plausible guess is that the claim triggers bus-wide address
re-arbitration, so the target's address is stale by the time the session opens.

**A dimmable's "off" needs the full 8-byte command.** The bare 1-byte
`[DIM_OFF]` is *accepted* — the session opens and the device answers — but the
fixture does not change. Off must use the same 8-byte shape as on
(`[DIM_OFF, 0, 0, cyc_hi, cyc_lo, cyc_hi, cyc_lo, 0]`). Beware that a session
ack does **not** confirm that the command took effect, and neither does a frame
from the device, which broadcasts about once a second anyway. So the CLI compares
the device's next status with the command (`Client::send_command_confirmed`). Round-tripping does work: `set <light> 30` reads back as `30%`,
which independently confirms the 0–255 level scale.

## What's implemented

| Capability | Notes |
|---|---|
| Relay switches (on/off) | water pump, water heater, step lights, etc.; type 30 as well, type 31 only with `--kind` |
| Dimmable lights | on/off and brightness |
| RGB lights | solid color, rainbow; `on` keeps the color only while the light is lit (an off light reports none) |
| H-bridge movement | awnings/slides/jacks, held with the dead-man protocol; type 33 as well, type 32 is refused |
| Generator | on/off; quiet-hours and auto-start config (PID writes) |
| Network clock | `set-time` broadcasts a TIME message as clock authority |
| Status / telemetry | tank %, battery volts, switch states |

Not yet wired as commands: levelers and HVAC/thermostat (they enumerate fine).

## Confidence & caveats

| Piece | Confidence | Basis |
|---|---|---|
| Transport (TCP 6969, COBS + CRC-8 seed `0x55`) | High | Decompiled; decodes 901/901 capture payloads, re-encodes byte-for-byte |
| IdsCan CAN-frame model + RemoteControl session handshake | High | Decompiled and validated live on the coach |
| Session key (TEA-variant `encrypt`) | High | Session opens against the real device |
| Relay / RGB / dimmable / H-bridge command values | High | Decompiled and live-confirmed (RGB, awning in **and** out, step light, dimmable on/off/level) |
| Type 2 relay (30) and H-bridge (33) commands | Low | Decompiled only; the reference coach has type 1 modules |
| Dimmable off needs the full 8-byte command | High | Live: the 1-byte form is acked and ignored |
| Commanding without an address claim | High | Live: claiming blocks every session; `--src` works. **Why is unknown** |
| Generator on/off, quiet-hours | High | Live-confirmed (also validates the PID-write / Diagnostic-session path) |
| Generator auto-start, `set-time` | Medium | Same code paths as confirmed features; not separately exercised |
| Tank % and switch decoding | High | Live-confirmed against known coach state (empty/⅔/full) |
| Light state (`mode` on/off; dimmable level 0–255) | High | Live: `set … 30` reads back `30%`; off/on observed on real fixtures |
| Battery volts | Medium | Capture-derived; on this coach the volts come from the generator module, not a `BatteryMonitor` |
| Your coach's device addresses/types | Medium | Enumerated live; addresses can reassign between sessions |
| Levelers / HVAC | Not wired | Enumerate, but no command support yet |

**Safety:** this actuates real RV hardware (pumps, heaters, and — on other
addresses — slides, jacks, awnings). Test with a harmless load (a light) first,
and never actuate motorized gear you can't watch.

## Use as a library

The crate is usable directly; see the API docs on
[docs.rs](https://docs.rs/rv-onecontrol).

```rust
use rv_onecontrol::client::{free_address, Client, Survey};
use rv_onecontrol::{command, session::REMOTE_CONTROL};
use std::time::Duration;

let mut c = Client::connect("192.168.1.1:6969")?;

// Every device tells its name and address about once a second.
let mut bus = Survey::default();
c.survey(&mut bus, Duration::from_secs(3), true)?;
let devices = bus.identified();
let pump = devices.iter().find(|d| d.name() == "Water Pump").expect("no pump");

// Devices ignore a command without a session, and open none with an address
// that is already taken.
let src = free_address(&bus.used_addresses()).expect("no free address");
if c.open_session(src, pump.address, REMOTE_CONTROL)? {
    // `relay_type1` fits device type 3; see `command` for other types.
    let state = c.send_command_confirmed(src, pump.address, &command::relay_type1(true))?;
    println!("{state:?}");
    c.close_session(src, pump.address, REMOTE_CONTROL)?;
}
# Ok::<(), std::io::Error>(())
```

## Adding support for more devices — or the MyRvLink generation

To map or command devices the built-ins don't cover:

1. Join your `MyRV_*` WiFi and run `onecontrol devices` — this enumerates the bus
   with the app's own names and types, no toggling needed.
2. To watch the app drive a device, run `onecontrol monitor --secs 60` and toggle
   it in the OneControl app; the tool tallies the live source addresses and
   decodes each command frame.

The `analysis/` directory has the Python scripts used to do this against a
decrypted capture (`cobs_decode.py` is the transport decoder).

**MyRvLink (newer gateways):** the app's other backend uses a different command
grammar, addressing, and framing; this crate detects it (`onecontrol probe`) but
does not command it. Supporting it needs a decrypted IdsCan→MyRvLink capture to
validate against — the decompiled reference tables are in
[`MYRVLINK.md`](MYRVLINK.md).

[`cobs`]: https://docs.rs/rv-onecontrol/latest/rv_onecontrol/cobs/
[`crc`]: https://docs.rs/rv-onecontrol/latest/rv_onecontrol/crc/
[`session`]: https://docs.rs/rv-onecontrol/latest/rv_onecontrol/session/
[`command`]: https://docs.rs/rv-onecontrol/latest/rv_onecontrol/command/
[`client`]: https://docs.rs/rv-onecontrol/latest/rv_onecontrol/client/
[`descriptors`]: https://docs.rs/rv-onecontrol/latest/rv_onecontrol/descriptors/
