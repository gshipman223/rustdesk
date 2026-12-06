//! Linux root service: heartbeat on behalf of the client while no `--server` runs (headless
//! boot, nobody logged in). See docs/gia/PRIVILEGE.md, "Headless Linux".
//! Modified by GIA Consulting (AGPL-3.0).
//!
//! Signal: a live `--server` process that descends from this service. Any such process runs
//! the client's own heartbeat loop, so the service then stays quiet. It resumes only after no
//! `--server` was seen for two heartbeat intervals, and waits the same grace after its own
//! start, because the service spawns `--server` right after starting the agent.

use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    /// A `--server` is alive or was seen within the grace: it heartbeats, not us.
    Defer,
    /// We are the heartbeat sender, but the last one is younger than the interval.
    Wait,
    /// Send a heartbeat now.
    Send,
}

pub struct Handover {
    interval: Duration,
    last_server: Instant,
    last_sent: Option<Instant>,
}

impl Handover {
    pub fn new(interval: Duration, now: Instant) -> Self {
        Self { interval, last_server: now, last_sent: None }
    }

    pub fn tick(&mut self, now: Instant, server_alive: bool) -> Decision {
        if server_alive {
            self.last_server = now;
            self.last_sent = None;
            return Decision::Defer;
        }
        if now.saturating_duration_since(self.last_server) <= self.interval * 2 {
            return Decision::Defer;
        }
        if self.last_sent.map(|t| now.saturating_duration_since(t) < self.interval).unwrap_or(false) {
            return Decision::Wait;
        }
        self.last_sent = Some(now);
        Decision::Send
    }
}

/// Whether `pid` is `root` or descends from it. `ppid` returns a process's parent.
pub fn descends_from(mut pid: u32, root: u32, ppid: impl Fn(u32) -> Option<u32>) -> bool {
    for _ in 0..16 {
        if pid == root {
            return true;
        }
        match ppid(pid) {
            Some(p) if p > 1 && p != pid => pid = p,
            _ => return false,
        }
    }
    false
}

/// Parent pid from the contents of `/proc/<pid>/stat` (the comm field may contain spaces and
/// parentheses, so parse after the last `)`).
pub fn parse_ppid(stat: &str) -> Option<u32> {
    let rest = &stat[stat.rfind(')')? + 1..];
    rest.split_whitespace().nth(1)?.parse().ok()
}

/// Whether a NUL-separated `/proc/<pid>/cmdline` is a `--server` invocation.
pub fn is_server_cmdline(cmdline: &[u8]) -> bool {
    cmdline.split(|b| *b == 0).nth(1) == Some(b"--server")
}

/// A `--server` process started (directly or through sudo/su) by this process is alive.
#[cfg(target_os = "linux")]
pub fn server_alive() -> bool {
    let me = std::process::id();
    let ppid = |pid: u32| std::fs::read_to_string(format!("/proc/{pid}/stat")).ok().and_then(|s| parse_ppid(&s));
    let Ok(rd) = std::fs::read_dir("/proc") else {
        return false;
    };
    rd.filter_map(|e| e.ok()?.file_name().to_str()?.parse::<u32>().ok())
        .filter(|&pid| pid != me)
        .filter(|pid| std::fs::read(format!("/proc/{pid}/cmdline")).map(|c| is_server_cmdline(&c)).unwrap_or(false))
        .any(|pid| descends_from(pid, me, ppid))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    const I: Duration = Duration::from_secs(15);

    #[test]
    fn waits_out_the_boot_grace_then_sends_every_interval() {
        let t0 = Instant::now();
        let mut h = Handover::new(I, t0);
        assert_eq!(h.tick(t0, false), Decision::Defer);
        assert_eq!(h.tick(t0 + I * 2, false), Decision::Defer);
        assert_eq!(h.tick(t0 + I * 2 + Duration::from_secs(3), false), Decision::Send);
        assert_eq!(h.tick(t0 + I * 3, false), Decision::Wait);
        assert_eq!(h.tick(t0 + I * 3 + Duration::from_secs(3), false), Decision::Send);
    }

    #[test]
    fn never_sends_while_a_server_is_alive_and_resumes_after_two_intervals() {
        let t0 = Instant::now();
        let mut h = Handover::new(I, t0);
        let t1 = t0 + I * 3;
        assert_eq!(h.tick(t1, false), Decision::Send);
        // --server appears: silent at once, however long it lives.
        for k in 1..100u32 {
            assert_eq!(h.tick(t1 + Duration::from_secs(3 * k as u64), true), Decision::Defer);
        }
        let gone = t1 + Duration::from_secs(300);
        assert_eq!(h.tick(gone, false), Decision::Defer);
        // A quick restart of --server (display change) inside the grace keeps us silent.
        assert_eq!(h.tick(gone + I, false), Decision::Defer);
        assert_eq!(h.tick(gone + I + Duration::from_secs(1), true), Decision::Defer);
        let gone = gone + I + Duration::from_secs(1);
        assert_eq!(h.tick(gone + I * 2, false), Decision::Defer);
        assert_eq!(h.tick(gone + I * 2 + Duration::from_secs(3), false), Decision::Send);
    }

    #[test]
    fn server_detection_follows_the_parent_chain() {
        assert_eq!(parse_ppid("4242 (rust desk) (x)) S 4100 4242 0"), Some(4100));
        assert!(is_server_cmdline(b"/usr/bin/rustdesk\0--server\0"));
        assert!(!is_server_cmdline(b"/usr/bin/rustdesk\0--service\0"));
        assert!(!is_server_cmdline(b"grep\0rustdesk --server\0"));
        // service 100 -> sudo 200 -> --server 300; an unrelated --server 400 under 1.
        let parents: HashMap<u32, u32> = [(200, 100), (300, 200), (400, 1), (100, 1)].into();
        let ppid = |p: u32| parents.get(&p).copied();
        assert!(descends_from(300, 100, ppid));
        assert!(!descends_from(400, 100, ppid));
        assert!(!descends_from(999, 100, ppid));
    }
}
