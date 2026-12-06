//! Telemetry snapshot (spec §5) and the privilege facts it reports.

use serde_json::{json, Value};
use std::{
    sync::Mutex,
    time::{Duration, Instant},
};
use sysinfo::{Disks, System, Users};

use crate::{
    argv,
    exec::{Cmd, Executor},
    Os,
};

#[derive(Debug, Clone, PartialEq)]
pub struct LoggedInUser {
    pub name: String,
    pub session: String,
    /// Windows session id from quser.
    pub id: Option<u32>,
    pub active: bool,
}

/// Parse `who` output: `gavin    console  Dec  6 10:00` / `bob pts/0 2026-12-06 10:00 (1.2.3.4)`.
pub fn parse_who(text: &str) -> Vec<LoggedInUser> {
    text.lines()
        .filter_map(|l| {
            let mut it = l.split_whitespace();
            let name = it.next()?.to_owned();
            let session = it.next().unwrap_or_default().to_owned();
            Some(LoggedInUser { name, session, id: None, active: true })
        })
        .collect()
}

/// Parse `quser` output. SESSIONNAME is blank for disconnected sessions, so the id is the
/// first all-digit token after the user name.
pub fn parse_quser(text: &str) -> Vec<LoggedInUser> {
    text.lines()
        .skip(1)
        .filter_map(|l| {
            let l = l.trim_start_matches(|c| c == ' ' || c == '>');
            let toks: Vec<&str> = l.split_whitespace().collect();
            let name = toks.first()?.to_string();
            let idx = toks.iter().skip(1).position(|t| t.chars().all(|c| c.is_ascii_digit()))? + 1;
            let session = if idx >= 2 { toks[1].to_owned() } else { String::new() };
            let state = toks.get(idx + 1).copied().unwrap_or_default();
            Some(LoggedInUser {
                name,
                session,
                id: toks[idx].parse().ok(),
                active: state.eq_ignore_ascii_case("active"),
            })
        })
        .collect()
}

pub fn parse_resolv_conf(text: &str) -> Vec<String> {
    text.lines()
        .filter_map(|l| {
            let mut it = l.split_whitespace();
            (it.next()? == "nameserver").then(|| it.next().map(str::to_owned))?
        })
        .collect()
}

#[cfg(unix)]
pub fn is_elevated() -> bool {
    unsafe { libc::geteuid() == 0 }
}

#[cfg(windows)]
pub fn is_elevated() -> bool {
    win::token_info().map(|t| t.0).unwrap_or(false)
}

/// "root" / "SYSTEM" / the login name the agent runs as.
pub fn agent_user() -> String {
    #[cfg(unix)]
    {
        let uid = unsafe { libc::geteuid() };
        if uid == 0 {
            return "root".into();
        }
        let users = Users::new_with_refreshed_list();
        users
            .list()
            .iter()
            .find(|u| u.id().to_string() == uid.to_string())
            .map(|u| u.name().to_owned())
            .or_else(|| std::env::var("USER").ok())
            .unwrap_or_else(|| uid.to_string())
    }
    #[cfg(windows)]
    {
        if win::token_info().map(|t| t.1).unwrap_or(false) {
            return "SYSTEM".into();
        }
        std::env::var("USERNAME").unwrap_or_default()
    }
}

#[cfg(windows)]
mod win {
    use windows_sys::Win32::{
        Foundation::{CloseHandle, HANDLE},
        Security::{
            GetTokenInformation, IsWellKnownSid, TokenElevation, TokenUser, WinLocalSystemSid,
            TOKEN_ELEVATION, TOKEN_QUERY, TOKEN_USER,
        },
        System::Threading::{GetCurrentProcess, OpenProcessToken},
    };

    /// (elevated, is LocalSystem)
    pub fn token_info() -> Option<(bool, bool)> {
        unsafe {
            let mut token: HANDLE = 0;
            if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
                return None;
            }
            let mut elev = TOKEN_ELEVATION { TokenIsElevated: 0 };
            let mut len = 0u32;
            let ok = GetTokenInformation(
                token,
                TokenElevation,
                &mut elev as *mut _ as *mut _,
                std::mem::size_of::<TOKEN_ELEVATION>() as u32,
                &mut len,
            );
            let mut buf = vec![0u8; 256];
            let ok2 = GetTokenInformation(token, TokenUser, buf.as_mut_ptr() as *mut _, buf.len() as u32, &mut len);
            let system = ok2 != 0 && {
                let tu = &*(buf.as_ptr() as *const TOKEN_USER);
                IsWellKnownSid(tu.User.Sid, WinLocalSystemSid) != 0
            };
            CloseHandle(token);
            (ok != 0).then_some((elev.TokenIsElevated != 0 || system, system))
        }
    }
}

