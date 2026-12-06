//! Local append-only audit log: one JSON line per job decision (spec §7).

use serde_json::json;
use std::{
    fs::OpenOptions,
    io::Write,
    path::{Path, PathBuf},
    sync::Mutex,
};

pub struct AuditLog {
    path: PathBuf,
    lock: Mutex<()>,
}

/// Spec §7 location, or `fallback_dir` when that is not writable (not root, tests).
pub fn default_path(fallback_dir: &Path) -> PathBuf {
    let preferred = if cfg!(windows) {
        std::env::var("ProgramData")
            .map(|p| PathBuf::from(p).join("GIA RD").join("mgmt-audit.log"))
            .ok()
    } else {
        Some(PathBuf::from("/var/log/gia-rd-mgmt.log"))
    };
    if let Some(p) = preferred {
        if let Some(parent) = p.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if open_append(&p).is_ok() {
            return p;
        }
    }
    fallback_dir.join("gia-rd-mgmt.log")
}

fn open_append(path: &Path) -> std::io::Result<std::fs::File> {
    let mut o = OpenOptions::new();
    o.append(true).create(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o640);
    }
    o.open(path)
}

impl AuditLog {
    pub fn new(path: PathBuf) -> Self {
        Self {
            path,
            lock: Mutex::new(()),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn record(&self, job_id: &str, action: &str, issuer: &str, verdict: &str, exit: Option<i32>) {
        let line = json!({
            "time": crate::now(), "job_id": job_id, "action": action, "issuer": issuer,
            "verdict": verdict, "exit": exit,
        });
        let _guard = self.lock.lock().unwrap();
        match open_append(&self.path) {
            Ok(mut f) => {
                if let Err(e) = writeln!(f, "{line}") {
                    log::warn!("gia_mgmt audit write failed: {e}");
                }
            }
            Err(e) => log::warn!("gia_mgmt audit open {} failed: {e}", self.path.display()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn appends_json_lines() {
        let dir = tempfile::tempdir().unwrap();
        let log = AuditLog::new(dir.path().join("a.log"));
        log.record("J1", "agent.ping", "gavin", "accepted", None);
        log.record("J1", "agent.ping", "gavin", "succeeded", Some(0));
        let text = std::fs::read_to_string(log.path()).unwrap();
        let lines: Vec<serde_json::Value> = text.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[1]["verdict"], "succeeded");
        assert_eq!(lines[1]["exit"], 0);
    }
}
