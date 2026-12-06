//! GIA RD remote management agent. Modified by GIA Consulting (AGPL-3.0).
//!
//! Wire contract: `docs/gia/mgmt-protocol.md`. Everything here is usable without Flutter or
//! the RustDesk client; the client plugs in its own HTTP through [`transport::Transport`].

pub mod actions;
pub mod agent;
pub mod argv;
pub mod audit;
pub mod envelope;
pub mod exec;
#[cfg(any(target_os = "linux", test))]
pub mod headless;
pub mod params;
pub mod report;
pub mod runner;
#[cfg(unix)]
pub mod spool;
pub mod state;
pub mod telemetry;
pub mod transport;
pub mod wol;

#[cfg(feature = "standalone")]
pub mod http;

pub use agent::{Agent, AgentConfig};

pub const AGENT_VERSION: &str = env!("CARGO_PKG_VERSION");
/// Commit the binary was built from (build.rs), for the About dialog's source link.
pub const SOURCE_COMMIT: &str = env!("GIA_MGMT_SOURCE_COMMIT");
pub const SOURCE_REPO: &str = match option_env!("GIA_MGMT_SOURCE_REPO") {
    Some(r) => r,
    None => "https://github.com/gshipman223/rustdesk",
};

/// Link to the exact source of this build (AGPL §13 offer for the modified client).
pub fn source_url() -> String {
    if SOURCE_COMMIT == "unknown" {
        format!("{SOURCE_REPO}/tree/gia-mgmt")
    } else {
        format!("{SOURCE_REPO}/commit/{SOURCE_COMMIT}")
    }
}
/// Reports carry at most the last 64 KiB of output (spec §3).
pub const OUTPUT_CAP: usize = 64 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Os {
    Windows,
    Macos,
    Linux,
}

impl Os {
    pub fn current() -> Os {
        if cfg!(windows) {
            Os::Windows
        } else if cfg!(target_os = "macos") {
            Os::Macos
        } else {
            Os::Linux
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Os::Windows => "windows",
            Os::Macos => "macos",
            Os::Linux => "linux",
        }
    }
}

pub fn arch() -> &'static str {
    match std::env::consts::ARCH {
        "x86_64" => "x86_64",
        "aarch64" => "aarch64",
        other => other,
    }
}

pub fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Keep the last `cap` bytes of `bytes` as UTF-8 (lossy), never splitting a character.
pub fn cap_tail(bytes: &[u8], cap: usize) -> String {
    let text = String::from_utf8_lossy(bytes);
    if text.len() <= cap {
        return text.into_owned();
    }
    let mut start = text.len() - cap;
    while !text.is_char_boundary(start) {
        start += 1;
    }
    text[start..].to_owned()
}

pub(crate) fn random_b64url(len: usize) -> Result<String, String> {
    use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
    let mut buf = vec![0u8; len];
    getrandom::getrandom(&mut buf).map_err(|e| e.to_string())?;
    Ok(URL_SAFE_NO_PAD.encode(buf))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cap_tail_keeps_last_bytes_on_char_boundary() {
        let big = vec![b'a'; OUTPUT_CAP + 100];
        let out = cap_tail(&big, OUTPUT_CAP);
        assert_eq!(out.len(), OUTPUT_CAP);
        let mut s = "é".repeat(10).into_bytes();
        s.extend_from_slice(b"xyz");
        let out = cap_tail(&s, 4);
        assert_eq!(out, "xyz");
        assert_eq!(cap_tail(b"short", 64), "short");
    }
}
