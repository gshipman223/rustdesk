//! Fixed argv templates per OS. Pure functions of validated params, so every OS's commands
//! are unit tested on every host. Nothing here runs anything.

use crate::{
    exec::Cmd,
    params::{Interpreter, LogLevel, LogSource, Manager, PkgKind, SvcOp, Uninstall},
    Os,
};

pub fn win_dir() -> String {
    std::env::var("SystemRoot")
        .ok()
        .filter(|s| s.len() >= 3 && !s.contains(['"', '\n']))
        .unwrap_or_else(|| "C:\\Windows".to_owned())
}

pub fn win_sys32(exe: &str) -> String {
    format!("{}\\System32\\{exe}", win_dir())
}

pub fn powershell(script: &str) -> Cmd {
    Cmd::new(win_sys32("WindowsPowerShell\\v1.0\\powershell.exe")).args([
        "-NoProfile",
        "-NonInteractive",
        "-ExecutionPolicy",
        "Bypass",
        "-Command",
        &format!("$ErrorActionPreference='Stop';[Console]::OutputEncoding=[Text.Encoding]::UTF8;{script}"),
    ])
}

pub const SHUTDOWN_UNIX: &str = "/sbin/shutdown";
pub const LOGINCTL: &str = "/usr/bin/loginctl";
pub const SYSTEMCTL: &str = "/usr/bin/systemctl";
pub const LAUNCHCTL: &str = "/bin/launchctl";

/// power.restart / power.shutdown. Unix `shutdown` counts in minutes, so a delay is rounded
/// up to whole minutes there; Windows takes seconds.
pub fn power(os: Os, shutdown: bool, delay: u32, message: Option<&str>, force: bool) -> Cmd {
    match os {
        Os::Windows => {
            let mut c = Cmd::new(win_sys32("shutdown.exe"))
                .arg(if shutdown { "/s" } else { "/r" })
                .arg("/t")
                .arg(delay.to_string());
            if force {
                c = c.arg("/f");
            }
            if let Some(m) = message.filter(|m| !m.is_empty()) {
                c = c.arg("/c").arg(m);
            }
            c.arg("/d").arg("p:4:1")
        }
        Os::Linux | Os::Macos => {
            let when = if delay == 0 {
                "now".to_owned()
            } else {
                format!("+{}", delay.div_ceil(60))
            };
            let mut c = Cmd::new(SHUTDOWN_UNIX)
                .arg(if shutdown { "-h" } else { "-r" })
                .arg(when);
            if let Some(m) = message.filter(|m| !m.is_empty()) {
                c = c.arg(m);
            }
            c
        }
    }
}

/// Windows locks through the LockWorkStation API instead (see actions).
pub fn lock(os: Os) -> Option<Cmd> {
    match os {
        Os::Windows => None,
        Os::Linux => Some(Cmd::new(LOGINCTL).arg("lock-sessions")),
        Os::Macos => Some(Cmd::new("/usr/bin/pmset").arg("displaysleepnow")),
    }
}

pub fn logoff_windows(session_id: u32) -> Cmd {
    Cmd::new(win_sys32("logoff.exe")).arg(session_id.to_string())
}

pub fn logoff_linux(user: &str) -> Cmd {
    Cmd::new(LOGINCTL).arg("terminate-user").arg(user)
}

pub fn logoff_macos(uid: u32) -> Cmd {
    Cmd::new(LAUNCHCTL).arg("bootout").arg(format!("user/{uid}"))
}

/// Who is logged in: `quser` on Windows, `who` elsewhere.
pub fn users(os: Os) -> Cmd {
    match os {
        Os::Windows => Cmd::new(win_sys32("quser.exe")),
        _ => Cmd::new("/usr/bin/who"),
    }
}

pub fn macos_console_user() -> Cmd {
    Cmd::new("/usr/bin/stat").args(["-f", "%u %Su", "/dev/console"])
}

