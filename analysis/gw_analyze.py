import struct, sys
import cobs_decode as C
from collections import Counter, defaultdict

PATH = sys.argv[1] if len(sys.argv) > 1 else "oc-dec.pcap"

def decode_dir(want):
    dec=C.Cobs(); out=[]
    for eth in C.packets(PATH):
        if len(eth)<14 or struct.unpack(">H",eth[12:14])[0]!=0x0800: continue
        ip=eth[14:]
        if len(ip)<20 or ip[9]!=6: continue
        tcp=ip[(ip[0]&0xf)*4:]
        if len(tcp)<20: continue
        sp,dp=struct.unpack(">HH",tcp[0:4])
        d="P" if dp==6969 else ("G" if sp==6969 else None)
        if d!=want: continue
        pl=tcp[(tcp[12]>>4)*4:]
        for b in pl:
            r=dec.byte(b)
            if r and r[2]: out.append(r[0])
    return out

G=decode_dir("G")
print(f"GW->phone payloads: {len(G)}, all decode w/ valid CRC")

# 1) enumeration records: payloads containing ASCII 5G part numbers
print("\n=== device-table records (contain 5G.. part number) ===")
seen=set()
for p in G:
    if b'5G' in p:
        # find the ascii run
        i=p.find(b'5G')
        j=i
        while j<len(p) and 32<=p[j]<127: j+=1
        pn=p[i:j].decode('latin1')
        key=(p[:i].hex(),pn)
        if key in seen: continue
        seen.add(key)
        print(f"  hdr={p[:i].hex()}  part={pn:12s}  full={p.hex()}")

# 2) classify by (len, first bytes) to find level/voltage reports
print("\n=== payload shape histogram (len, first 3 bytes) ===")
sh=Counter((len(p), p[:3].hex()) for p in G)
for (ln,h3),n in sh.most_common(25):
    print(f"  n={n:5d} len={ln:3d} head={h3}")
