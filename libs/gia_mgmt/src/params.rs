//! Per-action params validation (spec §6). Unknown keys are refused, every string is
//! bounded and restricted to a charset that is inert as an argv element.

use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::{Map, Value};
use std::net::Ipv4Addr;

use crate::Os;

#[derive(Debug, PartialEq)]
pub enum ParamError {
    Unsupported(String),
    Bad(String),
}

type R<T> = Result<T, ParamError>;

fn bad<T>(msg: impl Into<String>) -> R<T> {
    Err(ParamError::Bad(msg.into()))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogSource {
    System,
    Application,
    Security,
    Journal,
    Unified,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogLevel {
    Critical,
    Error,
    Warning,
    Info,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SvcOp {
    Start,
    Stop,
    Restart,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Interpreter {
    Powershell,
    Cmd,
    Bash,
    Zsh,
    Sh,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PkgKind {
    Msi,
    Exe,
    Pkg,
    Deb,
    Rpm,
    Dmg,
}

impl PkgKind {
    pub fn ext(self) -> &'static str {
        match self {
            PkgKind::Msi => "msi",
            PkgKind::Exe => "exe",
            PkgKind::Pkg => "pkg",
            PkgKind::Deb => "deb",
            PkgKind::Rpm => "rpm",
            PkgKind::Dmg => "dmg",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Manager {
    Winget,
    Choco,
    Brew,
    Apt,
    Dnf,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Uninstall {
    MsiProduct(String),
    /// Absolute path of an uninstaller .exe plus its validated argument string.
    ExeCommand { program: String, args: String },
    /// macOS receipt to forget, optionally with the app bundle to remove.
    PkgReceipt { pkg_id: String, app_path: Option<String> },
    AppBundle(String),
    LinuxPackage { kind: PkgKind, name: String },
}

#[derive(Debug, Clone, PartialEq)]
pub struct Download {
    pub url_path: String,
    pub sha256: [u8; 32],
    pub size: u64,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    Ping,
    StatusRefresh,
    Power {
        shutdown: bool,
        delay: Option<u32>,
        message: Option<String>,
        force: bool,
    },
    Lock,
    Logoff {
        user: Option<String>,
        delay: u32,
        message: Option<String>,
    },
    Message {
        title: Option<String>,
        message: String,
    },
    Wol {
        macs: Vec<[u8; 6]>,
        broadcast: Ipv4Addr,
        port: u16,
    },
    Pause {
        paused: bool,
    },
    LogsQuery {
        source: LogSource,
        level: Option<LogLevel>,
        since_minutes: u32,
        limit: u32,
        unit: Option<String>,
    },
    ProcList,
    ProcKill {
        pid: u32,
        name: String,
    },
    SvcList,
    SvcControl {
        name: String,
        op: SvcOp,
    },
    SoftwareList,
    NetInfo,
    ScriptRun {
        interpreter: Interpreter,
        content: Vec<u8>,
        timeout: u32,
        run_as_user: bool,
    },
    FilePush {
        download: Download,
        dest_path: String,
    },
    FilePull {
        path: String,
        max_bytes: u64,
    },
    SoftwareInstall {
        package_id: String,
        download: Download,
        kind: PkgKind,
        args: Option<String>,
        filename: String,
    },
    SoftwareUninstall(Uninstall),
    PkgMgr {
        install: bool,
        manager: Manager,
        id: String,
    },
}

impl Action {
    /// Actions still accepted while the agent is paused.
    pub fn allowed_while_paused(&self) -> bool {
        matches!(self, Action::Ping | Action::StatusRefresh | Action::Pause { .. })
    }
}

pub const MAX_PULL: u64 = 100 * 1024 * 1024;
pub const MAX_DOWNLOAD: u64 = 4 * 1024 * 1024 * 1024;
pub const MAX_SCRIPT: usize = 1024 * 1024;

struct Params<'a> {
    map: &'a Map<String, Value>,
}

impl<'a> Params<'a> {
    fn new(v: &'a Value, allowed: &[&str]) -> R<Self> {
        static EMPTY: std::sync::OnceLock<Map<String, Value>> = std::sync::OnceLock::new();
        let map = match v {
            Value::Object(m) => m,
            // `params` omitted is the same as {}.
            Value::Null => EMPTY.get_or_init(Map::new),
            _ => return bad("params must be an object"),
        };
        if let Some(k) = map.keys().find(|k| !allowed.contains(&k.as_str())) {
            return bad(format!("unknown param {k}"));
        }
        Ok(Self { map })
    }

    fn get(&self, k: &str) -> Option<&'a Value> {
        self.map.get(k).filter(|v| !v.is_null())
    }

    fn str_opt(&self, k: &str) -> R<Option<&'a str>> {
        match self.get(k) {
            None => Ok(None),
            Some(Value::String(s)) => Ok(Some(s)),
            Some(_) => bad(format!("{k} must be a string")),
        }
    }

    fn str_req(&self, k: &str) -> R<&'a str> {
        self.str_opt(k)?
            .ok_or_else(|| ParamError::Bad(format!("{k} is required")))
    }

    fn int_opt(&self, k: &str, min: u64, max: u64) -> R<Option<u64>> {
        match self.get(k) {
            None => Ok(None),
            Some(v) => match v.as_u64() {
                Some(n) if n >= min && n <= max => Ok(Some(n)),
                _ => bad(format!("{k} must be an integer in {min}..={max}")),
            },
        }
    }

    fn int_req(&self, k: &str, min: u64, max: u64) -> R<u64> {
        self.int_opt(k, min, max)?
            .ok_or_else(|| ParamError::Bad(format!("{k} is required")))
    }

    fn bool_opt(&self, k: &str) -> R<Option<bool>> {
        match self.get(k) {
            None => Ok(None),
            Some(Value::Bool(b)) => Ok(Some(*b)),
            Some(_) => bad(format!("{k} must be a boolean")),
        }
    }

    fn one_of<T: Copy>(&self, k: &str, table: &[(&str, T)], required: bool) -> R<Option<T>> {
        match self.str_opt(k)? {
            None if required => bad(format!("{k} is required")),
            None => Ok(None),
            Some(s) => table
                .iter()
                .find(|(n, _)| *n == s)
                .map(|(_, t)| Some(*t))
                .ok_or_else(|| ParamError::Bad(format!("{k}: {s:?} not allowed"))),
        }
    }
}

/// Human text shown to a user: bounded, no control characters other than newline/tab.
fn text(k: &str, s: &str, max_chars: usize, allow_empty: bool) -> R<String> {
    let n = s.chars().count();
    if n > max_chars || (!allow_empty && s.trim().is_empty()) {
        return bad(format!("{k} must be 1..={max_chars} characters"));
    }
    if s.chars().any(|c| c.is_control() && c != '\n' && c != '\t') {
        return bad(format!("{k} contains control characters"));
    }
    Ok(s.to_owned())
}

/// Identifier from a fixed charset that can never be read as an option (no leading '-').
fn ident(k: &str, s: &str, max: usize, extra: &str) -> R<String> {
    let ok = !s.is_empty()
        && s.len() <= max
        && !s.starts_with('-')
        && s.chars().all(|c| c.is_ascii_alphanumeric() || extra.contains(c));
    if !ok {
        return bad(format!("{k} has invalid characters or length"));
    }
    Ok(s.to_owned())
}

pub fn svc_name(s: &str) -> R<String> {
    ident("name", s, 128, "_.@-")
}

pub fn user_name(s: &str) -> R<String> {
    let s = ident("user", s, 64, "._@\\ -$")?;
    if s.trim() != s {
        return bad("user has surrounding spaces");
    }
    Ok(s)
}

pub fn parse_mac(s: &str) -> R<[u8; 6]> {
    let parts: Vec<&str> = s.split(|c| c == ':' || c == '-').collect();
    if parts.len() != 6 {
        return bad(format!("bad mac {s:?}"));
    }
    let mut out = [0u8; 6];
    for (i, p) in parts.iter().enumerate() {
        if p.len() != 2 {
            return bad(format!("bad mac {s:?}"));
        }
        out[i] = u8::from_str_radix(p, 16).map_err(|_| ParamError::Bad(format!("bad mac {s:?}")))?;
    }
    Ok(out)
}

fn sha256_hex(s: &str) -> R<[u8; 32]> {
    let v = hex::decode(s).map_err(|_| ParamError::Bad("sha256 must be hex".into()))?;
    v.try_into()
        .map_err(|_| ParamError::Bad("sha256 must be 32 bytes".into()))
}

fn url_path(s: &str) -> R<String> {
    const PREFIX: &str = "/api/mgmt/download/";
    let ok = s.starts_with(PREFIX)
        && s.len() > PREFIX.len()
        && s.len() <= 256
        && !s.contains("..")
        && !s.contains("//")
        && s
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "/._-".contains(c));
    if !ok {
        return bad("url_path must be /api/mgmt/download/...");
    }
    Ok(s.to_owned())
}

/// Absolute local path on `os`. No `..`, no NUL; Windows needs a drive letter (UNC refused).
pub fn abs_path(k: &str, s: &str, os: Os) -> R<String> {
    if s.is_empty() || s.len() > 1024 || s.chars().any(|c| c.is_control()) {
        return bad(format!("{k} is empty, too long or has control characters"));
    }
    let rest = match os {
        Os::Windows => {
            let b = s.as_bytes();
            if b.len() < 3 || !b[0].is_ascii_alphabetic() || b[1] != b':' || !matches!(b[2], b'\\' | b'/')
            {
                return bad(format!("{k} must start with a drive letter like C:\\"));
            }
            if s.contains(['*', '?', '"', '<', '>', '|']) || s[2..].contains(':') {
                return bad(format!("{k} has characters Windows forbids"));
            }
            &s[3..]
        }
        _ => match s.strip_prefix('/') {
            Some(r) => r,
            None => return bad(format!("{k} must be absolute")),
        },
    };
    if rest.split(['/', '\\']).any(|c| c == ".." || c == ".") {
        return bad(format!("{k} must not contain . or .. components"));
    }
    if rest.is_empty() || rest.ends_with(['/', '\\']) {
        return bad(format!("{k} must name a file"));
    }
    Ok(s.to_owned())
}

/// Installer/uninstaller argument string: no shell metacharacters, balanced quotes.
pub fn installer_args(s: &str) -> R<String> {
    let ok = s.len() <= 1024
        && s.chars().all(|c| {
            c.is_ascii_alphanumeric() || " _.,:=/\\\"'@+-{}()#~".contains(c)
        });
    if !ok {
        return bad("args contain characters outside the allowed set");
    }
    split_args(s)?;
    Ok(s.to_owned())
}

/// Split an argument string on spaces, honouring double and single quotes (quotes removed).
pub fn split_args(s: &str) -> R<Vec<String>> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_token = false;
    let mut quote: Option<char> = None;
    for c in s.chars() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some(_), c) => cur.push(c),
            (None, '"' | '\'') => {
                quote = Some(c);
                in_token = true;
            }
            (None, ' ') => {
                if in_token {
                    out.push(std::mem::take(&mut cur));
                    in_token = false;
                }
            }
            (None, c) => {
                cur.push(c);
                in_token = true;
            }
        }
    }
    if quote.is_some() {
        return bad("unbalanced quote in args");
    }
    if in_token {
        out.push(cur);
    }
    Ok(out)
}

