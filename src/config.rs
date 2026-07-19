//! Persistent per-coach device names in `~/.config/onecontrol/names.conf`.
//!
//! Device ids are coach-specific, so once you identify one (e.g. the tank
//! reading 22 % is your fuel tank) you label it and it sticks. Format is one
//! `0xNN=Label` per line; `#` starts a comment.

use std::fs;
use std::io;
use std::path::PathBuf;

/// `$XDG_CONFIG_HOME/onecontrol` (or `~/.config/onecontrol`).
pub fn config_dir() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| !p.as_os_str().is_empty())
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;
    Some(base.join("onecontrol"))
}

fn names_path() -> Option<PathBuf> {
    Some(config_dir()?.join("names.conf"))
}

/// Load saved `(id, label)` pairs. Missing/unreadable file → empty.
pub fn load_names() -> Vec<(u8, String)> {
    let Some(path) = names_path() else {
        return Vec::new();
    };
    let Ok(text) = fs::read_to_string(&path) else {
        return Vec::new();
    };
    text.lines().filter_map(parse_line).collect()
}

/// Save (or overwrite) a device's label. Returns the file path written.
pub fn save_name(id: u8, label: &str) -> io::Result<PathBuf> {
    let dir = config_dir().ok_or_else(|| io::Error::other("no config dir (set HOME)"))?;
    fs::create_dir_all(&dir)?;
    let path = dir.join("names.conf");

    let mut entries: Vec<(u8, String)> =
        load_names().into_iter().filter(|(i, _)| *i != id).collect();
    entries.push((id, label.to_string()));
    entries.sort_by_key(|(i, _)| *i);

    let mut out = String::from("# onecontrol device names — one `0xNN=Label` per line\n");
    for (i, l) in entries {
        out.push_str(&format!("0x{i:02x}={l}\n"));
    }
    fs::write(&path, out)?;
    Ok(path)
}

/// Parse `0xNN=Label` / `NN=Label`; ignore blanks and `#` comments.
pub fn parse_line(line: &str) -> Option<(u8, String)> {
    let line = line.trim();
    if line.is_empty() || line.starts_with('#') {
        return None;
    }
    let (id_s, label) = line.split_once('=')?;
    let id_s = id_s.trim();
    let id = if let Some(h) = id_s.strip_prefix("0x").or_else(|| id_s.strip_prefix("0X")) {
        u8::from_str_radix(h, 16).ok()?
    } else {
        id_s.parse().ok()?
    };
    Some((id, label.trim().to_string()))
}
