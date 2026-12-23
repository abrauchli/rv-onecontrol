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
bufs={"P":bytearray(),"G":bytearray()}
frames={"P":[],"G":[]}
for eth in packets(PATH):
    if len(eth)<14 or struct.unpack(">H",eth[12:14])[0]!=0x0800: continue
    ip=eth[14:]
    if len(ip)<20 or ip[9]!=6: continue
    tcp=ip[(ip[0]&0xf)*4:]
    if len(tcp)<20: continue
    sp,dp=struct.unpack(">HH",tcp[0:4])
    if PORT not in (sp,dp): continue
    pl=tcp[(tcp[12]>>4)*4:]
    if not pl: continue
    d="P" if dp==PORT else "G"
    b=bufs[d]; b+=pl
    while True:
        i=b.find(0)
        if i<0: break
        fr=bytes(b[:i]); del b[:i+1]
        if fr: frames[d].append(fr)

G=frames["G"]
print(f"GW->PHONE frames: {len(G)}")

# Group frames by a "sensor key": opcode(1) + selector bytes, treat trailing byte as CRC.
# Many status frames look like: <op> <len> <addr...> <value...> <crc>
# Print, per distinct (first N bytes) key, the distribution of the value bytes.
keys=defaultdict(list)
for fr in G:
    if len(fr)<4: continue
    key=fr[:4].hex()          # opcode + selector
    keys[key].append(fr)

# Look for keys whose frames are numerous and whose a value byte is STABLE
# (battery ~13.3 constant) or takes only a couple values (tanks full/empty).
print("\n=== stable/low-entropy status frame families (candidates for battery/tanks) ===")
for key,lst in sorted(keys.items(), key=lambda kv:-len(kv[1])):
    if len(lst)<20: continue
    # column-wise entropy across equal-length frames
    L=Counter(len(f) for f in lst).most_common(1)[0][0]
    same=[f for f in lst if len(f)==L]
    if len(same)<20 or L<5: continue
    cols=[]
    for i in range(L):
        vals=Counter(f[i] for f in same)
        cols.append(vals)
    # a "value" column: few distinct values but not constant framing; interesting if 1-4 distinct
    interesting=[(i,c) for i,c in enumerate(cols) if 1<=len(c)<=4 and i>=3 and i<L-1]
    varying=[i for i,c in enumerate(cols) if len(c)>1]
    if not interesting: continue
    print(f"\nkey {key} len {L} count {len(same)}  varying cols {varying}")
    ex=same[0].hex()
    print(f"   example: {ex}")
    for i in range(L):
        c=cols[i]
        if len(c)<=6:
            top=", ".join(f"{v:02x}x{n}" for v,n in c.most_common(6))
            print(f"   col[{i:2d}]: {top}")
