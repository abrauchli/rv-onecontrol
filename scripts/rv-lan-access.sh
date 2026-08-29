#!/usr/bin/env bash
#
# rv-lan-access.sh — reach the OneControl gateway while staying on another WiFi.
#
# Normally you join the coach's own `MyRV_*` network to use `onecontrol`. If the
# coach router is instead wired behind a second router (a Starlink dish, say),
# you can keep your laptop on that network — internet and all — and still reach
# the gateway. See docs/NETWORKING.md for the full explanation.
#
# The short version. The OneControl gateway sits at a fixed 192.168.1.1, which
# is also the default LAN address of most consumer routers — so the address
# means two different things at once, and every naive fix collapses on that
# collision. Two independent problems fall out of it:
#
#   On the coach router, its WAN interface owns 192.168.1.0/24 (it got a lease
#   from the upstream router), so packets for .1 leave via the WAN instead of
#   reaching the gateway on the LAN bridge. Its WAN DHCP client also installs a
#   /32 host route for its own gateway, which outranks any route you add — this
#   is why `route add` appears to succeed and changes nothing.
#
#   On the laptop, 192.168.1.1 is both the default gateway and the destination
#   you want. One address cannot be two next hops.
#
# The fixes:
#
#   Router — give the LAN interface a /28 that contains .1. It is MORE specific
#   than the WAN's /24, so .1 finally resolves to the LAN side, while the /28
#   stays small enough to exclude the laptop's own address so the router can
#   still answer it. Delete the WAN DHCP /32, and open one ipfw hole: the stock
#   inbound rule only admits traffic addressed to the LAN network.
#
#   Laptop — mark the default route `onlink`. That tells the kernel not to
#   resolve the gateway address through the routing table, which frees .1 as a
#   *destination* for a /32 route pointed at the coach router. One interface,
#   two roles, no extra hardware.
#
# The router half is runtime-only: this firmware auto-renumbers its LAN off
# 192.168.1.x whenever the WAN collides with it, so re-run `up` after any power
# cycle of the coach router. The laptop half is re-applied automatically if you
# install the NetworkManager hook (`install-hook`), because NetworkManager
# re-adds a plain default route on every DHCP renew.
#
# Usage:
#   rv-lan-access.sh up             # apply both halves
#   rv-lan-access.sh laptop         # laptop routes only (what the hook calls)
#   rv-lan-access.sh down           # revert the laptop half, close the ipfw hole
#   rv-lan-access.sh status         # show routes and probe reachability
#   rv-lan-access.sh install-hook   # re-apply laptop half on every reconnect
#   rv-lan-access.sh uninstall-hook
#
# Settings come from the environment or ~/.config/onecontrol/lan-access.conf.
# This targets one specific (Realtek/eCos) coach router; treat the addresses as
# defaults to adjust, not as universal truths.

set -uo pipefail

CONF="${CONF:-$HOME/.config/onecontrol/lan-access.conf}"
[ -r "$CONF" ] && . "$CONF"

ROUTER="${ROUTER:-192.168.1.160}"      # coach router, as seen from the laptop
AUTH="${AUTH:-admin:admin}"            # its web credentials
GW="${GW:-192.168.1.1}"                # OneControl gateway (and upstream router)
LAN_IP="${LAN_IP:-192.168.1.2}"        # give the router this on its LAN side
LAN_MASK="${LAN_MASK:-255.255.255.240}" # /28: contains $GW, excludes the laptop
WIFI="${WIFI:-wlo1}"
SSID="${SSID:-OrbitalSync}"            # upstream network the hook fires on
METRIC="${METRIC:-600}"
HOOK=/etc/NetworkManager/dispatcher.d/90-rv-onecontrol

die() { echo "rv-lan-access: $*" >&2; exit 1; }
say() { echo "==> $*"; }

# Run this as your normal user, not under sudo: it escalates only the commands
# that need it, and `install-hook` records paths relative to the invoking user.
SUDO=sudo
[ "$(id -u)" = 0 ] && SUDO=""
# If sudo needs a password, prefer a graphical askpass helper when the caller
# asked for one (SUDO_ASKPASS set) or when there is no tty to type into anyway
# (an editor, a desktop launcher, NetworkManager).
if [ -n "$SUDO" ] && ! sudo -n true 2>/dev/null; then
  if [ -n "${SUDO_ASKPASS:-}" ] || [ ! -t 0 ]; then
    : "${SUDO_ASKPASS:=/usr/bin/ssh-askpass}"
    if [ -x "$SUDO_ASKPASS" ]; then
      export SUDO_ASKPASS
      SUDO="sudo -A"
    elif [ ! -t 0 ]; then
      die "sudo needs a password and no tty or SUDO_ASKPASS helper is available"
    fi
  fi
fi

# --- coach router (eCos shell exposed by syscmd.htm) -------------------------

rcmd() {
  curl -s -m 20 -o /dev/null --basic -u "$AUTH" \
    --data-urlencode "sysCmd=$1" \
    --data-urlencode "submit-url=/syscmd.htm" \
    --data-urlencode "apply=Apply" \
    "http://$ROUTER/formSysCmd.htm" || return 1
  sleep 1
  curl -s -m 20 --basic -u "$AUTH" "http://$ROUTER/syscmd.htm" \
    | tr -d '\r' \
    | awk '/<textarea/{f=1;sub(/.*<textarea[^>]*>/,"")} f{print}' \
    | sed -n '1,/<\/textarea>/p' | sed 's|</textarea>.*||'
}

