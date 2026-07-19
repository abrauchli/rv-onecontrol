# Reverse-engineering status & continuation notes

Working handoff for picking this back up in a later session. `PROTOCOL.md` is
the reference spec; this file is the "where we are / what's next" log.

_Last updated: 2026-07-18 (second capture: RGB / leveler / bus id)._

## TL;DR

We decrypted two Wi-Fi captures of the OneControl/MyRV app driving a coach and
recovered enough to **control lights, water pump, water heater, and RGB accent
lights (solid color + rainbow)** from a PC (implemented + tested in this crate).
The command frame is fully generalized (`<vlen> <flag> <bus> <id> 00 <value>`),
and the once-mysterious byte 3 (`0xd6`/`0x2a`) is confirmed **per-session but
auto-derivable** as *broadcast-status-bus + 2* — so synthesized commands can now
target the right bus without guessing. The **leveler** is device `0x9c` (mirrors
the panel LCD as text) + `0xe1` (numeric tilt). See the second-capture section
of `PROTOCOL.md` for the full write-up.

### Still open

- Live end-to-end test of synthesized commands (owner-side; the coach net has no
  internet). Highest-value next step: confirm `onecontrol color 0xa6 <rrggbb>`
  actually changes the light.
- Awning **extend** (`out`) — only retract (`in`, code `0x04`) was captured;
  extend is inferred as `Forward` (`0x02`) and gated behind `--yes`. Capture an
  extend to confirm.
- Part-number → friendly-label table (we now have id → part number).
- Leveler angle scaling for `0xe1`; slides/HVAC not yet seen.
- Reliable read of `0x00`-valued sensors (empty tanks) — framing detail.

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
- **Subscription/keepalive traffic**: the phone repeats a small burst every
  ~2–3 s (the `Crli*` live-telemetry subscription channel, per the decompile).
  Not required just to send a one-off command, so the crate no longer replays it.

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

**Update (decompile done)**: `ilspycmd` was installed and the key assemblies
decompiled. The **transport is fully solved** — a custom COBS variant + CRC-8
(seed `0x55`), ported to `src/cobs.rs` + `src/crc.rs`, verified by decoding the
whole capture (901 payloads, 100 % CRC-valid) and re-encoding to the exact wire
bytes. The crate now uses the real transport. See `APP-INTERNALS.md`.

## Resolved by the decompile

- **`0x00`-valued payloads** (old blocker #1): the transport **is** COBS (a
  custom `numDataBits=6` zero-run-packing variant), so an embedded `0x00` — e.g.
  an empty tank — is encoded, not lost. Our earlier "not COBS" call was wrong;
  the code byte is not the first payload byte. Status decoding is unblocked.
- **The `80 d6` handle** (old blocker #2): `0xd6` is the `DeviceTableId` from the
  loaded device table (`protocol::DEFAULT_DEVICE_TABLE_ID`); `0x01 80` is a
  message-class/flag prefix. Stable per table; reassigned on table reload.
- **id ↔ label mapping** (old blocker #3): devices carry a `CanFunctionName`
  enum (`FUNCTION_NAME` in `IDS.Core.IDS_CAN.Descriptors`, e.g. `WATER_PUMP=5`,
  `FRESH_TANK=67`, `GREY_TANK=68`, `BLACK_TANK=69`, `FUEL_TANK=70`, `BATTERY=255`)
  the app localizes. The `5G…` string is `CanSoftwarePartNumber`.

## Open questions (remaining)

1. **Device-table record byte layout** — to parse the `GetDevices` enumeration
   and build a live id→`FunctionName`→label map on our side. The `Can*Index`
   constants are in `OneControl.Direct.MyRvLink.dll`.
2. **`ActionDimmable` / `ActionMovement` / `ActionHvac` payloads** — to control
   dimming, slides/awnings/jacks, and climate (command types 67/65/69).
3. **`DeviceTableId` refresh** — how the app gets/updates it from `GetDevices`,
   to stay robust across table reloads.
4. **Auth/pairing** — the captured app just opened TCP and talked; only one
   already-provisioned session was seen.

## Telemetry decoded + `status` CLI (2026-07-18)

Decoded the gateway→phone telemetry from the capture (all COBS/CRC-valid) and
shipped a human-friendly `status`/`list` CLI (`src/status.rs`):

- **Device value**: `01 03 <id> <val>` — switches report `0`/`1`; tanks/sensors
  report a **percentage 0–100** (both full tanks read `0x64`). A fuel tank at
  22 % will read `01 03 <id> 0x16`.
- **Analog/battery**: `05 03 <id> 00 <hi> <lo> …` → `u16(hi,lo)/256` volts
  (battery ≈ 13.2 V).

`status` groups these into Tanks (with bars) / Power / Switches; `list` dumps
every id+value for discovery; `--name 0xNN=Label` labels devices. **Not yet
field-tested** (capture network had no internet). The one thing still needing
the device table is automatic id→name/kind for *unknown* ids — currently a
built-in map (from the capture) + a value heuristic + `--name`.

## Next steps to unblock

- [ ] Parse the device table (`GetDevices` record layout / `Can*Index` in
      `OneControl.Direct.MyRvLink.dll`) to auto-map id→`FunctionName`→label/kind,
      removing the heuristic and the need for `--name`.
- [ ] Read the `ActionDimmable`/`ActionMovement`/`ActionHvac` `Encode()` methods
      and add those commands to `protocol.rs`.
- [ ] Capture a `monitor` session with a tank at **33 % or 66 %** to confirm the
      percentage model live on the coach.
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
