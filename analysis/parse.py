import struct, sys

PATH = "/tmp/claude-1000/-home-blk/eb68cd65-32dc-4a34-a975-ddf68f4a566b/scratchpad/oc-dec.pcap"
PORT = 6969

def packets(path):
    with open(path, "rb") as f:
        gh = f.read(24)
        magic = struct.unpack("<I", gh[:4])[0]
        if magic == 0xa1b2c3d4:
            end, nano = "<", False
        elif magic == 0xd4c3b2a1:
            end, nano = ">", False
        elif magic == 0xa1b23c4d:
            end, nano = "<", True
        else:
            end, nano = "<", False
        while True:
            ph = f.read(16)
            if len(ph) < 16:
                break
            ts_sec, ts_frac, incl, orig = struct.unpack(end + "IIII", ph)
            data = f.read(incl)
            if len(data) < incl:
                break
            ts = ts_sec + ts_frac / (1e9 if nano else 1e6)
            yield ts, data

def hhmmss(ts):
    import time
    t = time.gmtime(ts)
    # capture local tz was likely local; file used local wallclock in tcpdump display.
    return time.strftime("%H:%M:%S", t) + ("%.3f" % (ts % 1))[1:]

count = 0
for ts, eth in packets(PATH):
    if len(eth) < 14:
        continue
    etype = struct.unpack(">H", eth[12:14])[0]
    off = 14
    if etype == 0x8100:  # VLAN
        etype = struct.unpack(">H", eth[16:18])[0]
        off = 18
    if etype != 0x0800:
        continue
    ip = eth[off:]
    if len(ip) < 20:
        continue
    ihl = (ip[0] & 0x0f) * 4
    proto = ip[9]
    if proto != 6:  # TCP
        continue
    src = ".".join(str(b) for b in ip[12:16])
    dst = ".".join(str(b) for b in ip[16:20])
    tcp = ip[ihl:]
    if len(tcp) < 20:
        continue
    sport, dport = struct.unpack(">HH", tcp[0:4])
    if PORT not in (sport, dport):
        continue
    doff = (tcp[12] >> 4) * 4
    payload = tcp[doff:]
    if not payload:
        continue
    direction = "PHONE->GW" if dport == PORT else "GW->PHONE"
    print(f"{ts:.6f}\t{hhmmss(ts)}\t{direction}\t{len(payload)}\t{payload.hex()}")
    count += 1
sys.stderr.write(f"total payload pkts: {count}\n")
