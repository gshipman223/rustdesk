//! GIA RD remote management glue (feature `gia_mgmt`). Modified by GIA Consulting (AGPL-3.0).
//!
//! All logic lives in `libs/gia_mgmt`; this file only wires it to the client's config, HTTP
//! client and processes. Where the agent runs on each OS: docs/gia/PRIVILEGE.md.

#[cfg(target_os = "linux")]
mod headless;

use ::gia_mgmt::{
    envelope::PublicKeys,
    exec::SystemExecutor,
    runner::{self, Hooks},
    transport::{copy_limited, parse_body, Transport, TransportError},
    Agent, AgentConfig, Os,
};
use hbb_common::{config::Config, log};
use serde_json::{json, Value};
use std::{
    io::Write,
    path::Path,
    sync::{mpsc, Arc, Mutex, OnceLock},
    time::Duration,
};

const PUBKEY: Option<&str> = option_env!("GIA_MGMT_PUBKEY");
const ENABLED: Option<&str> = option_env!("GIA_MGMT_ENABLED");

fn keys() -> Option<PublicKeys> {
    if ENABLED == Some("0") {
        return None;
    }
    match PublicKeys::parse(PUBKEY?) {
        Ok(k) => Some(k),
        Err(e) => {
            log::error!("gia_mgmt disabled: GIA_MGMT_PUBKEY {e}");
            None
        }
    }
}

fn api_base() -> Option<String> {
    let url = crate::common::get_api_server(
        Config::get_option("api-server"),
        Config::get_option("custom-rendezvous-server"),
    );
    (!url.is_empty() && !crate::is_public(&url)).then(|| url.trim_end_matches('/').to_owned())
}

/// HTTP on top of the client's own blocking reqwest client (proxy and TLS fallback included).
#[derive(Default)]
struct ClientTransport {
    client: Mutex<Option<(String, reqwest::blocking::Client)>>,
}

impl ClientTransport {
    fn client(&self) -> Result<(String, reqwest::blocking::Client), TransportError> {
        let base = api_base().ok_or_else(|| TransportError::Io("no API server configured".into()))?;
        let mut cached = self.client.lock().unwrap();
        if let Some((b, c)) = cached.as_ref() {
            if *b == base {
                return Ok((base, c.clone()));
            }
        }
        let c = crate::hbbs_http::create_http_client_with_url(&format!("{base}/api/heartbeat"));
        *cached = Some((base.clone(), c.clone()));
        Ok((base, c))
    }
}

fn io(e: impl std::fmt::Display) -> TransportError {
    TransportError::Io(e.to_string())
}

fn finish(resp: reqwest::blocking::Response) -> Result<String, TransportError> {
    let status = resp.status();
    let text = resp.text().map_err(io)?;
    if status.is_success() {
        Ok(text)
    } else {
        Err(TransportError::Status(status.as_u16(), text))
    }
}

const LONG: Duration = Duration::from_secs(4 * 3600);

impl Transport for ClientTransport {
    fn post_json(&self, path: &str, body: &Value, bearer: Option<&str>) -> Result<Value, TransportError> {
        let (base, c) = self.client()?;
        let mut req = c.post(format!("{base}{path}")).json(body);
        if let Some(b) = bearer {
            req = req.bearer_auth(b);
        }
        finish(req.send().map_err(io)?).map(|t| parse_body(&t))
    }

    fn get_file(&self, path: &str, bearer: &str, out: &mut dyn Write, max_bytes: u64) -> Result<u64, TransportError> {
        let (base, c) = self.client()?;
        let mut resp = c.get(format!("{base}{path}")).bearer_auth(bearer).timeout(LONG).send().map_err(io)?;
        if !resp.status().is_success() {
            return Err(TransportError::Status(resp.status().as_u16(), String::new()));
        }
        copy_limited(&mut resp, out, max_bytes)
    }

