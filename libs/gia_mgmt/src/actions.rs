//! Running validated actions. Agent-internal actions (ping, status.refresh, pause) live in
//! [`crate::agent`]; everything that touches the OS is here.

use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::Mutex,
    time::{Duration, Instant},
};

use crate::{
    argv,
    exec::{Cmd, ExecOutput, Executor},
    params::{Action, Download, Interpreter, LogSource, Manager, PkgKind, Uninstall},
    report::{state_for_exit, JobState, Progress},
    telemetry,
    transport::Transport,
    Os,
};

pub fn sha256(data: &[u8]) -> [u8; 32] {
    Sha256::digest(data).into()
}

pub struct Ctx<'a> {
    pub os: Os,
    pub exec: &'a dyn Executor,
    pub transport: &'a dyn Transport,
    pub token: &'a str,
    /// Private (0700 / SYSTEM+Admins) scratch directory for downloads and scripts.
    pub work_dir: &'a Path,
    pub job_id: &'a str,
    /// Post an intermediate state (downloading/verifying/installing with progress).
    pub progress: &'a dyn Fn(JobState, Option<Progress>),
    pub install_lock: &'a Mutex<()>,
    pub elevated: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Outcome {
    pub state: JobState,
    pub exit_code: Option<i32>,
    pub reason: Option<String>,
    pub output: Option<String>,
    pub result: Option<Value>,
}

impl Outcome {
    pub fn ok(result: Value) -> Self {
        Self {
            state: JobState::Succeeded,
            exit_code: None,
            reason: None,
            output: None,
            result: Some(result),
        }
    }

    pub fn fail(reason: &str, detail: impl Into<String>) -> Self {
        Self {
            state: JobState::Failed,
            exit_code: None,
            reason: Some(reason.to_owned()),
            output: Some(detail.into()),
            result: None,
        }
    }

    pub fn from_exec(out: &ExecOutput, result: Option<Value>) -> Self {
        let state = if out.spawn_error.is_some() {
            JobState::Failed
        } else {
            state_for_exit(out.exit_code, out.timed_out)
        };
        let reason = match state {
            JobState::Failed if out.spawn_error.is_some() => Some("spawn_failed".to_owned()),
            JobState::Failed => Some("exit_code".to_owned()),
            JobState::TimedOut => Some("timeout".to_owned()),
            _ => None,
        };
        Self {
            state,
            exit_code: out.exit_code,
            reason,
            output: Some(out.output.clone()),
            result,
        }
    }
}

const SHORT: Duration = Duration::from_secs(60);
const PARSE_LIMIT: usize = 16 * 1024 * 1024;

fn run(ctx: &Ctx, cmd: &Cmd, timeout: Duration) -> ExecOutput {
    log::info!("gia_mgmt job {} runs {:?}", ctx.job_id, cmd.argv());
    ctx.exec.run(cmd, timeout, PARSE_LIMIT)
}

/// Run commands in order, stopping at the first failure.
fn run_all(ctx: &Ctx, cmds: &[Cmd], timeout: Duration) -> Outcome {
    let mut output = String::new();
    let mut last = ExecOutput { exit_code: Some(0), ..Default::default() };
    for c in cmds {
        last = run(ctx, c, timeout);
        output.push_str(&last.output);
        if !last.success() {
            break;
        }
    }
    last.output = crate::cap_tail(output.as_bytes(), crate::OUTPUT_CAP);
    Outcome::from_exec(&last, None)
}

pub fn run_action(ctx: &Ctx, action: &Action) -> Outcome {
    match action {
        Action::Power { shutdown, delay, message, force } => power(ctx, *shutdown, *delay, message.as_deref(), *force),
        Action::Lock => lock(ctx),
        Action::Logoff { user, delay, message } => logoff(ctx, user.as_deref(), *delay, message.as_deref()),
        Action::Message { title, message } => notify(ctx, title.as_deref().unwrap_or(""), message),
        Action::Wol { macs, broadcast, port } => match crate::wol::send(macs, *broadcast, *port) {
            Ok(sent) => Outcome::ok(json!({ "sent": sent })),
            Err(e) => Outcome::fail("send_failed", e),
        },
        Action::LogsQuery { source, level, since_minutes, limit, unit } => {
            logs(ctx, *source, *level, *since_minutes, *limit, unit.as_deref())
        }
        Action::ProcList => proc_list(),
        Action::ProcKill { pid, name } => proc_kill(ctx.os, *pid, name),
        Action::SvcList => svc_list(ctx),
        Action::SvcControl { name, op } => {
            Outcome::from_exec(&run(ctx, &argv::svc_control(ctx.os, name, *op), Duration::from_secs(120)), None)
        }
        Action::SoftwareList => software_list(ctx),
        Action::NetInfo => net_info(ctx),
        Action::ScriptRun { interpreter, content, timeout, run_as_user } => {
            script(ctx, *interpreter, content, *timeout, *run_as_user)
        }
        Action::FilePush { download, dest_path } => file_push(ctx, download, Path::new(dest_path)),
        Action::FilePull { path, max_bytes } => file_pull(ctx, Path::new(path), *max_bytes),
        Action::SoftwareInstall { download, kind, args, filename, package_id } => {
            install(ctx, download, *kind, args.as_deref(), filename, package_id)
        }
        Action::SoftwareUninstall(u) => uninstall(ctx, u),
        Action::PkgMgr { install, manager, id } => pkgmgr(ctx, *manager, *install, id),
        Action::Ping | Action::StatusRefresh | Action::Pause { .. } => {
            Outcome::fail("internal", "handled by the agent")
        }
    }
}

// ---- users and notices -------------------------------------------------------------------

/// (uid, login) of the macOS console user, if someone is logged in at the GUI.
fn macos_console_user(ctx: &Ctx) -> Option<(u32, String)> {
    let out = ctx.exec.run(&argv::macos_console_user(), Duration::from_secs(5), 1024);
    let text = out.stdout_text();
    let mut it = text.split_whitespace();
    let uid: u32 = it.next()?.parse().ok()?;
    let name = it.next()?.to_owned();
    (uid != 0 && name != "root").then_some((uid, name))
}