pub fn logged_in_users(os: Os, exec: &dyn Executor) -> Vec<LoggedInUser> {
    let out = exec.run(&argv::users(os), Duration::from_secs(10), 256 * 1024);
    let text = out.stdout_text();
    let mut users = match os {
        Os::Windows => parse_quser(&text),
        _ => parse_who(&text),
    };
    if os == Os::Windows && users.is_empty() && out.spawn_error.is_some() {
        // Windows Home has no quser.exe: fall back to who owns explorer.exe.
        users = explorer_owners();
    }
    users
}

fn explorer_owners() -> Vec<LoggedInUser> {
    let mut sys = System::new();
    sys.refresh_processes();
    let all = Users::new_with_refreshed_list();
    let mut names: Vec<String> = sys
        .processes()
        .values()
        .filter(|p| p.name().eq_ignore_ascii_case("explorer.exe"))
        .filter_map(|p| p.user_id().and_then(|u| all.get_user_by_id(u)).map(|u| u.name().to_owned()))
        .collect();
    names.sort();
    names.dedup();
    names
        .into_iter()
        .map(|name| LoggedInUser { name, session: "console".into(), id: None, active: true })
        .collect()
}

pub fn nics() -> Vec<Value> {
    #[cfg(target_os = "macos")]
    let link = macos_link_addrs();
    default_net::get_interfaces()
        .into_iter()
        .map(|mut i| {
            // default-net 0.14 reads the AF_LINK address at the wrong offset on macOS.
            #[cfg(target_os = "macos")]
            {
                i.mac_addr = link.get(&i.name).map(|o| default_net::interface::MacAddr::new(*o));
            }
            i
        })
        .filter(|i| !matches!(i.if_type, default_net::interface::InterfaceType::Loopback))
        .filter(|i| i.name != "lo" && i.name != "lo0")
        // Keep interfaces with an address, or a burned-in MAC (an unplugged NIC still matters
        // for Wake-on-LAN); drop the many address-less virtual ones.
        .filter(|i| {
            let burned_in = i.mac_addr.as_ref().map(|m| m.octets()).map(|o| o != [0; 6] && o[0] & 0x02 == 0).unwrap_or(false);
            let routable_v6 = i.ipv6.iter().any(|a| a.addr.segments()[0] & 0xffc0 != 0xfe80);
            !i.ipv4.is_empty() || routable_v6 || burned_in
        })
        .map(|i| {
            json!({
                "name": i.friendly_name.clone().unwrap_or_else(|| i.name.clone()),
                "mac": i.mac_addr.map(|m| m.address().to_lowercase()),
                "ipv4": i.ipv4.iter().map(|a| a.addr.to_string()).collect::<Vec<_>>(),
                "ipv6": i.ipv6.iter().map(|a| a.addr.to_string()).collect::<Vec<_>>(),
            })
        })
        .collect()
}

/// Interface name -> MAC on macOS. getifaddrs hands unprivileged processes a redacted
/// 02:00:00:00:00:00 (seen on macOS 27) and default-net 0.14 misreads it anyway;
/// networksetup reports the hardware ports' real addresses.
#[cfg(target_os = "macos")]
fn macos_link_addrs() -> std::collections::HashMap<String, [u8; 6]> {
    std::process::Command::new("/usr/sbin/networksetup")
        .arg("-listallhardwareports")
        .output()
        .map(|o| parse_hardware_ports(&String::from_utf8_lossy(&o.stdout)))
        .unwrap_or_default()
}

#[cfg(any(target_os = "macos", test))]
fn parse_hardware_ports(text: &str) -> std::collections::HashMap<String, [u8; 6]> {
    let mut out = std::collections::HashMap::new();
    let mut device = None;
    for line in text.lines() {
        if let Some(d) = line.strip_prefix("Device: ") {
            device = Some(d.trim().to_owned());
        } else if let (Some(a), Some(d)) = (line.strip_prefix("Ethernet Address: "), device.take()) {
            let octets: Vec<u8> = a.trim().split(':').filter_map(|h| u8::from_str_radix(h, 16).ok()).collect();
            if let Ok(mac) = <[u8; 6]>::try_from(octets) {
                out.insert(d, mac);
            }
        }
    }
    out
}

pub fn gateway() -> Option<String> {
    default_net::get_default_gateway()
        .ok()
        .or_else(|| default_net::get_default_interface().ok().and_then(|i| i.gateway))
        .map(|g| g.ip_addr.to_string())
        .filter(|g| g != "0.0.0.0")
        .or_else(route_gateway)
}

