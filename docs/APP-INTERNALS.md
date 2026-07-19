# What the official app reveals (IDS-CAN / MyRvLink)

Findings from static analysis of the official Android app, **OneControl 6.6.2**
(`com.lci1.one`, versionCode `2026052202`), pulled clean from a device over adb.
This answers "does the app enumerate devices and associate them with strings?"
and names the protocol we captured.

> The app's own code is the authoritative spec. Nothing here required running or
> installing it — only reading metadata. The APK/DLLs are proprietary Lippert
> code and are **not** committed to this repo.

## The app is .NET MAUI (Xamarin), and it names our protocol

The app is C#/.NET (mono runtime: `libmonosgen-2.0.so`, assemblies packed
LZ4-compressed in `lib/arm64-v8a/libassemblies.arm64-v8a.blob.so`). Extracting
the assembly blob (441 DLLs) surfaces the whole stack by name:

- `IDS.Core.IDS_CAN.dll`, `IDS.Core.IDS_CAN.Descriptors.dll` — the **IDS-CAN**
  protocol and its device/function descriptors. IDS-CAN is Lippert's RV-C-style
  vehicle bus; the gateway bridges it to TCP.
- `OneControl.Direct.MyRvLink.dll` — the **MyRvLink** direct-connection client.
  This is the exact protocol our capture used (the coach AP is `MyRV_*`, TCP
  6969). Class names: `DirectConnectionMyRvLink`, `MyRvLinkCommand`,
  `MyRvLinkDeviceTracker`, `MyRvLinkSessionManager`.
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

`0xd6` is the `DeviceTableId` (identifies the loaded device table — stable per
table, reassigned on reload). `MyRvLinkCommandType` (byte-level command opcodes)
is a full enum in `MyRvLinkCommand`: `GetDevices=1`, `GetDevicesMetadata=2`,
`RenameDevice=4`, `ActionSwitch=64`, `ActionMovement=65` (slides/awnings/jacks),
`ActionDimmable=67`, `ActionRgb=68`, `ActionHvac=69`, `Crli*` (live telemetry
subscription) `84–90`, `GetFirmwareInformation=96`, etc. — the roadmap for
supporting dimming and other device classes.

## What's left

The transport, CRC, command frame, and device vocabulary are now fully known.
Remaining, and best answered from these same decompiled sources:

- The device-table record byte layout (the `Can*Index` constants in `MyRvLink`)
  — to parse the enumeration and build a live id→`FunctionName`→label map.
- The `ActionDimmable` / `ActionMovement` / `ActionHvac` payloads — to control
  dimming, slides, awnings, jacks, and climate.
- How `DeviceTableId` is obtained/refreshed (from `GetDevices`), to make
  commands robust across table reloads.

Decompiled C# is under `analysis/` targets; the key files are
`OneControl.Direct.MyRvLink.dll`, `IDS.Core.IDS_CAN[.Descriptors].dll`, and
`IDS.Portable.Common.dll` (COBS/CRC).
