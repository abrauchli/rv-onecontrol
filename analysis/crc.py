samples = [
    ("440180d667028380"),
    ("440180d6700283b0"),
    ("440180d667028062"),
    ("440180d670028052"),
    ("440180d6d40283d8"),
    ("440180d6d402803a"),
    ("440180d64d02809c"),
    ("440180d64d02837e"),
]
frames = [bytes.fromhex(s) for s in samples]
data = [f[:-1] for f in frames]
ck   = [f[-1]  for f in frames]

def crc8(buf, poly, init, refin, refout, xorout):
    def rev8(b):
        r=0
        for _ in range(8):
            r=(r<<1)|(b&1); b>>=1
        return r
    crc=init
    for b in buf:
        if refin: b=rev8(b)
        crc^=b
        for _ in range(8):
            crc = ((crc<<1)^poly)&0xff if (crc&0x80) else (crc<<1)&0xff
    if refout: crc=rev8(crc)
    return crc^xorout

found=[]
# try CRC over full data, and over data without the fixed 4-byte header
ranges = {"full": lambda f: f, "no_hdr(4)": lambda f: f[4:], "no_hdr(2)": lambda f: f[2:]}
for rname, rf in ranges.items():
    for poly in range(256):
        for init in range(256):
            for refin in (False,True):
                for refout in (False,True):
                    for xorout in (0,0xff):
                        ok=all(crc8(rf(d), poly, init, refin, refout, xorout)==c for d,c in zip(data,ck))
                        if ok:
                            found.append((rname,poly,init,refin,refout,xorout))
    print(rname, "done")
for f in found[:20]:
    print("MATCH", f)
if not found:
    print("no simple CRC8 match; trying additive/xor variants")
    for rname, rf in ranges.items():
        for init in range(256):
            if all((sum(rf(d))+init)&0xff==c for d,c in zip(data,ck)):
                print("SUM match", rname, "init", init)
            x=init
            if all(__import__("functools").reduce(lambda a,b:a^b, rf(d), init)==c for d,c in zip(data,ck)):
                print("XOR match", rname, "init", init)