/// A message the logged-in user sees. `as_uid` runs the macOS dialog in that user's GUI
/// session when the agent is root. Text is always a separate argv element (or stdin).
pub fn message(os: Os, title: &str, message: &str, as_uid: Option<u32>) -> Cmd {
    match os {
        Os::Windows => {
            let text = if title.is_empty() {
                message.to_owned()
            } else {
                format!("{title}: {message}")
            };
            Cmd::new(win_sys32("msg.exe")).args(["*", "/TIME:600", &text])
        }
        Os::Macos => {
            let osa = [
                "/usr/bin/osascript",
                "-e",
                "on run argv",
                "-e",
                "display dialog (item 1 of argv) with title (item 2 of argv) buttons {\"OK\"} default button 1 giving up after 600",
                "-e",
                "end run",
                message,
                title,
            ];
            // From the root daemon: into the user's GUI bootstrap, and as that user.
            match as_uid {
                Some(uid) => Cmd::new(LAUNCHCTL)
                    .args(["asuser".to_owned(), uid.to_string(), "/usr/bin/sudo".to_owned(), "-n".to_owned()])
                    .args(["-u".to_owned(), format!("#{uid}"), "--".to_owned()])
                    .args(osa),
                None => Cmd::new(osa[0]).args(osa[1..].iter().copied()),
            }
        }
        // `wall` reads a file named on its command line, so the text goes through stdin.
        Os::Linux => {
            let text = if title.is_empty() {
                message.to_owned()
            } else {
                format!("{title}\n{message}")
            };
            Cmd::new("/usr/bin/wall").stdin(format!("{text}\n").into_bytes())
        }
    }
}

fn win_levels(level: Option<LogLevel>) -> Option<&'static str> {
    level.map(|l| match l {
        LogLevel::Critical => "1",
        LogLevel::Error => "1,2",
        LogLevel::Warning => "1,2,3",
        LogLevel::Info => "0,1,2,3,4",
    })
}

pub fn logs(
    os: Os,
    source: LogSource,
    level: Option<LogLevel>,
    since_minutes: u32,
    limit: u32,
    unit: Option<&str>,
) -> Cmd {
    match os {
        Os::Windows => {
            let log = match source {
                LogSource::Application => "Application",
                LogSource::Security => "Security",
                _ => "System",
            };
            let level = win_levels(level)
                .map(|l| format!("$f.Level=@({l});"))
                .unwrap_or_default();
            powershell(&format!(
                "$f=@{{LogName='{log}';StartTime=(Get-Date).AddMinutes(-{since_minutes})}};{level}\
                 try{{@(Get-WinEvent -FilterHashtable $f -MaxEvents {limit} | Select-Object \
                 @{{n='time';e={{$_.TimeCreated.ToUniversalTime().ToString('o')}}}},\
                 @{{n='level';e={{$_.LevelDisplayName}}}},@{{n='source';e={{$_.ProviderName}}}},\
                 @{{n='id';e={{$_.Id}}}},@{{n='message';e={{$_.Message}}}}) | ConvertTo-Json -Compress -Depth 2}}\
                 catch{{if($_.FullyQualifiedErrorId -match 'NoMatchingEventsFound'){{'[]'}}else{{throw}}}}"
            ))
        }
        Os::Linux => {
            let mut c = Cmd::new("/usr/bin/journalctl").args([
                "--no-pager".to_owned(),
                "--output=json".to_owned(),
                "--reverse".to_owned(),
                format!("--since=-{since_minutes}min"),
                format!("--lines={limit}"),
            ]);
            if let Some(l) = level {
                c = c.arg(format!(
                    "--priority={}",
                    match l {
                        LogLevel::Critical => "crit",
                        LogLevel::Error => "err",
                        LogLevel::Warning => "warning",
                        LogLevel::Info => "info",
                    }
                ));
            }
            if let Some(u) = unit {
                c = c.arg(format!("--unit={u}"));
            }
            c
        }
        Os::Macos => {
            let mut preds = Vec::new();
            match level {
                Some(LogLevel::Critical) => preds.push("messageType == fault".to_owned()),
                Some(LogLevel::Error | LogLevel::Warning) => {
                    preds.push("(messageType == error OR messageType == fault)".to_owned())
                }
                _ => {}
            }
            if let Some(u) = unit {
                preds.push(format!("subsystem == \"{u}\""));
            }
            let mut c = Cmd::new("/usr/bin/log").args([
                "show".to_owned(),
                "--style".to_owned(),
                "ndjson".to_owned(),
                "--last".to_owned(),
                format!("{since_minutes}m"),
            ]);
            if level == Some(LogLevel::Info) {
                c = c.arg("--info");
            }
            if !preds.is_empty() {
                c = c.arg("--predicate").arg(preds.join(" AND "));
            }
            c.tail_stdout()
        }
    }
}

