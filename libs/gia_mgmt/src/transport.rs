//! HTTP is pluggable: the client supplies one built on its own helpers, the standalone binary
//! uses ureq, tests use a mock.

use serde_json::Value;
use std::{io::Write, path::Path};

#[derive(Debug, Clone, PartialEq)]
pub enum TransportError {
    /// The server answered with a non-2xx status.
    Status(u16, String),
    /// Connection, TLS, timeout or I/O failure.
    Io(String),
}

impl std::fmt::Display for TransportError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            TransportError::Status(c, b) => write!(f, "HTTP {c}: {}", crate::cap_tail(b.as_bytes(), 200)),
            TransportError::Io(e) => write!(f, "{e}"),
        }
    }
}

pub trait Transport: Send + Sync {
    /// POST a JSON body to `path` (relative to the API server). A JSON reply is returned as
    /// is; a non-JSON reply (e.g. `SYSINFO_UPDATED`) comes back as `Value::String`.
    fn post_json(&self, path: &str, body: &Value, bearer: Option<&str>) -> Result<Value, TransportError>;

    /// GET `path` into `out`, failing once more than `max_bytes` arrive. Returns bytes written.
    fn get_file(&self, path: &str, bearer: &str, out: &mut dyn Write, max_bytes: u64) -> Result<u64, TransportError>;

    /// POST a file's bytes (application/octet-stream) to `path`.
    fn upload_file(&self, path: &str, bearer: &str, file: &Path) -> Result<Value, TransportError>;
}

/// Parse a response body the way [`Transport::post_json`] specifies.
pub fn parse_body(text: &str) -> Value {
    serde_json::from_str(text).unwrap_or_else(|_| Value::String(text.to_owned()))
}

/// Copy `reader` into `out`, refusing to go past `max_bytes`.
pub fn copy_limited(reader: &mut dyn std::io::Read, out: &mut dyn Write, max_bytes: u64) -> Result<u64, TransportError> {
    let mut buf = vec![0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        let n = reader.read(&mut buf).map_err(|e| TransportError::Io(e.to_string()))?;
        if n == 0 {
            return Ok(total);
        }
        total += n as u64;
        if total > max_bytes {
            return Err(TransportError::Io(format!("download exceeds {max_bytes} bytes")));
        }
        out.write_all(&buf[..n]).map_err(|e| TransportError::Io(e.to_string()))?;
    }
}