fn unix_uid(ctx: &Ctx, user: &str) -> Option<u32> {
    let out = ctx.exec.run(&Cmd::new("/usr/bin/id").args(["-u", user]), Duration::from_secs(5), 64);
    out.stdout_text().trim().parse().ok()
}

/// The interactive user a notice or run_as=user targets.
fn console_user(ctx: &Ctx) -> Option<String> {
    match ctx.os {
        Os::Macos => macos_console_user(ctx).map(|(_, n)| n),
        _ => {
            let users = telemetry::logged_in_users(ctx.os, ctx.exec);
            users
                .iter()
                .find(|u| u.active && (u.session.starts_with(':') || u.session == "console" || u.session.starts_with("tty")))
                .or_else(|| users.iter().find(|u| u.active))
                .map(|u| u.name.clone())
        }
    }
}

fn someone_logged_in(ctx: &Ctx) -> bool {
    match ctx.os {
        Os::Macos => macos_console_user(ctx).is_some(),
        _ => !telemetry::logged_in_users(ctx.os, ctx.exec).is_empty(),
    }
}

/// Show a message to the logged-in user without waiting for them to click.
pub fn show_notice(ctx: &Ctx, title: &str, message: &str) -> Result<(), String> {
    match ctx.os {
        Os::Macos => {
            let console = macos_console_user(ctx);
            if console.is_none() {
                return Err("no user is logged in at the console".into());
            }
            let as_uid = if ctx.elevated { console.map(|c| c.0) } else { None };
            ctx.exec.spawn_detached(&argv::message(Os::Macos, title, message, as_uid))
        }
        os => {
            // msg.exe * and wall both exit 0 when nobody is there to read it.
            if !someone_logged_in(ctx) {
                return Err("nobody is logged in".into());
            }
            let out = run(ctx, &argv::message(os, title, message, None), Duration::from_secs(30));
            if out.success() {
                Ok(())
            } else {
                Err(out.output)
            }
        }
    }
}

fn notify(ctx: &Ctx, title: &str, message: &str) -> Outcome {
    match show_notice(ctx, title, message) {
        Ok(()) => Outcome::ok(json!({ "shown": true })),
        Err(e) if !someone_logged_in(ctx) => Outcome::fail("no_user", e),
        Err(e) => Outcome::fail("notify_failed", e),
    }
}

// ---- power and session -------------------------------------------------------------------

pub const NOTICE_TITLE: &str = "GIA Consulting IT support";

fn power(ctx: &Ctx, shutdown: bool, delay: Option<u32>, message: Option<&str>, force: bool) -> Outcome {
    let user_present = someone_logged_in(ctx);
    // Spec §6/§7: with a user logged in, default to a 60 s countdown with a message.
    let delay = delay.unwrap_or(if user_present { 60 } else { 0 });
    let verb = if shutdown { "shut down" } else { "restart" };
    let default_msg = format!("This computer will {verb} in {delay} seconds at the request of your IT administrator. Please save your work.");
    let message = message.filter(|m| !m.is_empty()).map(str::to_owned).or_else(|| user_present.then(|| default_msg.clone()));
    // Windows shows /c itself; elsewhere the user gets a dialog / wall first.
    if ctx.os != Os::Windows && user_present {
        if let Err(e) = show_notice(ctx, NOTICE_TITLE, message.as_deref().unwrap_or(&default_msg)) {
            log::warn!("gia_mgmt power notice failed: {e}");
        }
    }
    let out = run(ctx, &argv::power(ctx.os, shutdown, delay, message.as_deref(), force), SHORT);
    Outcome::from_exec(&out, Some(json!({ "delay": delay, "user_notified": user_present })))
}

fn lock(ctx: &Ctx) -> Outcome {
    match argv::lock(ctx.os) {
        Some(cmd) => Outcome::from_exec(&run(ctx, &cmd, SHORT), None),
        None if !someone_logged_in(ctx) => Outcome::fail("no_user", "nobody is logged in"),
        None => lock_windows(),
    }
}

#[cfg(windows)]
fn lock_windows() -> Outcome {
    // Works from a process on the interactive desktop (the client's --server).
    if unsafe { windows_sys::Win32::System::Shutdown::LockWorkStation() } != 0 {
        Outcome::ok(json!({}))
    } else {
        Outcome::fail("lock_failed", std::io::Error::last_os_error().to_string())
    }
}

#[cfg(not(windows))]
fn lock_windows() -> Outcome {
    Outcome::fail("unsupported", "LockWorkStation is Windows only")
}

fn logoff(ctx: &Ctx, user: Option<&str>, delay: u32, message: Option<&str>) -> Outcome {
    let cmd = match ctx.os {
        Os::Windows => {
            let users = telemetry::logged_in_users(ctx.os, ctx.exec);
            let short = |n: &str| n.rsplit('\\').next().unwrap_or(n).to_lowercase();
            let target = match user {
                Some(u) => users.iter().find(|x| short(&x.name) == short(u)),
                None => users.iter().find(|x| x.active).or(users.first()),
            };
            match target.and_then(|t| t.id) {
                Some(id) => argv::logoff_windows(id),
                None => return Outcome::fail("no_user", "no matching Windows session"),
            }
        }
        Os::Linux => match user.map(str::to_owned).or_else(|| console_user(ctx)) {
            Some(u) => argv::logoff_linux(&u),
            None => return Outcome::fail("no_user", "nobody is logged in"),
        },
        Os::Macos => {
            let uid = match user {
                Some(u) => unix_uid(ctx, u),
                None => macos_console_user(ctx).map(|c| c.0),
            };
            match uid {
                Some(uid) if uid != 0 => argv::logoff_macos(uid),
                _ => return Outcome::fail("no_user", "no matching user"),
            }
        }
    };
    if delay > 0 || message.is_some() {
        let text = message
            .map(str::to_owned)
            .unwrap_or_else(|| format!("You will be signed out in {delay} seconds at the request of your IT administrator. Please save your work."));
        if let Err(e) = show_notice(ctx, NOTICE_TITLE, &text) {
            log::warn!("gia_mgmt logoff notice failed: {e}");
        }
        std::thread::sleep(Duration::from_secs(delay as u64));
    }
    Outcome::from_exec(&run(ctx, &cmd, SHORT), None)
}

