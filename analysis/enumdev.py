import struct, re, sys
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

def asc(fr):
    return "".join(chr(c) if 32<=c<127 else "." for c in fr)

# Frames that contain a run of >=3 printable ASCII letters/digits
printable_frames=[]
for d in ("P","G"):
    for fr in frames[d]:
        if re.search(rb"[A-Za-z0-9]{4,}", fr):
            printable_frames.append((d,fr))

print(f"frames with ASCII-ish content: {len(printable_frames)}")
seen=set()
for d,fr in printable_frames:
    key=fr.hex()
    if key in seen: continue
    seen.add(key)
    print(f"[{d}] len={len(fr):3d}  {asc(fr)!r}")
    print(f"        {fr.hex()}")