fn filename(s: &str, kind: PkgKind) -> R<String> {
    let s = ident("filename", s, 128, "._()+ -")?;
    if s.starts_with('.') || s.ends_with(' ') {
        return bad("filename must not start with '.' or end with a space");
    }
    let ok_ext = s
        .rsplit_once('.')
        .map(|(_, e)| e.eq_ignore_ascii_case(kind.ext()))
        .unwrap_or(false);
    if !ok_ext {
        return bad(format!("filename must end with .{}", kind.ext()));
    }
    Ok(s)
}

fn guid(s: &str) -> R<String> {
    let b = s.as_bytes();
    let ok = b.len() == 38
        && b[0] == b'{'
        && b[37] == b'}'
        && b[1..37].iter().enumerate().all(|(i, c)| match i {
            8 | 13 | 18 | 23 => *c == b'-',
            _ => c.is_ascii_hexdigit(),
        });
    if !ok {
        return bad("product_code must be a {GUID}");
    }
    Ok(s.to_owned())
}

fn app_path(s: &str) -> R<String> {
    let name = s
        .strip_prefix("/Applications/")
        .and_then(|n| n.strip_suffix(".app"))
        .ok_or_else(|| ParamError::Bad("app_path must be /Applications/<name>.app".into()))?;
    ident("app_path", name, 128, " ._()+-")?;
    if name.starts_with('.') {
        return bad("app_path must not be hidden");
    }
    Ok(s.to_owned())
}