// ---- information -------------------------------------------------------------------------

fn json_array(text: &str) -> Vec<Value> {
    match serde_json::from_str::<Value>(text.trim().trim_start_matches('\u{feff}')) {
        Ok(Value::Array(a)) => a,
        Ok(Value::Null) | Err(_) => Vec::new(),
        Ok(other) => vec![other],
    }
}

/// Journal `MESSAGE` may be a string or an array of bytes.
fn journal_text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Array(a) => String::from_utf8_lossy(&a.iter().filter_map(|b| b.as_u64().map(|b| b as u8)).collect::<Vec<_>>()).into_owned(),
        _ => String::new(),
    }
}

pub fn parse_logs(os: Os, text: &str, limit: usize) -> Vec<Value> {
    match os {
        Os::Windows => {
            let mut v = json_array(text);
            v.truncate(limit);
            v
        }
        Os::Linux => text
            .lines()
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            .take(limit)
            .map(|e| {
                let usec: i64 = e["__REALTIME_TIMESTAMP"].as_str().and_then(|s| s.parse().ok()).unwrap_or(0);
                json!({
                    "time": usec / 1_000_000,
                    "level": e["PRIORITY"].as_str().and_then(|p| p.parse::<u8>().ok()).map(|p| match p {
                        0..=2 => "critical", 3 => "error", 4 => "warning", _ => "info" }),
                    "source": e.get("_SYSTEMD_UNIT").or(e.get("SYSLOG_IDENTIFIER")).cloned().unwrap_or(Value::Null),
                    "message": journal_text(&e["MESSAGE"]),
                })
            })
            .collect(),
        Os::Macos => {
            let entries: Vec<Value> = text
                .lines()
                .filter_map(|l| serde_json::from_str::<Value>(l).ok())
                .filter(|e| e.get("eventMessage").is_some())
                .map(|e| {
                    json!({
                        "time": e["timestamp"],
                        "level": e["messageType"],
                        "source": if e["subsystem"].as_str().unwrap_or("").is_empty() { e["processImagePath"].clone() } else { e["subsystem"].clone() },
                        "message": e["eventMessage"],
                    })
                })
                .collect();
            // `log show` is oldest first; keep the newest `limit`, newest first.
            entries.into_iter().rev().take(limit).collect()
        }
    }
}

fn logs(ctx: &Ctx, source: LogSource, level: Option<crate::params::LogLevel>, since: u32, limit: u32, unit: Option<&str>) -> Outcome {
    let cmd = argv::logs(ctx.os, source, level, since, limit, unit);
    let out = ctx.exec.run(&cmd, Duration::from_secs(120), PARSE_LIMIT);
    let entries = parse_logs(ctx.os, &out.stdout_text(), limit as usize);
    // macOS `log show` on a busy day may hit the timeout: the newest lines read are still useful.
    if out.success() || (ctx.os == Os::Macos && out.timed_out && !entries.is_empty()) {
        let mut o = Outcome::ok(json!({ "entries": entries }));
        o.exit_code = out.exit_code;
        o
    } else {
        Outcome::from_exec(&out, None)
    }
}

fn proc_list() -> Outcome {
    use sysinfo::{System, Users};
    let mut sys = System::new();
    sys.refresh_processes();
    std::thread::sleep(Duration::from_millis(400));
    sys.refresh_processes();
    let users = Users::new_with_refreshed_list();
    let mut procs: Vec<Value> = sys
        .processes()
        .values()
        .map(|p| {
            json!({
                "pid": p.pid().as_u32(),
                "name": p.name(),
                "user": p.user_id().and_then(|u| users.get_user_by_id(u)).map(|u| u.name().to_owned()),
                "cpu": (p.cpu_usage() as f64 * 10.0).round() / 10.0,
                "mem": p.memory(),
            })
        })
        .collect();
    procs.sort_by(|a, b| b["mem"].as_u64().cmp(&a["mem"].as_u64()));
    Outcome::ok(json!({ "processes": procs }))
}

fn proc_kill(os: Os, pid: u32, name: &str) -> Outcome {
    use sysinfo::{Pid, System};
    if pid <= 4 || pid == std::process::id() || is_critical_process(os, name) {
        return Outcome::fail("refused", "refusing to kill a system process or the agent");
    }
    let mut sys = System::new();
    let spid = Pid::from_u32(pid);
    if !sys.refresh_process(spid) {
        return Outcome::fail("not_found", format!("no process {pid}"));
    }
    let Some(p) = sys.process(spid) else {
        return Outcome::fail("not_found", format!("no process {pid}"));
    };
    let same = if os == Os::Windows { p.name().eq_ignore_ascii_case(name) } else { p.name() == name };
    if !same {
        return Outcome::fail("name_mismatch", format!("pid {pid} is {:?}, not {name:?}", p.name()));
    }
    if p.kill() {
        Outcome::ok(json!({ "pid": pid }))
    } else {
        Outcome::fail("kill_failed", format!("could not kill {pid}"))
    }
}

/// Processes whose death crashes or reboots the machine.
fn is_critical_process(os: Os, name: &str) -> bool {
    const WINDOWS: &[&str] = &[
        "system", "registry", "smss.exe", "csrss.exe", "wininit.exe", "winlogon.exe", "services.exe",
        "lsass.exe", "lsaiso.exe", "svchost.exe", "memory compression",
    ];
    const UNIX: &[&str] = &["init", "systemd", "launchd", "kernel_task"];
    match os {
        Os::Windows => WINDOWS.contains(&name.to_ascii_lowercase().as_str()),
        _ => UNIX.contains(&name),
    }
}

