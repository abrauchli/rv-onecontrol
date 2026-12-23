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
#   rv-lan-access.sh install-hook   # re-apply laptop half on every reconnect;
#                                   # run it again after changing this script or
#                                   # the settings, the hook uses root-owned copies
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
HOOK_SCRIPT=/usr/local/lib/rv-onecontrol/rv-lan-access.sh # root's copy of this script

die() { echo "rv-lan-access: $*" >&2; exit 1; }
say() { echo "==> $*"; }

# Run this as your normal user, not under sudo: it escalates only the commands
# that need it, and it reads your own settings file.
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

# Is the upstream router really $GW? If it isn't, a default route via $GW leads
# nowhere, and `onlink` makes the kernel accept it without complaint. Ask
# NetworkManager first, since the kernel's default route may be missing. If
# neither knows a gateway, there is no default route to lose either, so go on.
gateway_matches() {
  local gw
  gw=$(nmcli -g IP4.GATEWAY dev show "$WIFI" 2>/dev/null | head -n1)
  [ -n "$gw" ] || gw=$(ip route show default dev "$WIFI" | awk '$2 == "via" {print $3; exit}')
  [ "$gw" = "$GW" ] && return 0
  if [ -z "$gw" ]; then
    echo "rv-lan-access: the gateway of $WIFI is unknown, assuming GW=$GW" >&2
    return 0
  fi
  echo "rv-lan-access: the gateway of $WIFI is '$gw', not GW=$GW" >&2
  return 1
}

# The laptop's address on $WIFI.
laptop_ip() {
  ip -o -4 addr show dev "$WIFI" 2>/dev/null | awk '{print $4; exit}' | cut -d/ -f1
}

# Die unless the laptop half can be applied. `up` checks this before it changes
# the coach router, which can take minutes to answer.
check_laptop() {
  [ -n "$(laptop_ip)" ] || die "no IPv4 address on $WIFI"
  gateway_matches || die "laptop routes left alone; the trick only works while the upstream router is $GW"
}

# set_default <source address> [extra route flags]: replace the default route on
# $WIFI, or put the old one back.
set_default() {
  local src="$1" old; shift
  old=$(ip route show default dev "$WIFI" | head -n1)
  $SUDO ip route flush default dev "$WIFI"
  $SUDO ip route add default via "$GW" dev "$WIFI" "$@" proto dhcp \
        src "$src" metric "$METRIC" && return 0
  # shellcheck disable=SC2086 # a route is a list of words
  [ -n "$old" ] && $SUDO ip route add $old dev "$WIFI"
  return 1
}

laptop_up() {
  local src
  check_laptop
  src=$(laptop_ip)

  # Flush first. NetworkManager re-adds a plain (non-onlink) default on every
  # DHCP renew, and a duplicate is actively harmful: if the kernel picks the
  # plain one it resolves $GW through our own /32 and hairpins all internet
  # traffic through the coach router.
  say "laptop: onlink default via $GW, and $GW/32 via $ROUTER"
  set_default "$src" onlink || die "could not set the onlink default route"
  $SUDO ip route replace "$GW/32" via "$ROUTER" dev "$WIFI" metric 100 \
        || die "could not set the host route"
}

laptop_down() {
  local src
  src=$(laptop_ip)
  say "laptop: restore normal routing"
  $SUDO ip route del "$GW/32" 2>/dev/null
  if [ -n "$src" ]; then
    if gateway_matches; then
      set_default "$src" || echo "rv-lan-access: could not restore the default route" >&2
    else
      say "laptop: default route left alone"
    fi
  fi
}

# --- NetworkManager hook -----------------------------------------------------

# Print the hook. NetworkManager runs it as root, so nothing in it may lead to a
# file that a user can write: it calls root's copy of this script, with the
# settings baked in and CONF pointing nowhere.
hook_text() {
  local q_wifi q_ssid
  q_wifi=$(printf %q "$WIFI"); q_ssid=$(printf %q "$SSID")
  cat <<EOF
#!/bin/bash
# Installed by rv-lan-access.sh. Re-applies the laptop-side routes that let
# onecontrol reach the OneControl gateway, because NetworkManager replaces the
# default route on every reconnect and DHCP renew. Scoped to one SSID so it
# cannot affect any other network.
[ "\$1" = $q_wifi ] || exit 0
[ "\${CONNECTION_ID:-}" = $q_ssid ] || exit 0
case "\$2" in
  up|dhcp4-change) ;;
  *) exit 0 ;;
esac
export CONF=/dev/null
export ROUTER=$ROUTER GW=$GW METRIC=$METRIC WIFI=$q_wifi SSID=$q_ssid
exec $HOOK_SCRIPT laptop
EOF
}

# The settings end up in a script that root runs.
check_settings() {
  local ipv4='^[0-9]{1,3}(\.[0-9]{1,3}){3}$'
  [[ "$ROUTER" =~ $ipv4 ]] || die "ROUTER is not an IPv4 address: $ROUTER"
  [[ "$GW" =~ $ipv4 ]] || die "GW is not an IPv4 address: $GW"
  [[ "$METRIC" =~ ^[0-9]+$ ]] || die "METRIC is not a number: $METRIC"
  [[ "$WIFI" =~ ^[A-Za-z0-9._-]+$ ]] || die "WIFI is not an interface name: $WIFI"
}

install_hook() {
  # Under sudo, $HOME is root's and your settings would be missed.
  [ -z "${SUDO_USER:-}" ] || die "run install-hook as yourself, without sudo"
  check_settings
  $SUDO install -D -o root -g root -m 755 "$(readlink -f "$0")" "$HOOK_SCRIPT" \
    || die "could not install $HOOK_SCRIPT"
  hook_text | $SUDO tee "$HOOK" >/dev/null || die "could not write $HOOK"
  $SUDO chown root:root "$HOOK" || die "could not make root the owner of $HOOK"
  $SUDO chmod 755 "$HOOK" || die "could not make $HOOK executable"
  say "installed $HOOK (fires on '$SSID' over $WIFI)"
  say "it uses copies of this script and of the settings; run install-hook again after changing them"
}

uninstall_hook() {
  $SUDO rm -f "$HOOK" "$HOOK_SCRIPT" || die "could not remove $HOOK"
  $SUDO rmdir "$(dirname "$HOOK_SCRIPT")" 2>/dev/null
  say "removed $HOOK"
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
  up)             check_laptop; router_up; laptop_up; status ;;
  laptop)         laptop_up ;;
  down)           laptop_down; rcmd "ipfw delete 11999" >/dev/null 2>&1
                  say "router keeps $LAN_IP until it reboots"
                  [ ! -e "$HOOK" ] || say "the hook is still installed and re-applies the routes on the next reconnect; remove it with uninstall-hook" ;;
  status)         status ;;
  install-hook)   install_hook ;;
  uninstall-hook) uninstall_hook ;;
  *) die "usage: $0 [up|laptop|down|status|install-hook|uninstall-hook]" ;;
esac