pub fn svc_list(os: Os) -> Vec<Cmd> {
    match os {
        Os::Windows => vec![powershell(
            "@(Get-CimInstance Win32_Service | Select-Object @{n='name';e={$_.Name}},\
             @{n='display';e={$_.DisplayName}},@{n='state';e={$_.State}},@{n='start';e={$_.StartMode}}) \
             | ConvertTo-Json -Compress",
        )],
        Os::Linux => vec![
            Cmd::new(SYSTEMCTL).args(["list-units", "--type=service", "--all", "--no-pager", "--no-legend", "--plain"]),
            Cmd::new(SYSTEMCTL).args(["list-unit-files", "--type=service", "--no-pager", "--no-legend", "--plain"]),
        ],
        Os::Macos => vec![Cmd::new(LAUNCHCTL).arg("list")],
    }
}

pub fn svc_control(os: Os, name: &str, op: SvcOp) -> Cmd {
    match os {
        // `name` matches ^[A-Za-z0-9_.@-]+$, so it cannot leave the single quotes.
        Os::Windows => powershell(&match op {
            SvcOp::Start => format!("Start-Service -Name '{name}'"),
            SvcOp::Stop => format!("Stop-Service -Name '{name}' -Force"),
            SvcOp::Restart => format!("Restart-Service -Name '{name}' -Force"),
        }),
        Os::Linux => Cmd::new(SYSTEMCTL)
            .arg(match op {
                SvcOp::Start => "start",
                SvcOp::Stop => "stop",
                SvcOp::Restart => "restart",
            })
            .arg("--")
            .arg(name),
        Os::Macos => {
            let target = format!("system/{name}");
            match op {
                SvcOp::Start => Cmd::new(LAUNCHCTL).args(["kickstart", &target]),
                SvcOp::Restart => Cmd::new(LAUNCHCTL).args(["kickstart", "-k", &target]),
                SvcOp::Stop => Cmd::new(LAUNCHCTL).args(["kill", "SIGTERM", &target]),
            }
        }
    }
}

pub const DPKG_QUERY: &str = "/usr/bin/dpkg-query";
pub const RPM: &str = "/usr/bin/rpm";
pub const APT_GET: &str = "/usr/bin/apt-get";
pub const DPKG: &str = "/usr/bin/dpkg";
pub const DNF: &str = "/usr/bin/dnf";

