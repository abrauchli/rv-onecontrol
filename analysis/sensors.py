import struct, sys
from collections import defaultdict, Counter
PATH = sys.argv[1] if len(sys.argv) > 1 else "oc-dec.pcap"
PORT=6969
def packets(path):
    f=open(path,"rb"); struct.unpack("<I",f.read(24)[:4])
    while True:
        ph=f.read(16)
        if len(ph)<16: break
        s,fr,incl,_=struct.unpack("<IIII",ph); d=f.read(incl)
        if len(d)<incl: break
        yield d
buf=bytearray(); G=[]
for eth in packets(PATH):
    if len(eth)<14 or struct.unpack(">H",eth[12:14])[0]!=0x0800: continue
    ip=eth[14:]
    if len(ip)<20 or ip[9]!=6: continue
    tcp=ip[(ip[0]&0xf)*4:]
    if len(tcp)<20: continue
    sp,dp=struct.unpack(">HH",tcp[0:4])
    if PORT not in (sp,dp): continue
    if sp!=PORT: continue   # GW->PHONE only
    pl=tcp[(tcp[12]>>4)*4:]
    if not pl: continue
    buf+=pl
    while True:
        i=buf.find(0)
        if i<0: break
        fr=bytes(buf[:i]); del buf[:i+1]
        if fr: G.append(fr)

# Hypothesis: scalar reports keyed by a device/instance selector byte, value = 1-2 bytes.
# Tabulate, per (opcode, selector), the LAST-seen distinct value payloads.
# Selector taken as bytes[2:4], value as bytes[4:-1] (strip trailing crc).
fam=defaultdict(Counter)
last=defaultdict(dict)
for fr in G:
    if not (5<=len(fr)<=10): continue
    op=fr[:2].hex()
    sel=fr[2:4].hex()
    val=fr[4:-1].hex()
    fam[(op,sel)][val]+=1

print("=== scalar families: (opcode, selector) -> distinct value payloads (count) ===")
for (op,sel),vals in sorted(fam.items()):
    if len(vals)>12: continue          # skip high-entropy (noise/crc-carrying)
    total=sum(vals.values())
    if total<15: continue
    top=", ".join(f"{v}({n})" for v,n in vals.most_common(8))
    print(f"op {op} sel {sel}  n={total:4d}  vals: {top}")

# Specifically hunt the value 13.3V in common encodings anywhere in G frames
print("\n=== frames containing plausible 13.3V encodings ===")
targets={"0x85(133 dV)":b"\x85","0x010A(266*0.05V)":b"\x01\x0a",
         "0x0532(1330 cV)":b"\x05\x32","0x33F4(13300 mV)":b"\x33\xf4",
         "0x0A01 le(266)":b"\x0a\x01","0x3205 le":b"\x32\x05"}
seen=Counter()
for fr in G:
    for name,pat in targets.items():
        if pat in fr:
            seen[name]+=1
for name,n in seen.most_common():
    print(f"  {name}: {n} frames")