fn download(p: &Params) -> R<Download> {
    Ok(Download {
        url_path: url_path(p.str_req("url_path")?)?,
        sha256: sha256_hex(p.str_req("sha256")?)?,
        size: p.int_req("size", 0, MAX_DOWNLOAD)?,
    })
}

fn require_os(os: Os, allowed: &[Os], what: &str) -> R<()> {
    if allowed.contains(&os) {
        Ok(())
    } else {
        bad(format!("{what} is not available on {}", os.as_str()))
    }
}

pub fn parse(action: &str, params: &Value, os: Os) -> R<Action> {
    use Os::*;
    let p = |allowed: &[&str]| Params::new(params, allowed);
    Ok(match action {
        "agent.ping" => {
            p(&[])?;
            Action::Ping
        }
        "status.refresh" => {
            p(&[])?;
            Action::StatusRefresh
        }
        "power.restart" | "power.shutdown" => {
            let p = p(&["delay", "message", "force"])?;
            Action::Power {
                shutdown: action == "power.shutdown",
                delay: p.int_opt("delay", 0, 3600)?.map(|d| d as u32),
                message: p.str_opt("message")?.map(|m| text("message", m, 256, true)).transpose()?,
                force: p.bool_opt("force")?.unwrap_or(false),
            }
        }
        "session.lock" => {
            p(&[])?;
            Action::Lock
        }
        "session.logoff" => {
            let p = p(&["user", "delay", "message"])?;
            Action::Logoff {
                user: p.str_opt("user")?.map(user_name).transpose()?,
                delay: p.int_opt("delay", 0, 600)?.unwrap_or(0) as u32,
                message: p.str_opt("message")?.map(|m| text("message", m, 256, true)).transpose()?,
            }
        }
        "user.message" => {
            let p = p(&["title", "message"])?;
            Action::Message {
                title: p.str_opt("title")?.map(|t| text("title", t, 64, true)).transpose()?,
                message: text("message", p.str_req("message")?, 1024, false)?,
            }
        }
        "wol.send" => {
            let p = p(&["macs", "broadcast", "port"])?;
            let macs = match p.get("macs") {
                Some(Value::Array(a)) if !a.is_empty() && a.len() <= 32 => a
                    .iter()
                    .map(|m| m.as_str().ok_or(ParamError::Bad("macs must be strings".into())).and_then(parse_mac))
                    .collect::<R<Vec<_>>>()?,
                _ => return bad("macs must be an array of 1..=32 MAC addresses"),
            };
            let broadcast = match p.str_opt("broadcast")? {
                None => Ipv4Addr::BROADCAST,
                Some(s) => s
                    .parse()
                    .map_err(|_| ParamError::Bad("broadcast must be an IPv4 address".into()))?,
            };
            Action::Wol {
                macs,
                broadcast,
                port: p.int_opt("port", 1, 65535)?.unwrap_or(9) as u16,
            }
        }
        "agent.pause" => {
            let p = p(&["paused"])?;
            Action::Pause {
                paused: p
                    .bool_opt("paused")?
                    .ok_or_else(|| ParamError::Bad("paused is required".into()))?,
            }
        }
        "logs.query" => {
            let p = p(&["source", "level", "since_minutes", "limit", "unit"])?;
            let source = p
                .one_of(
                    "source",
                    &[
                        ("system", LogSource::System),
                        ("application", LogSource::Application),
                        ("security", LogSource::Security),
                        ("journal", LogSource::Journal),
                        ("unified", LogSource::Unified),
                    ],
                    true,
                )?
                .unwrap_or(LogSource::System);
            let valid = match os {
                Windows => matches!(source, LogSource::System | LogSource::Application | LogSource::Security),
                Linux => matches!(source, LogSource::System | LogSource::Journal),
                Macos => matches!(source, LogSource::System | LogSource::Unified),
            };
            if !valid {
                return bad(format!("source is not available on {}", os.as_str()));
            }
            let unit = p.str_opt("unit")?.map(svc_name).transpose()?;
            if unit.is_some() && os == Windows {
                return bad("unit is not available on windows");
            }
            Action::LogsQuery {
                source,
                level: p.one_of(
                    "level",
                    &[
                        ("critical", LogLevel::Critical),
                        ("error", LogLevel::Error),
                        ("warning", LogLevel::Warning),
                        ("info", LogLevel::Info),
                    ],
                    false,
                )?,
                since_minutes: p.int_opt("since_minutes", 1, 1440)?.unwrap_or(60) as u32,
                limit: p.int_opt("limit", 1, 500)?.unwrap_or(100) as u32,
                unit,
            }
        }
        "proc.list" => {
            p(&[])?;
            Action::ProcList
        }
        "proc.kill" => {
            let p = p(&["pid", "name"])?;
            Action::ProcKill {
                pid: p.int_req("pid", 1, u32::MAX as u64)? as u32,
                name: text("name", p.str_req("name")?, 256, false)?,
            }
        }
        "svc.list" => {
            p(&[])?;
            Action::SvcList
        }
        "svc.control" => {
            let p = p(&["name", "op"])?;
            Action::SvcControl {
                name: svc_name(p.str_req("name")?)?,
                op: p
                    .one_of(
                        "op",
                        &[("start", SvcOp::Start), ("stop", SvcOp::Stop), ("restart", SvcOp::Restart)],
                        true,
                    )?
                    .unwrap_or(SvcOp::Start),
            }
        }
        "software.list" => {
            p(&[])?;
            Action::SoftwareList
        }
        "net.info" => {
            p(&[])?;
            Action::NetInfo
        }
        "script.run" => {
            let p = p(&["interpreter", "content_b64", "sha256", "timeout", "run_as"])?;
            let interpreter = p
                .one_of(
                    "interpreter",
                    &[
                        ("powershell", Interpreter::Powershell),
                        ("cmd", Interpreter::Cmd),
                        ("bash", Interpreter::Bash),
                        ("zsh", Interpreter::Zsh),
                        ("sh", Interpreter::Sh),
                    ],
                    true,
                )?
                .unwrap_or(Interpreter::Sh);
            let windows_interp = matches!(interpreter, Interpreter::Powershell | Interpreter::Cmd);
            if windows_interp != (os == Windows) {
                return bad(format!("interpreter is not available on {}", os.as_str()));
            }
            let content = STANDARD
                .decode(p.str_req("content_b64")?)
                .map_err(|_| ParamError::Bad("content_b64 is not base64".into()))?;
            if content.is_empty() || content.len() > MAX_SCRIPT {
                return bad("script must be 1 byte..1 MiB");
            }
            let want = sha256_hex(p.str_req("sha256")?)?;
            if crate::actions::sha256(&content) != want {
                return bad("sha256 does not match content");
            }
            let run_as_user = p
                .one_of("run_as", &[("system", false), ("user", true)], false)?
                .unwrap_or(false);
            Action::ScriptRun {
                interpreter,
                content,
                timeout: p.int_req("timeout", 1, 3600)? as u32,
                run_as_user,
            }
        }
        "file.push" => {
            let p = p(&["url_path", "sha256", "size", "dest_path"])?;
            Action::FilePush {
                download: download(&p)?,
                dest_path: abs_path("dest_path", p.str_req("dest_path")?, os)?,
            }
        }
        "file.pull" => {
            let p = p(&["path", "max_bytes"])?;
            Action::FilePull {
                path: abs_path("path", p.str_req("path")?, os)?,
                max_bytes: p.int_opt("max_bytes", 1, MAX_PULL)?.unwrap_or(MAX_PULL),
            }
        }
        "software.install" => {
            let p = p(&["package_id", "url_path", "sha256", "size", "kind", "args", "filename"])?;
            let kind = pkg_kind(&p, os, true)?;
            let package_id = match p.get("package_id") {
                Some(Value::Number(n)) if n.is_u64() => n.to_string(),
                Some(Value::String(s)) => ident("package_id", s, 64, "._-")?,
                _ => return bad("package_id is required"),
            };
            Action::SoftwareInstall {
                package_id,
                download: download(&p)?,
                kind,
                args: p.str_opt("args")?.map(installer_args).transpose()?,
                filename: filename(p.str_req("filename")?, kind)?,
            }
        }
        "software.uninstall" => {
            let p = p(&["kind", "product_code", "uninstall_cmd", "pkg_id", "app_path"])?;
            let kind = pkg_kind(&p, os, false)?;
            let given = ["product_code", "uninstall_cmd", "pkg_id", "app_path"]
                .iter()
                .filter(|k| p.get(k).is_some())
                .count();
            let u = match kind {
                PkgKind::Msi if given == 1 => Uninstall::MsiProduct(guid(p.str_req("product_code")?)?),
                PkgKind::Exe if given == 1 => {
                    let cmd = p.str_req("uninstall_cmd")?;
                    let (program, args) = split_command(cmd)?;
                    Uninstall::ExeCommand { program, args }
                }
                PkgKind::Pkg if p.get("pkg_id").is_some() && given <= 2 => Uninstall::PkgReceipt {
                    pkg_id: ident("pkg_id", p.str_req("pkg_id")?, 128, "._-")?,
                    app_path: p.str_opt("app_path")?.map(app_path).transpose()?,
                },
                PkgKind::Dmg if given == 1 => Uninstall::AppBundle(app_path(p.str_req("app_path")?)?),
                PkgKind::Deb | PkgKind::Rpm if given == 1 => Uninstall::LinuxPackage {
                    kind,
                    name: ident("pkg_id", p.str_req("pkg_id")?, 128, "._+-")?,
                },
                _ => return bad("uninstall recipe does not match kind"),
            };
            Action::SoftwareUninstall(u)
        }
        "pkgmgr.install" | "pkgmgr.uninstall" => {
            let p = p(&["manager", "id"])?;
            let manager = p
                .one_of(
                    "manager",
                    &[
                        ("winget", Manager::Winget),
                        ("choco", Manager::Choco),
                        ("brew", Manager::Brew),
                        ("apt", Manager::Apt),
                        ("dnf", Manager::Dnf),
                    ],
                    true,
                )?
                .unwrap_or(Manager::Apt);
            let allowed: &[Os] = match manager {
                Manager::Winget | Manager::Choco => &[Windows],
                Manager::Brew => &[Macos],
                Manager::Apt | Manager::Dnf => &[Linux],
            };
            require_os(os, allowed, "manager")?;
            Action::PkgMgr {
                install: action == "pkgmgr.install",
                manager,
                id: pkg_id(p.str_req("id")?)?,
            }
        }
        other => {
            return Err(ParamError::Unsupported(format!("unknown action {other}")));
        }
    })
}

