# Reaching the gateway from another network

The normal way to use `rv-onecontrol` is to join the coach's own `MyRV_*` WiFi.
This document is for the case where that isn't what you want: the coach router is
wired behind a **second** router — a Starlink dish, a campground uplink, a
travel router — and you'd rather keep your laptop on *that* network, with
internet, and still reach the coach.

It can be done with routing alone, on one WiFi interface, with no extra
hardware. But the obvious approaches all fail, and they fail for interesting
reasons, so this is the long version. The working configuration is scripted in
[`scripts/rv-lan-access.sh`](../scripts/rv-lan-access.sh).

> Worked out against one specific setup (a Realtek/eCos coach router in front of
> a ~2019 IdsCan gateway). The *shape* of the problem is general; the interface
> names, rule numbers, and web endpoints are not.

## The collision

The OneControl gateway answers on a fixed **`192.168.1.1:6969`**. That address is
also the factory LAN address of a large fraction of consumer routers — including
Starlink's. So on a laptop joined to the upstream network, `192.168.1.1` means
two different machines at once:

- the **default gateway**, which is how packets reach the internet, and
- the **OneControl gateway**, which is what you want to talk to.

Every simple fix dies on this. You cannot add a route for `192.168.1.1` that
points somewhere else, because the default route *itself* has to resolve
`192.168.1.1` as its next hop — so your new route hijacks the internet, or the
lookup goes circular. One address genuinely cannot be two next hops.

## The topology

In the reference setup:

```
laptop  192.168.1.25/24                     (upstream WiFi)
   |
   |  upstream router / dish   192.168.1.1  <-- collision, half 1
   |
coach router ("the .160")
   eth1  WAN  192.168.1.160/24              (leased from upstream)
   eth0 + wlan0  LAN bridge, broadcasts MyRV_<serial>
        |
   OneControl "Ethernet Bridge"  192.168.1.1/24   <-- collision, half 2
        (device 0x23, CAN-to-Ethernet Gateway, MAC d8:d7:23:…)
```