/// Fallback when default-net cannot read the gateway (seen on macOS).
fn route_gateway() -> Option<String> {
    let (prog, args): (&str, &[&str]) = if cfg!(target_os = "macos") {
        ("/sbin/route", &["-n", "get", "default"])
    } else if cfg!(target_os = "linux") {
        ("/sbin/ip", &["route", "show", "default"])
    } else {
        return None;
    };
    let out = std::process::Command::new(prog).args(args).output().ok()?;
    parse_route_gateway(&String::from_utf8_lossy(&out.stdout))
}

/// `gateway: 192.168.0.1` (macOS route) or `default via 192.168.0.1 dev eth0` (Linux ip).
pub fn parse_route_gateway(text: &str) -> Option<String> {
    for line in text.lines() {
        let toks: Vec<&str> = line.split_whitespace().collect();
        if toks.first() == Some(&"gateway:") {
            return toks.get(1).map(|s| s.to_string());
        }
        if let Some(i) = toks.iter().position(|t| *t == "via") {
            return toks.get(i + 1).map(|s| s.to_string());
        }
    }
    None
}

pub struct Collector {
    os: Os,
    sys: Mutex<System>,
    dns_cache: Mutex<Option<(Instant, Vec<String>)>>,
    reboot_cache: Mutex<Option<(Instant, bool)>>,
}

const SLOW_CACHE: Duration = Duration::from_secs(600);

impl Collector {
    pub fn new(os: Os) -> Self {
        let mut sys = System::new();
        sys.refresh_cpu();
        Self {
            os,
            sys: Mutex::new(sys),
            dns_cache: Mutex::new(None),
            reboot_cache: Mutex::new(None),
        }
    }

    pub fn dns(&self, exec: &dyn Executor) -> Vec<String> {
        let mut cache = self.dns_cache.lock().unwrap();
        if let Some((t, v)) = cache.as_ref() {
            if t.elapsed() < SLOW_CACHE {
                return v.clone();
            }
        }
        let v = match self.os {
            Os::Windows => exec
                .run(&argv::dns_windows(), Duration::from_secs(30), 64 * 1024)
                .stdout_text()
                .lines()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .map(str::to_owned)
                .collect(),
            _ => parse_resolv_conf(&std::fs::read_to_string("/etc/resolv.conf").unwrap_or_default()),
        };
        *cache = Some((Instant::now(), v.clone()));
        v
    }

    /// OS-reported pending reboot (Windows servicing keys, Debian's reboot-required flag).
    pub fn os_pending_reboot(&self, exec: &dyn Executor) -> bool {
        let mut cache = self.reboot_cache.lock().unwrap();
        if let Some((t, v)) = cache.as_ref() {
            if t.elapsed() < SLOW_CACHE {
                return *v;
            }
        }
        let v = match self.os {
            Os::Windows => argv::pending_reboot_windows()
                .iter()
                .any(|c: &Cmd| exec.run(c, Duration::from_secs(10), 0).exit_code == Some(0)),
            Os::Linux => std::path::Path::new("/run/reboot-required").exists()
                || std::path::Path::new("/var/run/reboot-required").exists(),
            Os::Macos => false,
        };
        *cache = Some((Instant::now(), v));
        v
    }

    pub fn boot_time(&self) -> i64 {
        self.sys.lock().unwrap().boot_time() as i64
    }

