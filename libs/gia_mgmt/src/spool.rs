//! macOS/Linux hand-off from the user-level `--server` (which receives heartbeat replies) to
//! the root service (which runs the agent). See docs/gia/PRIVILEGE.md.
//!
//! The directory is root-owned with mode 1733: anyone may drop a file, nobody but root may
//! list or read. Contents are untrusted: every job inside is signature-checked by the agent,
//! so a local user can at most deliver genuine jobs late or trigger an enrolment attempt.

use serde_json::Value;
use std::{
    fs,
    io::{Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
};

pub const MAX_FILE: u64 = 16 * 1024 * 1024;
pub const MAX_PER_DRAIN: usize = 20;

pub fn default_dir() -> PathBuf {
    if cfg!(target_os = "macos") {
        PathBuf::from("/var/run/gia-rd-mgmt")
    } else {
        PathBuf::from("/run/gia-rd-mgmt")
    }
}

/// Root side: create (or repair) the drop directory.
pub fn init_dir(dir: &Path) -> std::io::Result<()> {
    match fs::symlink_metadata(dir) {
        Ok(m) if m.file_type().is_symlink() || !m.is_dir() => {
            fs::remove_file(dir)?;
            fs::create_dir(dir)?;
        }
        Ok(_) => {}
        Err(_) => fs::create_dir(dir)?,
    }
    fs::set_permissions(dir, fs::Permissions::from_mode(0o1733))
}

/// User side: drop one heartbeat `gia_mgmt` value. `owner_uid` is the uid the directory must
/// belong to (0 in production), so nothing is written into a directory a user planted.
pub fn write(dir: &Path, value: &Value, owner_uid: u32) -> Result<(), String> {
    let m = fs::symlink_metadata(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    if m.file_type().is_symlink() || !m.is_dir() || m.uid() != owner_uid {
        return Err(format!("{} is not the agent's spool directory", dir.display()));
    }
    let data = serde_json::to_vec(value).map_err(|e| e.to_string())?;
    if data.len() as u64 > MAX_FILE {
        return Err("heartbeat value too large".into());
    }
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let name = format!("{nanos}-{}.json", std::process::id());
    let tmp = dir.join(format!(".{name}.tmp"));
    let mut f = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)
        .map_err(|e| e.to_string())?;
    f.write_all(&data).map_err(|e| e.to_string())?;
    drop(f);
    fs::rename(&tmp, dir.join(name)).map_err(|e| e.to_string())
}

/// Root side: read and delete waiting files, oldest first. Symlinks, non-files and oversized
/// files are deleted unread.
pub fn drain(dir: &Path) -> Vec<Value> {
    let mut names: Vec<String> = match fs::read_dir(dir) {
        Ok(rd) => rd.filter_map(|e| e.ok()).map(|e| e.file_name().to_string_lossy().into_owned()).collect(),
        Err(_) => return Vec::new(),
    };
    names.sort();
    let mut out = Vec::new();
    let now = crate::now();
    for name in names {
        let path = dir.join(&name);
        if name.starts_with('.') {
            // Leftover temp files from a writer that died.
            let stale = fs::symlink_metadata(&path).map(|m| now - m.mtime() > 300).unwrap_or(true);
            if stale {
                let _ = fs::remove_file(&path);
            }
            continue;
        }
        if out.len() < MAX_PER_DRAIN && name.ends_with(".json") {
            if let Some(v) = read_one(&path) {
                out.push(v);
            }
        }
        let _ = fs::remove_file(&path);
    }
    out
}

fn read_one(path: &Path) -> Option<Value> {
    let f = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    let m = f.metadata().ok()?;
    if !m.is_file() || m.len() > MAX_FILE {
        return None;
    }
    let mut buf = Vec::new();
    f.take(MAX_FILE + 1).read_to_end(&mut buf).ok()?;
    serde_json::from_slice(&buf).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn my_uid() -> u32 {
        unsafe { libc::geteuid() }
    }

    #[test]
    fn write_then_drain_in_order() {
        let base = tempfile::tempdir().unwrap();
        let dir = base.path().join("spool");
        init_dir(&dir).unwrap();
        assert_eq!(fs::metadata(&dir).unwrap().permissions().mode() & 0o7777, 0o1733);
        write(&dir, &json!({"v": 1, "n": 1}), my_uid()).unwrap();
        write(&dir, &json!({"v": 1, "n": 2}), my_uid()).unwrap();
        let got = drain(&dir);
        assert_eq!(got, vec![json!({"v": 1, "n": 1}), json!({"v": 1, "n": 2})]);
        assert!(drain(&dir).is_empty());
    }

    #[test]
    fn refuses_foreign_dir_and_skips_symlinks() {
        let base = tempfile::tempdir().unwrap();
        let dir = base.path().join("spool");
        init_dir(&dir).unwrap();
        assert!(write(&dir, &json!({}), my_uid().wrapping_add(1)).is_err());
        let secret = base.path().join("secret");
        fs::write(&secret, b"{\"v\":1}").unwrap();
        std::os::unix::fs::symlink(&secret, dir.join("x.json")).unwrap();
        fs::write(dir.join("junk.json"), b"not json").unwrap();
        assert!(drain(&dir).is_empty());
        assert!(secret.exists(), "the symlink target must survive");
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);
        // A planted symlink in place of the directory is replaced.
        let planted = base.path().join("planted");
        std::os::unix::fs::symlink(&secret, &planted).unwrap();
        init_dir(&planted).unwrap();
        assert!(fs::symlink_metadata(&planted).unwrap().is_dir());
    }
}
