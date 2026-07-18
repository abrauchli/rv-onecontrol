import struct, time
from collections import Counter

PATH = "/tmp/claude-1000/-home-blk/eb68cd65-32dc-4a34-a975-ddf68f4a566b/scratchpad/oc-dec.pcap"
PORT = 6969

def packets(path):
    with open(path, "rb") as f:
        magic = struct.unpack("<I", f.read(24)[:4])[0]
        nano = magic == 0xa1b23c4d
        while True:
            ph = f.read(16)
            if len(ph) < 16: break
            ts_sec, ts_frac, incl, _ = struct.unpack("<IIII", ph)
            data = f.read(incl)
            if len(data) < incl: break
            yield ts_sec + ts_frac/(1e9 if nano else 1e6), data

def hhmmss(ts):
    return time.strftime("%H:%M:%S", time.gmtime(ts)) + ("%.3f" % (ts % 1))[1:]

buffers = {"P": bytearray(), "G": bytearray()}
allframes = []  # (ts, dir, frame)
for ts, eth in packets(PATH):
    if len(eth) < 14 or struct.unpack(">H", eth[12:14])[0] != 0x0800: continue
    ip = eth[14:]
    if len(ip) < 20 or ip[9] != 6: continue
    tcp = ip[(ip[0]&0x0f)*4:]
    if len(tcp) < 20: continue
    sport, dport = struct.unpack(">HH", tcp[0:4])
    if PORT not in (sport, dport): continue
    payload = tcp[(tcp[12]>>4)*4:]
    if not payload: continue
    d = "P" if dport == PORT else "G"
    buf = buffers[d]; buf += payload
    while True:
        i = buf.find(0)
        if i < 0: break
        fr = bytes(buf[:i]); del buf[:i+1]
        if fr: allframes.append((ts, d, fr))

# Periodic heartbeat opcodes to suppress from the command timeline
HEARTBEAT = {"4301","4108","4308","c304","4003","4708","4502","4043"}

print("======== PHONE->GW command-candidate timeline (heartbeats suppressed) ========")
for ts, d, fr in allframes:
    if d != "P": continue
    op = fr[:2].hex()
    if op in HEARTBEAT: continue
    print(f"{hhmmss(ts)}  {op}  len={len(fr):2d}  {fr.hex()}")

# For each such command, show GW->PHONE frames in the +/-0.3s window that are NOT heartbeats (state changes)
print("\n======== state-change context around each command ========")
cmds = [(ts, fr) for ts, d, fr in allframes if d=="P" and fr[:2].hex() not in HEARTBEAT]
for cts, cfr in cmds:
    ctx = [(ts, fr) for ts, d, fr in allframes if d=="G" and cts-0.05 <= ts <= cts+0.5]
    # keep only less-common opcodes as "interesting"
    print(f"\n>>> CMD {hhmmss(cts)} {cfr.hex()}")
    seen=set()
    for ts, fr in ctx[:14]:
        print(f"     G {hhmmss(ts)} {fr.hex()}")
