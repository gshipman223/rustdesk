//! Blocking ureq transport for the standalone test agent.

use serde_json::Value;
use std::{io::Write, path::Path, time::Duration};

use crate::transport::{copy_limited, parse_body, Transport, TransportError};

pub struct UreqTransport {
    base: String,
    agent: ureq::Agent,
}

impl UreqTransport {
    pub fn new(base: &str) -> Self {
        Self {
            base: base.trim_end_matches('/').to_owned(),
            agent: ureq::AgentBuilder::new()
                .timeout_connect(Duration::from_secs(15))
                .timeout_read(Duration::from_secs(120))
                .user_agent(&format!("gia-mgmt-agent/{}", crate::AGENT_VERSION))
                .build(),
        }
    }

    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.base)
    }

    fn req(&self, method: &str, path: &str, bearer: Option<&str>) -> ureq::Request {
        let r = self.agent.request(method, &self.url(path));
        match bearer {
            Some(b) => r.set("Authorization", &format!("Bearer {b}")),
            None => r,
        }
    }
}

fn map_err(e: ureq::Error) -> TransportError {
    match e {
        ureq::Error::Status(code, resp) => TransportError::Status(code, resp.into_string().unwrap_or_default()),
        ureq::Error::Transport(t) => TransportError::Io(t.to_string()),
    }
}

fn body_of(resp: ureq::Response) -> Result<Value, TransportError> {
    let text = resp.into_string().map_err(|e| TransportError::Io(e.to_string()))?;
    Ok(parse_body(&text))
}

impl Transport for UreqTransport {
    fn post_json(&self, path: &str, body: &Value, bearer: Option<&str>) -> Result<Value, TransportError> {
        let resp = self.req("POST", path, bearer).send_json(body).map_err(map_err)?;
        body_of(resp)
    }

    fn get_file(&self, path: &str, bearer: &str, out: &mut dyn Write, max_bytes: u64) -> Result<u64, TransportError> {
        let resp = self
            .req("GET", path, Some(bearer))
            .timeout(Duration::from_secs(4 * 3600))
            .call()
            .map_err(map_err)?;
        copy_limited(&mut resp.into_reader(), out, max_bytes)
    }

    fn upload_file(&self, path: &str, bearer: &str, file: &Path) -> Result<Value, TransportError> {
        let f = std::fs::File::open(file).map_err(|e| TransportError::Io(e.to_string()))?;
        let resp = self
            .req("POST", path, Some(bearer))
            .set("Content-Type", "application/octet-stream")
            .timeout(Duration::from_secs(4 * 3600))
            .send(f)
            .map_err(map_err)?;
        body_of(resp)
    }
}