pub fn parse_systemd_services(units: &str, files: &str) -> Vec<Value> {
    let starts: std::collections::HashMap<&str, &str> = files
        .lines()
        .filter_map(|l| {
            let mut it = l.split_whitespace();
            Some((it.next()?, it.next()?))
        })
        .collect();
    units
        .lines()
        .filter_map(|l| {
            let mut it = l.split_whitespace();
            let unit = it.next()?;
            let _load = it.next()?;
            let _active = it.next()?;
            let sub = it.next()?;
            let desc: Vec<&str> = it.collect();
            Some(json!({
                "name": unit, "display": desc.join(" "), "state": sub,
                "start": starts.get(unit).copied().unwrap_or(""),
            }))
        })
        .collect()
}

pub fn parse_launchctl_list(text: &str) -> Vec<Value> {
    text.lines()
        .skip(1)
        .filter_map(|l| {
            let mut it = l.split('\t');
            let pid = it.next()?;
            let _status = it.next()?;
            let label = it.next()?;
            Some(json!({
                "name": label, "display": label,
                "state": if pid.trim() == "-" { "stopped" } else { "running" }, "start": "",
            }))
        })
        .collect()
}

fn svc_list(ctx: &Ctx) -> Outcome {
    let cmds = argv::svc_list(ctx.os);
    let outs: Vec<ExecOutput> = cmds.iter().map(|c| run(ctx, c, Duration::from_secs(120))).collect();
    if let Some(bad) = outs.iter().find(|o| !o.success()) {
        return Outcome::from_exec(bad, None);
    }
    let services = match ctx.os {
        Os::Windows => json_array(&outs[0].stdout_text()),
        Os::Linux => parse_systemd_services(&outs[0].stdout_text(), &outs[1].stdout_text()),
        Os::Macos => parse_launchctl_list(&outs[0].stdout_text()),
    };
    Outcome::ok(json!({ "services": services }))
}

pub fn parse_tsv_packages(text: &str, source: &str) -> Vec<Value> {
    text.lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| {
            let mut it = l.split('\t');
            json!({
                "name": it.next().unwrap_or_default(),
                "version": it.next().unwrap_or_default(),
                "publisher": it.next().unwrap_or_default(),
                "source": source,
            })
        })
        .collect()
}

pub fn parse_macos_app(path: &str, plist_json: &str) -> Option<Value> {
    let v: Value = serde_json::from_str(plist_json).ok()?;
    let name = v["CFBundleDisplayName"]
        .as_str()
        .or(v["CFBundleName"].as_str())
        .map(str::to_owned)
        .or_else(|| Path::new(path).file_stem().map(|s| s.to_string_lossy().into_owned()))?;
    Some(json!({
        "name": name,
        "version": v["CFBundleShortVersionString"].as_str().or(v["CFBundleVersion"].as_str()),
        "publisher": v["CFBundleIdentifier"],
        "path": path,
        "source": "app",
    }))
}

/// `.app` bundles in /Applications and one folder level below (e.g. /Applications/Utilities).
fn macos_apps(ctx: &Ctx) -> Vec<Value> {
    let mut bundles = Vec::new();
    let is_app = |p: &Path| p.extension().map(|e| e == "app").unwrap_or(false);
    for e in fs::read_dir("/Applications").into_iter().flatten().flatten() {
        let p = e.path();
        if is_app(&p) {
            bundles.push(p);
        } else if p.is_dir() {
            bundles.extend(fs::read_dir(&p).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| is_app(p)));
        }
    }
    bundles.sort();
    bundles
        .iter()
        .take(2000)
        .filter_map(|b| {
            let plist = b.join("Contents/Info.plist");
            let out = ctx.exec.run(&argv::plist_json(&plist.to_string_lossy()), Duration::from_secs(10), 1024 * 1024);
            parse_macos_app(&b.to_string_lossy(), &out.stdout_text())
        })
        .collect()
}

fn software_list(ctx: &Ctx) -> Outcome {
    let has = |p: &str| Path::new(p).exists();
    let cmds = argv::software_list(ctx.os, &has);
    let mut software = Vec::new();
    match ctx.os {
        Os::Windows => {
            let out = run(ctx, &cmds[0], Duration::from_secs(120));
            if !out.success() {
                return Outcome::from_exec(&out, None);
            }
            software = json_array(&out.stdout_text());
        }
        Os::Linux => {
            for c in &cmds {
                let out = run(ctx, c, Duration::from_secs(120));
                if out.success() {
                    let source = if c.program.ends_with("rpm") { "rpm" } else { "dpkg" };
                    software.extend(parse_tsv_packages(&out.stdout_text(), source));
                }
            }
        }
        Os::Macos => {
            software = macos_apps(ctx);
            let pkgs = run(ctx, &cmds[0], Duration::from_secs(60));
            software.extend(
                pkgs.stdout_text()
                    .lines()
                    .filter(|l| !l.trim().is_empty())
                    .map(|l| json!({ "name": l.trim(), "source": "pkg" })),
            );
        }
    }
    Outcome::ok(json!({ "software": software }))
}

fn net_info(ctx: &Ctx) -> Outcome {
    let routes = run(ctx, &argv::routes(ctx.os), SHORT);
    let collector = telemetry::Collector::new(ctx.os);
    Outcome::ok(json!({
        "nics": telemetry::nics(),
        "gateway": telemetry::gateway(),
        "dns": collector.dns(ctx.exec),
        "routes": crate::cap_tail(&routes.stdout, crate::OUTPUT_CAP),
    }))
}

// ---- scripts -----------------------------------------------------------------------------

struct TempDir(PathBuf);

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn job_dir(ctx: &Ctx, prefix: &str) -> Result<TempDir, String> {
    crate::state::ensure_private_dir(ctx.work_dir).map_err(|e| e.to_string())?;
    let dir = ctx.work_dir.join(format!("{prefix}-{}", ctx.job_id));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    crate::state::restrict(&dir).map_err(|e| e.to_string())?;
    Ok(TempDir(dir))
}

