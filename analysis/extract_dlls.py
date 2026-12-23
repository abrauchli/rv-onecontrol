import struct, os, sys
import lz4.block  # pip install lz4
BLOB=sys.argv[1] if len(sys.argv)>1 else "blob/lib/arm64-v8a/libassemblies.arm64-v8a.blob.so"
OUT="dlls"
os.makedirs(OUT, exist_ok=True)
data=open(BLOB,"rb").read()

# find all XALZ block offsets
offs=[]
i=0
while True:
    j=data.find(b"XALZ", i)
    if j<0: break
    offs.append(j); i=j+4
offs.append(len(data))
print(f"XALZ blocks: {len(offs)-1}")

ok=0; fail=0
for k in range(len(offs)-1):
    o=offs[k]; end=offs[k+1]
    idx=struct.unpack_from("<I", data, o+4)[0]
    usize=struct.unpack_from("<I", data, o+8)[0]
    comp=data[o+12:end]
    try:
        raw=lz4.block.decompress(comp, uncompressed_size=usize)
    except Exception as e:
        # trailing bytes can upset it; retry trimming
        try:
            raw=lz4.block.decompress(comp[:usize*2], uncompressed_size=usize)
        except Exception as e2:
            fail+=1; continue
    # name from PE metadata module name: look for '<something>.dll\x00' near typical spot
    name=None
    p=raw.find(b".dll\x00")
    if p>0:
        s=p
        while s>0 and 32<=raw[s-1]<127: s-=1
        cand=raw[s:p+4].decode("latin1")
        if 3<len(cand)<80: name=cand
    fn=f"{idx:03d}_{(name or 'unknown').replace('/','_')}"
    if not fn.endswith(".dll"): fn+=".dll"
    open(os.path.join(OUT,fn),"wb").write(raw)
    ok+=1
print(f"extracted {ok}, failed {fail}")
