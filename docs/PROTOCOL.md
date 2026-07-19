# OneControl / MyRV local WiFi protocol — capture notes

Working notes from reverse-engineering the gateway protocol out of a single
Wi-Fi packet capture. The capture recorded: launching the app, then from the app
turning lights on and off, the water pump on and off, and the water heater off
and on again.

> **Note:** the framing/checksum described below were later confirmed and
> superseded by decompiling the official app — the transport is a custom **COBS**
> variant with a **CRC-8** (seed `0x55`) trailer. See `APP-INTERNALS.md` for the
> authoritative spec (and `src/cobs.rs` / `src/crc.rs` for the implementation).
> This file is kept as the capture-derived analysis and the device/telemetry
> object model, which remain accurate.

## Capture & decryption

- Source: `onecontrol_lights_onoff_waterpump_onoff_waterheater_onoff.pcapng`,
  an 802.11 monitor-mode capture (radiotap), ~83k frames over 165 s.
- The coach broadcasts SSID **`MyRV_20218F1191800116`**, BSSID
  `00:e0:61:50:73:cd`. The link is **WPA-encrypted**; the capture contains the
  full EAPOL 4-way handshake, so it decrypts with the PSK:

  ```sh
  editcap -F pcap in.pcapng in.pcap
  airdecap-ng -p '<wifi-psk>' -e 'MyRV_20218F1191800116' in.pcap
  # -> in-dec.pcap  (20,753 WPA frames decrypted)
  ```

## Network topology

- Phone: `192.168.0.106` (DHCP from the AP).
- AP / router: `192.168.0.2` (`00:e0:61:50:73:cd`), also the DNS server.
- **OneControl gateway: `192.168.1.1`**, reached on a second subnet.
- The app opens **one** TCP connection `phone:36516 → 192.168.1.1:6969` and keeps
  it open for the whole session (one SYN, then ~20k data segments). All control
  and telemetry rides this one socket.

## Framing

The byte stream is a sequence of frames delimited by `0x00`. On the wire each
frame is bracketed on both sides, so the app's output looks like:

```
00 <frame> 00 00 <frame> 00 00 <frame> 00 …
```

Observed frames never contain an internal `0x00`, which is why a plain
split-on-`0x00` recovers them cleanly. Whether the gateway escapes payload
`0x00` bytes (e.g. COBS) could not be determined — no frame that needed it
appeared. `frame::encode` refuses to emit a frame containing `0x00` rather than
risk a mis-parse.

Each frame's first byte looks like an opcode; the high nibble and a following
length-ish byte recur (`4301`, `4108`, `4308`, `c304`, `4003`, `4708`, `4502`…).
These carry the continuous bridged-bus telemetry (thousands per session) and are
not decoded here.

## The connect / keepalive burst

Right after connecting, and then every ~2–3 s, the app repeats this 5-frame
burst (subscription/keepalive):

```
4301063501d5
41084135081c46e33440754789
43080235432e351681020163
c3040135400160
400303359a
```

Replaying it keeps status flowing. It is not required just to send a one-off
command. Captured verbatim in `protocol::KEEPALIVE_FRAMES`.

## Device set-state command (`44 01`)

Eight `4401` frames appear in the capture, and their timing lines up exactly
with the six app actions:

| time (UTC)   | frame              | device id | state    | action        |
|--------------|--------------------|-----------|----------|---------------|
| 20:28:07.671 | `440180d667028380` | `0x67`    | `83` on  | lights on     |
| 20:28:07.891 | `440180d6700283b0` | `0x70`    | `83` on  | lights on     |
| 20:28:15.134 | `440180d667028062` | `0x67`    | `80` off | lights off    |
| 20:28:15.536 | `440180d670028052` | `0x70`    | `80` off | lights off    |
| 20:28:43.839 | `440180d6d40283d8` | `0xd4`    | `83` on  | water pump on |
| 20:28:45.410 | `440180d6d402803a` | `0xd4`    | `80` off | water pump off|
| 20:28:50.071 | `440180d64d02809c` | `0x4d`    | `80` off | water heater off |
| 20:28:57.641 | `440180d64d02837e` | `0x4d`    | `83` on  | water heater on |

Structure:

```
44 01 80 d6 <id> 02 <state> <crc8>
```

- `44 01` — opcode / subtype for "set output".
- `80 d6` — a 2-byte handle. Constant across this session. **Possibly assigned
  per session** during the `4506`/`4408` device-discovery exchange the app runs
  when a control screen opens (those frames burst right before the first
  command). Unverified across reconnects — the main risk for synthesized frames.