/// `create_dir` never reuses an existing path, so a planted symlink cannot redirect it.
fn user_temp_dir(job_id: &str) -> Result<TempDir, String> {
    let suffix = crate::random_b64url(9)?.replace(['-', '_'], "x");
    let dir = std::env::temp_dir().join(format!("gia-mgmt-{job_id}-{suffix}"));
    fs::create_dir(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    crate::state::restrict(&dir).map_err(|e| e.to_string())?;
    Ok(TempDir(dir))
}

#[cfg(unix)]
fn chown_to(ctx: &Ctx, path: &Path, user: &str) -> Result<(), String> {
    use std::os::unix::ffi::OsStrExt;
    let uid = unix_uid(ctx, user).ok_or_else(|| format!("unknown user {user}"))?;
    let c = std::ffi::CString::new(path.as_os_str().as_bytes()).map_err(|e| e.to_string())?;
    if unsafe { libc::chown(c.as_ptr(), uid, u32::MAX) } != 0 {
        return Err(std::io::Error::last_os_error().to_string());
    }
    Ok(())
}

fn script(ctx: &Ctx, interp: Interpreter, content: &[u8], timeout: u32, run_as_user: bool) -> Outcome {
    let user = if run_as_user {
        if ctx.os == Os::Windows {
            return Outcome::fail("unsupported", "run_as=user is not available on Windows");
        }
        match console_user(ctx) {
            Some(u) => Some(u),
            None => return Outcome::fail("no_user", "nobody is logged in"),
        }
    } else {
        None
    };
    // A script for another account lives in its own fresh temp dir that account owns; the
    // agent's work dir stays private.
    let dir = match &user {
        None => job_dir(ctx, "script"),
        Some(_) => user_temp_dir(ctx.job_id),
    };
    let dir = match dir {
        Ok(d) => d,
        Err(e) => return Outcome::fail("io", e),
    };
    let path = dir.0.join(format!("script.{}", argv::script_ext(interp)));
    if let Err(e) = crate::state::write_private(&path, content) {
        return Outcome::fail("io", e.to_string());
    }
    #[cfg(unix)]
    if let Some(u) = &user {
        if let Err(e) = chown_to(ctx, &dir.0, u).and_then(|_| chown_to(ctx, &path, u)) {
            return Outcome::fail("io", e);
        }
    }
    let cmd = argv::script(interp, &path.to_string_lossy(), user.as_deref());
    let out = run(ctx, &cmd, Duration::from_secs(timeout as u64));
    Outcome::from_exec(&out, Some(json!({ "exit": out.exit_code, "run_as": user })))
}

// ---- downloads ---------------------------------------------------------------------------

struct HashingWriter<'a> {
    file: fs::File,
    hasher: Sha256,
    done: u64,
    total: u64,
    last: Instant,
    progress: &'a dyn Fn(JobState, Option<Progress>),
}

impl Write for HashingWriter<'_> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let n = self.file.write(buf)?;
        self.hasher.update(&buf[..n]);
        self.done += n as u64;
        if self.last.elapsed() >= Duration::from_secs(2) {
            self.last = Instant::now();
            (self.progress)(JobState::Downloading, Some(Progress { done: self.done, total: self.total }));
        }
        Ok(n)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.file.flush()
    }
}

/// Download `dl` to `dest`, then check size and sha256 from the signed payload. On any
/// mismatch the file is deleted and nothing runs.
pub fn download_verified(ctx: &Ctx, dl: &Download, dest: &Path) -> Result<(), Outcome> {
    (ctx.progress)(JobState::Downloading, Some(Progress { done: 0, total: dl.size }));
    let file = {
        let _ = fs::remove_file(dest);
        let mut o = fs::OpenOptions::new();
        o.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            o.mode(0o600);
        }
        o.open(dest).map_err(|e| Outcome::fail("io", format!("{}: {e}", dest.display())))?
    };
    let mut w = HashingWriter {
        file,
        hasher: Sha256::new(),
        done: 0,
        total: dl.size,
        last: Instant::now(),
        progress: ctx.progress,
    };
    let fetched = ctx.transport.get_file(&dl.url_path, ctx.token, &mut w, dl.size);
    let _ = w.file.sync_all();
    let digest: [u8; 32] = w.hasher.clone().finalize().into();
    let done = w.done;
    drop(w);
    let fail = |o: Outcome| {
        let _ = fs::remove_file(dest);
        Err(o)
    };
    if let Err(e) = fetched {
        return fail(Outcome::fail("download_failed", e.to_string()));
    }
    (ctx.progress)(JobState::Verifying, Some(Progress { done, total: dl.size }));
    if done != dl.size {
        return fail(Outcome::fail("size_mismatch", format!("got {done} bytes, expected {}", dl.size)));
    }
    if digest != dl.sha256 {
        return fail(Outcome::fail(
            "sha256_mismatch",
            format!("got {}, expected {}", hex::encode(digest), hex::encode(dl.sha256)),
        ));
    }
    Ok(())
}

fn file_push(ctx: &Ctx, dl: &Download, dest: &Path) -> Outcome {
    let Some(parent) = dest.parent().filter(|p| p.is_dir()) else {
        return Outcome::fail("io", "destination directory does not exist");
    };
    let name = dest.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let part = parent.join(format!(".{name}.gia-part-{}", ctx.job_id));
    if let Err(o) = download_verified(ctx, dl, &part) {
        return o;
    }
    if let Ok(m) = fs::symlink_metadata(dest) {
        if m.is_dir() {
            let _ = fs::remove_file(&part);
            return Outcome::fail("io", "destination is a directory");
        }
    }
    match fs::rename(&part, dest) {
        Ok(()) => Outcome::ok(json!({ "size": dl.size, "sha256": hex::encode(dl.sha256), "path": dest })),
        Err(e) => {
            let _ = fs::remove_file(&part);
            Outcome::fail("io", e.to_string())
        }
    }
}

fn file_pull(ctx: &Ctx, path: &Path, max_bytes: u64) -> Outcome {
    let meta = match fs::metadata(path) {
        Ok(m) if m.is_file() => m,
        Ok(_) => return Outcome::fail("not_a_file", path.display().to_string()),
        Err(e) => return Outcome::fail("io", format!("{}: {e}", path.display())),
    };
    if meta.len() > max_bytes {
        return Outcome::fail("too_large", format!("{} bytes > {max_bytes}", meta.len()));
    }
    let digest = match fs::File::open(path).and_then(|mut f| {
        let mut h = Sha256::new();
        std::io::copy(&mut f, &mut h)?;
        Ok(h.finalize())
    }) {
        Ok(d) => hex::encode(d),
        Err(e) => return Outcome::fail("io", e.to_string()),
    };
    match ctx.transport.upload_file(&format!("/api/mgmt/upload/{}", ctx.job_id), ctx.token, path) {
        Ok(_) => Outcome::ok(json!({ "size": meta.len(), "sha256": digest, "path": path })),
        Err(e) => Outcome::fail("upload_failed", e.to_string()),
    }
}

