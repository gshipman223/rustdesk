//! Standalone GIA RD management agent for end-to-end tests against the console without
//! building the RustDesk client. Modified by GIA Consulting (AGPL-3.0).
//!
//! gia-mgmt-agent --api http://127.0.0.1:18480 --id X --uuid Y --pubkey B64 --state DIR [--once]

use gia_mgmt::{
    envelope::PublicKeys, exec::SystemExecutor, http::UreqTransport, state::StateStore, transport::Transport, Agent,
    AgentConfig, Os,
};
use serde_json::{json, Value};
use std::{
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

const USAGE: &str = "usage: gia-mgmt-agent --api URL --id ID --uuid B64UUID --pubkey B64KEY[,B64KEY] --state DIR
       [--once] [--interval SECS] [--client-version 1.5.3] [--audit PATH]
       gia-mgmt-agent --state DIR --pause on|off
--uuid is sent verbatim, i.e. already base64 as the RustDesk client sends it.";

const HEARTBEAT: Duration = Duration::from_secs(15);
const TELEMETRY: Duration = Duration::from_secs(60);

struct Args {
    api: String,
    id: String,
    uuid: String,
    pubkey: String,
    state: PathBuf,
    once: bool,
    interval: Duration,
    client_version: String,
    audit: Option<PathBuf>,
    pause: Option<bool>,
}

fn parse_args() -> Result<Args, String> {
    let mut a = Args {
        api: String::new(),
        id: String::new(),
        uuid: String::new(),
        pubkey: std::env::var("GIA_MGMT_PUBKEY").unwrap_or_default(),
        state: PathBuf::new(),
        once: false,
        interval: HEARTBEAT,
        client_version: "1.5.3".into(),
        audit: None,
        pause: None,
    };
    let mut it = std::env::args().skip(1);
    while let Some(k) = it.next() {
        let mut v = || it.next().ok_or_else(|| format!("{k} needs a value"));
        match k.as_str() {
            "--api" => a.api = v()?,
            "--id" => a.id = v()?,
            "--uuid" => a.uuid = v()?,
            "--pubkey" => a.pubkey = v()?,
            "--state" => a.state = PathBuf::from(v()?),
            "--once" => a.once = true,
            "--interval" => {
                a.interval = Duration::from_secs(v()?.parse().map_err(|_| "--interval takes seconds")?)
            }
            "--client-version" => a.client_version = v()?,
            "--audit" => a.audit = Some(PathBuf::from(v()?)),
            "--pause" => {
                a.pause = Some(match v()?.as_str() {
                    "on" => true,
                    "off" => false,
                    _ => return Err("--pause takes on|off".into()),
                })
            }
            "-h" | "--help" => return Err(USAGE.into()),
            other => return Err(format!("unknown argument {other}\n{USAGE}")),
        }
    }
    if a.state.as_os_str().is_empty() {
        return Err(USAGE.into());
    }
    if a.pause.is_none() && (a.api.is_empty() || a.id.is_empty() || a.uuid.is_empty() || a.pubkey.is_empty()) {
        return Err(USAGE.into());
    }
    Ok(a)
}

/// Same encoding as hbb_common::get_version_number.
fn version_number(v: &str) -> i64 {
    let mut parts = v.split('-');
    let mut n = 0;
    if let Some(v) = parts.next() {
        let mut last = 0;
        for x in v.split('.') {
            last = x.parse::<i64>().unwrap_or(0);
            n = n * 1000 + last;
        }
        n -= last;
        n += last * 10;
    }
    if let Some(v) = parts.next() {
        n += v.parse::<i64>().unwrap_or(0);
    }
    n
}

/// The body crate::get_sysinfo() builds in the client, plus version/id/uuid.
fn sysinfo_body(a: &Args) -> Value {
    use sysinfo::System;
    let mut sys = System::new();
    sys.refresh_memory();
    sys.refresh_cpu();
    let memory = (sys.total_memory() as f64 / 1024. / 1024. / 1024. * 100.).round() / 100.;
    let cpus = sys.cpus();
    let brand = cpus.first().map(|c| c.brand().trim_end().to_owned()).unwrap_or_default();
    let freq = (cpus.first().map(|c| c.frequency()).unwrap_or(0) as f64 / 1000. * 100.).round() / 100.;
    let cpu = if freq > 0. { format!("{brand}, {freq}GHz, ") } else { String::new() };
    let mut os = format!("{} / {}", sys.distribution_id(), sys.long_os_version().unwrap_or_default());
    if cfg!(windows) {
        os = format!("{os} - {}", sys.os_version().unwrap_or_default());
    }
    let mut hostname = sys.host_name().unwrap_or_default();
    if cfg!(target_os = "macos") {
        hostname = hostname.trim_end_matches(".local").to_owned();
    }
    let mut v = json!({
        "cpu": format!("{cpu}{}/{} cores", cpus.len(), sys.physical_core_count().unwrap_or(cpus.len())),
        "memory": format!("{memory}GB"),
        "os": os,
        "hostname": hostname,
        "version": a.client_version,
        "id": a.id,
        "uuid": a.uuid,
    });
    let users = gia_mgmt::telemetry::logged_in_users(Os::current(), &SystemExecutor);
    if let Some(u) = users.iter().find(|u| u.active).or(users.first()) {
        v["username"] = json!(u.name);
    }
    v
}

fn main() {
    if std::env::var("RUST_LOG").is_err() {
        std::env::set_var("RUST_LOG", "info");
    }
    simple_logger();
    let a = match parse_args() {
        Ok(a) => a,
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(2);
        }
    };
    if let Some(p) = a.pause {
        match StateStore::new(&a.state).set_local_pause(p) {
            Ok(()) => println!("management {}", if p { "paused" } else { "unpaused" }),
            Err(e) => {
                eprintln!("{e}");
                std::process::exit(1);
            }
        }
        return;
    }
    let keys = match PublicKeys::parse(&a.pubkey) {
        Ok(k) => k,
        Err(e) => {
            eprintln!("--pubkey: {e}");
            std::process::exit(2);
        }
    };
    let transport = Arc::new(UreqTransport::new(&a.api));
    let cfg = AgentConfig {
        id: a.id.clone(),
        uuid: a.uuid.clone(),
        keys,
        state_dir: a.state.clone(),
        audit_path: a.audit.clone(),
        os: Os::current(),
    };
    let agent = match Agent::new(cfg, transport.clone(), Arc::new(SystemExecutor)) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(1);
        }
    };
    log::info!(
        "gia-mgmt-agent {} id={} api={} elevated={} audit={}",
        gia_mgmt::AGENT_VERSION,
        a.id,
        a.api,
        gia_mgmt::telemetry::is_elevated(),
        agent.audit_path().display()
    );
    let mut modified_at: i64 = 0;
    let mut sysinfo_needed = true;
    let mut last_telemetry: Option<Instant> = None;
    let mut once_rounds = 0;
    loop {
        let mut had_jobs = false;
        if sysinfo_needed {
            match transport.post_json("/api/sysinfo", &sysinfo_body(&a), None) {
                Ok(Value::String(s)) if s == "SYSINFO_UPDATED" => {
                    log::info!("sysinfo updated");
                    sysinfo_needed = false;
                }
                Ok(other) => log::warn!("sysinfo reply: {other}"),
                Err(e) => log::warn!("sysinfo failed: {e}"),
            }
        }
        let body = json!({"id": a.id, "uuid": a.uuid, "ver": version_number(&a.client_version), "modified_at": modified_at});
        match transport.post_json("/api/heartbeat", &body, None) {
            Ok(reply) => {
                if reply.get("sysinfo").is_some() {
                    sysinfo_needed = true;
                }
                if let Some(m) = reply.get("modified_at").and_then(Value::as_i64) {
                    modified_at = m;
                }
                if let Some(g) = reply.get("gia_mgmt") {
                    had_jobs = g.get("jobs").and_then(Value::as_array).map(|j| !j.is_empty()).unwrap_or(false);
                    agent.on_heartbeat_reply(g);
                }
            }
            Err(e) => log::warn!("heartbeat failed: {e}"),
        }
        // --once: keep polling while the console still has jobs (max 20 rounds), then stop.
        once_rounds += 1;
        if a.once && had_jobs && once_rounds < 20 {
            std::thread::sleep(Duration::from_secs(1));
            continue;
        }
        if a.once {
            if !agent.wait_idle(Duration::from_secs(3600)) {
                log::warn!("jobs still running at exit");
            }
            agent.telemetry_tick();
            return;
        }
        let due = last_telemetry.map(|t| t.elapsed() >= TELEMETRY).unwrap_or(true);
        if agent.take_telemetry_request() || due {
            agent.telemetry_tick();
            last_telemetry = Some(Instant::now());
        }
        let wait = agent.poll_interval().unwrap_or(a.interval);
        let start = Instant::now();
        while start.elapsed() < wait {
            std::thread::sleep(Duration::from_millis(250));
            if agent.take_telemetry_request() {
                agent.telemetry_tick();
                last_telemetry = Some(Instant::now());
            }
        }
    }
}

/// Minimal stderr logger so the binary needs no logging crate beyond `log`.
fn simple_logger() {
    struct L(log::LevelFilter);
    impl log::Log for L {
        fn enabled(&self, m: &log::Metadata) -> bool {
            m.level() <= self.0
        }
        fn log(&self, r: &log::Record) {
            if self.enabled(r.metadata()) {
                eprintln!("[{}] {} {}", gia_mgmt::now(), r.level(), r.args());
            }
        }
        fn flush(&self) {}
    }
    let level = match std::env::var("RUST_LOG").unwrap_or_default().as_str() {
        "trace" => log::LevelFilter::Trace,
        "debug" => log::LevelFilter::Debug,
        "warn" => log::LevelFilter::Warn,
        "error" => log::LevelFilter::Error,
        _ => log::LevelFilter::Info,
    };
    let _ = log::set_boxed_logger(Box::new(L(level)));
    log::set_max_level(level);
}

#[cfg(test)]
mod tests {
    #[test]
    fn version_encoding_matches_client() {
        assert_eq!(super::version_number("1.5.3"), 1005030);
        assert_eq!(super::version_number("1.1.10"), 1001100);
        assert_eq!(super::version_number("1.2.3-1"), 1002031);
    }
}