    fn upload_file(&self, path: &str, bearer: &str, file: &Path) -> Result<Value, TransportError> {
        let (base, c) = self.client()?;
        let f = std::fs::File::open(file).map_err(io)?;
        let resp = c
            .post(format!("{base}{path}"))
            .bearer_auth(bearer)
            .header(reqwest::header::CONTENT_TYPE, "application/octet-stream")
            .timeout(LONG)
            .body(f)
            .send()
            .map_err(io)?;
        finish(resp).map(|t| parse_body(&t))
    }
}

fn start_agent(spool: Option<std::path::PathBuf>) -> Option<mpsc::Sender<Value>> {
    let keys = keys()?;
    let (tx, rx) = mpsc::channel();
    let transport: Arc<dyn Transport> = Arc::new(ClientTransport::default());
    let hooks = Hooks {
        build: Box::new(move || {
            let id = Config::get_id();
            if id.is_empty() || api_base().is_none() {
                return None;
            }
            let cfg = AgentConfig {
                id,
                uuid: crate::encode64(hbb_common::get_uuid()),
                keys: keys.clone(),
                state_dir: Config::path("gia_mgmt"),
                audit_path: None,
                os: Os::current(),
            };
            Agent::new(cfg, transport.clone(), Arc::new(SystemExecutor))
                .map_err(|e| log::warn!("gia_mgmt agent not started: {e}"))
                .ok()
        }),
        current_id: Box::new(Config::get_id),
        spool,
    };
    if let Err(e) = runner::spawn(hooks, rx) {
        log::error!("gia_mgmt: cannot start the agent thread: {e}");
        return None;
    }
    log::info!("gia_mgmt agent {} started", ::gia_mgmt::AGENT_VERSION);
    Some(tx)
}

/// Hook in `hbbs_http::sync` after each heartbeat reply. Never blocks.
#[allow(unused_variables)]
pub fn on_heartbeat(value: Option<Value>) {
    #[cfg(windows)]
    {
        // The installed service's --server runs as LocalSystem, so the agent lives here.
        static AGENT: OnceLock<Option<Mutex<mpsc::Sender<Value>>>> = OnceLock::new();
        let tx = AGENT.get_or_init(|| {
            if !::gia_mgmt::telemetry::is_elevated() {
                log::info!("gia_mgmt: not elevated (portable or user run), management stays off");
                return None;
            }
            start_agent(None).map(Mutex::new)
        });
        if let (Some(tx), Some(v)) = (tx, value) {
            tx.lock().unwrap().send(v).ok();
        }
    }
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    {
        // The heartbeat comes from the user-level --server; the root service runs the agent.
        if let Some(v) = value {
            if keys().is_some() {
                if let Err(e) = ::gia_mgmt::spool::write(&::gia_mgmt::spool::default_dir(), &v, 0) {
                    hbb_common::throttled_log!(crate::common::API_LOG_INTERVAL, warn, "gia_mgmt hand-off failed: {e}");
                }
            }
        }
    }
}

/// Hook at the start of the root service (`start_os_service`) on macOS and Linux.
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub fn start_service_agent() {
    static STARTED: OnceLock<Option<mpsc::Sender<Value>>> = OnceLock::new();
    STARTED.get_or_init(|| {
        keys()?;
        let dir = ::gia_mgmt::spool::default_dir();
        if let Err(e) = ::gia_mgmt::spool::init_dir(&dir) {
            log::error!("gia_mgmt: cannot create {}: {e}", dir.display());
            return None;
        }
        let tx = start_agent(Some(dir))?;
        // Headless Linux: no --server, no heartbeat; the service sends it meanwhile.
        #[cfg(target_os = "linux")]
        headless::start(tx.clone());
        Some(tx)
    });
}

/// `main_get_common("gia-mgmt-about")`: the About dialog line and source link.
pub fn about() -> String {
    if keys().is_none() {
        return String::new();
    }
    json!({ "line": "Managed by GIA Consulting", "url": ::gia_mgmt::source_url() }).to_string()
}