// ---- installs ----------------------------------------------------------------------------

const INSTALL_TIMEOUT: Duration = Duration::from_secs(3600);

fn install(ctx: &Ctx, dl: &Download, kind: PkgKind, args: Option<&str>, filename: &str, package_id: &str) -> Outcome {
    let _serial = ctx.install_lock.lock().unwrap();
    let dir = match job_dir(ctx, "pkg") {
        Ok(d) => d,
        Err(e) => return Outcome::fail("io", e),
    };
    let file = dir.0.join(filename);
    if let Err(o) = download_verified(ctx, dl, &file) {
        return o;
    }
    (ctx.progress)(JobState::Installing, None);
    let log_path = ctx.work_dir.join(format!("install-{}.log", ctx.job_id));
    let file_s = file.to_string_lossy().into_owned();
    let has = |p: &str| Path::new(p).exists();
    let mut outcome = if kind == PkgKind::Dmg {
        install_dmg(ctx, &file_s, &dir.0)
    } else {
        let cmd = argv::install(kind, &file_s, args, &log_path.to_string_lossy(), &has);
        Outcome::from_exec(&run(ctx, &cmd, INSTALL_TIMEOUT), None)
    };
    outcome.result = Some(json!({
        "exit": outcome.exit_code, "package_id": package_id,
        "log_path": (kind == PkgKind::Msi).then(|| log_path.to_string_lossy().into_owned()),
    }));
    outcome
}

/// Mount read-only, install the first .pkg inside, else copy the first .app to /Applications.
fn install_dmg(ctx: &Ctx, file: &str, dir: &Path) -> Outcome {
    let mnt = dir.join("mnt");
    if let Err(e) = fs::create_dir(&mnt) {
        return Outcome::fail("io", e.to_string());
    }
    let mnt_s = mnt.to_string_lossy().into_owned();
    let attach = run(ctx, &argv::dmg_attach(file, &mnt_s), Duration::from_secs(300));
    if !attach.success() {
        return Outcome::from_exec(&attach, None);
    }
    let entries: Vec<PathBuf> = fs::read_dir(&mnt)
        .map(|rd| rd.filter_map(|e| e.ok().map(|e| e.path())).collect())
        .unwrap_or_default();
    let is_ext = |p: &PathBuf, ext: &str| p.extension().map(|e| e.eq_ignore_ascii_case(ext)).unwrap_or(false);
    let pkg = entries.iter().find(|p| is_ext(p, "pkg"));
    let app = entries.iter().find(|p| is_ext(p, "app") && !fs::symlink_metadata(p).map(|m| m.file_type().is_symlink()).unwrap_or(true));
    let outcome = match (pkg, app) {
        (Some(pkg), _) => {
            let has = |_: &str| true;
            Outcome::from_exec(&run(ctx, &argv::install(PkgKind::Pkg, &pkg.to_string_lossy(), None, "", &has), INSTALL_TIMEOUT), None)
        }
        (None, Some(app)) => {
            let name = app.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let dest = format!("/Applications/{name}");
            if Path::new(&dest).exists() {
                if let Err(e) = remove_app_bundle(&dest) {
                    return Outcome::fail("io", e);
                }
            }
            Outcome::from_exec(&run(ctx, &argv::ditto(&app.to_string_lossy(), &dest), INSTALL_TIMEOUT), None)
        }
        _ => Outcome::fail("empty_dmg", "no .pkg or .app at the top of the disk image"),
    };
    let _ = run(ctx, &argv::dmg_detach(&mnt_s), Duration::from_secs(120));
    outcome
}

/// Remove a validated `/Applications/<name>.app` bundle; never follows a symlink.
pub fn remove_app_bundle(path: &str) -> Result<(), String> {
    let meta = fs::symlink_metadata(path).map_err(|e| format!("{path}: {e}"))?;
    if !meta.is_dir() || meta.file_type().is_symlink() {
        return Err(format!("{path} is not an application bundle directory"));
    }
    fs::remove_dir_all(path).map_err(|e| format!("{path}: {e}"))
}

fn uninstall(ctx: &Ctx, u: &Uninstall) -> Outcome {
    let _serial = ctx.install_lock.lock().unwrap();
    let app = match u {
        Uninstall::AppBundle(p) => Some(p.as_str()),
        Uninstall::PkgReceipt { app_path, .. } => app_path.as_deref(),
        _ => None,
    };
    if let Some(app) = app {
        if let Err(e) = remove_app_bundle(app) {
            if matches!(u, Uninstall::AppBundle(_)) || Path::new(app).exists() {
                return Outcome::fail("io", e);
            }
        }
    }
    let has = |p: &str| Path::new(p).exists();
    let cmds = argv::uninstall(u, &has);
    if cmds.is_empty() {
        return Outcome::ok(json!({ "removed": app }));
    }
    let mut o = run_all(ctx, &cmds, INSTALL_TIMEOUT);
    o.result = Some(json!({ "exit": o.exit_code, "removed": app }));
    o
}

fn winget_path() -> Option<String> {
    let pf = std::env::var("ProgramFiles").unwrap_or_else(|_| "C:\\Program Files".into());
    let apps = Path::new(&pf).join("WindowsApps");
    let mut found: Vec<PathBuf> = fs::read_dir(&apps)
        .ok()?
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_string_lossy().starts_with("Microsoft.DesktopAppInstaller_"))
        .map(|e| e.path().join("winget.exe"))
        .filter(|p| p.exists())
        .collect();
    found.sort();
    found.pop().map(|p| p.to_string_lossy().into_owned())
}

