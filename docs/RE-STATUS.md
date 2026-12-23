# Reverse-engineering status

What is confirmed, what is open, and where it comes from. `PROTOCOL.md` has the
frames of the captures; `MYRVLINK.md` the newer gateway generation. Citations like
`091:2693` are assembly number and line in a decompile of the official app, which
is not part of this repository.

## Live findings (2026-08-28): why commands and `status` were both lying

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

## Root cause (2026-07-20): one CAN frame, and commands need a session

**1. Every command frame is a single 29-bit IDS-CAN frame.** After COBS de-framing
the layout is `[len][4-byte big-endian CAN-ID | 0x80000000][data…]`
(`098:1864-1890`). The CAN-ID packs (`091:2693-2702`):
`((MsgType&0x1C)<<24) | (SrcAddr<<18) | ((MsgType&3)<<16) | (Tgt<<8) | Opcode`.
The names in `PROTOCOL.md` and `src/protocol.rs` map to it like this:

| our name | real meaning |
|---|---|
| byte1 "flag" `0x80`/`0x81` | `0x80 | (MsgType&0x1C) | (SrcAddr>>6)` — the `0x81` is just **our source address bit 6 set**, not a protocol flag |
| byte2 "bus" `0xd6`/`0x2a` | `((SrcAddr&0x3F)<<2) | (MsgType&3)` — low 6 bits of **our claimed CAN source address** + 2-bit message type |
| byte3 "device" | `TargetAddress` — the device's live CAN node address |
| byte4 "sub-index" `0x00`/`0x42-45` | `MessageData` = the **opcode** |

`0xd6→0x35` and `0x2a→0x4a` are two *source addresses* the app claimed in two
sessions (`091:6985-7167`).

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

**3. Commands are silently dropped without an open session.** The app's command
runner calls `ActivateSessionAsync(RemoteControl…)` and returns
`ErrorDeviceOffline` *without transmitting* if it fails (`105:1415-1476`).

**The session key** is `SESSION_ID.Encrypt(seed)` (assembly 092), a 32-round TEA
variant keyed by a per-session-type `Cypher`; `REMOTE_CONTROL` = id 4, cypher
`2976579765`. It is reimplemented in `src/session.rs`; real devices accept its keys.

## Command values (assembly 177)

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

### Generator on/off + PID writes (quiet hours) (2026-07-21)

- **Generator on/off** — a plain `COMMAND` (130) to the Generator Genie (device
  type 24), opcode 0, data `[0x02]`=on / `[0x01]`=off, under a RemoteControl
  session (`LogicalDeviceGeneratorGenieCommand`, assembly 177). CLI:
  `onecontrol generator on|off`.
- **PID-write subsystem** — a second write path beyond COMMAND frames.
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
  running generator. The client writes the enable flag last when enabling, so
  that it never applies to a window that was not stored.
- **Set clock (`set-time`)** — quiet hours needs the coach to know the time. Time
  is a **network broadcast**, not a per-device write: a device becomes the clock
  authority and broadcasts `MESSAGE_TYPE 7` (`TIME_MESSAGE_PAYLOAD`, 091:9952) —
  8 bytes `[epoch u32 BE][timeSinceClockSet u16 BE][timeZone u8][0]`, epoch in
  **seconds since 2000-01-01** (not Unix). `Client::broadcast_time` /
  `read_network_time`; CLI `onecontrol set-time [HH:MM]` (defaults to this
  machine's local time). We encode local wall-clock as the epoch with timezone
  byte 0 (device local == our local), which sidesteps the tz-byte semantics;
  `time_since_clock_set=0` = "just set" (authoritative). Sent from our
  address; a single broadcast sets every device's RTC, which then free-runs.
- **Generator auto-start config** — three more PID writes (Diagnostic session),
  CLI `generator auto-start [--min-voltage <V|off>] [--duration <min>]
  [--off-time <min>]`: `GENERATOR_AUTO_START_LOW_VOLTAGE`=150 (u32 **16.16
  fixed-point volts**, raw = V×65536) gated by `..._ENABLED`=446 (u8; `off` →
  446=0, a voltage → 150=V×65536 then 446=1), `GENERATOR_AUTO_RUN_DURATION_MINUTES`
  =152 (u16 min), `GENERATOR_AUTO_RUN_MIN_OFF_TIME_MINUTES`=153 (u16 min). Mirrors
  the app's `PerformCommand(AutoStart*Mode)` (assembly 177).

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

  Type 2 is implemented but not tried on hardware. DEVICE_TYPE 32 (latching
  H-bridge, type 2) and 31 (momentary relay, type 2) have no known layout, so
  `awning`, `on` and `off` refuse them.

**In-motion-lockout disarm (the awning-specific precondition).** Before moving a
hazardous device the app broadcasts two `REQUEST` (128) frames, opcode 2, to the
broadcast address (0x00), payload `0x55` then `0xAA`
(`SendDisableInMotionLockoutCommand`, 105:135), throttled to once / 5 s. Lights
are never gated by this; movers are — so a live lockout accepts the session and
COMMAND but refuses to energize the relay, which uniquely explains "RGB worked,
awning didn't." Implemented as `Client::disable_in_motion_lockout`, sent at the
start of a movement and refreshed every 4 s.

## Confirmed on hardware

- Session handshake and key, COMMAND framing, passive enumeration with the app's
  exact names (2026-07-20/21).
- RGB (rainbow, off, solid), latching-relay switches (step light), dimmable on, off
  and level, awning **in and out** with the lockout disarm (Type 1 H-bridge).
- Generator on/off and quiet hours, which also confirms PID writes and that the
  coach grants a **Diagnostic** session, plus `set-time` (2026-07-21).
- Addresses move: the awning went from `0xf4` to `0xa1`, since the movers share one
  module whose block of claimed addresses shifts between sessions. The stable
  identity is MAC, device type and device instance.
- Tanks report **0–100 %** in steps of the sender: 3 segments give 0/33/66/100, the
  9-segment fuel sender 0/11/…/100.

## Open questions

- Why does an announced address claim stop every session from opening?
- Type 2 relays and H-bridges (30–33): this coach has none, so their commands come
  from the decompile only.
- Does `RESPONSE` traffic carry our source address as its target? The client
  doesn't check it, so another client's session at the same moment could be
  mistaken for ours.
- Does an RGB light come back in its last color with mode `127` (Restore)? An off
  light reports no color, so `on` now sends white.
- Generator auto-start: the same path as quiet hours, not tried by itself.
- Slides: the same module as the awning, not tried. Levelers and HVAC enumerate but
  have no commands here. The angle scaling of the leveler tilt (`0xe1`) is unknown.
- The newer MyRvLink generation (`MYRVLINK.md`) needs a capture from such a coach.

## Tooling notes

- Decompile the app's assemblies per type, `ilspycmd -t <FullTypeName>`: as a whole
  module it aborts to an empty file at the first type that crashes it.
- The capture and how to decrypt it: `PROTOCOL.md`. The scripts that read it:
  `analysis/README.md`. Never name a script `enum.py`: it shadows the standard
  library.
