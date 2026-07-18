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

- **Command frame**: `MyRvLink` has `MyRvLinkCommand`, `ClientCommandId`,
  `CommandType`, `DeviceCommandByteIndex`, `CommandPayloadIndex` — consistent
  with our `44 01 … <id> 02 <state> <crc>` "device command" message.
- **Checksums**: the app uses **CRC-32** (`Crc32`, `Crc32Le`) for *block /
  firmware* transfers (`DeviceBlockWrite … Crc`). That's a different message
  class from the small device-command frames, whose trailer we recovered as
  CRC-8. Both coexist in MyRvLink.
- **Part numbers**: `CanSoftwarePartNumber` == the `5G…` strings — confirmed.
- **Tank level**: level is a percentage; the app buckets by sender resolution
  (matches the 33 %/11 % stepping) — consistent with our `0501` finding.

## What this changes for the RE

The protocol is fully implemented in **readable C#** in the APK. The fastest way
to finish decoding (exact record byte-offsets, the `FunctionName` enum's numeric
values, the command opcodes, the CRC-8 parameters, and whether the `80 d6`
handle is session-assigned) is to **decompile these assemblies** rather than
keep inferring from captures:

1. Extract assemblies from `libassemblies.arm64-v8a.blob.so` (LZ4 `XALZ`
   blocks). Script: `analysis/extract_dlls.py`.
2. Decompile with **ILSpy / `ilspycmd`** or **dnSpyEx** on a machine with the
   .NET SDK (not available on this box — no `dotnet`/`mono`/`ilspy` here, so we
   only did metadata/string extraction).
3. Read `OneControl.Direct.MyRvLink.dll` (`MyRvLinkCommand`, the command
   factory, the device-table decoder) and `IDS.Core.IDS_CAN[.Descriptors].dll`
   (`FunctionName`/`CanDeviceType` enums with values).

Priority targets: the `FunctionName` enum values (id→label map), the device-table
record layout (the `*Index` constants), and the command builder (confirms our
frame + reveals dimming and other device commands).