alive() {
  curl -s -m 8 -o /dev/null -w '%{http_code}' --basic -u "$AUTH" \
    "http://$ROUTER/portfw.htm" 2>/dev/null
}

# Its httpd is single-threaded and wedges under load; it recovers unaided, so
# wait rather than retrying harder.
wait_alive() {
  for _ in $(seq 1 20); do
    [ "$(alive)" = "200" ] && return 0
    sleep 10
  done
  return 1
}

router_up() {
  [ "$(alive)" = "200" ] || { say "waiting for $ROUTER"; wait_alive || die "$ROUTER unreachable"; }

  say "router: LAN interface -> $LAN_IP/$LAN_MASK (beats the WAN's /24 for $GW)"
  rcmd "ifconfig eth0 $LAN_IP netmask $LAN_MASK" >/dev/null; sleep 3

  say "router: drop the WAN DHCP /32 host route for $GW"
  rcmd "route delete -host $GW" >/dev/null; sleep 2

  say "router: admit inbound WAN traffic addressed to $GW"
  rcmd "ipfw delete 11999" >/dev/null 2>&1; sleep 1
  rcmd "ipfw add 11999 skipto 60000 ip from any to $GW in recv eth1" >/dev/null; sleep 2
}

# --- laptop ------------------------------------------------------------------

laptop_up() {
  local src
  src=$(ip -o -4 addr show dev "$WIFI" 2>/dev/null | awk '{print $4}' | cut -d/ -f1)
  [ -n "$src" ] || die "no IPv4 address on $WIFI"

  # Flush first. NetworkManager re-adds a plain (non-onlink) default on every
  # DHCP renew, and a duplicate is actively harmful: if the kernel picks the
  # plain one it resolves $GW through our own /32 and hairpins all internet
  # traffic through the coach router.
  say "laptop: onlink default via $GW, and $GW/32 via $ROUTER"
  $SUDO ip route flush default dev "$WIFI"
  $SUDO ip route add default via "$GW" dev "$WIFI" onlink proto dhcp \
        src "$src" metric "$METRIC" || die "could not set the onlink default route"
  $SUDO ip route replace "$GW/32" via "$ROUTER" dev "$WIFI" metric 100 \
        || die "could not set the host route"
}

laptop_down() {
  local src
  src=$(ip -o -4 addr show dev "$WIFI" 2>/dev/null | awk '{print $4}' | cut -d/ -f1)
  say "laptop: restore normal routing"
  $SUDO ip route del "$GW/32" 2>/dev/null
  if [ -n "$src" ]; then
    $SUDO ip route flush default dev "$WIFI"
    $SUDO ip route add default via "$GW" dev "$WIFI" proto dhcp \
          src "$src" metric "$METRIC"
  fi
}

# --- NetworkManager hook -----------------------------------------------------

install_hook() {
  local self; self=$(readlink -f "$0")
  # If invoked under sudo, $HOME is root's; bake the *invoking* user's config
  # path so a later `lan-access.conf` is still honoured.
  local conf_path="$CONF" home
  if [ -n "${SUDO_USER:-}" ]; then
    home=$(getent passwd "$SUDO_USER" | cut -d: -f6)
    [ -n "$home" ] && conf_path="$home/.config/onecontrol/lan-access.conf"
  fi
  $SUDO tee "$HOOK" >/dev/null <<EOF
#!/bin/sh
# Installed by rv-lan-access.sh. Re-applies the laptop-side routes that let
# onecontrol reach the OneControl gateway, because NetworkManager replaces the
# default route on every reconnect and DHCP renew. Scoped to one SSID so it
# cannot affect any other network.
[ "\$1" = "$WIFI" ] || exit 0
[ "\$CONNECTION_ID" = "$SSID" ] || exit 0
case "\$2" in
  up|dhcp4-change) ;;
  *) exit 0 ;;
esac
# NetworkManager runs this as root, where \$HOME would point at /root and the
# config file would be missed; name it explicitly.
CONF="$conf_path" exec "$self" laptop
EOF
  $SUDO chmod 755 "$HOOK"
  $SUDO chown root:root "$HOOK"
  say "installed $HOOK (fires on '$SSID' over $WIFI)"
}

uninstall_hook() {
  $SUDO rm -f "$HOOK" && say "removed $HOOK"
}

# --- status ------------------------------------------------------------------

status() {
  echo "--- coach router routes ---"
  rcmd "show route" | sed -n '1,9p'
  echo "--- laptop routes ---"
  ip route show | grep -E "^default|$GW" || true
  local n; n=$(ip route show default dev "$WIFI" | wc -l)
  [ "$n" -gt 1 ] && echo "WARNING: $n default routes on $WIFI; re-run 'up' or install the hook"
  echo "--- reachability ---"
  if timeout 5 bash -c "exec 3<>/dev/tcp/$GW/6969" 2>/dev/null; then
    echo "OK   $GW:6969 reachable"
  else
    echo "FAIL $GW:6969 unreachable"
  fi
  if curl -s -m 8 -o /dev/null http://detectportal.firefox.com/success.txt; then
    echo "OK   internet up"
  else
    echo "FAIL no internet"
  fi
}

case "${1:-up}" in
  up)             router_up; laptop_up; status ;;
  laptop)         laptop_up ;;
  down)           laptop_down; rcmd "ipfw delete 11999" >/dev/null 2>&1
                  say "router keeps $LAN_IP until it reboots" ;;
  status)         status ;;
  install-hook)   install_hook ;;
  uninstall-hook) uninstall_hook ;;
  *) die "usage: $0 [up|laptop|down|status|install-hook|uninstall-hook]" ;;
esac
