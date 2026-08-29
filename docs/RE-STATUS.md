# Reverse-engineering status & continuation notes

Working handoff for picking this back up in a later session. `PROTOCOL.md` is
the reference spec; this file is the "where we are / what's next" log.

_Last updated: 2026-08-28 (live session against the coach: commands were failing
for two unrelated reasons, `status` was showing a fraction of the bus, and light
state was being decoded as colour. See "Live findings (2026-08-28)" directly
below; the 07-20 protocol model itself is unchanged and still correct.)_

## ✅ Live findings (2026-08-28): why commands and `status` were both lying

All confirmed against the coach, not decompiled. Each was silent — no error, no
warning — which is what made them expensive.

**1. Broadcasting an address claim prevents any session from opening.** The
`SESSION_REQUEST_SEED` goes unanswered for every device, whichever address is
claimed, including one nothing else uses. Passing that *same* address via
`--src` (which skips the claim) opens the session every time — verified both
ways with 0x21. The CLI now takes a free address quietly by default; `--claim`
opts back in. **Root cause still open.** A plausible guess is that the claim
triggers bus-wide address re-arbitration, so the target's address is stale by
the time we request a seed; that is untested. `Client::claim_address` is
unchanged, so the experiment is easy to redo.

**2. A session ack and a device response do NOT mean a command took effect.**
A dimmable's off was sending a bare 1-byte `[DIM_OFF]`. The session opened, the
device answered, and the fixture ignored it. Off needs the same 8-byte shape as
on: `[DIM_OFF, 0, 0, cyc_hi, cyc_lo, cyc_hi, cyc_lo, 0]`. Always read state back
before believing a command worked.

