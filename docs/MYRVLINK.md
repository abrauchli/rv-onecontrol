# MyRvLink v5: the newer gateway generation

The app has several backends for a direct connection. Coaches like the reference
one use **IDS-CAN over WiFi** (`OneControl.Direct.IdsCan`, assemblies 178/095/098),
which this crate implements. Newer gateways use **MyRvLink v5**
(`OneControl.Direct.MyRvLinkTcpIp` 182 and `MyRvLink` 180), which it only detects
(`onecontrol probe`). None of this is confirmed on hardware; it is from the
decompile.

| | IdsCan (this crate) | MyRvLink v5 |
|---|---|---|
| Command | one CAN frame: `[len][CAN-id][data]` | `<clientCmdId u16 BE> <cmdType> <deviceTableId> <state> <dev…>` |
| Command type | message type and opcode in the CAN-id | `MyRvLinkCommandType` at index 2 (ActionSwitch=0x40, Movement=0x41, Dimmable=0x43, Rgb=0x44) |
| Switch state | `0x83` on / `0x80` off | `0x01` on / `0x00` off |
| Addressing | CAN node address | one `DeviceTableId` (byte[4] of the `GatewayInformation` event) + device id |
| Handshake | seed/key session per device | none — the gateway pushes `GatewayInformation` (13 B) on connect; the client reads it, then `GetDevices`, then acts |
| Multi-byte ints | big-endian | big-endian |

`MyRvLinkTcpIp` rejects gateways below version 5.

Layouts, from the `Encode()` methods and event classes:

- **GatewayInformation event** (13 B): `[0]=0x01 [1]=ProtoVerMajor [2]=Options
  [3]=DeviceCount [4]=DeviceTableId [5-8]=DeviceTableCrc u32 BE [9-12]=MetaCrc`.
- **ActionSwitch**: `[0-1]=clientCmdId BE [2]=0x40 [3]=DeviceTableId [4]=state
  (00/01) [5..]=one-or-more device ids`.
- **Movement** `RvLinkMovementCommand`: Stop=0, **Forward/extend=2**, Reverse=3,
  HomeReset=4, AutoForward=5. (Not to be confused with the relay byte `0x04` of an
  IdsCan retract.) Live moves also OR
  in `0x80` valid + a relay bit (0x10/0x20).
- **ActionDimmable** `[cid16][0x43][tableId][dev][level…]`; the unit of
  the level is unknown.
- **Device table** (for auto-mapping): device record `[2]=DeviceType [3]=Instance
  [4-5]=ProductId [6-11]=MAC`; metadata record `[2-3]=FunctionName u16 BE
  [4]=FunctionInstance [5]=RawDeviceCapability [6]=IdsCanVersion [7-10]=CircuitId
  [11-18]=SoftwarePartNumber ASCII`. Kind ← `DeviceType` (Switch=8, RgbLight=13,
  DimmableLight=20, TankSensor=10, BatteryMonitor=49). Label ← `FunctionName`.

To tell the generations apart, look at the frame *length*: `GatewayInformation` has
13 bytes, while an IdsCan status `01 03 <id> <val>` also starts with `0x01`.
