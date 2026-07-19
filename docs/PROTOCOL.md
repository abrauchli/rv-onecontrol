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
- Dimming levels for lights (only full on/off captured).
- Reliable read of `0x00`-valued sensors (empty tanks) — see above.
- Other devices: awnings, slides, jacks, HVAC, temperatures.
- Whether `80 d6` is stable or per-session (the single biggest open question).

## Reproducing the analysis

`analysis/` contains the pure-Python (stdlib-only) scripts used here:

- `parse.py` — dump TCP payloads on port 6969 from the decrypted pcap.
- `frames.py` — reassemble the stream, split on `0x00`, tally opcodes, list rare
  (command-candidate) frames.
- `timeline.py` — chronological command-frame timeline with telemetry context.
- `crc.py` — brute-force the CRC parameters against the 8 command frames.

Point their `PATH` constant at your decrypted `*-dec.pcap`.
