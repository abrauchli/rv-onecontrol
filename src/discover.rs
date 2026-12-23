//! Finding the gateway on the local network, and NetworkManager helpers.
//!
//! The OneControl gateway has no fixed address across coaches/sessions (the
//! reference capture reached it at `192.168.1.1:6969`, but a given `MyRV_*`
//! network may hand you a different subnet and put the gateway elsewhere). So
//! we discover it: check the WiFi SSID, then TCP-scan the local `/24` for
//! something listening on port 6969, and also probe the known off-subnet
//! address. NetworkManager (`nmcli`) is used for SSID info and connecting.

use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::process::Command;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

pub const PORT: u16 = 6969;
/// Address the reference capture used (often off-subnet; probed as a fallback).
pub const CAPTURE_GATEWAY: Ipv4Addr = Ipv4Addr::new(192, 168, 1, 1);

/// Run `nmcli` and return its output, for parsing. It translates some values
/// ("yes") even in terse mode, hence the locale.
fn nmcli(args: &[&str]) -> std::io::Result<String> {
    let out = Command::new("nmcli")
        .args(args)
        .env("LC_ALL", "C.UTF-8")
        .output()
        .map_err(|e| std::io::Error::new(e.kind(), format!("can't run nmcli: {e}")))?;
    if !out.status.success() {
        let why = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(std::io::Error::other(format!("nmcli failed: {why}")));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// The WiFi SSID currently connected on this host, via `nmcli`. `None` if there
/// is none or `nmcli` failed; [`wifi_ssid`] tells the two apart.
pub fn current_ssid() -> Option<String> {
    wifi_ssid().ok().flatten()
}

/// The WiFi SSID currently connected on this host, if any.
pub fn wifi_ssid() -> std::io::Result<Option<String>> {
    // Without `--rescan no`, nmcli blocks for a new scan whenever its list is
    // older than 30 s; the active network is in the old one too.
    let out = nmcli(&["-t", "-f", "active,ssid", "dev", "wifi", "list", "--rescan", "no"])?;
    Ok(active_ssid(&out))
}

fn active_ssid(nmcli_output: &str) -> Option<String> {
    nmcli_output
        .lines()
        .find_map(|l| l.strip_prefix("yes:").map(unescape_nmcli))
}

/// Available `MyRV_*` SSIDs seen in a scan (deduped); empty if `nmcli` failed,
/// see [`scan_myrv_ssids`].
pub fn list_myrv_ssids() -> Vec<String> {
    scan_myrv_ssids().unwrap_or_default()
}

/// Available `MyRV_*` SSIDs seen in a scan (deduped).
pub fn scan_myrv_ssids() -> std::io::Result<Vec<String>> {
    let mut v = Vec::new();
    for line in nmcli(&["-t", "-f", "ssid", "dev", "wifi", "list"])?.lines() {
        let ssid = unescape_nmcli(line);
        if ssid.starts_with("MyRV") && !v.contains(&ssid) {
            v.push(ssid);
        }
    }
    Ok(v)
}

/// Connect to a WiFi SSID via NetworkManager. `nmcli` asks for the password on
/// the terminal if it doesn't know it.
pub fn connect_ssid(ssid: &str) -> std::io::Result<()> {
    let status = Command::new("nmcli")
        .args(["--ask", "dev", "wifi", "connect", ssid])
        .status()?;
    if status.success() {
        Ok(())
    } else {
        Err(std::io::Error::other(format!(
            "nmcli failed to connect to {ssid}"
        )))
    }
}

/// Local IPv4 address, prefix length, and interface for the network we're on.
///
/// Prefers the **connected WiFi** interface (via nmcli) — that's the one joined
/// to the coach's `MyRV_*` network — falling back to the first non-virtual
/// interface with a global IPv4 (skipping bridges, docker, veth, VPNs, …). This
/// avoids picking a `virbr0`/`docker0` bridge that happens to sort first.
pub fn local_ipv4() -> Option<(Ipv4Addr, u8, String)> {
    if let Some(iface) = wifi_iface() {
        if let Some((ip, prefix)) = iface_ipv4(&iface) {
            return Some((ip, prefix, iface));
        }
    }
    let out = Command::new("ip")
        .args(["-o", "-4", "addr", "show", "scope", "global"])
        .output()
        .ok()?;
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        let parts: Vec<&str> = line.split_whitespace().collect();
        let iface = parts.get(1).copied().unwrap_or("");
        if is_virtual(iface) {
            continue;
        }
        let Some(pos) = parts.iter().position(|&p| p == "inet") else {
            continue;
        };
        if let Some((ip, prefix)) = parts.get(pos + 1).and_then(|c| c.split_once('/')) {
            if let (Ok(ip), Ok(prefix)) = (ip.parse(), prefix.parse()) {
                return Some((ip, prefix, iface.to_string()));
            }
        }
    }
    None
}

/// The connected WiFi interface name, per `nmcli`.
fn wifi_iface() -> Option<String> {
    for line in nmcli(&["-t", "-f", "device,type,state", "dev"]).ok()?.lines() {
        let f: Vec<&str> = line.splitn(3, ':').collect();
        if f.len() == 3 && f[1] == "wifi" && f[2].starts_with("connected") {
            return Some(f[0].to_string());
        }
    }
    None
}

fn iface_ipv4(iface: &str) -> Option<(Ipv4Addr, u8)> {
    let out = Command::new("ip")
        .args(["-o", "-4", "addr", "show", "dev", iface])
        .output()
        .ok()?;
    let s = String::from_utf8_lossy(&out.stdout);
    let parts: Vec<&str> = s.split_whitespace().collect();
    let pos = parts.iter().position(|&p| p == "inet")?;
    let (ip, prefix) = parts.get(pos + 1)?.split_once('/')?;
    Some((ip.parse().ok()?, prefix.parse().ok()?))
}

fn is_virtual(iface: &str) -> bool {
    const PREFIXES: &[&str] = &[
        "lo",
        "virbr",
        "docker",
        "veth",
        "br-",
        "tun",
        "tap",
        "wg",
        "vnet",
        "vmnet",
        "bond",
        "dummy",
        "tailscale",
        "zt",
    ];
    PREFIXES.iter().any(|p| iface.starts_with(p))
}

/// Default-route gateway (the AP), from `ip route show default`.
pub fn default_gateway() -> Option<Ipv4Addr> {
    let out = Command::new("ip")
        .args(["route", "show", "default"])
        .output()
        .ok()?;
    let s = String::from_utf8_lossy(&out.stdout);
    let mut it = s.split_whitespace();
    while let Some(tok) = it.next() {
        if tok == "via" {
            return it.next()?.parse().ok();
        }
    }
    None
}

/// TCP-scan `candidates` for a listener on [`PORT`], concurrently.
pub fn scan(candidates: &[Ipv4Addr], timeout: Duration) -> Vec<Ipv4Addr> {
    let (tx, rx) = mpsc::channel();
    let mut handles = Vec::new();
    for &ip in candidates {
        let tx = tx.clone();
        handles.push(thread::spawn(move || {
            let addr = SocketAddr::from((ip, PORT));
            if TcpStream::connect_timeout(&addr, timeout).is_ok() {
                let _ = tx.send(ip);
            }
        }));
    }
    drop(tx);
    let mut found: Vec<Ipv4Addr> = rx.iter().collect();
    for h in handles {
        let _ = h.join();
    }
    found.sort();
    found.dedup();
    found
}

/// Is `ip:PORT` reachable right now?
pub fn reachable(ip: Ipv4Addr, timeout: Duration) -> bool {
    TcpStream::connect_timeout(&SocketAddr::from((ip, PORT)), timeout).is_ok()
}

/// Add a link-scoped route to `<net>.0/24` on `iface` (via sudo). `net` is the
/// first three octets, e.g. `"192.168.1"`. The gateway sits on the same WiFi
/// L2, so a `dev` (on-link) route — not a `via` route — is what's needed.
///
/// Uses `ip route replace`, which creates the route or overwrites an identical
/// one, so re-running `discover --fix` is idempotent (`ip route add` fails with
/// "RTNETLINK answers: File exists" the second time).
pub fn add_link_route(net: &str, iface: &str) -> std::io::Result<()> {
    let dst = format!("{net}.0/24");
    let status = Command::new("sudo")
        .args(["ip", "route", "replace", &dst, "dev", iface])
        .status()?;
    if status.success() {
        Ok(())
    } else {
        Err(std::io::Error::other(format!(
            "`sudo ip route replace {dst} dev {iface}` failed"
        )))
    }
}

/// Best-effort: populate the ARP/neighbor cache for `ip` so the first TCP
/// connect doesn't fail while the kernel is still resolving the L2 address.
///
/// A freshly added on-link route has **no** neighbor entry, and `connect()`'s
/// short timeout can expire before ARP resolves — which is exactly why a manual
/// `ping` "fixed" it. A single ICMP echo (unprivileged on modern Linux) kicks
/// off resolution; we ignore its result and let the caller re-probe.
pub fn prime_arp(ip: Ipv4Addr) {
    let _ = Command::new("ping")
        .args(["-c", "1", "-W", "1", &ip.to_string()])
        .output();
}

/// Undo `nmcli -t` field escaping (`\:` and `\\`).
fn unescape_nmcli(s: &str) -> String {
    s.replace("\\:", ":").replace("\\\\", "\\")
}

/// Every host address in the `/24` containing `ip`, excluding `ip` itself.
pub fn subnet_hosts(ip: Ipv4Addr) -> Vec<Ipv4Addr> {
    let o = ip.octets();
    (1u8..=254)
        .map(|h| Ipv4Addr::new(o[0], o[1], o[2], h))
        .filter(|&h| h != ip)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_active_ssid_is_found_and_unescaped() {
        let out = "no:Other\nyes:MyRV\\:1\nno:MyRV_2\n";
        assert_eq!(active_ssid(out).as_deref(), Some("MyRV:1"));
        assert_eq!(active_ssid("no:Other\n"), None);
    }
}
