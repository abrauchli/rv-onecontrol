# Reverse-engineering status & continuation notes

Working handoff for picking this back up in a later session. `PROTOCOL.md` is
the reference spec; this file is the "where we are / what's next" log.

_Last updated: 2026-07-18._

## TL;DR

We decrypted one Wi-Fi capture of the OneControl/MyRV app driving a coach and
recovered enough to **control lights, water pump, and water heater** from a PC
(implemented + tested in this crate). Device **enumeration** and **status/
telemetry** are understood structurally but not fully decoded — the main blocker
is a `0x00`-in-payload framing detail (see Open questions).

## Source material

- Capture: `onecontrol_lights_onoff_waterpump_onoff_waterheater_onoff.pcapng`
  (802.11 monitor mode, ~83k frames, 165 s). **Not** committed (gitignored).
  Action sequence performed while capturing: app launch → lights on/off →
  water pump on/off → water heater off/on.
- Coach AP: SSID `MyRV_20218F1191800116`, BSSID `00:e0:61:50:73:cd`.
- WPA-encrypted; the capture has the full EAPOL handshake, so it decrypts with
  the network PSK (kept out of the repo). Decrypt recipe:
  ```sh
  editcap -F pcap in.pcapng in.pcap
  airdecap-ng -p '<wifi-psk>' -e 'MyRV_20218F1191800116' in.pcap   # -> in-dec.pcap
  ```
- Ground truth reported by the owner at capture time (for correlating status):
  battery ≈ 13.3 V constant; **grey** and **black-2** tanks full; **fresh**,
  **fuel**, and **black** tanks at 0. App displays waste/water tanks in ~33 %
  steps and fuel in ~11 % steps.

## Environment / tooling notes

- Build: `cargo` is at `~/.cargo/bin` (not always on `PATH`; `source ~/.cargo/env`).
  `cargo test` covers the recovered command bytes + CRC.
- No `tshark`/`wireshark` GUI and no passwordless sudo to install them.
  `tcpdump`, `editcap`, `aircrack-ng`/`airdecap-ng`, and `capinfos` are present.
