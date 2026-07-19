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

## Install / build

```sh
cargo build --release
# binary at target/release/onecontrol
```

## CLI usage

```sh
# See exactly what would be sent, without connecting:
onecontrol --dry-run on lights
#   light-ch1 on -> 00440180d66702838000
#   light-ch2 on -> 00440180d6700283b000

# Control a coach on the default gateway (192.168.1.1:6969):
onecontrol on pump
onecontrol off heater
onecontrol --addr 192.168.1.1:6969 on lights

# Target a device id you discovered yourself:
onecontrol on 0x4d

# Watch the live decoded payload stream (great for discovering your coach's ids):
onecontrol monitor --secs 20

# Send an arbitrary MyRvLink payload; CRC + COBS framing added for you:
onecontrol raw 0180d6d40083
```

Device names: `lights`, `light1`, `light2`, `pump`, `heater`, or any `0xNN` /
decimal id.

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
2. Run `onecontrol monitor --secs 60` and, while it runs, toggle things in the
   OneControl app.
3. Look for decoded payloads `01 80 <tableId> <device-id> 00 <state>` where
   `<state>` is `83`(on)/`80`(off). Feed the ids back in via `onecontrol on 0xNN`.
   If your `<tableId>` isn't `0xd6`, set `protocol::DEFAULT_DEVICE_TABLE_ID`.

The `analysis/` directory has the pure-Python scripts used to do exactly this
against a decrypted capture (`cobs_decode.py` is the transport decoder).

## Confidence & caveats

| Piece                                        | Confidence | Basis |
|----------------------------------------------|-----------|-------|
| Transport = TCP 6969 on the MyRV AP          | High      | Capture |
| COBS framing + CRC-8 (seed `0x55`)           | High      | Ported from decompiled app; decodes 901/901 payloads, reproduces every frame |
| On/off payload `01 80 d6 <id> 00 <83/80>`    | High      | 8 frames map exactly to the 6 app actions |
| Device ids `0x67/0x70/0xd4/0x4d`             | Medium    | Correct for the captured coach; yours may differ |
| `DeviceTableId 0xd6` stable across reconnects | Medium   | It's the loaded-table id; reassigned when the table reloads |
| No auth/pairing needed before commands       | Medium    | The captured app just opened TCP and talked |

If synthesized commands are ignored by your gateway, the most likely culprit is
the **`DeviceTableId`** (`0xd6`) differing on your coach or after a table reload.
Capture your own session with `monitor`, read it out of a real payload, and set
`protocol::DEFAULT_DEVICE_TABLE_ID`. Dimming, awnings, slides, tank levels and
status decoding are **not** implemented yet — the command types exist in the app
(see `docs/APP-INTERNALS.md`) but aren't ported.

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

## License

MIT