/// `has` tells which Linux tools exist (dpkg-query / rpm).
pub fn software_list(os: Os, has: &dyn Fn(&str) -> bool) -> Vec<Cmd> {
    match os {
        Os::Windows => vec![powershell(
            "$p='HKLM:\\Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\*',\
             'HKLM:\\Software\\WOW6432Node\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\*';\
             @(Get-ItemProperty $p -ErrorAction SilentlyContinue | Where-Object {$_.DisplayName -and -not $_.SystemComponent} \
             | Select-Object @{n='name';e={$_.DisplayName}},@{n='version';e={$_.DisplayVersion}},\
             @{n='publisher';e={$_.Publisher}},@{n='uninstall';e={$_.UninstallString}},\
             @{n='product_code';e={if($_.PSChildName -match '^\\{[0-9A-Fa-f-]{36}\\}$'){$_.PSChildName}}},\
             @{n='source';e={'registry'}}) | ConvertTo-Json -Compress",
        )],
        Os::Linux => {
            let mut v = Vec::new();
            if has(DPKG_QUERY) {
                v.push(Cmd::new(DPKG_QUERY).args(["-W", "-f", "${Package}\t${Version}\t${Maintainer}\n"]));
            }
            if has(RPM) {
                v.push(Cmd::new(RPM).args(["-qa", "--qf", "%{NAME}\t%{VERSION}-%{RELEASE}\t%{VENDOR}\n"]));
            }
            v
        }
        // Apps are found by scanning /Applications (see `plist_json`); this lists receipts.
        Os::Macos => vec![Cmd::new("/usr/sbin/pkgutil").arg("--pkgs")],
    }
}

/// An app bundle's Info.plist (often binary) as JSON on stdout.
pub fn plist_json(info_plist: &str) -> Cmd {
    Cmd::new("/usr/bin/plutil").args(["-convert", "json", "-o", "-", info_plist])
}

pub fn routes(os: Os) -> Cmd {
    match os {
        Os::Windows => Cmd::new(win_sys32("route.exe")).arg("print"),
        Os::Linux => Cmd::new("/sbin/ip").args(["route", "show"]),
        Os::Macos => Cmd::new("/usr/sbin/netstat").arg("-rn"),
    }
}

pub fn dns_windows() -> Cmd {
    powershell(
        "Get-DnsClientServerAddress -AddressFamily IPv4 | Select-Object -ExpandProperty ServerAddresses | Sort-Object -Unique",
    )
}

pub fn pending_reboot_windows() -> Vec<Cmd> {
    let reg = win_sys32("reg.exe");
    vec![
        Cmd::new(&reg).args(["query", "HKLM\\SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\Component Based Servicing\\RebootPending"]),
        Cmd::new(&reg).args(["query", "HKLM\\SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\WindowsUpdate\\Auto Update\\RebootRequired"]),
        Cmd::new(&reg).args(["query", "HKLM\\SYSTEM\\CurrentControlSet\\Control\\Session Manager", "/v", "PendingFileRenameOperations"]),
    ]
}

/// `run_as` is the login name a Unix script runs as (via sudo); Windows scripts run as the
/// agent's own account.
pub fn script(interp: Interpreter, path: &str, run_as: Option<&str>) -> Cmd {
    let base = match interp {
        Interpreter::Powershell => Cmd::new(win_sys32("WindowsPowerShell\\v1.0\\powershell.exe"))
            .args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-File", path]),
        Interpreter::Cmd => Cmd::new(win_sys32("cmd.exe")).args(["/d", "/c", path]),
        Interpreter::Bash => Cmd::new("/bin/bash").arg(path),
        Interpreter::Zsh => Cmd::new("/bin/zsh").arg(path),
        Interpreter::Sh => Cmd::new("/bin/sh").arg(path),
    };
    match run_as {
        Some(user) => Cmd::new("/usr/bin/sudo")
            .args(["-n", "-H", "-u", user, "--"])
            .args(base.argv()),
        None => base,
    }
}

pub fn script_ext(interp: Interpreter) -> &'static str {
    match interp {
        Interpreter::Powershell => "ps1",
        Interpreter::Cmd => "cmd",
        _ => "sh",
    }
}