- `<id>` — device: `0x67`/`0x70` lights, `0xd4` pump, `0x4d` heater.
- `02` — constant; likely a value-length or "boolean output" tag.
- `<state>` — `0x83` on, `0x80` off. (Only two values seen; dimming untested.)
- `<crc8>` — see below.

## Checksum

The trailer is a **CRC-8** recovered by brute force over the eight command
frames. Parameters that reproduce every sample:

- polynomial `0x31` (Dallas/Maxim family), **reflected** input and output,
- computed over the **whole frame** including the constant `44 01 80 d6` header,
- with `init = 0x9B`, `xorout = 0x00`.

(Because the 4-byte header is constant, several `(init, xorout)` pairs fit; the
above is the parameterization used in `crc.rs`. Equivalent to CRC-8/Maxim with
the header folded into the init.) All eight CRCs are asserted in
`tests/protocol.rs`.

## Device enumeration & object model

**Does the app get human-readable device names? No — not over the local bus.**
It enumerates the coach by **module part number** and by a **1-byte object id**,
and applies friendly labels client-side (or from the cloud API).

### Part-number inventory (`4408` GW→PHONE)

The gateway reports each installed module as an ASCII **Lippert part number**:

```
44 08 <handle> <handle> "5G21447-B" 01 <crc>
                        └── ASCII ──┘
```

Part numbers seen in the reference capture: `5G20205-H`, `5G21377-D`,
`5G21246-B`, `5G22895-E`, `5G17727-H`, `5G17723-J`, `5G21447-B`. The phone also
registers itself, as the string `Pixel 7`. A separate text field exists
(`4308 … 879c`) carrying a fixed-width label, but it was **blank/spaces** here —
so functional names like "Grey Tank" or "Water Pump" are **not** transmitted;
the app maps part numbers / object ids to labels itself.

### Cloud is optional

The app issued 36 DNS lookups for `oc-api-p01.lci1.com` but **never opened a TCP
connection to it** (the only TCP SYNs were to the gateway `:6969` and a DoT
resolver). No internet was reachable through the coach AP, and everything —
enumeration, status, control — worked purely locally. So the cloud API is not
required for local control.

### Object ids are shared between commands and status

The same 1-byte id used to *command* a device (`44 01 … <id> …`) is the key the
gateway uses to *report* it. Status reports look like `<op> 03 <id> <value…>
<crc>`:

| opcode | meaning (inferred)        | example                              |
|--------|---------------------------|--------------------------------------|
| `0501` | level (0–100 %) / on-off  | `05 01 03 27 64 <crc>` → obj `0x27` = `0x64` = **100 %** |
| `c304` | presence/status flag      | `c3 04 01 <id> 40 01 <crc>` (~35 objects) |
| `4301` | presence/status flag      | `43 01 03 <id> 01 <crc>` |
| `4305` | analog reading            | `43 05 03 3d 05 0d 15 33 02 <crc>` (`0x0d` = 13 → battery volts) |