fn resolve_manager(ctx: &Ctx, manager: Manager) -> Result<(String, Option<String>), String> {
    let first = |c: &[&str]| c.iter().find(|p| Path::new(p).exists()).map(|p| p.to_string());
    match manager {
        Manager::Winget => winget_path().map(|p| (p, None)).ok_or_else(|| "winget is not installed".into()),
        Manager::Choco => {
            let pd = std::env::var("ProgramData").unwrap_or_else(|_| "C:\\ProgramData".into());
            let p = format!("{pd}\\chocolatey\\bin\\choco.exe");
            if Path::new(&p).exists() {
                Ok((p, None))
            } else {
                Err("chocolatey is not installed".into())
            }
        }
        Manager::Brew => {
            let brew = first(&["/opt/homebrew/bin/brew", "/usr/local/bin/brew"]).ok_or("Homebrew is not installed")?;
            // Homebrew refuses to run as root: run it as the account that owns it.
            let owner = if ctx.elevated {
                let out = ctx.exec.run(&Cmd::new("/usr/bin/stat").args(["-f", "%Su", &brew]), Duration::from_secs(5), 256);
                let o = out.stdout_text().trim().to_owned();
                if o.is_empty() || o == "root" {
                    return Err("cannot determine the Homebrew owner".into());
                }
                crate::params::user_name(&o).map_err(|_| "unexpected Homebrew owner name".to_owned())?;
                Some(o)
            } else {
                None
            };
            Ok((brew, owner))
        }
        Manager::Apt => first(&[argv::APT_GET]).map(|p| (p, None)).ok_or_else(|| "apt-get is not installed".into()),
        Manager::Dnf => first(&[argv::DNF]).map(|p| (p, None)).ok_or_else(|| "dnf is not installed".into()),
    }
}