/// Install a verified package file. `has` tells which Linux front ends exist.
pub fn install(
    kind: PkgKind,
    file: &str,
    args: Option<&str>,
    log_path: &str,
    has: &dyn Fn(&str) -> bool,
) -> Cmd {
    let split = || {
        args.map(|a| crate::params::split_args(a).unwrap_or_default())
            .unwrap_or_default()
    };
    match kind {
        PkgKind::Msi => Cmd::new(win_sys32("msiexec.exe"))
            .args(["/i", file, "/qn", "/norestart", "/l*v", log_path])
            .raw_tail(args.map(str::to_owned)),
        PkgKind::Exe => Cmd::new(file).raw_tail(args.map(str::to_owned)),
        PkgKind::Pkg => Cmd::new("/usr/sbin/installer")
            .args(split())
            .args(["-pkg", file, "-target", "/"]),
        PkgKind::Dmg => Cmd::new("/usr/bin/hdiutil").args(["attach", "-nobrowse", "-readonly", "-noautoopen", file]),
        PkgKind::Deb if has(APT_GET) => Cmd::new(APT_GET)
            .env("DEBIAN_FRONTEND", "noninteractive")
            .args(["install", "-y"])
            .args(split())
            .arg(file),
        PkgKind::Deb => Cmd::new(DPKG).args(split()).args(["-i", file]),
        PkgKind::Rpm if has(DNF) => Cmd::new(DNF).args(["install", "-y"]).args(split()).arg(file),
        PkgKind::Rpm => Cmd::new(RPM).args(["-U", "--replacepkgs"]).args(split()).arg(file),
    }
}

pub fn dmg_attach(file: &str, mountpoint: &str) -> Cmd {
    Cmd::new("/usr/bin/hdiutil").args(["attach", "-nobrowse", "-readonly", "-noautoopen", "-mountpoint", mountpoint, file])
}

pub fn dmg_detach(mountpoint: &str) -> Cmd {
    Cmd::new("/usr/bin/hdiutil").args(["detach", mountpoint, "-force"])
}

pub fn ditto(src: &str, dst: &str) -> Cmd {
    Cmd::new("/usr/bin/ditto").args([src, dst])
}

/// Commands for an uninstall recipe. App bundle removal is done in-process, not by `rm`.
pub fn uninstall(u: &Uninstall, has: &dyn Fn(&str) -> bool) -> Vec<Cmd> {
    match u {
        Uninstall::MsiProduct(code) => vec![Cmd::new(win_sys32("msiexec.exe")).args(["/x", code, "/qn", "/norestart"])],
        Uninstall::ExeCommand { program, args } => {
            vec![Cmd::new(program).raw_tail(Some(args.clone()))]
        }
        Uninstall::PkgReceipt { pkg_id, .. } => vec![Cmd::new("/usr/sbin/pkgutil").args(["--forget", pkg_id])],
        Uninstall::AppBundle(_) => vec![],
        Uninstall::LinuxPackage { kind: PkgKind::Deb, name } if has(APT_GET) => vec![Cmd::new(APT_GET)
            .env("DEBIAN_FRONTEND", "noninteractive")
            .args(["remove", "-y", name])],
        Uninstall::LinuxPackage { kind: PkgKind::Deb, name } => vec![Cmd::new(DPKG).args(["-r", name])],
        Uninstall::LinuxPackage { name, .. } if has(DNF) => vec![Cmd::new(DNF).args(["remove", "-y", name])],
        Uninstall::LinuxPackage { name, .. } => vec![Cmd::new(RPM).args(["-e", name])],
    }
}