Decoded from the reference capture (matches the coach's real state):

| object id | reads              | is                       |
|-----------|--------------------|--------------------------|
| `0x27`    | `0501` → `0x64` (100 %) | a **full** tank (grey or black 2) |
| `0x60`    | `0501` → `0x64` (100 %) | a **full** tank (grey or black 2) |
| `0x67`    | `0501` → `0x01` when on | light channel (command id) |
| `0x70`    | `0501` → `0x01` when on | light channel (command id) |
| `0x4d`    | `0501` → `0x01`         | water heater (command id)|
| `0xd4`    | `0501` → `0x01` when on | water pump (command id)  |
| `0x3d`    | `4305` → `…0d…` (13 V)   | battery / DC source      |

**Tank level is a percentage, `0x00`–`0x64` (0–100 %).** Both full tanks read
exactly `0x64`. The coarse stepping seen in the app is the *sender's*
resolution, not the wire format: a 3-segment tank (fresh water / grey / black
waste) reports `0 / 33 / 66 / 100`, and a finer sender like the fuel gauge
(~9 segments) reports `0 / 11 / 22 / … / 100`. Either way "full" is `0x64` and
"empty" is `0x00`.

**The `0` readings (empty fresh / fuel / black tanks) do not survive a naive
decode**, precisely because the level byte is then `0x00` — the frame delimiter.
`05 01 03 <id> 00 …` gets fragmented by a plain split-on-`0x00`. The stream
re-syncs at the next delimiter (which is why commands far downstream still
decode), but a correct decoder must handle a `0x00` *value* — the protocol
either escapes it or the reader must be delimiter-aware per field. This is the
concrete case behind the `frame` module's escaping caveat, and it is the main
thing to solve before tank telemetry can be read reliably.

## Not yet decoded

- Exact scaling of the battery/analog readings (`4305`) — `0x0d` = 13 V integer
  is visible; the fractional part / units need a couple more reference points.
- Mapping object ids ↔ part numbers ↔ friendly labels (needs the app's own
  table or the cloud API response).
- Reliable read of `0x00`-valued sensors (empty tanks) — see above.
- Slides, jacks, HVAC, temperatures (RGB, awning, leveler, dimming now decoded —
  see the second-capture section below).

**Resolved by the second capture** (see below): `80 d6` is **per-session** (byte 3
is a session bus id) but **derivable** from the broadcast status-bus + 2; RGB
color/rainbow control; the leveler devices; dimming/awning "hold" commands; and
the part-number device table.

## Reproducing the analysis

`analysis/` contains the pure-Python (stdlib-only) scripts used here:

- `parse.py` — dump TCP payloads on port 6969 from the decrypted pcap.
- `frames.py` — reassemble the stream, split on `0x00`, tally opcodes, list rare
  (command-candidate) frames.
- `timeline.py` — chronological command-frame timeline with telemetry context.
- `crc.py` — brute-force the CRC parameters against the 8 command frames.

Point their `PATH` constant at your decrypted `*-dec.pcap`.

---

## Second capture — RGB, leveler, dimming, and the per-session bus id

Source: `dump-lvler-info-manual-retract-awning-side-dim-led-rainbow-yellow-solid-purple-brightness100.pcapng`
(same coach/SSID, decrypted the same way). Actions performed: open the Level-Up
**leveler** in info then manual mode (no actual leveling), retract an **awning**,
**dim** the ambient LEDs (~90 %), enable **rainbow** on the accent light, back to
**solid** (kept the last rainbow color, amber), set a **purple**, brightness 100.

This capture generalized the command frame and answered the biggest open
question ("is `80 d6` per-session?" — **yes**).

### General command layout

Every phone→gateway command is:

```
<vlen> <flag> <bus> <device-id> 0x00 <value…>
 │      │      │     │           │    └ exactly <vlen> value bytes
 │      │      │     │           └ constant separator
 │      │      │     └ device/circuit id
 │      │      └ session bus id (see below)
 │      └ flag byte: 0x80 (first capture) / 0x81 (this capture)
 └ number of value bytes after the separator
```

- **`vlen` = value length.** on/off → `01` (one state byte); RGB → `08` (eight
  value bytes). This is what made `01 80 d6 …` look like a fixed prefix — the
  `01` was just "one value byte."
- on/off value: `0x83` (on) / `0x80` (off), as before.

### The bus id (byte 3) is per-session — and derivable

Byte 3 was `0xd6` in the first capture and `0x2a` in this one; it is reassigned
each session. It is **not** the gateway's device id and not otherwise constant.
But the gateway continuously broadcasts per-device status in a sibling frame
family:

```
<len> <0x80|0x81> <status-bus> <device> <0x11|0x31> 0x00 <val…>
```

and, verified across **both** captures, the command bus id equals the
**status-bus + 2**:

| capture | status-bus (broadcast) | command bus (byte 3) |
|---------|------------------------|----------------------|
| first   | `0xd4`                 | `0xd6`               |
| second  | `0x28`                 | `0x2a`               |

A client learns it passively within ~2 s of connecting by taking the most
common `status-bus` and adding 2. Implemented in
`Client::discover_bus_id`; the CLI auto-detects it for every command.
(The parallel `0x11`/`0x31` marker distinguishes analog vs. digital status; a
third channel with byte 3 `0x4a`/`0x35` carries metadata/analog and is skipped.)

### RGB lights (`ActionRgb`) — verified

The accent light is device **`0xa6`**. A color command carries eight value bytes:

```
08 <flag> <bus> a6 00  <mode> <R> <G> <B> <t0> <t1> <t2> <t3>
                        │      └───────┘   └─────────────┘
                        │      color        animation/trailing state
                        └ 0x01 = solid, 0x08 = rainbow
```

Confirmed input→output against telemetry echoes (`08 03 a6 <mode> <RGB> …`):

| command payload                    | resulting telemetry           | color        |
|------------------------------------|-------------------------------|--------------|
| `08 81 2a a6 00 01 eb99f7 00000000`| `08 03 a6 01 eb99f7 …`         | light purple |
| `08 81 2a a6 00 08 000000 0002ee00`| `08 03 a6 08 <sweeping> …`     | rainbow      |
| `08 81 2a a6 00 01 a15e00 0002ee00`| `08 03 a6 01 a15e00 …`         | amber        |

- **Solid** uses `mode 0x01`; a clean set uses all-zero trailing.
- **Rainbow** uses `mode 0x08`; during it the telemetry `RGB` sweeps hue while
  the trailing `00 02 ee 00` (animation config) stays. "Back to solid" freezes
  whatever hue was showing (here amber `a15e00`).

Implemented as `set_rgb_wire` / `set_rainbow_wire`, pinned in `tests/protocol.rs`.

**Brightness / on / off.** No absolute-brightness command was ever seen on the
wire for the RGB light: the owner's LED-dim and final brightness/purple actions
fell in the part of the capture the wireless monitor dropped (391 bad CCMP
frames). For a colorable light, brightness *is* scaling the RGB output, so the
CLI implements `set <id> 0-100` by scaling the current color (hue-preserving,
absolute), `on` by re-asserting the color, and `off` by setting `000000`. The
decompiled app confirms the field semantics (`RgbLightMode` 1 = solid, 8 =
rainbow; RGB at bytes 6–8; rainbow interval/auto-off in bytes 7–8) but its BLE
`MyRvLinkCommand` framing differs from the TCP wire, so the wire capture stays
authoritative for the exact bytes.

### The Level-Up leveler — devices `0x9c` and `0xe1`

Opening the leveler screen makes the gateway **mirror the panel's LCD** as text
on device **`0x9c`** (frames `08 87 9c 00 <addr> <chars…>`, a scrolling display
buffer). Reassembled, it reproduces the physical panel exactly and matched the
owner's live readings:

```
Front/Rear: +0.2    Side/Side:  +0.0    Jacks down
PSI switch closed   Voltage / Angle     MANUAL MODE   IDS-CAN
Auto Retract        Manual  Info
```

Device **`0xe1`** carries the numeric leveler telemetry (two 16-bit fields that
tracked together as the unit moved in manual mode); exact angle scaling TBD. A
separate `03 81 <bus> e7 00 <2 bytes>` stream (values `02`/`04`/`05` = the
movement enum below) is the leveler's manual-mode jog.

### Movement — awnings (held commands), devices `0xf4` and `0xe9`

The two patio awnings (main `0xf4`, side `0xe9`) are **held** commands: the motor
runs only while the phone keeps sending frames, and the gateway stops it within
~1 s of them ceasing (a dead-man's switch). Each ~0.5 s tick sends two frames —
a **move** on the command bus and a **keepalive** on the transaction bus
(command bus − 2) — bracketed by a begin/commit/end handshake. Retracting one
awning (verified, `bus 0x2a`, code `0x04`):

```
begin      02 81 28 f4 42 00 04
commit     06 81 28 f4 43 00 04 <4-byte client token>   (token content unvalidated)
… every ~0.5 s while held …
keepalive  02 81 28 f4 44 00 04
move       01 81 2a f4 00 04
… release …
stop       01 81 2a f4 00 00
end        02 81 28 f4 45 00 04
```

The code byte `0x04` is the app's `RvLinkMovementCommand` (`Stop=0, Forward=2,
Reverse=3, HomeReset=4, AutoForward=5`) — retract = `HomeReset`. **Only retract
(`in`) was captured**; extend (`out`) is inferred as `Forward` (`0x02`) and is
unconfirmed, so the CLI gates `out` behind `--yes`. Both frame families and the
bus−2 rule are pinned in `tests/protocol.rs`; implemented as
`movement_*_wire` / `Client::run_movement` and the `awning` CLI command.

### Device table with part numbers (finally captured)

This session's metadata stream did include the device table: frames
`08 8X <id> 4a 00 <ascii part-number>` map each device id to a Lippert part
number (the friendly-name source still needs the app's part→label table):

| part number | device ids (this coach) |
|-------------|-------------------------|
| `17723-J`   | 09, 65, 75, a5, c1, d1, d9, f9 |
| `21447-B`   | 05, 35, 51, 59, 6d, 81, dd, e5, fd |
| `21377-D`   | 19, 2d, 3d, 95, 99, e1 |
| `22895-E`   | f1, f5 |
| `21246-B` / `17727-H` / `20205-H` | 9d / a9 (multi-record) |

`analysis/` script `newcap*.py` (in the scratchpad) reproduces all of the above
from the decrypted second capture.
