import struct, time, sys, re
from collections import Counter, defaultdict

PATH = "/tmp/claude-1000/-home-blk/eb68cd65-32dc-4a34-a975-ddf68f4a566b/scratchpad/oc-dec.pcap"
PORT = 6969

def packets(path):
    with open(path, "rb") as f:
        gh = f.read(24)
        magic = struct.unpack("<I", gh[:4])[0]
        nano = magic == 0xa1b23c4d
        end = "<"
        while True:
            ph = f.read(16)
            if len(ph) < 16: break
            ts_sec, ts_frac, incl, orig = struct.unpack(end + "IIII", ph)
            data = f.read(incl)
            if len(data) < incl: break
            yield ts_sec + ts_frac/(1e9 if nano else 1e6), data

def hhmmss(ts):
    return time.strftime("%H:%M:%S", time.gmtime(ts)) + ("%.3f" % (ts % 1))[1:]

# reconstruct per-direction byte stream, split on 0x00, timestamp each frame at completion
buffers = {"PHONE->GW": bytearray(), "GW->PHONE": bytearray()}
frames = {"PHONE->GW": [], "GW->PHONE": []}  # (ts, bytes)

for ts, eth in packets(PATH):
    if len(eth) < 14: continue
    if struct.unpack(">H", eth[12:14])[0] != 0x0800: continue
    ip = eth[14:]
    if len(ip) < 20 or ip[9] != 6: continue
    ihl = (ip[0] & 0x0f) * 4
    tcp = ip[ihl:]
    if len(tcp) < 20: continue
    sport, dport = struct.unpack(">HH", tcp[0:4])
    if PORT not in (sport, dport): continue
    doff = (tcp[12] >> 4) * 4
    payload = tcp[doff:]
    if not payload: continue
    d = "PHONE->GW" if dport == PORT else "GW->PHONE"
    buf = buffers[d]
    buf += payload
    while True:
        i = buf.find(0)
        if i < 0: break
        frame = bytes(buf[:i])
        del buf[:i+1]
        if frame:
            frames[d].append((ts, frame))

def template(fr):
    # opcode = first byte; second byte often subtype/len
    return fr[:2].hex() if len(fr) >= 2 else fr.hex()

for d in ("PHONE->GW", "GW->PHONE"):
    print(f"\n########## {d}: {len(frames[d])} frames ##########")
    tally = Counter(template(fr) for _, fr in frames[d])
    print("top opcodes (first 2 bytes):", tally.most_common(12))

# Focus: PHONE->GW rare frames (likely commands)
print("\n===== PHONE->GW frames grouped, showing RARE templates (count<=6) with samples =====")
byt = defaultdict(list)
for ts, fr in frames["PHONE->GW"]:
    byt[template(fr)].append((ts, fr))
for tpl, lst in sorted(byt.items(), key=lambda kv: len(kv[1])):
    if len(lst) <= 8:
        print(f"\n-- opcode {tpl}  count={len(lst)}")
        for ts, fr in lst:
            print(f"   {hhmmss(ts)}  {fr.hex()}")