/// Package-manager commands. `program` is the resolved manager binary; `run_as` is the
/// account Homebrew must run as (it refuses root).
pub fn pkgmgr(manager: Manager, install: bool, id: &str, program: &str, run_as: Option<&str>) -> Vec<Cmd> {
    let verb = if install { "install" } else { "uninstall" };
    match manager {
        Manager::Winget => {
            // The msstore source fails certificate pinning under SYSTEM (0x8A15005E), which
            // leaves winget with an ambiguous match; the community source is the catalogue.
            let mut c = Cmd::new(program).args([
                verb,
                "--id",
                id,
                "--exact",
                "--source",
                "winget",
                "--silent",
                "--accept-source-agreements",
                "--disable-interactivity",
            ]);
            if install {
                c = c.arg("--accept-package-agreements");
            }
            vec![c]
        }
        Manager::Choco => vec![Cmd::new(program).args([verb, id, "-y", "--no-progress"])],
        Manager::Brew => {
            let brew = [program, verb, id];
            let c = match run_as {
                Some(user) => Cmd::new("/usr/bin/sudo").args(["-n", "-H", "-u", user, "--"]).args(brew),
                None => Cmd::new(program).args(brew[1..].iter().copied()),
            };
            vec![c.env("HOMEBREW_NO_AUTO_UPDATE", "1").env("NONINTERACTIVE", "1")]
        }
        Manager::Apt => {
            let mut v = Vec::new();
            if install {
                v.push(Cmd::new(program).env("DEBIAN_FRONTEND", "noninteractive").args(["update", "-q"]));
            }
            v.push(
                Cmd::new(program)
                    .env("DEBIAN_FRONTEND", "noninteractive")
                    .args([if install { "install" } else { "remove" }, "-y", id]),
            );
            v
        }
        Manager::Dnf => vec![Cmd::new(program).args([if install { "install" } else { "remove" }, "-y", id])],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn argv(c: &Cmd) -> Vec<String> {
        c.argv()
    }

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn power_per_os() {
        let sd = win_sys32("shutdown.exe");
        assert_eq!(
            argv(&power(Os::Windows, false, 60, Some("Patch \"now\" & calc"), true)),
            s(&[&sd, "/r", "/t", "60", "/f", "/c", "Patch \"now\" & calc", "/d", "p:4:1"])
        );
        assert_eq!(argv(&power(Os::Windows, true, 0, None, false)), s(&[&sd, "/s", "/t", "0", "/d", "p:4:1"]));
        assert_eq!(argv(&power(Os::Linux, false, 0, None, false)), s(&["/sbin/shutdown", "-r", "now"]));
        assert_eq!(argv(&power(Os::Linux, true, 61, Some("bye; rm -rf /"), true)), s(&["/sbin/shutdown", "-h", "+2", "bye; rm -rf /"]));
        assert_eq!(argv(&power(Os::Macos, false, 60, Some(""), false)), s(&["/sbin/shutdown", "-r", "+1"]));
    }

    #[test]
    fn session_commands() {
        assert!(lock(Os::Windows).is_none());
        assert_eq!(argv(&lock(Os::Linux).unwrap()), s(&["/usr/bin/loginctl", "lock-sessions"]));
        assert_eq!(argv(&lock(Os::Macos).unwrap()), s(&["/usr/bin/pmset", "displaysleepnow"]));
        assert_eq!(argv(&logoff_windows(3)), s(&[&win_sys32("logoff.exe"), "3"]));
        assert_eq!(argv(&logoff_linux("gavin")), s(&["/usr/bin/loginctl", "terminate-user", "gavin"]));
        assert_eq!(argv(&logoff_macos(501)), s(&["/bin/launchctl", "bootout", "user/501"]));
    }

    #[test]
    fn messages_keep_text_out_of_code() {
        let evil = "\" & do shell script \"id";
        let mac = message(Os::Macos, "IT", evil, Some(501));
        assert_eq!(&mac.argv()[..9], &s(&["/bin/launchctl", "asuser", "501", "/usr/bin/sudo", "-n", "-u", "#501", "--", "/usr/bin/osascript"])[..]);
        assert_eq!(mac.argv()[mac.argv().len() - 2], evil);
        assert!(mac.argv().iter().filter(|a| a.contains("display dialog")).all(|a| !a.contains(evil)));
        let lin = message(Os::Linux, "", "/etc/shadow", None);
        assert_eq!(lin.argv(), s(&["/usr/bin/wall"]));
        assert_eq!(lin.stdin.as_deref(), Some(&b"/etc/shadow\n"[..]));
        assert_eq!(argv(&message(Os::Windows, "IT", "hi", None)), s(&[&win_sys32("msg.exe"), "*", "/TIME:600", "IT: hi"]));
    }

    #[test]
    fn logs_per_os() {
        let l = logs(Os::Linux, LogSource::Journal, Some(LogLevel::Error), 30, 50, Some("sshd.service"));
        assert_eq!(
            l.argv(),
            s(&["/usr/bin/journalctl", "--no-pager", "--output=json", "--reverse", "--since=-30min", "--lines=50", "--priority=err", "--unit=sshd.service"])
        );
        let m = logs(Os::Macos, LogSource::Unified, Some(LogLevel::Critical), 5, 10, Some("com.apple.xpc"));
        assert_eq!(
            m.argv(),
            s(&["/usr/bin/log", "show", "--style", "ndjson", "--last", "5m", "--predicate", "messageType == fault AND subsystem == \"com.apple.xpc\""])
        );
        assert!(m.tail_stdout);
        let w = logs(Os::Windows, LogSource::Security, Some(LogLevel::Warning), 60, 100, None);
        let script = w.argv().last().unwrap().clone();
        assert!(script.contains("LogName='Security'") && script.contains("$f.Level=@(1,2,3)") && script.contains("-MaxEvents 100"));
        assert!(script.contains("AddMinutes(-60)"));
    }

    #[test]
    fn services_per_os() {
        let w = svc_control(Os::Windows, "Spooler", SvcOp::Restart);
        assert!(w.argv().last().unwrap().ends_with("Restart-Service -Name 'Spooler' -Force"));
        assert_eq!(argv(&svc_control(Os::Linux, "sshd", SvcOp::Stop)), s(&["/usr/bin/systemctl", "stop", "--", "sshd"]));
        assert_eq!(argv(&svc_control(Os::Macos, "com.x.y", SvcOp::Restart)), s(&["/bin/launchctl", "kickstart", "-k", "system/com.x.y"]));
        assert_eq!(argv(&svc_control(Os::Macos, "com.x.y", SvcOp::Stop)), s(&["/bin/launchctl", "kill", "SIGTERM", "system/com.x.y"]));
        assert_eq!(svc_list(Os::Linux).len(), 2);
    }

    #[test]
    fn scripts_per_os() {
        assert_eq!(argv(&script(Interpreter::Bash, "/var/lib/x/run/a.sh", None)), s(&["/bin/bash", "/var/lib/x/run/a.sh"]));
        assert_eq!(
            argv(&script(Interpreter::Zsh, "/tmp/a.sh", Some("gavin"))),
            s(&["/usr/bin/sudo", "-n", "-H", "-u", "gavin", "--", "/bin/zsh", "/tmp/a.sh"])
        );
        let ps = script(Interpreter::Powershell, "C:\\x\\a.ps1", None);
        assert_eq!(&ps.argv()[1..], &s(&["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-File", "C:\\x\\a.ps1"])[..]);
        assert_eq!(argv(&script(Interpreter::Cmd, "C:\\x\\a.cmd", None)), s(&[&win_sys32("cmd.exe"), "/d", "/c", "C:\\x\\a.cmd"]));
    }

    #[test]
    fn installs_per_kind() {
        let all = |_: &str| true;
        let none = |_: &str| false;
        let msi = install(PkgKind::Msi, "C:\\t\\a.msi", Some("ALLUSERS=1 DIR=\"C:\\P F\""), "C:\\t\\a.log", &all);
        assert_eq!(
            msi.argv(),
            s(&[&win_sys32("msiexec.exe"), "/i", "C:\\t\\a.msi", "/qn", "/norestart", "/l*v", "C:\\t\\a.log", "ALLUSERS=1 DIR=\"C:\\P F\""])
        );
        assert_eq!(install(PkgKind::Exe, "C:\\t\\s.exe", Some("/S"), "", &all).argv(), s(&["C:\\t\\s.exe", "/S"]));
        assert_eq!(install(PkgKind::Exe, "C:\\t\\s.exe", None, "", &all).raw_tail, None);
        assert_eq!(install(PkgKind::Pkg, "/x/a.pkg", None, "", &all).argv(), s(&["/usr/sbin/installer", "-pkg", "/x/a.pkg", "-target", "/"]));
        let deb = install(PkgKind::Deb, "/x/a.deb", None, "", &all);
        assert_eq!(deb.argv(), s(&["/usr/bin/apt-get", "install", "-y", "/x/a.deb"]));
        assert_eq!(deb.env, vec![("DEBIAN_FRONTEND".to_owned(), "noninteractive".to_owned())]);
        assert_eq!(install(PkgKind::Deb, "/x/a.deb", None, "", &none).argv(), s(&["/usr/bin/dpkg", "-i", "/x/a.deb"]));
        assert_eq!(install(PkgKind::Rpm, "/x/a.rpm", None, "", &all).argv(), s(&["/usr/bin/dnf", "install", "-y", "/x/a.rpm"]));
        assert_eq!(install(PkgKind::Rpm, "/x/a.rpm", None, "", &none).argv(), s(&["/usr/bin/rpm", "-U", "--replacepkgs", "/x/a.rpm"]));
    }

    #[test]
    fn uninstalls_and_package_managers() {
        let all = |_: &str| true;
        let code = "{12345678-1234-1234-1234-123456789ABC}".to_owned();
        assert_eq!(uninstall(&Uninstall::MsiProduct(code.clone()), &all)[0].argv(), s(&[&win_sys32("msiexec.exe"), "/x", &code, "/qn", "/norestart"]));
        assert_eq!(
            uninstall(&Uninstall::ExeCommand { program: "C:\\A\\u.exe".into(), args: "/S".into() }, &all)[0].argv(),
            s(&["C:\\A\\u.exe", "/S"])
        );
        assert_eq!(
            uninstall(&Uninstall::LinuxPackage { kind: PkgKind::Rpm, name: "foo".into() }, &|_| false)[0].argv(),
            s(&["/usr/bin/rpm", "-e", "foo"])
        );
        assert!(uninstall(&Uninstall::AppBundle("/Applications/X.app".into()), &all).is_empty());
        let w = pkgmgr(Manager::Winget, true, "Mozilla.Firefox", "C:\\w\\winget.exe", None);
        assert_eq!(
            w[0].argv(),
            s(&["C:\\w\\winget.exe", "install", "--id", "Mozilla.Firefox", "--exact", "--source", "winget", "--silent", "--accept-source-agreements", "--disable-interactivity", "--accept-package-agreements"])
        );
        let b = pkgmgr(Manager::Brew, false, "wget", "/opt/homebrew/bin/brew", Some("gavin"));
        assert_eq!(b[0].argv(), s(&["/usr/bin/sudo", "-n", "-H", "-u", "gavin", "--", "/opt/homebrew/bin/brew", "uninstall", "wget"]));
        let a = pkgmgr(Manager::Apt, true, "curl", "/usr/bin/apt-get", None);
        assert_eq!(a.len(), 2);
        assert_eq!(a[1].argv(), s(&["/usr/bin/apt-get", "install", "-y", "curl"]));
        assert_eq!(pkgmgr(Manager::Choco, false, "git", "C:\\c\\choco.exe", None)[0].argv(), s(&["C:\\c\\choco.exe", "uninstall", "git", "-y", "--no-progress"]));
        assert_eq!(pkgmgr(Manager::Dnf, true, "git", "/usr/bin/dnf", None)[0].argv(), s(&["/usr/bin/dnf", "install", "-y", "git"]));
    }
}
