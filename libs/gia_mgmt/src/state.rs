//! Agent state file (token, enrolment nonce, seen jobs, pause flag), mode 0600 / SYSTEM+Admins.

use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs,
    io::Write,
    path::{Path, PathBuf},
};

use crate::report::Report;

pub const STATE_FILE: &str = "gia_mgmt_state.json";
/// Presence of this file next to the state file pauses the agent (local kill switch). Only
/// root/Administrators can create it there; a remote `agent.pause` cannot remove it.
pub const PAUSE_FILE: &str = "gia_mgmt.pause";
/// Seen jobs are kept until `expires_at` plus one day (spec §2 step 4).
pub const SEEN_GRACE: i64 = 86_400;

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct SeenJob {
    pub expires_at: i64,
    #[serde(default)]
    pub action: String,
    /// Latest report for the job, re-posted when the console re-delivers it (spec §9).
    #[serde(default)]
    pub last: Option<Report>,
    /// Whether `last` reached the console.
    #[serde(default)]
    pub delivered: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct State {
    #[serde(default)]
    pub token: Option<String>,
    #[serde(default)]
    pub nonce: Option<String>,
    #[serde(default)]
    pub seen: BTreeMap<String, SeenJob>,
    /// Set by a remote `agent.pause`.
    #[serde(default)]
    pub paused_remote: bool,
    /// Time a job finished with `reboot_required`, for telemetry's `pending_reboot`.
    #[serde(default)]
    pub reboot_required_at: Option<i64>,
}

impl State {
    pub fn prune(&mut self, now: i64) {
        self.seen.retain(|_, s| s.expires_at + SEEN_GRACE >= now);
    }
}

pub struct StateStore {
    dir: PathBuf,
    restricted: std::sync::atomic::AtomicBool,
}

impl StateStore {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self {
            dir: dir.into(),
            restricted: Default::default(),
        }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn path(&self) -> PathBuf {
        self.dir.join(STATE_FILE)
    }

    pub fn locally_paused(&self) -> bool {
        self.dir.join(PAUSE_FILE).exists()
    }

    pub fn set_local_pause(&self, paused: bool) -> std::io::Result<()> {
        let p = self.dir.join(PAUSE_FILE);
        if paused {
            ensure_private_dir(&self.dir)?;
            write_private(&p, b"paused\n")
        } else if p.exists() {
            fs::remove_file(p)
        } else {
            Ok(())
        }
    }

    /// A missing file is an empty state; an unreadable one is an error (never silently reset,
    /// that would forget the seen set).
    pub fn load(&self) -> Result<State, String> {
        match fs::read(self.path()) {
            Ok(b) => serde_json::from_slice(&b).map_err(|e| format!("state file corrupt: {e}")),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(State::default()),
            Err(e) => Err(format!("state file unreadable: {e}")),
        }
    }

    pub fn save(&self, state: &State) -> Result<(), String> {
        ensure_private_dir(&self.dir).map_err(|e| format!("state dir: {e}"))?;
        let data = serde_json::to_vec_pretty(state).map_err(|e| e.to_string())?;
        let tmp = self.dir.join(format!("{STATE_FILE}.tmp"));
        write_private(&tmp, &data).map_err(|e| format!("write state: {e}"))?;
        fs::rename(&tmp, self.path()).map_err(|e| format!("rename state: {e}"))?;
        // Once per process also re-tighten a directory created by someone else.
        if !self.restricted.swap(true, std::sync::atomic::Ordering::SeqCst) {
            restrict(&self.dir).map_err(|e| format!("restrict state dir: {e}"))?;
            #[cfg(windows)]
            restrict(&self.path()).map_err(|e| format!("restrict state: {e}"))?;
        }
        Ok(())
    }
}

pub fn ensure_private_dir(dir: &Path) -> std::io::Result<()> {
    if !dir.exists() {
        fs::create_dir_all(dir)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
        }
        #[cfg(windows)]
        restrict(dir)?;
    }
    Ok(())
}