/// Spec regex plus: no `..`, no leading `.` or `/` (apt reads a path-like id as a local file).
fn pkg_id(s: &str) -> R<String> {
    let s = ident("id", s, 128, "._+@/-")?;
    if s.contains("..") || s.starts_with(['.', '/']) || s.ends_with('/') {
        return bad("id must be a package name, not a path");
    }
    Ok(s)
}

fn pkg_kind(p: &Params, os: Os, install: bool) -> R<PkgKind> {
    let kind = p
        .one_of(
            "kind",
            &[
                ("msi", PkgKind::Msi),
                ("exe", PkgKind::Exe),
                ("pkg", PkgKind::Pkg),
                ("deb", PkgKind::Deb),
                ("rpm", PkgKind::Rpm),
                ("dmg", PkgKind::Dmg),
            ],
            true,
        )?
        .unwrap_or(PkgKind::Msi);
    let allowed: &[Os] = match kind {
        PkgKind::Msi | PkgKind::Exe => &[Os::Windows],
        PkgKind::Pkg | PkgKind::Dmg => &[Os::Macos],
        PkgKind::Deb | PkgKind::Rpm => &[Os::Linux],
    };
    let _ = install;
    require_os(os, allowed, "kind")?;
    Ok(kind)
}

/// `"C:\Program Files\X\uninst.exe" /S` -> (program, args). The program must be an absolute
/// .exe path; the rest must pass [`installer_args`].
fn split_command(cmd: &str) -> R<(String, String)> {
    let cmd = cmd.trim();
    let (program, rest) = if let Some(r) = cmd.strip_prefix('"') {
        let end = r
            .find('"')
            .ok_or_else(|| ParamError::Bad("unbalanced quote in uninstall_cmd".into()))?;
        (&r[..end], r[end + 1..].trim_start())
    } else {
        let lower = cmd.to_ascii_lowercase();
        let end = lower
            .find(".exe")
            .map(|i| i + 4)
            .ok_or_else(|| ParamError::Bad("uninstall_cmd must name an .exe".into()))?;
        (&cmd[..end], cmd[end..].trim_start())
    };
    if !program.to_ascii_lowercase().ends_with(".exe") {
        return bad("uninstall_cmd must name an .exe");
    }
    let program = abs_path("uninstall_cmd", program, Os::Windows)?;
    Ok((program, installer_args(rest)?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn ok(action: &str, params: Value, os: Os) -> Action {
        parse(action, &params, os).unwrap_or_else(|e| panic!("{action} {params}: {e:?}"))
    }

    fn rejected(action: &str, params: Value, os: Os) {
        match parse(action, &params, os) {
            Err(ParamError::Bad(_)) => {}
            other => panic!("{action} {params} on {os:?} should be bad_params: {other:?}"),
        }
    }

    const INJECTIONS: &[&str] = &[
        "svc; rm -rf /",
        "a && b",
        "$(id)",
        "`id`",
        "a|b",
        "-rf",
        "--help",
        "x\ny",
        "a\0b",
        "../../etc",
        "",
    ];

    #[test]
    fn empty_param_actions() {
        for a in ["agent.ping", "status.refresh", "session.lock", "proc.list", "svc.list", "software.list", "net.info"] {
            for os in [Os::Windows, Os::Macos, Os::Linux] {
                ok(a, json!({}), os);
                ok(a, Value::Null, os);
                rejected(a, json!({"x": 1}), os);
                rejected(a, json!([1]), os);
            }
        }
        assert!(matches!(
            parse("shell.exec", &json!({}), Os::Linux),
            Err(ParamError::Unsupported(_))
        ));
    }

    #[test]
    fn power() {
        assert_eq!(
            ok("power.restart", json!({"delay": 60, "message": "Patch", "force": true}), Os::Windows),
            Action::Power { shutdown: false, delay: Some(60), message: Some("Patch".into()), force: true }
        );
        assert_eq!(
            ok("power.shutdown", json!({}), Os::Linux),
            Action::Power { shutdown: true, delay: None, message: None, force: false }
        );
        ok("power.restart", json!({"delay": 0}), Os::Macos);
        ok("power.restart", json!({"delay": 3600, "message": "x".repeat(256)}), Os::Macos);
        rejected("power.restart", json!({"delay": 3601}), Os::Linux);
        rejected("power.restart", json!({"delay": -1}), Os::Linux);
        rejected("power.restart", json!({"delay": "60"}), Os::Linux);
        rejected("power.restart", json!({"message": "x".repeat(257)}), Os::Linux);
        rejected("power.restart", json!({"message": "a\u{1b}[2J"}), Os::Linux);
        rejected("power.restart", json!({"force": "yes"}), Os::Linux);
        rejected("power.restart", json!({"cmd": "x"}), Os::Linux);
    }

    #[test]
    fn logoff_and_message() {
        ok("session.logoff", json!({}), Os::Linux);
        ok("session.logoff", json!({"user": "DOMAIN\\gavin", "delay": 600, "message": "bye"}), Os::Windows);
        ok("session.logoff", json!({"user": "first.last@corp"}), Os::Macos);
        for u in INJECTIONS {
            rejected("session.logoff", json!({ "user": u }), Os::Linux);
        }
        rejected("session.logoff", json!({"delay": 601}), Os::Linux);
        ok("user.message", json!({"message": "Hi\nthere"}), Os::Linux);
        ok("user.message", json!({"title": "IT", "message": "x".repeat(1024)}), Os::Windows);
        rejected("user.message", json!({}), Os::Linux);
        rejected("user.message", json!({"message": "  "}), Os::Linux);
        rejected("user.message", json!({"message": "x".repeat(1025)}), Os::Linux);
        rejected("user.message", json!({"message": "x", "title": "t".repeat(65)}), Os::Linux);
        rejected("user.message", json!({"message": "a\0b"}), Os::Linux);
    }

    #[test]
    fn wol_and_pause() {
        assert_eq!(
            ok("wol.send", json!({"macs": ["aa:bb:cc:dd:ee:ff", "00-11-22-33-44-55"]}), Os::Linux),
            Action::Wol {
                macs: vec![[0xaa, 0xbb, 0xcc, 0xdd, 0xee, 0xff], [0, 0x11, 0x22, 0x33, 0x44, 0x55]],
                broadcast: Ipv4Addr::BROADCAST,
                port: 9
            }
        );
        ok("wol.send", json!({"macs": ["aa:bb:cc:dd:ee:ff"], "broadcast": "192.168.0.255", "port": 7}), Os::Windows);
        rejected("wol.send", json!({"macs": []}), Os::Linux);
        rejected("wol.send", json!({"macs": ["aa:bb:cc:dd:ee"]}), Os::Linux);
        rejected("wol.send", json!({"macs": ["zz:bb:cc:dd:ee:ff"]}), Os::Linux);
        rejected("wol.send", json!({"macs": ["aa:bb:cc:dd:ee:ff"], "broadcast": "host; id"}), Os::Linux);
        rejected("wol.send", json!({"macs": ["aa:bb:cc:dd:ee:ff"], "port": 0}), Os::Linux);
        rejected("wol.send", json!({"macs": vec!["aa:bb:cc:dd:ee:ff"; 33]}), Os::Linux);
        assert_eq!(ok("agent.pause", json!({"paused": true}), Os::Linux), Action::Pause { paused: true });
        rejected("agent.pause", json!({}), Os::Linux);
        rejected("agent.pause", json!({"paused": 1}), Os::Linux);
    }

    #[test]
    fn logs() {
        assert_eq!(
            ok("logs.query", json!({"source": "system"}), Os::Windows),
            Action::LogsQuery { source: LogSource::System, level: None, since_minutes: 60, limit: 100, unit: None }
        );
        ok("logs.query", json!({"source": "journal", "level": "error", "since_minutes": 1440, "limit": 500, "unit": "sshd.service"}), Os::Linux);
        ok("logs.query", json!({"source": "unified", "unit": "com.apple.xpc"}), Os::Macos);
        rejected("logs.query", json!({"source": "journal"}), Os::Windows);
        rejected("logs.query", json!({"source": "security"}), Os::Linux);
        rejected("logs.query", json!({"source": "system", "unit": "x"}), Os::Windows);
        rejected("logs.query", json!({"source": "system", "since_minutes": 0}), Os::Linux);
        rejected("logs.query", json!({"source": "system", "limit": 501}), Os::Linux);
        rejected("logs.query", json!({"source": "system", "level": "debug"}), Os::Linux);
        rejected("logs.query", json!({}), Os::Linux);
        for u in INJECTIONS {
            rejected("logs.query", json!({"source": "journal", "unit": u}), Os::Linux);
        }
        rejected("logs.query", json!({"source": "unified", "unit": "a\" OR 1"}), Os::Macos);
    }

    #[test]
    fn processes_and_services() {
        ok("proc.kill", json!({"pid": 1234, "name": "notepad.exe"}), Os::Windows);
        rejected("proc.kill", json!({"pid": 0, "name": "x"}), Os::Linux);
        rejected("proc.kill", json!({"pid": 12}), Os::Linux);
        rejected("proc.kill", json!({"pid": "12", "name": "x"}), Os::Linux);
        assert_eq!(
            ok("svc.control", json!({"name": "Spooler", "op": "restart"}), Os::Windows),
            Action::SvcControl { name: "Spooler".into(), op: SvcOp::Restart }
        );
        ok("svc.control", json!({"name": "getty@tty1.service", "op": "stop"}), Os::Linux);
        rejected("svc.control", json!({"name": "x", "op": "disable"}), Os::Linux);
        rejected("svc.control", json!({"name": "x".repeat(129), "op": "stop"}), Os::Linux);
        for n in INJECTIONS {
            rejected("svc.control", json!({"name": n, "op": "stop"}), Os::Linux);
        }
        rejected("svc.control", json!({"name": "a'b", "op": "stop"}), Os::Windows);
        rejected("svc.control", json!({"name": "a b", "op": "stop"}), Os::Windows);
    }

    fn script(interp: &str, body: &[u8]) -> Value {
        json!({"interpreter": interp, "content_b64": STANDARD.encode(body),
            "sha256": hex::encode(crate::actions::sha256(body)), "timeout": 60})
    }

    #[test]
    fn scripts() {
        match ok("script.run", script("bash", b"echo hi"), Os::Linux) {
            Action::ScriptRun { interpreter, content, timeout, run_as_user } => {
                assert_eq!((interpreter, content.as_slice(), timeout, run_as_user), (Interpreter::Bash, &b"echo hi"[..], 60, false));
            }
            other => panic!("{other:?}"),
        }
        ok("script.run", script("powershell", b"Get-Date"), Os::Windows);
        ok("script.run", script("zsh", b"date"), Os::Macos);
        rejected("script.run", script("powershell", b"x"), Os::Linux);
        rejected("script.run", script("bash", b"x"), Os::Windows);
        rejected("script.run", script("python", b"x"), Os::Linux);
        let mut s = script("sh", b"echo hi");
        s["sha256"] = json!(hex::encode(crate::actions::sha256(b"echo HI")));
        rejected("script.run", s, Os::Linux);
        let mut s = script("sh", b"echo hi");
        s["timeout"] = json!(3601);
        rejected("script.run", s, Os::Linux);
        let mut s = script("sh", b"echo hi");
        s["run_as"] = json!("root");
        rejected("script.run", s, Os::Linux);
        let mut s = script("sh", b"echo hi");
        s["run_as"] = json!("user");
        assert!(matches!(ok("script.run", s, Os::Linux), Action::ScriptRun { run_as_user: true, .. }));
        rejected("script.run", script("sh", b""), Os::Linux);
    }

    fn dl(extra: Value) -> Value {
        let mut v = json!({"url_path": "/api/mgmt/download/01JF8000000000000000000000",
            "sha256": "ab".repeat(32), "size": 1024});
        for (k, val) in extra.as_object().unwrap() {
            v[k] = val.clone();
        }
        v
    }

    #[test]
    fn files() {
        ok("file.push", dl(json!({"dest_path": "C:\\Users\\Public\\x.txt"})), Os::Windows);
        ok("file.push", dl(json!({"dest_path": "/opt/gia/x.conf"})), Os::Linux);
        for p in ["relative/x", "/etc/../shadow", "/tmp/./x", "/tmp/", "\\\\server\\share\\x", "C:x", "/a\0b"] {
            rejected("file.push", dl(json!({ "dest_path": p })), Os::Linux);
            rejected("file.push", dl(json!({ "dest_path": p })), Os::Windows);
        }
        rejected("file.push", dl(json!({"dest_path": "C:\\a\\..\\b"})), Os::Windows);
        rejected("file.push", dl(json!({"dest_path": "C:\\a\\b:stream"})), Os::Windows);
        for u in ["/api/mgmt/download/", "https://evil/x", "/api/mgmt/download/../../x", "/api/other/x", "/api/mgmt/download/a?b"] {
            let mut v = dl(json!({"dest_path": "/tmp/x"}));
            v["url_path"] = json!(u);
            rejected("file.push", v, Os::Linux);
        }
        let mut v = dl(json!({"dest_path": "/tmp/x"}));
        v["sha256"] = json!("abc");
        rejected("file.push", v, Os::Linux);
        assert_eq!(
            ok("file.pull", json!({"path": "/var/log/syslog"}), Os::Linux),
            Action::FilePull { path: "/var/log/syslog".into(), max_bytes: MAX_PULL }
        );
        rejected("file.pull", json!({"path": "/var/log/syslog", "max_bytes": MAX_PULL + 1}), Os::Linux);
    }

    #[test]
    fn installs() {
        ok("software.install", dl(json!({"package_id": 7, "kind": "msi", "filename": "App 1.2.msi", "args": "ALLUSERS=1 INSTALLDIR=\"C:\\Program Files\\App\""})), Os::Windows);
        ok("software.install", dl(json!({"package_id": "7", "kind": "exe", "filename": "setup.exe", "args": "/S"})), Os::Windows);
        ok("software.install", dl(json!({"package_id": 7, "kind": "pkg", "filename": "App.pkg"})), Os::Macos);
        ok("software.install", dl(json!({"package_id": 7, "kind": "dmg", "filename": "App.dmg"})), Os::Macos);
        ok("software.install", dl(json!({"package_id": 7, "kind": "deb", "filename": "app_1.0_amd64.deb"})), Os::Linux);
        ok("software.install", dl(json!({"package_id": 7, "kind": "rpm", "filename": "app-1.0.x86_64.rpm"})), Os::Linux);
        rejected("software.install", dl(json!({"package_id": 7, "kind": "msi", "filename": "App.msi"})), Os::Linux);
        rejected("software.install", dl(json!({"package_id": 7, "kind": "msi", "filename": "App.exe"})), Os::Windows);
        rejected("software.install", dl(json!({"package_id": 7, "kind": "msi", "filename": "..\\App.msi"})), Os::Windows);
        rejected("software.install", dl(json!({"package_id": 7, "kind": "msi", "filename": "-x.msi"})), Os::Windows);
        for a in ["/S & calc", "/S | x", "/S > c:\\x", "%PATH%", "/S\n/x", "\"unbalanced", "$(id)", "`id`", "a;b"] {
            rejected("software.install", dl(json!({"package_id": 7, "kind": "exe", "filename": "s.exe", "args": a})), Os::Windows);
        }
    }

    #[test]
    fn uninstall_recipes() {
        assert_eq!(
            ok("software.uninstall", json!({"kind": "msi", "product_code": "{12345678-1234-1234-1234-123456789ABC}"}), Os::Windows),
            Action::SoftwareUninstall(Uninstall::MsiProduct("{12345678-1234-1234-1234-123456789ABC}".into()))
        );
        assert_eq!(
            ok("software.uninstall", json!({"kind": "exe", "uninstall_cmd": "\"C:\\Program Files\\App\\unins000.exe\" /SILENT"}), Os::Windows),
            Action::SoftwareUninstall(Uninstall::ExeCommand { program: "C:\\Program Files\\App\\unins000.exe".into(), args: "/SILENT".into() })
        );
        ok("software.uninstall", json!({"kind": "exe", "uninstall_cmd": "C:\\App\\uninst.exe /S"}), Os::Windows);
        ok("software.uninstall", json!({"kind": "pkg", "pkg_id": "com.example.app", "app_path": "/Applications/Example.app"}), Os::Macos);
        ok("software.uninstall", json!({"kind": "dmg", "app_path": "/Applications/Example App.app"}), Os::Macos);
        ok("software.uninstall", json!({"kind": "deb", "pkg_id": "libfoo2"}), Os::Linux);
        rejected("software.uninstall", json!({"kind": "msi", "product_code": "{bad}"}), Os::Windows);
        rejected("software.uninstall", json!({"kind": "exe", "uninstall_cmd": "cmd.exe /c del C:\\"}), Os::Windows);
        rejected("software.uninstall", json!({"kind": "exe", "uninstall_cmd": "\"C:\\a\\u.exe\" /S & calc"}), Os::Windows);
        rejected("software.uninstall", json!({"kind": "dmg", "app_path": "/Applications/../System.app"}), Os::Macos);
        rejected("software.uninstall", json!({"kind": "dmg", "app_path": "/System/Applications/Safari.app"}), Os::Macos);
        rejected("software.uninstall", json!({"kind": "dmg", "app_path": "/Applications/x/../y.app"}), Os::Macos);
        rejected("software.uninstall", json!({"kind": "deb", "pkg_id": "-oAPT::x"}), Os::Linux);
        rejected("software.uninstall", json!({"kind": "msi", "product_code": "{12345678-1234-1234-1234-123456789ABC}", "pkg_id": "x"}), Os::Windows);
    }

    #[test]
    fn package_managers() {
        assert_eq!(
            ok("pkgmgr.install", json!({"manager": "winget", "id": "Mozilla.Firefox"}), Os::Windows),
            Action::PkgMgr { install: true, manager: Manager::Winget, id: "Mozilla.Firefox".into() }
        );
        ok("pkgmgr.uninstall", json!({"manager": "brew", "id": "homebrew/cask/firefox"}), Os::Macos);
        ok("pkgmgr.install", json!({"manager": "apt", "id": "libstdc++6"}), Os::Linux);
        rejected("pkgmgr.install", json!({"manager": "apt", "id": "x"}), Os::Windows);
        rejected("pkgmgr.install", json!({"manager": "npm", "id": "x"}), Os::Linux);
        for i in INJECTIONS {
            rejected("pkgmgr.install", json!({"manager": "apt", "id": i}), Os::Linux);
        }
        rejected("pkgmgr.install", json!({"manager": "apt", "id": "x".repeat(129)}), Os::Linux);
    }

    #[test]
    fn split_args_quotes() {
        assert_eq!(split_args("/S  /D=\"C:\\a b\" 'x y'").unwrap(), vec!["/S", "/D=C:\\a b", "x y"]);
        assert_eq!(split_args("").unwrap(), Vec::<String>::new());
        assert_eq!(split_args("\"\"").unwrap(), vec![""]);
        assert!(split_args("\"a").is_err());
    }
}