The gateway is a **wired** device on the coach router's LAN bridge, and the
coach router is itself the `MyRV_*` access point — so your phone's app traffic
goes through this router too. That matters; see [The phone](#the-phone).

## Why it doesn't work out of the box

Three separate faults, stacked. Each one alone is enough to block everything.

**1. The coach router's WAN owns `192.168.1.0/24`.** It leased `192.168.1.160`
from the upstream router, so as far as its routing table is concerned the whole
`192.168.1.0/24` — the gateway's address included — lives out on the WAN. A
packet for `.1` arriving from your laptop gets sent straight back out to the
upstream router.

**2. The WAN DHCP client installs a `/32` host route for its own gateway.**

```
192.168.1.1   0.0.0.0   255.255.255.255   UH   eth1
```

A `/32` outranks everything you can add. This is the one that wastes an
afternoon: `route add` returns success, prints nothing, changes nothing.

**3. The firmware auto-renumbers its own LAN.** The saved config says the LAN is
`192.168.1.2/24` — deliberately the same subnet as the gateway, which is how the
factory setup works. But when the WAN lease collides with it, the firmware
silently rewrites the *running* LAN to `192.168.0.2`, keeping the mask. So the
coach router itself can no longer reach the gateway on its own LAN. You can watch
this happen live: save `192.168.1.2` in the LAN form, then read back `ifconfig`
and find `192.168.0.2`.

## The fix

Two halves, one on each machine.

### Router: a `/28` that outranks the WAN

Give the LAN interface an address on the gateway's subnet with a mask **longer
than the WAN's `/24`**, so longest-prefix match sends `.1` to the LAN side:

```sh
ifconfig eth0 192.168.1.2 netmask 255.255.255.240   # 192.168.1.0/28
route delete -host 192.168.1.1                      # drop the DHCP /32
ipfw add 11999 skipto 60000 ip from any to 192.168.1.1 in recv eth1
```

Why a `/28` and not something wider:

- it must **contain** `192.168.1.1`, and
- it must **exclude the laptop's own address** (`192.168.1.25` here). If the LAN
  net covered `.25`, the router would try to answer you out of the LAN port and
  you'd lose access to it entirely.

`192.168.1.0/28` spans `.0–.15`: gateway in, laptop out, with `.4–.14` left over
for a DHCP pool. A `/23` — the intuitive "just widen the LAN" move — does **not**
work: `/23` is *shorter* than the WAN's `/24`, so `.1` still leaves via the WAN.

The `ipfw` rule is needed because the stock inbound rule only admits traffic
aimed at the LAN network:

```
12000  skipto 60000 ip from any to 192.168.0.0/24 in recv eth1
```

Anything else falls through to `58000 deny ip from any to any in recv eth1`.

### Laptop: `onlink`

```sh
ip route flush default dev wlo1
ip route add default via 192.168.1.1 dev wlo1 onlink proto dhcp \
   src 192.168.1.25 metric 600
ip route replace 192.168.1.1/32 via 192.168.1.160 dev wlo1 metric 100
```

`onlink` is the whole trick. It tells the kernel **not** to resolve the gateway
address through the routing table — just assume it's directly reachable on
`wlo1` and ARP for it. That breaks the circularity, freeing `192.168.1.1` to be a
*destination* with its own `/32` pointed at the coach router. Linux picks the
link-layer address by **next hop**, not by destination, so the two coexist:
internet traffic goes to the upstream router's MAC, gateway traffic to the coach
router's MAC, both out the same interface.

**Flush before adding.** NetworkManager re-adds a plain, non-`onlink` default on
every DHCP renew. Two defaults at the same metric is worse than useless: if the
kernel picks the plain one, it resolves `192.168.1.1` through your own `/32` and
hairpins all internet traffic through the coach router. The NetworkManager hook
(`rv-lan-access.sh install-hook`) exists to re-apply this on every reconnect.

All of this only holds while the upstream router really is `192.168.1.1`, and
with `onlink` the kernel accepts a wrong next hop without an error. So the script
compares `GW` with the gateway of the current lease first and leaves the routes
alone if they differ.

### No NAT is required

An earlier plan assumed the return path needed SNAT — the gateway is `/24`, so it
sees `192.168.1.25` as on-link and should ARP for a laptop that isn't on its
segment. In practice it replies to the **link-layer source of the incoming
frame**, which is the coach router, and the reply routes back normally. Measured,
not assumed: 12 SYNs out, 12 SYN-ACKs back.

This is fortunate, because NAT is not available on this firmware:

| Attempted | Result |
|---|---|
| `natd` port redirect to `192.168.1.1` | Refused: target outside the LAN subnet. The GUI saves the rule; `natd` drops it, and the matching `ipfw` counter stays at 0. |
| In-kernel `ipfw nat` | Not compiled in; the rule won't load. |
| Proxy ARP | No `arp` command in the firmware shell. |
| Userland proxy | No `nc`, `socat`, or `telnet` on the box. |

## Diagnosing on the router

The web UI exposes a root shell at `syscmd.htm` (`formSysCmd.htm`, field
`sysCmd`; the POST 302s, and output lands in the `<textarea name="msg">` of the
next `syscmd.htm` GET). Two tools carry the whole investigation:

```sh
show route                                     # the routing table
ipfw add 20 count ip from 192.168.1.1 to any in recv eth0
ipfw show | grep '^00020'                      # packets/bytes
```

`count` rules are non-destructive — they tally and fall through — so you can
instrument the live path freely. Insert them **below rule 52**, or the stock
`allow` rules match first and your counter never sees the traffic. They answer
questions no other tool on this box can:

- *Is the gateway even on the LAN?* Count `from 192.168.1.1 … in recv eth0`.
- *Which way do our packets leave?* Compare `out xmit eth0` against `out xmit eth1`.
- *What's the gateway's netmask?* Count its broadcasts. Traffic to
  `192.168.1.255` and none to `192.168.255.255` means `/24`.
- *Does it have a working default gateway?* Count traffic to anything off its own
  subnet. Here: zero, so it never routes — which is why a spoofed off-subnet
  source address is not a viable trick.

### Hazards

- **Don't run `ping` on the router.** It wedges the single-threaded httpd for
  around four minutes. It does recover unaided — wait, don't power-cycle. Drive
  test traffic from the laptop instead.
- **The static-route web form (`formRouteAdd.htm`) hangs** and never persists.
  Use the shell.
- `route add -host … -interface eth0` is accepted and **ignored** — the stack
  picks the egress from the destination's subnet. Hence the `/28`.
- `route`, `ping`, and `netstat` print to the serial console, not to the web
  textarea. `ifconfig`, `show`, and `ipfw` do return output.
- Applying LAN settings **reloads the firewall**, dropping rule `11999`. Re-add it.

## Persistence

The router half does **not** survive a reboot: the auto-renumber reasserts, and
the WAN DHCP client reinstalls its `/32`. Nothing in the web UI prevents either —
the LAN address is rewritten at apply time, before it's ever stored. So after any
power cycle of the coach router, re-run:

```sh
./scripts/rv-lan-access.sh up
```

The laptop half survives reboots but not reconnects; the NetworkManager hook
handles that:

```sh
./scripts/rv-lan-access.sh install-hook     # scoped to one SSID
```

NetworkManager runs the hook as root. So it doesn't use the script in your
checkout or your `lan-access.conf`, which any of your programs could change, but
root-owned copies: the script in `/usr/local/lib/rv-onecontrol/`, and the settings
in the hook itself. **Run `install-hook` again after changing either** — and once
if you installed the hook before it worked this way.

## The phone

Because the coach router is the `MyRV_*` access point, the phone app depends on
the same routing. Under the collision — LAN renumbered to `192.168.0.x`, phone
leased `192.168.0.10x`, gateway at `192.168.1.1` — the phone's traffic is
off-subnet, goes to the router, and gets forwarded out to the upstream network.
**So the app can't work while the upstream router is powered up**, and does work
when it isn't, because the LAN reverts to its native `192.168.1.2/24` and
everything is on-link again.

Setting the LAN to `/28` with a DHCP pool of `192.168.1.4–14` should fix that
too: the phone gets an address on the gateway's own subnet and talks to it
directly, as the factory intended. Confirm by checking the address the phone
actually receives — if it's `192.168.0.x`, the DHCP server is still serving the
renumbered pool and the phone will need a static address instead
(`192.168.1.5/28`, gateway `192.168.1.2`).

## Reverting

```sh
./scripts/rv-lan-access.sh down             # laptop routes, and the ipfw hole
./scripts/rv-lan-access.sh uninstall-hook   # else the hook re-applies the routes
```

Rebooting the coach router undoes everything else it did at runtime. The one
change that is written to flash is the LAN mask and DHCP pool, in the LAN setup
page — restore the mask to `255.255.255.0` and the pool to its original range to
put it back exactly as it was.
