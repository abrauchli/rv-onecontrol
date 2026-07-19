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

/// The WiFi SSID currently connected on this host, via `nmcli`.
pub fn current_ssid() -> Option<String> {
    let out = Command::new("nmcli")
        .args(["-t", "-f", "active,ssid", "dev", "wifi"])
        .output()
        .ok()?;
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        if let Some(rest) = line.strip_prefix("yes:") {
            return Some(unescape_nmcli(rest));
        }
    }
    None
}

/// Available `MyRV_*` SSIDs seen in a scan (deduped).
pub fn list_myrv_ssids() -> Vec<String> {
    let mut v = Vec::new();
    if let Ok(out) = Command::new("nmcli")
        .args(["-t", "-f", "ssid", "dev", "wifi", "list"])
        .output()
    {
        for line in String::from_utf8_lossy(&out.stdout).lines() {
            let ssid = unescape_nmcli(line);
            if ssid.starts_with("MyRV") && !v.contains(&ssid) {
                v.push(ssid);
            }
        }
    }
    v
}

/// Connect to a WiFi SSID via NetworkManager.
pub fn connect_ssid(ssid: &str) -> std::io::Result<()> {
    let status = Command::new("nmcli")
        .args(["dev", "wifi", "connect", ssid])
        .status()?;
    if status.success() {
        Ok(())
    } else {
        Err(std::io::Error::other(format!(
            "nmcli failed to connect to {ssid}"
        )))
    }
}

/// Local IPv4 address, prefix length, and interface, from `ip -o -4 addr`.
pub fn local_ipv4() -> Option<(Ipv4Addr, u8, String)> {
    let out = Command::new("ip")
        .args(["-o", "-4", "addr", "show", "scope", "global"])
        .output()
        .ok()?;
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        let parts: Vec<&str> = line.split_whitespace().collect();
        let Some(pos) = parts.iter().position(|&p| p == "inet") else {
            continue;
        };
        let iface = parts.get(1).copied().unwrap_or("").to_string();
        let (ip, prefix) = parts.get(pos + 1)?.split_once('/')?;
        if let (Ok(ip), Ok(prefix)) = (ip.parse(), prefix.parse()) {
            return Some((ip, prefix, iface));
        }
    }
    None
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