    /// Everything in the spec §5 body except id/uuid/ts/agent_version/mgmt_paused, which the
    /// agent adds.
    pub fn collect(&self, exec: &dyn Executor, agent_reboot_flag: bool) -> Value {
        let (cpu_pct, cpu_count, mem_total, mem_used, uptime, boot_time, os_version, hostname) = {
            let mut sys = self.sys.lock().unwrap();
            sys.refresh_cpu();
            sys.refresh_memory();
            (
                (sys.global_cpu_info().cpu_usage() as f64 * 10.0).round() / 10.0,
                sys.cpus().len(),
                sys.total_memory(),
                sys.used_memory(),
                sys.uptime(),
                sys.boot_time(),
                sys.long_os_version().unwrap_or_default(),
                sys.host_name().unwrap_or_default(),
            )
        };
        let disks: Vec<Value> = Disks::new_with_refreshed_list()
            .list()
            .iter()
            .filter(|d| d.total_space() > 0)
            .filter(|d| {
                let fs = d.file_system().to_string_lossy().to_lowercase();
                !matches!(fs.as_str(), "squashfs" | "tmpfs" | "devtmpfs" | "overlay" | "autofs")
            })
            .map(|d| {
                json!({
                    "mount": d.mount_point().to_string_lossy(),
                    "fs": d.file_system().to_string_lossy(),
                    "total": d.total_space(),
                    "free": d.available_space(),
                })
            })
            .collect();
        let users: Vec<Value> = logged_in_users(self.os, exec)
            .into_iter()
            .map(|u| json!({"name": u.name, "session": u.session, "since": Value::Null}))
            .collect();
        json!({
            "os": self.os.as_str(),
            "os_version": os_version,
            "arch": crate::arch(),
            "hostname": hostname,
            "uptime": uptime,
            "boot_time": boot_time,
            "cpu_pct": cpu_pct,
            "cpu_count": cpu_count,
            "mem_total": mem_total,
            "mem_used": mem_used,
            "disks": disks,
            "users": users,
            "nics": nics(),
            "gateway": gateway(),
            "dns": self.dns(exec),
            "elevated": is_elevated(),
            "agent_user": agent_user(),
            "pending_reboot": agent_reboot_flag || self.os_pending_reboot(exec),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn who_output() {
        let u = parse_who("gavin    console  Dec  6 10:00 \ngavin    ttys000  Dec  6 10:05\nbob pts/0 2026-12-06 10:00 (1.2.3.4)\n");
        assert_eq!(u.len(), 3);
        assert_eq!((u[0].name.as_str(), u[0].session.as_str()), ("gavin", "console"));
        assert_eq!(u[2].session, "pts/0");
        assert!(parse_who("").is_empty());
    }

    #[test]
    fn quser_output() {
        let text = " USERNAME              SESSIONNAME        ID  STATE   IDLE TIME  LOGON TIME\n\
                    >gavin                 console             1  Active      none   06/12/2026 9:00 AM\n \
                    bob                                       3  Disc            5  06/12/2026 8:00 AM\n";
        let u = parse_quser(text);
        assert_eq!(
            u,
            vec![
                LoggedInUser { name: "gavin".into(), session: "console".into(), id: Some(1), active: true },
                LoggedInUser { name: "bob".into(), session: "".into(), id: Some(3), active: false },
            ]
        );
    }

    #[test]
    fn route_gateway_output() {
        assert_eq!(parse_route_gateway("   route to: default\ndestination: default\n    gateway: 192.168.0.1\n").as_deref(), Some("192.168.0.1"));
        assert_eq!(parse_route_gateway("default via 10.0.0.1 dev eth0 proto dhcp\n").as_deref(), Some("10.0.0.1"));
        assert_eq!(parse_route_gateway(""), None);
    }

    #[test]
    fn resolv_conf() {
        assert_eq!(
            parse_resolv_conf("# x\nnameserver 1.1.1.1\nsearch lan\nnameserver  fe80::1%en0\n"),
            vec!["1.1.1.1", "fe80::1%en0"]
        );
    }

    #[test]
    fn collect_has_spec_fields() {
        struct NoExec;
        impl Executor for NoExec {
            fn run(&self, _: &Cmd, _: Duration, _: usize) -> crate::exec::ExecOutput {
                crate::exec::ExecOutput { stdout: b"gavin console Dec 6 10:00\n".to_vec(), exit_code: Some(1), ..Default::default() }
            }
            fn spawn_detached(&self, _: &Cmd) -> Result<(), String> {
                Ok(())
            }
        }
        let c = Collector::new(Os::current());
        let v = c.collect(&NoExec, false);
        for k in ["os", "os_version", "arch", "hostname", "uptime", "boot_time", "cpu_pct", "cpu_count", "mem_total", "mem_used", "disks", "users", "nics", "gateway", "dns", "elevated", "agent_user", "pending_reboot"] {
            assert!(v.get(k).is_some(), "missing {k}");
        }
        assert!(v["mem_total"].as_u64().unwrap() > 0);
        assert_eq!(v["elevated"], is_elevated());
    }

    #[test]
    fn hardware_ports() {
        let m = parse_hardware_ports(
            "\nHardware Port: Ethernet\nDevice: en0\nEthernet Address: 20:a5:cb:d4:2b:32\n\nHardware Port: Wi-Fi\nDevice: en1\nEthernet Address: N/A\n\nHardware Port: Bridge\nDevice: bridge0\nEthernet Address: 36:ab:cd:00:11:22\n",
        );
        assert_eq!(m.get("en0"), Some(&[0x20, 0xa5, 0xcb, 0xd4, 0x2b, 0x32]));
        assert!(!m.contains_key("en1"));
        assert_eq!(m.len(), 2);
    }
}