/// Create/truncate `path` readable only by its owner (0600; on Windows SYSTEM+Administrators).
pub fn write_private(path: &Path, data: &[u8]) -> std::io::Result<()> {
    let _ = fs::remove_file(path);
    let mut opts = fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts.open(path)?;
    f.write_all(data)?;
    f.sync_all()?;
    drop(f);
    // On Windows the file inherits the directory's SYSTEM+Administrators ACL (see `restrict`).
    #[cfg(unix)]
    restrict(path)?;
    Ok(())
}

#[cfg(unix)]
pub fn restrict(path: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let mode = if path.is_dir() { 0o700 } else { 0o600 };
    fs::set_permissions(path, fs::Permissions::from_mode(mode))
}

/// Replace inherited ACEs with full control for SYSTEM (S-1-5-18) and Administrators
/// (S-1-5-32-544) only; on a directory the grants are inherited by everything created in it.
#[cfg(windows)]
pub fn restrict(path: &Path) -> std::io::Result<()> {
    let (system, admins) = if path.is_dir() {
        ("*S-1-5-18:(OI)(CI)(F)", "*S-1-5-32-544:(OI)(CI)(F)")
    } else {
        ("*S-1-5-18:(F)", "*S-1-5-32-544:(F)")
    };
    let out = std::process::Command::new(crate::argv::win_sys32("icacls.exe"))
        .arg(path)
        .args(["/inheritance:r", "/grant:r", system, admins])
        .output()?;
    if out.status.success() {
        Ok(())
    } else {
        Err(std::io::Error::new(
            std::io::ErrorKind::Other,
            String::from_utf8_lossy(&out.stderr).into_owned(),
        ))
    }
}

/// Holds an exclusive lock on the state directory so two agents (two server processes on one
/// machine) never share a seen set.
pub struct InstanceLock {
    _file: fs::File,
}

impl InstanceLock {
    pub fn acquire(dir: &Path) -> Result<Self, String> {
        ensure_private_dir(dir).map_err(|e| e.to_string())?;
        let path = dir.join("gia_mgmt.lock");
        let mut opts = fs::OpenOptions::new();
        opts.read(true).write(true).create(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            opts.share_mode(0);
        }
        let file = opts
            .open(&path)
            .map_err(|e| format!("another agent holds {}: {e}", path.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::io::AsRawFd;
            if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
                return Err(format!("another agent holds {}", path.display()));
            }
        }
        Ok(Self { _file: file })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_prune_and_permissions() {
        let dir = tempfile::tempdir().unwrap();
        let store = StateStore::new(dir.path().join("st"));
        assert_eq!(store.load().unwrap(), State::default());
        let mut s = State {
            token: Some("tok".into()),
            ..Default::default()
        };
        s.seen.insert("A".into(), SeenJob { expires_at: 100, ..Default::default() });
        s.seen.insert("B".into(), SeenJob { expires_at: 100_000, ..Default::default() });
        s.prune(100 + SEEN_GRACE + 1);
        assert_eq!(s.seen.keys().collect::<Vec<_>>(), vec!["B"]);
        store.save(&s).unwrap();
        store.save(&s).unwrap();
        assert_eq!(store.load().unwrap(), s);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(&store.path()), 0o600);
            assert_eq!(mode(store.dir()), 0o700);
        }
        fs::write(store.path(), b"{garbage").unwrap();
        assert!(store.load().is_err());
    }

    #[test]
    fn local_pause_file() {
        let dir = tempfile::tempdir().unwrap();
        let store = StateStore::new(dir.path());
        assert!(!store.locally_paused());
        store.set_local_pause(true).unwrap();
        assert!(store.locally_paused());
        store.set_local_pause(false).unwrap();
        assert!(!store.locally_paused());
    }

    #[test]
    fn single_instance() {
        let dir = tempfile::tempdir().unwrap();
        let a = InstanceLock::acquire(dir.path()).unwrap();
        assert!(InstanceLock::acquire(dir.path()).is_err());
        drop(a);
        assert!(InstanceLock::acquire(dir.path()).is_ok());
    }
}
