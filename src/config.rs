//! Persistent per-coach device names in `~/.config/onecontrol/names.conf`.
//!
//! Device ids are coach-specific, so once you identify one (e.g. the tank
//! reading 22 % is your fuel tank) you label it and it sticks. Format is one
//! `0xNN=Label` per line; `#` starts a comment.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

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
///
/// Every other line of the file is kept, comments included. A file that exists
/// but can't be read is an error, not an empty list.
pub fn save_name(id: u8, label: &str) -> io::Result<PathBuf> {
    let dir = config_dir().ok_or_else(|| io::Error::other("no config dir (set HOME)"))?;
    fs::create_dir_all(&dir)?;
    let path = dir.join("names.conf");
    save_name_in(&path, id, label)?;
    Ok(path)
}

fn save_name_in(path: &Path, id: u8, label: &str) -> io::Result<()> {
    let old = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            String::from("# onecontrol device names — one `0xNN=Label` per line\n")
        }
        Err(e) => return Err(io::Error::new(e.kind(), format!("{}: {e}", path.display()))),
    };
    let entry = format!("0x{id:02x}={label}");
    let mut lines: Vec<&str> = Vec::new();
    let mut placed = false;
    for line in old.lines() {
        if parse_line(line).is_none_or(|(i, _)| i != id) {
            lines.push(line);
        } else if !placed {
            lines.push(&entry);
            placed = true;
        }
    }
    if !placed {
        lines.push(&entry);
    }

    // Replace the file in one step, so that a crash can't leave half of it. Go
    // through a symlink rather than replacing it, also if its target doesn't
    // exist yet. (The links form no loop, or the read above had failed.)
    let mut target = path.to_path_buf();
    while let Ok(link) = fs::read_link(&target) {
        target = target.with_file_name("").join(link);
    }
    let tmp = target.with_extension("conf.tmp");
    fs::write(&tmp, lines.join("\n") + "\n")?;
    if let Ok(meta) = fs::metadata(&target) {
        fs::set_permissions(&tmp, meta.permissions())?;
    }
    fs::rename(&tmp, &target)
}

/// Parse `0xNN=Label` / `NN=Label`; ignore blanks and `#` comments.
pub fn parse_line(line: &str) -> Option<(u8, String)> {
    let line = line.trim();
    if line.is_empty() || line.starts_with('#') {
        return None;
    }
    let (id_s, label) = line.split_once('=')?;
    Some((crate::protocol::parse_id(id_s)?, label.trim().to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fresh names file for one test.
    fn temp_file(test: &str, content: Option<&[u8]>) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("onecontrol-{test}-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("names.conf");
        if let Some(c) = content {
            fs::write(&path, c).unwrap();
        }
        path
    }

    #[test]
    fn saving_a_name_keeps_the_rest_of_the_file() {
        let path = temp_file("keep", Some(b"# mine\n0x7c=Old\nnot an entry\n0x01=Fuel\n0x7c=Dup\n"));
        save_name_in(&path, 0x7c, "Battery").unwrap();
        save_name_in(&path, 0x02, "Grey").unwrap();
        let text = fs::read_to_string(&path).unwrap();
        fs::remove_dir_all(path.parent().unwrap()).unwrap();
        assert_eq!(text, "# mine\n0x7c=Battery\nnot an entry\n0x01=Fuel\n0x02=Grey\n");
    }

    #[test]
    fn an_unreadable_names_file_is_not_overwritten() {
        let content = b"0x01=Caf\xe9\n0x02=Fuel\n";
        let path = temp_file("latin1", Some(content));
        let result = save_name_in(&path, 0x7c, "Battery");
        let after = fs::read(&path).unwrap();
        fs::remove_dir_all(path.parent().unwrap()).unwrap();
        assert!(result.is_err());
        assert_eq!(after, content);
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_is_kept_even_if_its_target_does_not_exist_yet() {
        let path = temp_file("link", None);
        let dir = path.parent().unwrap();
        fs::create_dir_all(dir.join("dot")).unwrap();
        std::os::unix::fs::symlink("dot/names.conf", &path).unwrap();
        save_name_in(&path, 0x01, "Fuel").unwrap(); // creates the target
        save_name_in(&path, 0x02, "Grey").unwrap(); // replaces it
        let is_link = path.is_symlink();
        let text = fs::read_to_string(dir.join("dot/names.conf"));
        fs::remove_dir_all(dir).unwrap();
        assert!(is_link);
        assert!(text.unwrap().ends_with("0x01=Fuel\n0x02=Grey\n"));
    }

    #[test]
    fn the_first_name_creates_the_file() {
        let path = temp_file("new", None);
        save_name_in(&path, 0x7c, "Battery").unwrap();
        let text = fs::read_to_string(&path).unwrap();
        fs::remove_dir_all(path.parent().unwrap()).unwrap();
        assert!(text.starts_with('#') && text.ends_with("0x7c=Battery\n"), "{text}");
    }
}