**3. Light state is `08 03 <id> <mode> <a> <b> <c>`, and `mode` is on/off.**
An off fixture sends an otherwise all-zero record, so testing for non-zero
colour bytes (what we did) made every off light invisible in `status` — 9 of 11
lights on this coach. `a b c` are a real RGB triple only for an RGB fixture; a
**dimmable repeats its level** as `<level> 00 <level>`, so `01 87 00 87` was
rendering as magenta `#870087` for a plain white ceiling light. Levels are
0–255 (`0x87` = 135 can't be a percent); confirmed by round-trip, `set … 30`
reads back `30%`.

**4. Friendly names are bundled, never transmitted — confirmed twice.** A live
30 s `--raw --subscribe` capture contains no name strings at all, matching the
07-20 capture note. `FunctionName == 0` is the app's `UNKNOWN` sentinel and
means an **unpopulated channel** (a spare tank input, an unwired H-bridge), not
a decode failure; group devices by MAC and they line up as the unused outputs of
modules whose other channels are named. The app hides them.

**5. Telemetry category must come from `DeviceType`.** An empty tank and an off
switch are both the byte `0`, so the old shape-guess filed empty tanks under
"Switches" — a tank only landed correctly when it happened to be non-empty.
Verified against known coach state (fuel/black empty, black 2 at ⅔, fresh/grey
full).

**6. The gateway dumps a burst of state right after connect.** Enumerating in a
separate pass before listening swallows it, leaving the snapshot missing over
half its devices. Identity and telemetry must be read in one pass.

Also worth knowing: the reference-capture ids seeded into `status::Registry`
belong to a *different* coach, and node addresses differ per coach — a stale id
that happens to collide mislabels a live device (0x7c was hard-coded "Battery"
but is this coach's Generator Genie). They are now a last resort only.

_Last updated before this session: 2026-07-20 (decoded the IdsCan backend
end-to-end — the whole grammar is one CAN frame; the "movement transaction" is
really the session handshake; commands need a live seed/key session. See "Root
cause (2026-07-20)" below — it supersedes the 07-19 hypotheses.)_

## ✅ Root cause (2026-07-20): our frame model is wrong, and commands need a session

Decoding the `OneControl.Direct.IdsCan` backend (assemblies 178 / 105 / 098 /
091 / 090) resolves both open threads. Three independent findings, all traced to
`file:line` in `.decompile/src/`:

**1. Every command frame IS a single 29-bit IDS-CAN frame** — not the
`<len><flag><bus><dev><sub><data>` grammar we modeled. After COBS de-framing the
layout is `[len][4-byte big-endian CAN-ID | 0x80000000][data…]`
(`098:1864-1890`). The CAN-ID packs (`091:2693-2702`):
`((MsgType&0x1C)<<24) | (SrcAddr<<18) | ((MsgType&3)<<16) | (Tgt<<8) | Opcode`.
So our bytes decode as:

| our name | real meaning |
|---|---|
| byte1 "flag" `0x80`/`0x81` | `0x80 | (MsgType&0x1C) | (SrcAddr>>6)` — the `0x81` is just **our source address bit 6 set**, not a protocol flag |
| byte2 "bus" `0xd6`/`0x2a` | `((SrcAddr&0x3F)<<2) | (MsgType&3)` — low 6 bits of **our claimed CAN source address** + 2-bit message type |
| byte3 "device" | `TargetAddress` — the device's live CAN node address (correct-ish) |
| byte4 "sub-index" `0x00`/`0x42-45` | `MessageData` = the **opcode** |

This retro-explains everything: `0xd6→0x35`, `0x2a→0x4a` are two *source
addresses* the app claimed in two sessions (dynamic J1939-style address claim,
`091:6985-7167`); the "+2" heuristic worked only because the 2-bit `MsgType`
field went `0→2` (STATUS→COMMAND) while the source nibble happened to match —
**fragile and not a real offset**. `DEFAULT_DEVICE_TABLE_ID`/"bus" is a fiction.

**2. The "movement transaction" `0x42/0x43/0x44/0x45` is the SESSION handshake.**
Those are `SESSION_REQUEST_SEED=66`, `TRANSMIT_KEY=67`, `HEARTBEAT=68`,
`SESSION_END=69` (`091:3376-3382`), sent as REQUEST (msgtype 128) frames. Our
captured `begin`/`commit`/`keepalive`/`end` decode exactly: `begin` = REQUEST_SEED
with SessionID `0x0004`; `commit` = TRANSMIT_KEY with SessionID + a **4-byte key**
(the "client token" we treated as an opaque id is `SESSION_ID.Encrypt(seed)`).
The client-side state machine is `SessionClient.TryOpenSession` (`091:12657`):
send REQUEST_SEED → gateway RESPONDS with a fresh **seed** → client sends
`Encrypt(seed)` as the key → gateway confirms → `IsOpen=true`, then HEARTBEAT
every <500 ms (device drops the session after 5 s, `091:8170`).

**3. Commands are silently dropped without an open session.** The command runner
calls `ActivateSessionAsync(RemoteControl…)` and returns `ErrorDeviceOffline`
*without transmitting* if it fails (`105:1415-1476`); the PID-write path (RGB /
brightness) literally spins `while(!session.IsOpen) TryOpenSession()` before it
will put a byte on the wire (`091:7629-7636`). So: **switch/RGB with no session =
no-op** (exactly our symptom), and our movement code *does* send the session
frames but **replays a stale key** against a fresh seed → the session never opens.

### Both blocker assemblies are now RECOVERED (2026-07-20)
The two assemblies came out empty/absent because `ilspycmd` decompiles the whole
module as one file and **aborts to 0 bytes on the first crashing type** (a record
hitting an ILSpy `RecordDecompiler` NRE). Fix: decompile the needed types with
`ilspycmd -t <FullTypeName>` (per-type, routes around the crash). Recovered
sources saved under `.decompile/src/*/recovered/`.

- **`SESSION_ID.Encrypt`** — lives in **`IDS.Core.IDS_CAN.SESSION_ID`**, assembly
  **092** (not a "Types" assembly). It is a **32-round TEA variant** keyed by a
  per-session-type `Cypher`; **`REMOTE_CONTROL` = id 4, cypher `2976579765`**.
  Independently reimplemented in `src/session.rs` (`SessionId::encrypt`) from the
  observed TEA-variant algorithm, with the CAN-ID codec and session opcodes.
  Self-computed reference vectors pin it
  (`encrypt(0)=0xa935f52d`); **still needs a captured `seed→key` pair to validate
  against the device.**
- **`OneControl.Devices` (177)** command values — recovered and they **confirm
  our captured command bytes were correct all along** (the no-op was the missing
  session, not the payload):
  - **Relay Type1** (`LogicalDeviceRelayBasicCommandType1`): `CommandByte=0`,
    `data[0]` = bits Latch(0x80)+Disconnect(0x02)+State(0x01) ⇒ **ON=0x83 /
    OFF=0x80** — exactly our capture. (Relay **Type2** instead puts On=1/Off=0 in
    `CommandByte` with empty data — a device may be either type.)
  - **RGB** (`LightRgb.LogicalDeviceLightRgbCommand`): `CommandByte=0`, data =
    `[mode,R,G,B,autoOff,intMSB,intLSB,0]`; mode **Off=0, On=1, Blink=2, Jump3=4,
    Jump7=5, Fade3=6, Fade7=7, Rainbow=8, Restore=127**. Matches our capture.
  - **Dimmable** (`LogicalDeviceLightDimmableCommand`): `CommandByte=0`, data =
    `[cmd, maxBrightness, duration, cyc1MSB, cyc1LSB, cyc2MSB, cyc2LSB, 0]`; cmd
    Off=0/On=1/Blink=2/Swell=3/Settings=126/Restore=127. **Brightness byte is a
    raw 0–255 `MaxBrightness`** (index 1), default cycle time 220.

### Client implemented (2026-07-20) — full CAN/session path wired in
The command path is rebuilt on the CAN-frame model and the session layer:
- `src/session.rs` — CAN-id codec (`build_frame`/`parse_frame`), `SessionId`
  + `encrypt`, session/claim message builders. `src/command.rs` — relay/RGB/
  dimmable command values. `src/client.rs` — `claim_address`, `open_session`
  (seed→key→ack, 500 ms resend), `session_heartbeat`, `send_command`,
  `close_session`, `control`, `run_movement_session`. CLI `set`/`on`/`off`/
  `awning` now claim an address, open a `REMOTE_CONTROL` session, then command;
  `--bus`/`+2` are gone, replaced by `--src` (optional address override).
- The new COMMAND frame is **byte-for-byte identical** to the captured switch
  wire (pinned by `tests/protocol.rs::new_can_frame_equals_old_captured_switch`),
  so the rebuild is provably consistent with real capture bytes.

**Verified against the decompile + capture (high confidence):** CAN-id codec;
`encrypt` (TEA variant, REMOTE_CONTROL cypher 2976579765); handshake sequence
and payload layouts (66→67→ack, 68 heartbeat, 69 end, all BE); command values
(relay Type1 0x83/0x80, RGB `[mode,R,G,B,…]`, rainbow interval 0x02ee=750 ms);
address-claim frame + timings (listen 1 s, claim timeout 1 s, session timeout 5 s).

**Still needs the coach to confirm (can't be tested offline):**
1. **End-to-end**: does the gateway honor our self-claimed source address over
   the WiFi/CAN bridge, and open the session? The claim + handshake are faithful
   to the app but unproven against real hardware. This is the one live test that
   matters now.
2. **`encrypt` vs. a real `seed→key` pair** — the reference vectors are
   self-computed; one capture of the app opening a device confirms the algorithm
   (verify only — the fresh seed means a key still can't be replayed).
3. **Relay Type1 vs Type2** — we default Type1 (the captured devices). A Type2
   switch needs `command::relay_type2` (state in the command byte). No
   device-table detection yet, so the type is currently a guess per device.
4. **Movement extend + relay/valid bits** — the captured retract used a bare
   code `0x04`; live forward/extend may need `0x80|relayBit` per device wiring.
5. **`ProtocolVersion` byte (7)** in the claim — only matters on equal-MAC
   contention; low risk.

Not implemented (out of scope, not needed to command known ids): device-table
enumeration for automatic id→type/name mapping — target ids still come from the
user / the built-in registry.

### Live validation on the coach (2026-07-20) — core protocol CONFIRMED
First run against the real gateway (`MyRV_20218F1191800116`):
- **RGB accent light `0xa6`: `rainbow` and `off` physically worked.** This proves
  the whole chain end-to-end on hardware — address claim, the seed→`encrypt(seed)`
  →key handshake, and the COMMAND frame. **`encrypt` is validated against a real
  device** (not just self-computed vectors).
- **Interior "lights" `0x67`/`0x70` did not actuate.** `0x67` *opened a session*
  and responded but the `relay_type1` command did nothing → almost certainly a
  **dimmable light, not a basic switch** (needs `command::dimmable`). `0x70` did
  not open a session → **stale address** (nothing lives there now).
- **Awning did not move** — see the movement section below.
- Takeaway: the protocol layer is solved; remaining failures are **device
  identification** (right address + right command type per device), which needs
  either the device table or per-device probing. Added diagnostics for this:
  `set … --kind relay|relay2|dimmable|rgb` (force a command type) and a decoded
  `monitor` that tallies live source addresses (the real device ids right now).

### ✅ Working end-to-end (2026-07-21)
With passive enumeration + name/auto-type targeting (the `descriptors` module,
`Client::enumerate_devices`, `onecontrol devices`), the tool now controls the
coach for real. **Confirmed on hardware:** address claim, session handshake
(so `encrypt` is correct), COMMAND framing, RGB (rainbow/off/solid), awning
movement **in AND out** (confirms the `MOVE_OUT=0x01` extend fix, the
in-motion-lockout disarm, and Type1 H-bridge decoding), latching-relay switches
(step light), and enumeration showing the app's exact names. The device-
identification gap is closed: enumeration revealed the awning had reassigned
`0xf4→0xa1` (the movers share one H-bridge module whose claimed-address block
shifts between sessions) while the tank/pump module kept its addresses — so
per-module address volatility is real, and targeting by name/MAC (as the app
does) is the fix. Interior lights confirmed **Dimmable**.

**Not yet directly exercised (likely fine):** slides (same H-bridge module as the
awning); dimmable brightness *levels* (type + on/off confirmed, the 0–255 scaling
is decompile-derived); Type2 relay/H-bridge devices (this coach's movers are all
Type1); levelers/HVAC (enumerate fine, not wired as commands).

### Generator on/off + PID writes (quiet hours) (2026-07-21)
Two new capabilities, both decoded from the app:
- **Generator on/off** — a plain `COMMAND` (130) to the Generator Genie (device
  type 24), opcode 0, data `[0x02]`=on / `[0x01]`=off, under a RemoteControl
  session (`LogicalDeviceGeneratorGenieCommand`, assembly 177). CLI:
  `onecontrol generator on|off`.
- **PID-write subsystem (new)** — a second write path beyond COMMAND frames.
  A PID write is `REQUEST` (128) opcode **17** (`PID_READ_WRITE`), data
  `[PID u16 BE][value 48-bit BE]` (value always 6 bytes, left-zero-padded), and
  success is the echoed read-back in `RESPONSE`/17 (`readback == written`; no ACK
  opcode). It requires a **Diagnostic** session (SESSION_ID **2**, not
  RemoteControl 4) held across the batch with heartbeats. Ported to
  `session::msg::pid_write` / `Client::pid_write`.
- **Quiet hours** uses four PID writes to the generator:
  `GENERATOR_QUIET_HOURS_ENABLED`=155 (u8 0/1), `_START_TIME`=148 and
  `_END_TIME`=149 (u16 **minutes since midnight**), `QUIET_HOURS_DISABLED_DAYS`=447
  (u8 day mask: Sun=1…Sat=0x40 — days quiet hours does NOT apply). CLI:
  `onecontrol generator quiet-hours --enable --start 22:00 --end 08:00 [--days sat,sun]`
  / `--disable`. Note quiet hours suppresses **auto-start**; it doesn't stop a
  running generator. **Neither is hardware-tested yet** (esp. whether the coach
  grants us a Diagnostic session for the PID writes).
- **Set clock (`set-time`)** — quiet hours needs the coach to know the time. Time
  is a **network broadcast**, not a per-device write: a device becomes the clock
  authority and broadcasts `MESSAGE_TYPE 7` (`TIME_MESSAGE_PAYLOAD`, 091:9952) —
  8 bytes `[epoch u32 BE][timeSinceClockSet u16 BE][timeZone u8][0]`, epoch in
  **seconds since 2000-01-01** (not Unix). `Client::broadcast_time` /
  `read_network_time`; CLI `onecontrol set-time [HH:MM]` (defaults to this
  machine's local time). We encode local wall-clock as the epoch with timezone
  byte 0 (device local == our local), which sidesteps the tz-byte semantics;
  `time_since_clock_set=0` = "just set" (authoritative). Sent from our claimed
  address; a single broadcast sets every device's RTC, which then free-runs. Not
  hardware-tested.
- **Generator auto-start config** — three more PID writes (Diagnostic session),
  CLI `generator auto-start [--min-voltage <V|off>] [--duration <min>]
  [--off-time <min>]`: `GENERATOR_AUTO_START_LOW_VOLTAGE`=150 (u32 **16.16
  fixed-point volts**, raw = V×65536) gated by `..._ENABLED`=446 (u8; `off` →
  446=0, a voltage → 150=V×65536 then 446=1), `GENERATOR_AUTO_RUN_DURATION_MINUTES`
  =152 (u16 min), `GENERATOR_AUTO_RUN_MIN_OFF_TIME_MINUTES`=153 (u16 min). Mirrors
  the app's `PerformCommand(AutoStart*Mode)` (assembly 177).

**Confirmed on hardware (2026-07-21, later):** generator on/off; **generator quiet
hours** — which validates the whole PID-write subsystem AND that the coach grants
us a **Diagnostic session**, plus `set-time`. So auto-start (same path, same
session) is high-confidence.

### H-bridge movement (awning/slide/jack) — full layout (2026-07-20)
Movement is **not** a special path: it is an ordinary `COMMAND` (130) frame to
the mover's address under a `RemoteControl` session, from the recovered
`LogicalDeviceRelayHBridgeMomentaryCommand*` (assembly 177). Two generations
(picked by DEVICE_TYPE in the H-bridge factory):
- **Type1** (DEVICE_TYPE 6): `CommandByte = 0`, `data[0]` is a relay bitfield —
  `Relay1 = 0x01`, `Relay2 = 0x04`, `ClearFault = 0x40`, Stop = `0x00`. For an
  **awning** (FUNCTION_CLASS not special-cased): Relay1 = Forward = **extend**,
  Relay2 = Reverse = **retract**. So retract = `data [0x04]` (matches the
  capture), extend = `data [0x01]`. **The old `MOVE_OUT = 0x02` was wrong** (it
  sets neither relay bit → Stop); fixed to `0x01` in `protocol.rs`.
- **Type2** (DEVICE_TYPE 33): direction is the `CommandByte` (Forward=1, Reverse=2,
  Stop=0, HomeReset=4, …) with **empty data** — a completely different frame.
- Re-send the direction every ≤500 ms (firmware dead-man auto-stops at 800 ms);
  on release send Stop ~5×. Our 400 ms tick is fine.

**In-motion-lockout disarm (the awning-specific precondition).** Before moving a
hazardous device the app broadcasts two `REQUEST` (128) frames, opcode 2, to the
broadcast address (0x00), payload `0x55` then `0xAA`
(`SendDisableInMotionLockoutCommand`, 105:135), throttled to once / 5 s. Lights
are never gated by this; movers are — so a live lockout accepts the session and
COMMAND but refuses to energize the relay, which uniquely explains "RGB worked,
awning didn't." Implemented as `Client::disable_in_motion_lockout`, sent at the
start of a movement and refreshed every 4 s.

**Awning still-open items (need the coach):** the verified awning address is
**`0xf4`** (the captured patio awning, provably Type1); `0xe9` ("side") was always
a guess. Test order: aim the known-good retract (`opcode 0, data [0x04]`) at
`0xf4`; if it moves, the earlier failure was the wrong address (and/or the now-
added lockout disarm). Then resolve the real side-awning address + its DEVICE_TYPE
(Type1 vs Type2) from the device table.

--- superseded 2026-07-19 hypotheses below (kept for the v2/MyRvLink tables,
which are accurate for the *other* backend but do not apply to this coach) ---


## ⚠️ Major finding (2026-07-19): our captures are the app's IDS-CAN backend, not MyRvLink

**Corrected 2026-07-19 (after the "same exact APK" pushback):** the earlier
draft of this section claimed the captures were made with an *older app*. That
was **wrong**. The captures were made with the **same installed app version** —
the app simply has **multiple direct-connection backends** and used a *different
one* for this coach than the MyRvLink code first analyzed:

| assembly | backend | grammar | this coach? |
|---|---|---|---|
| `OneControl.Direct.MyRvLinkTcpIp` (182) + `MyRvLink` (180) | MyRvLink **v5** over TCP | `<cid16 BE><type><DeviceTableId><state><dev…>` | no (newer gateways) |
| **`OneControl.Direct.IdsCan` (178) + `IDS.Net.Wifi` (095) + `IDS.Portable.CAN` (098)** | **IDS-CAN bridged over WiFi TCP** | `<vlen><flag 80/81><srcAddr><dev><sub><data>` | **YES — this is our captures** |

Evidence: (1) the capture's phone→gw stream contains **zero** MyRvLink v5 command
signatures (no valid `MyRvLinkCommandType` at byte[2]; byte[2] is always the
session bus 0x35/0x4a/0xd4/0xd6/0x28/0x2a) and **zero** 13-byte `GatewayInformation`
events; (2) `MyRvLinkTcpIp.SendCommandRawAsync` only ever emits `command.Encode()`
(pure v5) — there is **no** legacy path in MyRvLink, and it *rejects* gateways
below `Version5`; (3) `OneControl.Direct.IdsCan` uses `SourceAddress` addressing
(`GetDeviceByAddress`), a `Transmit29`/`TransmitRequestAsync` CAN send path, and
an explicit **`IdsCanSession.TryOpenSession` → `DeviceSessionOpened`** — matching
the capture's source-address "bus", circuit ids, and `0x42–0x45` per-device
transaction. So the capture grammar is **IDS-CAN**, and our crate's model is the
right protocol for this coach.

### Consequence for the silent no-op (revised prime suspect)
The IDS-CAN backend opens a **session to a device** before commanding it
(`TryOpenSession`/`DeviceSessionOpened`). Our tool sends switch/RGB commands
**without** opening a session (only movement uses the `0x42–0x45` transaction).
The capture's ~1 Hz 5-frame subscribe burst + the per-device transaction are very
likely that session machinery — and a command to a device with **no open
session is probably dropped**. This, not a wrong protocol generation, is now the
leading explanation. The authoritative spec for our commands is assemblies
**178 / 098 / 091** (IDS-CAN / RV-C framing), *not* the MyRvLink v5 classes.
Next: decode `IdsCanSession.TryOpenSession` and the `Transmit29` CAN framing to
learn the exact session-open bytes and whether commands require it.

--- superseded draft (kept for the v5 reference tables, which are accurate for
the *MyRvLink* backend but do NOT apply to this coach) ---

The installed app also implements **MyRvLink protocol v5**, whose command grammar
differs from our captures (this is the OTHER backend, above):

| | Our captures (old-gen; what this crate emits) | Installed app (v2) |
|---|---|---|
| Command | `<vlen> <flag 80/81> <bus> <dev> 00 <value>` | `<clientCmdId u16 BE> <cmdType> <deviceTableId> <state> <dev…>` |
| CmdType byte | `0x80`/`0x81` at index 1 | `MyRvLinkCommandType` at index 2 (ActionSwitch=0x40, Movement=0x41, Dimmable=0x43, Rgb=0x44) |
| Switch state | `0x83` on / `0x80` off | `0x01` on / `0x00` off |
| Addressing | per-session `bus` byte + circuit id | one `DeviceTableId` (byte[4] of the `GatewayInformation` event) + device id |
| Handshake | 5-frame subscribe burst + `0x42–0x45` movement txn | none — gateway pushes `GatewayInformation` (13 B) on connect; client just reads it, then `GetDevices`, then acts |
| Multi-byte ints | (n/a) | **big-endian** (`enum Endian{Big=0}`) |

Exact v2 layouts (from the decompiled `Encode()`/event classes, cited in
`.decompile/ANALYSIS.md`):
- **GatewayInformation event** (13 B): `[0]=0x01 [1]=ProtoVerMajor [2]=Options
  [3]=DeviceCount [4]=DeviceTableId [5-8]=DeviceTableCrc u32 BE [9-12]=MetaCrc`.
- **ActionSwitch**: `[0-1]=clientCmdId BE [2]=0x40 [3]=DeviceTableId [4]=state
  (00/01) [5..]=one-or-more device ids`.
- **Movement** `RvLinkMovementCommand`: Stop=0, **Forward/extend=2**, Reverse=3,
  HomeReset=4 (the `0x04` retract we captured), AutoForward=5. Live moves also OR
  in `0x80` valid + a relay bit (0x10/0x20).
- **ActionDimmable** `[cid16][0x43][tableId][dev][level…]`; brightness units live
  in the un-decompiled `OneControl.Devices` (assembly 177 came out empty) — TBD.
- **Device table** (for auto-mapping): device record `[2]=DeviceType [3]=Instance
  [4-5]=ProductId [6-11]=MAC`; metadata record `[2-3]=FunctionName u16 BE
  [4]=FunctionInstance [5]=RawDeviceCapability [6]=IdsCanVersion [7-10]=CircuitId
  [11-18]=SoftwarePartNumber ASCII`. Kind ← `DeviceType` (Switch=8, RgbLight=13,
  DimmableLight=20, TankSensor=10, BatteryMonitor=49). Label ← `FunctionName`.

**Correction to an earlier agent claim:** a subagent decoded our capture's
GW→phone stream, tallied byte[0] against the v2 `MyRvLinkEventType` enum, saw
plausible names (DimmableLightStatus/GatewayInformation/RvStatus) and concluded
"the live gateway speaks v2." **This was a false positive.** Validating frame
*length*, there are **zero** real 13-byte `GatewayInformation` events in either
capture — the "GatewayInformation" hits are 4-byte `01 03 <id> <val>` old-gen
device-value frames that merely start with `0x01`. **Both captures are old-gen
in both directions and internally consistent.** So the captured coach spoke
old-gen; the captures were made with an *older* app than the one installed now.

### What this means for the silent no-op (the open question)
The captures (this coach, a working app session) are old-gen, so our old-gen
command model should work **if the coach still speaks old-gen**. It doesn't, so
either (a) the coach's gateway now speaks **v2** (the app was upgraded old→v2
between capture time and now; the gateway may have been too), or (b) a bug in our
old-gen path: wrong device id (`0x6a` isn't the RGB light — `0xa6` was; the side
awning may not be `0xe9`), the **subscribe-burst precondition** we never send
(and our hardcoded burst uses the stale bus `0x35`), or a wrong per-session bus.

**This cannot be resolved from static artifacts** — it needs one live test on the
coach:
1. `onecontrol monitor --secs 5` and look for a **13-byte payload starting with
   `0x01`** (a v2 `GatewayInformation`). Present ⇒ coach speaks **v2** ⇒ implement
   the v2 grammar above. Absent ⇒ coach speaks **old-gen** ⇒ the no-op is (b):
   add the subscribe burst on the correct session bus / fix the device ids.
2. Either way, send one real command and watch for its echo/ack (old-gen: the
   `08 03 <id>`-family echo we already use; v2: a `DeviceCommand` event, byte[0]
   `0x02`, same clientCmdId).

_(Original 2026-07-18 status below is still accurate for the old-gen protocol.)_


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