- Analysis is done with stdlib-only Python scripts in `analysis/` (point each
  script's `PATH` constant at your `*-dec.pcap`). Do **not** name a script
  `enum.py` — it shadows the stdlib and breaks `re`.

## What's confirmed (high confidence)

- **Transport**: single long-lived TCP connection to the gateway
  `192.168.1.1:6969`. No cloud, no BLE in this path.
- **Framing**: `0x00`-delimited; on the wire each frame is bracketed
  `00 <frame> 00`. Implemented in `frame.rs`.
- **CRC**: reflected CRC-8, poly `0x31`, over the whole frame; params in
  `crc.rs`, pinned by tests.
- **Command** (`set output`): `44 01 80 d6 <id> 02 <state> <crc>`,
  `state` = `0x83` on / `0x80` off. All 8 captured command frames are
  reproduced byte-for-byte by `protocol::set_state_frame` (see
  `tests/protocol.rs`).
- **Object ids** (shared by command *and* status):
  `0x67` + `0x70` = the two light channels, `0xd4` = water pump,
  `0x4d` = water heater.
- **Enumeration**: gateway lists modules by **Lippert part number** ASCII in
  `4408` frames (`5G21377-D`, `5G21447-B`, `5G17723-J`, …). No friendly names on
  the bus; the phone registers as `Pixel 7`.
- **Cloud optional**: app did 36 DNS lookups for `oc-api-p01.lci1.com` but never
  connected (no internet via the AP). Everything worked locally.
- **Tank level model**: `0501` reports level as **0–100 %** (`0x00`–`0x64`).
  Both full tanks read `0x64`. App stepping = sender resolution
  (3-segment → 0/33/66/100, 9-segment fuel → 0/11/…/100).

## What's partially understood

- **Status opcodes**: `0501` (level/state), `c304` and `4301` (presence/status
  flags, values `40 01` / `01` across ~35 object ids), `4305` (analog).
  Structure known; exact semantics per opcode not fully nailed.
- **Battery/analog** (`4305`): `0x0d` = 13 (integer volts) is visible in the
  stable stream; the fractional part and units are not yet derived.
- **Connect/keepalive burst**: 5 frames the app repeats every ~2–3 s, captured
  verbatim in `protocol::KEEPALIVE_FRAMES`. Purpose (subscribe vs heartbeat)
  assumed, not proven.

## Major update: the official app is a readable spec (2026-07-18)

Pulled OneControl 6.6.2 (`com.lci1.one`) off the phone via adb and statically
analyzed it — see `APP-INTERNALS.md`. It's a **.NET MAUI** app; the protocol is
**IDS-CAN bridged to TCP, "MyRvLink"** (`OneControl.Direct.MyRvLink.dll`,
`IDS.Core.IDS_CAN.dll`). This **answers the enumeration question**: devices are a
structured **Device Table**; each record has `CanFunctionName` (a friendly-label
enum: `GREY_WATER_TANK`, `WATER_PUMP`, `ELECTRIC_WATER_HEATER`, `DIMMABLE_LIGHT`,
`BATTERY_VOLTAGE`, …), `CanSoftwarePartNumber` (the `5G…` string), `CanCircuitId`
(our command `<id>`), etc. Friendly names are the app localizing that enum, not
free text on the wire. The C# also confirms our command frame and shows CRC-32 is
used for a *different* (block/firmware) message class than our CRC-8 commands.

**This changes strategy**: decompiling the assemblies beats black-box capture
work for the remaining unknowns. No `dotnet`/`mono`/`ilspy` on this box, so only
metadata/string extraction was done here; full decompile is the next step.

## Open questions / blockers (priority order)

1. **`0x00`-valued payloads / escaping.** The empty tanks (level `0x00`) collide
   with the frame delimiter, so `05 01 03 <id> 00 …` fragments under a naive
   split. Stream re-syncs at the next delimiter, so it hasn't hurt command
   decoding, but **reliable status reading is blocked until we know how the
   gateway represents an embedded `0x00`** (escape scheme? min value? per-field
   length?). Highest-value thing to resolve. Not COBS — command frames' first
   byte is real data and the CRC validates, which rules out standard COBS.
2. **Is the `80 d6` control handle static or per-session?** It may be assigned
   during the `4506`/`4408` discovery burst the app runs when a control screen
   opens. If synthesized commands are ignored after reconnect, this is the prime
   suspect. `protocol::CONTROL_HANDLE` is the knob.
3. **Object-id ↔ part-number ↔ friendly-label mapping.** Needs either the app's
   built-in table (decompile) or the cloud API response from
   `oc-api-p01.lci1.com`.
4. **Whether any auth/pairing precedes commands.** The captured app just opened
   TCP and talked, but we've only seen one already-provisioned session.

## Next steps to unblock

- [ ] **Decompile the app assemblies** (highest value now). On a box with the
      .NET SDK: run `analysis/extract_dlls.py` on
      `libassemblies.arm64-v8a.blob.so`, then `ilspycmd`/dnSpyEx on
      `OneControl.Direct.MyRvLink.dll` + `IDS.Core.IDS_CAN[.Descriptors].dll`.
      Extract: the `FunctionName`/`CanDeviceType` enum values (id→label map), the
      device-table record byte layout (`*Index` constants), the command builder
      (confirms the frame, reveals dimming + other device commands), the CRC
      params, and the `80 d6` handle logic (settles Open question #2).
- [ ] Capture a `monitor` session with a tank sitting at **33 % or 66 %**
      (non-zero, non-full). Confirms the percentage model and, crucially, shows
      how a mid-range `0x00`-free value looks vs. how `0`/embedded-zero is
      encoded → cracks Open question #1.
- [ ] Capture **two fresh app connects** (disconnect Wi-Fi, reconnect, reopen a
      control screen each time) and diff the `4506`/`4408` discovery burst and
      the `80 d6` handle across sessions → answers Open question #2.
- [ ] Toggle **dimming** on a light and capture → find the dim-level command
      (only full on/off seen so far).
- [ ] Enumerate **other devices** (awnings, slides, jacks, HVAC) by toggling
      each in the app while monitoring; log new object ids + command frames.
- [ ] Try to reach the cloud API (`oc-api-p01.lci1.com`) from a device with
      internet and capture the label/config JSON → Open question #3.
- [ ] Improve the decoder to be delimiter-aware once #1 is understood, then add
      a `status` subcommand that prints decoded tank %, battery V, and on/off.
- [ ] Consider decompiling the Android app (`com.lci1.one`) for the id→label
      table and to confirm the handshake/handle logic.

## Repo map

- `src/frame.rs` — `0x00` framing + `Decoder` (note the escaping caveat).
- `src/crc.rs` — CRC-8 (poly `0x31`, reflected).
- `src/protocol.rs` — command builder, device ids, keepalive frames, handle.
- `src/client.rs` — blocking TCP client (`set_state`, `monitor`/read, keepalive).
- `src/bin/onecontrol.rs` — CLI: `on`/`off`/`raw`/`monitor`, `--dry-run`.
- `tests/protocol.rs` — pins the 8 captured commands, CRC, framing, decoder.
- `docs/PROTOCOL.md` — full reference spec (framing, command, object model,
  enumeration, telemetry).
- `analysis/*.py` — stdlib-only scripts used for the RE (parse, frames,
  timeline, crc, enumdev, sensors, telemetry).
