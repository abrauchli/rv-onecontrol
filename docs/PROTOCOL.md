# OneControl / MyRV local WiFi protocol — capture notes

Working notes from reverse-engineering the gateway protocol out of a single
Wi-Fi packet capture. The capture recorded: launching the app, then from the app
turning lights on and off, the water pump on and off, and the water heater off
and on again.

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

## Not yet decoded

- Telemetry/status frames (tank levels, on/off state feedback, battery, etc.).
- Dimming levels for lights (only full on/off captured).
- Other devices: awnings, slides, jacks, HVAC, temperatures.
- Whether `80 d6` is stable or per-session (the single biggest open question).
- Any payload `0x00` escaping scheme.

## Reproducing the analysis

`analysis/` contains the pure-Python (stdlib-only) scripts used here:

- `parse.py` — dump TCP payloads on port 6969 from the decrypted pcap.
- `frames.py` — reassemble the stream, split on `0x00`, tally opcodes, list rare
  (command-candidate) frames.
- `timeline.py` — chronological command-frame timeline with telemetry context.
- `crc.py` — brute-force the CRC parameters against the 8 command frames.

Point their `PATH` constant at your decrypted `*-dec.pcap`.
