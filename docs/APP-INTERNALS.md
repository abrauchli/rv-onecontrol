# What the official app reveals (IDS-CAN / MyRvLink)

Findings from static analysis of the official Android app, **OneControl 6.6.2**
(`com.lci1.one`, versionCode `2026052202`), pulled clean from a device over adb.
This answers "does the app enumerate devices and associate them with strings?"
and names the protocol we captured.

> The app's own code is the authoritative spec. Nothing here required running or
> installing it — only reading metadata. The APK/DLLs are proprietary Lippert
> code and are **not** committed to this repo.

> ⚠️ **Superseded in part (2026-07-20) — read `RE-STATUS.md` first.** This file's
> transport/COBS/CRC and device-vocabulary findings are correct. But two later
> corrections overturn claims below: (1) this coach uses the **`OneControl.Direct.
> IdsCan`** backend, **not MyRvLink** — the app has multiple direct backends and
> chose IdsCan for this gateway; the `MyRvLink*` classes are a *different* backend
> (newer gateways). (2) The whole command frame is one **29-bit IDS-CAN frame**:
> the byte this file calls `DeviceTableId` (`0xd6`) is actually part of the CAN-id
> (message-type + our source-address low bits), and the `MyRvLinkCommandType`
> opcode list is the MyRvLink backend's — the IdsCan backend uses `CommandByte`
> in the CAN-id and puts the command value in the payload. See RE-STATUS.md
> "Root cause (2026-07-20)" and `src/session.rs` for the authoritative model.

## The app is .NET MAUI (Xamarin), and it names our protocol

The app is C#/.NET (mono runtime: `libmonosgen-2.0.so`, assemblies packed
LZ4-compressed in `lib/arm64-v8a/libassemblies.arm64-v8a.blob.so`). Extracting
the assembly blob (441 DLLs) surfaces the whole stack by name:

- `IDS.Core.IDS_CAN.dll`, `IDS.Core.IDS_CAN.Descriptors.dll` — the **IDS-CAN**
  protocol and its device/function descriptors. IDS-CAN is Lippert's RV-C-style
  vehicle bus; the gateway bridges it to TCP.
- `OneControl.Direct.IdsCan.dll` — the **IDS-CAN-over-TCP** direct client, and
  **this is the backend our coach actually uses** (`DirectConnectionIdsCan`,
  `IdsCanSession`, `IdsCanCommandRunner`). Corrected 2026-07-19; see RE-STATUS.md.
- `OneControl.Direct.MyRvLink.dll` — the MyRvLink direct client
  (`DirectConnectionMyRvLink`, `MyRvLinkCommand`, `MyRvLinkSessionManager`). A
  **different** backend for newer gateways (MyRvLink v5 over TCP) — *not* what
  this coach speaks, though it shares the device-model semantics below.
- `IDS.Net.Wifi.dll` — the Wi-Fi transport. `IDS.Portable.CAN.dll`,
  `IDS.Portable.LogicalDevices.dll`, `OneControl.Devices.dll` — device model.
- There is also a `MyRvLinkBle` variant (Bluetooth) and an `IdsCanAccessoryBle`
  path — i.e. the same object model runs over BLE on other coaches.

## Yes — devices are enumerated as a structured Device Table

The gateway streams a **Device Table** (and a **Device Metadata Table**), which
the app loads ("Loaded MyRvLink Device Table <n>", keyed by a `TableId` + CRC).
Each device record is a set of typed fields — decoded by these members in
`MyRvLink` (the `*Index` names are byte offsets into the record):