fn pkgmgr(ctx: &Ctx, manager: Manager, install: bool, id: &str) -> Outcome {
    let _serial = ctx.install_lock.lock().unwrap();
    let (program, run_as) = match resolve_manager(ctx, manager) {
        Ok(p) => p,
        Err(e) => return Outcome::fail("manager_missing", e),
    };
    (ctx.progress)(JobState::Installing, None);
    let mut o = run_all(ctx, &argv::pkgmgr(manager, install, id, &program, run_as.as_deref()), Duration::from_secs(1800));
    o.result = Some(json!({ "exit": o.exit_code, "manager": program }));
    o
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::transport::TransportError;

    pub struct FakeTransport {
        pub file: Vec<u8>,
    }

    impl Transport for FakeTransport {
        fn post_json(&self, _: &str, _: &Value, _: Option<&str>) -> Result<Value, TransportError> {
            Ok(json!({"ok": true}))
        }
        fn get_file(&self, _: &str, _: &str, out: &mut dyn Write, max: u64) -> Result<u64, TransportError> {
            crate::transport::copy_limited(&mut self.file.as_slice(), out, max)
        }
        fn upload_file(&self, _: &str, _: &str, _: &Path) -> Result<Value, TransportError> {
            Ok(json!({"ok": true}))
        }
    }

    struct NoExec;
    impl Executor for NoExec {
        fn run(&self, c: &Cmd, _: Duration, _: usize) -> ExecOutput {
            panic!("must not run {:?}", c.argv())
        }
        fn spawn_detached(&self, _: &Cmd) -> Result<(), String> {
            panic!("must not run")
        }
    }

    fn with_ctx<T>(file: Vec<u8>, f: impl FnOnce(&Ctx, &Path) -> T) -> (T, Vec<JobState>) {
        let dir = tempfile::tempdir().unwrap();
        let t = FakeTransport { file };
        let states = Mutex::new(Vec::new());
        let progress = |s: JobState, _: Option<Progress>| states.lock().unwrap().push(s);
        let lock = Mutex::new(());
        let ctx = Ctx {
            os: Os::current(),
            exec: &NoExec,
            transport: &t,
            token: "t",
            work_dir: &dir.path().join("work"),
            job_id: "01JF8000000000000000000000",
            progress: &progress,
            install_lock: &lock,
            elevated: false,
        };
        let r = f(&ctx, dir.path());
        drop(ctx);
        (r, states.into_inner().unwrap())
    }

    fn dl(data: &[u8]) -> Download {
        Download { url_path: "/api/mgmt/download/x".into(), sha256: sha256(data), size: data.len() as u64 }
    }

    #[test]
    fn critical_processes_are_never_killed() {
        for (os, pid, name) in [(Os::Windows, 1036, "lsass.exe"), (Os::Windows, 700, "CSRSS.EXE"), (Os::Linux, 1234, "systemd")] {
            assert_eq!(proc_kill(os, pid, name).reason.as_deref(), Some("refused"), "{name}");
        }
    }

    #[test]
    fn sha256_mismatch_refuses_and_deletes() {
        let ((o, exists), _) = with_ctx(b"evil".to_vec(), |ctx, dir| {
            let dest = dir.join("x.bin");
            let mut d = dl(b"good");
            d.size = 4;
            let o = download_verified(ctx, &d, &dest).unwrap_err();
            (o, dest.exists())
        });
        assert_eq!(o.reason.as_deref(), Some("sha256_mismatch"));
        assert!(!exists);
    }

    #[test]
    fn size_mismatch_and_oversize_refused() {
        let ((short, long), _) = with_ctx(b"abc".to_vec(), |ctx, dir| {
            let mut d = dl(b"abc");
            d.size = 4;
            let short = download_verified(ctx, &d, &dir.join("a")).unwrap_err();
            d.size = 2;
            let long = download_verified(ctx, &d, &dir.join("b")).unwrap_err();
            (short, long)
        });
        assert_eq!(short.reason.as_deref(), Some("size_mismatch"));
        assert_eq!(long.reason.as_deref(), Some("download_failed"));
    }

    #[test]
    fn install_with_bad_hash_never_executes() {
        // NoExec panics if anything runs.
        let (o, states) = with_ctx(b"tampered".to_vec(), |ctx, _| {
            let d = dl(b"original");
            let kind = match ctx.os {
                Os::Windows => PkgKind::Msi,
                Os::Macos => PkgKind::Pkg,
                Os::Linux => PkgKind::Deb,
            };
            install(ctx, &Download { size: 8, ..d }, kind, None, &format!("a.{}", kind.ext()), "1")
        });
        assert_eq!(o.state, JobState::Failed);
        assert_eq!(o.reason.as_deref(), Some("sha256_mismatch"));
        assert!(!states.contains(&JobState::Installing));
    }

    #[test]
    fn file_push_verifies_then_renames() {
        let ((o, content), states) = with_ctx(b"hello".to_vec(), |ctx, dir| {
            let dest = dir.join("out.txt");
            let o = file_push(ctx, &dl(b"hello"), &dest);
            (o, fs::read(&dest).ok())
        });
        assert_eq!(o.state, JobState::Succeeded, "{o:?}");
        assert_eq!(content.as_deref(), Some(&b"hello"[..]));
        assert_eq!(states, vec![JobState::Downloading, JobState::Verifying]);
    }

    #[test]
    fn file_pull_limits() {
        let ((ok, big, missing), _) = with_ctx(vec![], |ctx, dir| {
            let p = dir.join("f");
            fs::write(&p, b"12345").unwrap();
            (file_pull(ctx, &p, 5), file_pull(ctx, &p, 4), file_pull(ctx, &dir.join("nope"), 5))
        });
        assert_eq!(ok.state, JobState::Succeeded);
        assert_eq!(ok.result.unwrap()["sha256"], hex::encode(sha256(b"12345")));
        assert_eq!(big.reason.as_deref(), Some("too_large"));
        assert_eq!(missing.reason.as_deref(), Some("io"));
    }

    #[test]
    fn exit_code_outcomes() {
        let o = Outcome::from_exec(&ExecOutput { exit_code: Some(3010), ..Default::default() }, None);
        assert_eq!(o.state, JobState::RebootRequired);
        let o = Outcome::from_exec(&ExecOutput { exit_code: Some(1641), ..Default::default() }, None);
        assert_eq!(o.state, JobState::RebootRequired);
        let o = Outcome::from_exec(&ExecOutput { exit_code: Some(1), ..Default::default() }, None);
        assert_eq!((o.state, o.reason.as_deref()), (JobState::Failed, Some("exit_code")));
        let o = Outcome::from_exec(&ExecOutput { timed_out: true, ..Default::default() }, None);
        assert_eq!(o.state, JobState::TimedOut);
    }

    #[test]
    fn parsers() {
        let lin = "{\"__REALTIME_TIMESTAMP\":\"1796500000123456\",\"PRIORITY\":\"3\",\"_SYSTEMD_UNIT\":\"ssh.service\",\"MESSAGE\":\"boom\"}\n\
                   {\"__REALTIME_TIMESTAMP\":\"1796500000000000\",\"PRIORITY\":\"6\",\"SYSLOG_IDENTIFIER\":\"k\",\"MESSAGE\":[104,105]}\n";
        let e = parse_logs(Os::Linux, lin, 10);
        assert_eq!(e[0], json!({"time":1796500000,"level":"error","source":"ssh.service","message":"boom"}));
        assert_eq!(e[1]["message"], "hi");
        assert_eq!(parse_logs(Os::Linux, lin, 1).len(), 1);
        let mac = "Filtering the log data\n{\"timestamp\":\"t1\",\"messageType\":\"Error\",\"subsystem\":\"a\",\"eventMessage\":\"old\"}\n{\"timestamp\":\"t2\",\"messageType\":\"Fault\",\"subsystem\":\"\",\"processImagePath\":\"/bin/x\",\"eventMessage\":\"new\"}\n";
        let e = parse_logs(Os::Macos, mac, 1);
        assert_eq!(e, vec![json!({"time":"t2","level":"Fault","source":"/bin/x","message":"new"})]);
        assert_eq!(parse_logs(Os::Windows, "{\"id\":1}", 5), vec![json!({"id":1})]);
        assert_eq!(parse_logs(Os::Windows, "\u{feff}[{\"id\":1},{\"id\":2}]", 1).len(), 1);
        let s = parse_systemd_services(
            "ssh.service loaded active running OpenBSD Secure Shell server\ncron.service loaded inactive dead Regular background\n",
            "ssh.service enabled enabled\ncron.service disabled enabled\n",
        );
        assert_eq!(s[0], json!({"name":"ssh.service","display":"OpenBSD Secure Shell server","state":"running","start":"enabled"}));
        assert_eq!(s[1]["start"], "disabled");
        let l = parse_launchctl_list("PID\tStatus\tLabel\n123\t0\tcom.a\n-\t0\tcom.b\n");
        assert_eq!((l[0]["state"].as_str(), l[1]["state"].as_str()), (Some("running"), Some("stopped")));
        let p = parse_tsv_packages("curl\t8.5\tUbuntu Devs\n\n", "dpkg");
        assert_eq!(p, vec![json!({"name":"curl","version":"8.5","publisher":"Ubuntu Devs","source":"dpkg"})]);
        let m = parse_macos_app("/Applications/Foo.app", "{\"CFBundleName\":\"Foo\",\"CFBundleShortVersionString\":\"2.1\",\"CFBundleIdentifier\":\"com.foo\"}").unwrap();
        assert_eq!(m, json!({"name":"Foo","version":"2.1","publisher":"com.foo","path":"/Applications/Foo.app","source":"app"}));
        assert_eq!(parse_macos_app("/Applications/Bar.app", "{}").unwrap()["name"], "Bar");
        assert!(parse_macos_app("/x", "garbage").is_none());
    }

    #[cfg(unix)]
    #[test]
    fn app_bundle_removal_refuses_symlink() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("real");
        fs::create_dir(&target).unwrap();
        let link = dir.path().join("X.app");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert!(remove_app_bundle(&link.to_string_lossy()).is_err());
        assert!(target.exists());
        let app = dir.path().join("Y.app");
        fs::create_dir_all(app.join("Contents")).unwrap();
        remove_app_bundle(&app.to_string_lossy()).unwrap();
        assert!(!app.exists());
    }
}
