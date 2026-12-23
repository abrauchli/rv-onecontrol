import struct, sys
# --- Crc8 (exact port from IDS.Portable.Common) ---
TABLE=[0,94,188,226,97,63,221,131,194,156,126,32,163,253,31,65,157,195,33,127,252,162,64,30,95,1,227,189,62,96,130,220,35,125,159,193,66,28,254,160,225,191,93,3,128,222,60,98,190,224,2,92,223,129,99,61,124,34,192,158,29,67,161,255,70,24,250,164,39,121,155,197,132,218,56,102,229,187,89,7,219,133,103,57,186,228,6,88,25,71,165,251,120,38,196,154,101,59,217,135,4,90,184,230,167,249,27,69,198,152,122,36,248,166,68,26,153,199,37,123,58,100,134,216,91,5,231,185,140,210,48,110,237,179,81,15,78,16,242,172,47,113,147,205,17,79,173,243,112,46,204,146,211,141,111,49,178,236,14,80,175,241,19,77,206,144,114,44,109,51,209,143,12,82,176,238,50,108,142,208,83,13,239,177,240,174,76,18,145,207,45,115,202,148,118,40,171,245,23,73,8,86,180,234,105,55,213,139,87,9,235,181,54,104,138,212,149,203,41,119,244,170,72,22,233,183,85,11,136,214,52,106,43,117,151,201,74,20,246,168,116,42,200,150,21,75,169,247,182,232,10,84,215,137,107,53]
def crc8(buf):
    c=0x55
    for b in buf: c=TABLE[(c^b)&0xFF]
    return c

# --- CobsDecoder (numDataBits=6, useCrc=True), exact port ---
class Cobs:
    def __init__(s,bits=6,use_crc=True):
        s.LSB=1<<bits; s.MAXD=s.LSB-1; s.use_crc=use_crc
        s.reset()
    def reset(s): s.code=0; s.out=bytearray()
    def byte(s,b):
        if b==0:
            res=None
            if s.code==0 and len(s.out)>(1 if s.use_crc else 0):
                if s.use_crc:
                    got=s.out[-1]; body=s.out[:-1]
                    calc=crc8(body)
                    res=(bytes(body), got, calc==got)
                else:
                    res=(bytes(s.out),None,True)
            s.reset(); return res
        if s.code<=0: s.code=b&0xFF
        else: s.code-=1; s.out.append(b)
        if (s.code & s.MAXD)==0:
            while s.code>0: s.out.append(0); s.code-=s.LSB
        return None

# --- feed the captured phone->gw 6969 stream ---
PORT=6969
def packets(p):
    f=open(p,"rb");struct.unpack("<I",f.read(24)[:4])
    while True:
        h=f.read(16)
        if len(h)<16:break
        _,_,incl,_=struct.unpack("<IIII",h);d=f.read(incl)
        if len(d)<incl:break
        yield d
def main(path):
    dec=Cobs()
    payloads=[]
    for eth in packets(path):
        if len(eth)<14 or struct.unpack(">H",eth[12:14])[0]!=0x0800: continue
        ip=eth[14:]
        if len(ip)<20 or ip[9]!=6: continue
        tcp=ip[(ip[0]&0xf)*4:]
        if len(tcp)<20: continue
        sp,dp=struct.unpack(">HH",tcp[0:4])
        if dp!=PORT: continue     # phone -> gateway
        pl=tcp[(tcp[12]>>4)*4:]
        for b in pl:
            r=dec.byte(b)
            if r: payloads.append(r)

    CT={0:"Unknown",1:"GetDevices",2:"GetDevicesMetadata",3:"RemoveOffline",4:"RenameDevice",5:"SetRTC",64:"ActionSwitch",65:"ActionMovement",66:"ActionGenGenie",67:"ActionDimmable",68:"ActionRgb",69:"ActionHvac",70:"ActionAccessoryGw",96:"GetFirmwareInfo"}
    from collections import Counter
    print(f"decoded payloads: {len(payloads)}   crc-ok: {sum(1 for _,_,ok in payloads if ok)}")
    tally=Counter()
    for body,crc,ok in payloads:
        ct=body[2] if len(body)>2 else -1
        tally[CT.get(ct,hex(ct))]+=1
    print("command types:", tally.most_common())
    print("\n--- ActionSwitch payloads (type 64) ---")
    for body,crc,ok in payloads:
        if len(body)>2 and body[2]==64:
            cid=body[0]|(body[1]<<8)
            tableId=body[3]; state=body[4]; devids=body[5:]
            print(f"  cid={cid:5d} tableId=0x{tableId:02x} state={state} devids={devids.hex()} crcok={ok}  raw={body.hex()}")

if __name__ == "__main__":
    main(sys.argv[1] if len(sys.argv) > 1 else "oc-dec.pcap")