| record field (decoder)          | meaning                                   |
|---------------------------------|-------------------------------------------|
| `CanDeviceType`                 | device class enum                         |
| `CanFunctionName`               | **function enum → the friendly label**    |
| `CanFunctionInstance`           | which instance (tank #1 vs #2, etc.)      |
| `CanDeviceInstance`             | device instance                           |
| `CanCircuitId` / `CircuitNumber`| circuit / output id (our command `<id>`)  |
| `CanSoftwarePartNumber`         | the `5G…` ASCII part number we saw on-wire |
| `CanProductId`, `CanMac`, `CanVersion`, `CanRawDeviceCapability` | identity/caps |

So the **friendly name is not free text on the wire**. Each device reports a
`CanFunctionName` **enum value**, and the app maps that enum to a localized
display string. The `5G…` string we saw in the `4408` frames is the
`CanSoftwarePartNumber` field of the same record.

## The FunctionName catalog (device vocabulary)

`IDS.Core.IDS_CAN.Descriptors.dll` contains the full `FunctionName` enum —
hundreds of values. The ones relevant to this coach:

- Tanks: `FRESH_WATER_TANK`, `GREY_WATER_TANK`, `BLACK_WATER_TANK`,
  `GALLEY_GREY_TANK`, `GALLEY_BLACK_TANK`, `AUXILIARY_FUEL_TANK`,
  `GENERATOR_FUEL_TANK`, `LP_TANK` (+ `_HEATER` variants).
- Water: `WATER_PUMP`, `ELECTRIC_WATER_HEATER`, `GAS_WATER_HEATER`.
- Power: `BATTERY_VOLTAGE`, `AUXILIARY_BATTERY`, `CHASSIS_BATTERY`,
  `DC_BATTERY_MONITOR`, `BATTERY_BANK`.
- Lights: `DIMMABLE_LIGHT`, `CENTRAL_LIGHTS`, plus dozens of named zones
  (`BED_LIGHT`, `GALLEY_LIGHT`, `AWNING_LIGHT_IF_EQUIP`, `EXTERIOR_LIGHT`, …).
- Also present: awnings, slide-outs, jacks/levelers, HVAC/thermostat, generator.

This is the table that turns our captured object ids into names: e.g. the two
tanks reading `0x64` map (via the device table) to `CanFunctionName` values like
`GREY_WATER_TANK` / `BLACK_WATER_TANK`, the pump id `0xd4` to `WATER_PUMP`, the
heater id `0x4d` to `ELECTRIC_WATER_HEATER`, and the light ids `0x67`/`0x70` to
`DIMMABLE_LIGHT` (or a named zone).

## Cross-checks against our capture

- **Command frame**: the captured `44 01 … <id> 02 <state> <crc>` bytes are the
  **COBS-encoded** form of the 6-byte payload `01 80 d6 <id> 00 <state>` (the
  `44`, `02`, and trailing byte are COBS code bytes + CRC, not payload). See the
  Transport section — the ported decoder recovers the payload exactly.
- **Checksums**: our black-box "CRC-8 over the raw frame" was a lucky fit; the
  real checksum is CRC-8 (seed `0x55`) over the *payload*, inside COBS. The
  `CRC-32` (`Crc32`, `Crc32Le`) in the code is a separate checksum for
  block/firmware transfers only.
- **Part numbers**: `CanSoftwarePartNumber` == the `5G…` strings — confirmed.
- **Tank level**: level is a percentage; the app buckets by sender resolution
  (matches the 33 %/11 % stepping) — consistent with our `0501` finding.

## Transport (decompiled — definitive)

The assemblies were decompiled with `ilspycmd`. The transport is
`IDS.Portable.Common.COBS.CobsStream`, used by both the Wi-Fi and BLE paths:

- **Framing: a custom COBS variant**, `CobsEncoder(prependStartFrame: true,
  useCrc: true, frameByte: 0x00, numDataBits: 6)`. It is *not* standard COBS.
  Each code byte packs two counts with `numDataBits = 6`: the low 6 bits are the
  number of literal (non-zero) bytes that follow, and each `0x40` above that is
  one `0x00` byte emitted after them (zero run-length). A frame is `0x00`
  (start) `<code><data>…` `0x00` (end). **This is how a `0x00` sensor value —
  e.g. an empty tank — is carried without colliding with the delimiter**, which
  was our previous open blocker.
- **Trailer: CRC-8**, table-driven, **seed `0x55`**, `crc = TABLE[crc ^ byte]`
  (from `IDS.Portable.Common.Crc8`). The last decoded byte is this CRC over the
  payload. (The `CRC-32` in the code is a *separate* checksum used only for
  block/firmware transfers, not per-frame.)

Ports of both live in this crate: `src/crc.rs` and `src/cobs.rs`. Feeding the
capture's phone→gateway stream through the ported decoder yields **901 payloads,
all CRC-valid**, and re-encoding reproduces every captured wire frame
byte-for-byte (`tests/protocol.rs`, `analysis/cobs_decode.py`).

### Decoded device command

Our captured on/off wire frames decode to a 6-byte payload:

```
01 80 d6 <device-id> 00 <state>        state: 0x83 = on, 0x80 = off (low bit)
```

⚠️ **Reinterpreted (2026-07-20).** This is one IDS-CAN frame, not a
`DeviceTableId`-addressed message. `01` = data length; `80 d6 <device-id> 00` =
the 4-byte big-endian CAN-id (`msg-type COMMAND`, our source address, the target
device's CAN node address, and the opcode = `CommandByte` = `0x00`); `83`/`80` =
the 1-byte data payload. So `0xd6` is *not* a table id — it is
`((src & 0x3F) << 2) | (msgType & 3)` with `src = 0x35`. The
`MyRvLinkCommandType` opcode enum below is the **MyRvLink backend's**; the IdsCan
backend our coach uses carries `CommandByte` in the CAN-id and the command value
in the payload (relay `0x83`/`0x80`, RGB `[mode,R,G,B,…]`, etc.). See
`src/session.rs` / `src/command.rs`.

For reference, the MyRvLink `MyRvLinkCommandType` enum (the *other* backend):
`GetDevices=1`, `GetDevicesMetadata=2`, `ActionSwitch=64`, `ActionMovement=65`,
`ActionDimmable=67`, `ActionRgb=68`, `ActionHvac=69`, `GetFirmwareInformation=96`.

## What's left

Transport, CRC, the CAN/session command model, the command values, address
claim, and the device vocabulary are now all recovered and (for RGB) validated
on the coach — see RE-STATUS.md (2026-07-20). The one remaining piece is:

- **Device-table enumeration** (`GetDevices`) to build a live
  address→`DeviceType`→`FunctionName` map, so commands target the *current* CAN
  address with the *right* command type (relay vs dimmable vs RGB vs H-bridge)
  instead of stale/guessed ids. The record layout is known (RE-STATUS "Q3"); the
  live CAN address of each device comes from watching the bus. This is the gap
  behind the interior-lights and side-awning failures.

Decompiled C# is under `.decompile/src/` (gitignored); the key assemblies are
`OneControl.Direct.IdsCan.dll`, `IDS.Core.IDS_CAN[.Descriptors].dll`,
`OneControl.Devices.dll`, and `IDS.Portable.Common.dll` (COBS/CRC).
