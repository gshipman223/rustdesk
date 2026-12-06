//! Signed job envelope (spec §2): decode, verify, and the full verification order.

use base64::{engine::general_purpose::STANDARD, Engine};
use ed25519_dalek::{Signature, VerifyingKey};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::{
    params::{self, Action, ParamError},
    Os,
};

/// Clock skew tolerated before `issued_at` (spec §2 step 3).
pub const CLOCK_SKEW: i64 = 300;

#[derive(Clone)]
pub struct PublicKeys {
    keys: Vec<(String, VerifyingKey)>,
}

impl PublicKeys {
    /// Parse one or more comma-separated standard-base64 32-byte keys (several allow rotation).
    pub fn parse(list: &str) -> Result<Self, String> {
        let mut keys = Vec::new();
        for item in list.split(',').map(str::trim).filter(|s| !s.is_empty()) {
            let raw = STANDARD
                .decode(item)
                .map_err(|e| format!("public key is not base64: {e}"))?;
            let bytes: [u8; 32] = raw
                .as_slice()
                .try_into()
                .map_err(|_| "public key must be 32 bytes".to_owned())?;
            let key = VerifyingKey::from_bytes(&bytes).map_err(|e| e.to_string())?;
            keys.push((kid_of(&bytes), key));
        }
        if keys.is_empty() {
            return Err("no public key".into());
        }
        Ok(Self { keys })
    }

    pub fn kids(&self) -> Vec<String> {
        self.keys.iter().map(|(k, _)| k.clone()).collect()
    }

    fn get(&self, kid: &str) -> Option<&VerifyingKey> {
        self.keys.iter().find(|(k, _)| k == kid).map(|(_, v)| v)
    }
}

/// First 8 hex chars of sha256(pubkey).
pub fn kid_of(pubkey: &[u8; 32]) -> String {
    hex::encode(&Sha256::digest(pubkey)[..4])
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Job {
    pub v: u64,
    pub job_id: String,
    pub device_id: String,
    pub device_uuid: String,
    pub action: String,
    #[serde(default)]
    pub params: Value,
    pub issued_at: i64,
    pub expires_at: i64,
    #[serde(default)]
    pub issuer: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Rejection {
    /// One of the spec §2 reason codes.
    pub reason: &'static str,
    /// The job id, when it can be attributed (from a signed payload, or a well-formed id
    /// from an unsigned one, which the console logs as a security event).
    pub job_id: Option<String>,
    pub detail: String,
}

impl Rejection {
    fn new(reason: &'static str, job_id: Option<String>, detail: impl Into<String>) -> Self {
        Self {
            reason,
            job_id,
            detail: detail.into(),
        }
    }
}

/// ULID: 26 chars of Crockford base32.
pub fn is_ulid(s: &str) -> bool {
    s.len() == 26
        && s.bytes().all(|b| {
            b.is_ascii_digit() || (b.is_ascii_uppercase() && !matches!(b, b'I' | b'L' | b'O' | b'U'))
        })
}

fn untrusted_job_id(raw: &[u8]) -> Option<String> {
    let v: Value = serde_json::from_slice(raw).ok()?;
    let id = v.get("job_id")?.as_str()?;
    is_ulid(id).then(|| id.to_owned())
}

/// Steps 1 to 3 of spec §2: key id, signature over the raw payload bytes, version, device
/// binding and validity window. Replay (4) and params (5) need agent state, see [`verify`].
pub fn check_envelope(
    env: &Value,
    keys: &PublicKeys,
    id: &str,
    uuid: &str,
    now: i64,
) -> Result<Job, Rejection> {
    let b64 = |field: &str| -> Option<Vec<u8>> { STANDARD.decode(env.get(field)?.as_str()?).ok() };
    let raw = b64("payload")
        .ok_or_else(|| Rejection::new("bad_signature", None, "payload is not base64"))?;
    let unsigned_id = || untrusted_job_id(&raw);
    let key = env
        .get("kid")
        .and_then(Value::as_str)
        .and_then(|kid| keys.get(kid))
        .ok_or_else(|| Rejection::new("bad_signature", unsigned_id(), "unknown kid"))?;
    let sig = b64("sig")
        .and_then(|s| <[u8; 64]>::try_from(s.as_slice()).ok())
        .map(|s| Signature::from_bytes(&s))
        .ok_or_else(|| Rejection::new("bad_signature", unsigned_id(), "malformed signature"))?;
    key.verify_strict(&raw, &sig)
        .map_err(|_| Rejection::new("bad_signature", unsigned_id(), "signature mismatch"))?;

    let job: Job = serde_json::from_slice(&raw)
        .map_err(|e| Rejection::new("bad_params", unsigned_id(), format!("payload: {e}")))?;
    let jid = is_ulid(&job.job_id).then(|| job.job_id.clone());
    if job.v != 1 {
        return Err(Rejection::new("bad_version", jid, format!("v={}", job.v)));
    }
    if job.device_id != id || job.device_uuid != uuid {
        return Err(Rejection::new("wrong_device", jid, "device id/uuid mismatch"));
    }
    if now > job.expires_at {
        return Err(Rejection::new("expired", jid, "expired"));
    }
    if now < job.issued_at.saturating_sub(CLOCK_SKEW) {
        return Err(Rejection::new("not_yet_valid", jid, "issued in the future"));
    }
    if jid.is_none() {
        return Err(Rejection::new("bad_params", None, "job_id is not a ULID"));
    }
    Ok(job)
}

/// Step 5: action known on this OS and params valid.
pub fn check_action(job: &Job, os: Os) -> Result<Action, Rejection> {
    params::parse(&job.action, &job.params, os).map_err(|e| match e {
        ParamError::Unsupported(d) => {
            Rejection::new("unsupported_action", Some(job.job_id.clone()), d)
        }
        ParamError::Bad(d) => Rejection::new("bad_params", Some(job.job_id.clone()), d),
    })
}

/// The whole spec §2 order in one call (used by tests and the vectors).
pub fn verify(
    env: &Value,
    keys: &PublicKeys,
    id: &str,
    uuid: &str,
    now: i64,
    seen: &dyn Fn(&str) -> bool,
    os: Os,
) -> Result<(Job, Action), Rejection> {
    let job = check_envelope(env, keys, id, uuid, now)?;
    if seen(&job.job_id) {
        return Err(Rejection::new("replay", Some(job.job_id), "job already seen"));
    }
    let action = check_action(&job, os)?;
    Ok((job, action))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use ed25519_dalek::{Signer, SigningKey};
    use serde_json::json;

    pub const SEED: [u8; 32] = [0x42; 32];

    pub fn signing_key() -> SigningKey {
        SigningKey::from_bytes(&SEED)
    }

    pub fn test_keys() -> PublicKeys {
        PublicKeys::parse(&STANDARD.encode(signing_key().verifying_key().to_bytes())).unwrap()
    }

    pub fn sign_raw(raw: &[u8]) -> Value {
        let sk = signing_key();
        json!({
            "kid": kid_of(&sk.verifying_key().to_bytes()),
            "payload": STANDARD.encode(raw),
            "sig": STANDARD.encode(sk.sign(raw).to_bytes()),
        })
    }

    pub fn job_value(job_id: &str, action: &str, params: Value, issued: i64) -> Value {
        json!({"v":1,"job_id":job_id,"device_id":"10001","device_uuid":"Z2lhLXZlY3Rvci1kZXZpY2U=",
            "action":action,"params":params,"issued_at":issued,"expires_at":issued+600,"issuer":"test"})
    }

    fn vectors_from(text: &str) {
        let vectors: Value = serde_json::from_str(text).unwrap();
        let sk = signing_key();
        assert_eq!(
            vectors["public_key"],
            STANDARD.encode(sk.verifying_key().to_bytes())
        );
        assert_eq!(vectors["kid"], kid_of(&sk.verifying_key().to_bytes()));
        let keys = test_keys();
        let seen: Vec<String> = serde_json::from_value(vectors["seen_job_ids"].clone()).unwrap();
        let cases = vectors["cases"].as_array().unwrap();
        assert!(!cases.is_empty());
        for case in cases {
            let result = verify(
                &case["envelope"],
                &keys,
                vectors["device_id"].as_str().unwrap(),
                vectors["device_uuid"].as_str().unwrap(),
                vectors["now"].as_i64().unwrap(),
                &|id| seen.iter().any(|s| s == id),
                Os::current(),
            );
            let verdict = match result {
                Ok(_) => "valid",
                Err(r) => r.reason,
            };
            assert_eq!(verdict, case["expected"], "{}", case["name"]);
        }
    }

    /// The fixture shipped in this repo, plus an independent regeneration from the seed.
    #[test]
    fn shared_vectors() {
        let text = include_str!("../../../docs/gia/mgmt-test-vectors.json");
        vectors_from(text);
        let vectors: Value = serde_json::from_str(text).unwrap();
        let sk = signing_key();
        let actions = [
            "agent.ping",
            "status.refresh",
            "net.info",
            "agent.ping",
            "agent.ping",
            "agent.ping",
            "agent.ping",
        ];
        assert_eq!(vectors["cases"].as_array().unwrap().len(), actions.len());
        for (index, action) in actions.iter().enumerate() {
            let device = if index == 6 { "10002" } else { "10001" };
            let issued = if index == 5 { 1796499300 } else { 1796500000 };
            let payload = format!(
                r#"{{"v":1,"job_id":"01JF8{index:021}","device_id":"{device}","device_uuid":"Z2lhLXZlY3Rvci1kZXZpY2U=","action":"{action}","params":{{}},"issued_at":{issued},"expires_at":{},"issuer":"vector"}}"#,
                issued + 600
            );
            let mut sig = sk.sign(payload.as_bytes()).to_bytes();
            if index == 4 {
                sig[0] ^= 1;
            }
            let delivered = if index == 3 {
                payload.replace("vector", "edited")
            } else {
                payload
            };
            assert_eq!(
                vectors["cases"][index]["envelope"],
                json!({"kid":"3097e2de","payload":STANDARD.encode(delivered),"sig":STANDARD.encode(sig)}),
                "case {index}"
            );
        }
    }

    /// The console's copy, when the console checkout sits next to this one.
    #[test]
    fn console_vectors_if_present() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../console/docs/gia/mgmt-test-vectors.json");
        if let Ok(text) = std::fs::read_to_string(path) {
            vectors_from(&text);
        }
    }

    #[test]
    fn verification_order_and_verdicts() {
        let id = "01ARZ3NDEKTSV4RRFFQ69G5FAV";
        let job = job_value(id, "agent.ping", json!({}), 1000);
        let raw = serde_json::to_vec_pretty(&job).unwrap();
        let env = sign_raw(&raw);
        let keys = test_keys();
        let uuid = "Z2lhLXZlY3Rvci1kZXZpY2U=";
        let never = |_: &str| false;
        let check = |e: &Value, dev: &str, now: i64, seen: &dyn Fn(&str) -> bool| {
            verify(e, &keys, dev, uuid, now, seen, Os::Linux).map(|(j, _)| j.job_id)
        };
        assert_eq!(check(&env, "10001", 700, &never), Ok(id.into()));
        assert_eq!(check(&env, "10001", 1600, &never), Ok(id.into()));
        let reason = |r: Result<String, Rejection>| r.unwrap_err().reason;
        assert_eq!(reason(check(&env, "10001", 699, &never)), "not_yet_valid");
        assert_eq!(reason(check(&env, "10001", 1601, &never)), "expired");
        assert_eq!(reason(check(&env, "10002", 1000, &never)), "wrong_device");
        let rejection = check(&env, "10001", 1000, &|s| s == id).unwrap_err();
        assert_eq!((rejection.reason, rejection.job_id), ("replay", Some(id.into())));
        // Wrong device outranks expiry; a bad signature outranks everything.
        assert_eq!(reason(check(&env, "10002", 99999, &never)), "wrong_device");
        for (field, replacement) in [
            ("kid", json!("deadbeef")),
            ("sig", json!(STANDARD.encode([0u8; 64]))),
            ("sig", json!("not base64!")),
            ("payload", json!(STANDARD.encode(job.to_string()))),
            ("payload", Value::Null),
        ] {
            let mut changed = env.clone();
            changed[field] = replacement;
            assert_eq!(reason(check(&changed, "10002", 99999, &never)), "bad_signature");
        }
        // A forged payload keeps its well-formed id so the console can log the attempt.
        let mut forged = env.clone();
        forged["kid"] = json!("deadbeef");
        assert_eq!(
            check(&forged, "10001", 1000, &never).unwrap_err().job_id,
            Some(id.into())
        );
    }

    #[test]
    fn unknown_kid_and_key_rotation() {
        let other = SigningKey::from_bytes(&[7; 32]);
        let raw = job_value("01ARZ3NDEKTSV4RRFFQ69G5FAV", "agent.ping", json!({}), 1000).to_string();
        let env = json!({
            "kid": kid_of(&other.verifying_key().to_bytes()),
            "payload": STANDARD.encode(&raw),
            "sig": STANDARD.encode(other.sign(raw.as_bytes()).to_bytes()),
        });
        let uuid = "Z2lhLXZlY3Rvci1kZXZpY2U=";
        let r = check_envelope(&env, &test_keys(), "10001", uuid, 1000).unwrap_err();
        assert_eq!(r.reason, "bad_signature");
        let both = format!(
            "{}, {}",
            STANDARD.encode(signing_key().verifying_key().to_bytes()),
            STANDARD.encode(other.verifying_key().to_bytes())
        );
        let keys = PublicKeys::parse(&both).unwrap();
        assert_eq!(keys.kids().len(), 2);
        assert!(check_envelope(&env, &keys, "10001", uuid, 1000).is_ok());
        assert!(PublicKeys::parse("").is_err());
        assert!(PublicKeys::parse("AAAA").is_err());
    }

    #[test]
    fn bad_version_payload_and_job_id() {
        let uuid = "Z2lhLXZlY3Rvci1kZXZpY2U=";
        let keys = test_keys();
        let mut job = job_value("01ARZ3NDEKTSV4RRFFQ69G5FAV", "agent.ping", json!({}), 1000);
        job["v"] = json!(2);
        let r = check_envelope(&sign_raw(job.to_string().as_bytes()), &keys, "10001", uuid, 1000);
        assert_eq!(r.unwrap_err().reason, "bad_version");
        let r = check_envelope(&sign_raw(b"not json"), &keys, "10001", uuid, 1000);
        assert_eq!(r.unwrap_err().reason, "bad_params");
        let job = job_value("../../etc/passwd", "agent.ping", json!({}), 1000);
        let r = check_envelope(&sign_raw(job.to_string().as_bytes()), &keys, "10001", uuid, 1000);
        assert_eq!(r.unwrap_err(), Rejection::new("bad_params", None, "job_id is not a ULID"));
    }

    #[test]
    fn step_five_unknown_action_and_params() {
        let uuid = "Z2lhLXZlY3Rvci1kZXZpY2U=";
        let keys = test_keys();
        let never = |_: &str| false;
        for (action, params, reason) in [
            ("shell.exec", json!({"cmd":"id"}), "unsupported_action"),
            ("agent.ping", json!({"x":1}), "bad_params"),
            ("svc.control", json!({"name":"svc; rm -rf /","op":"stop"}), "bad_params"),
        ] {
            let job = job_value("01ARZ3NDEKTSV4RRFFQ69G5FAV", action, params, 1000);
            let env = sign_raw(job.to_string().as_bytes());
            let r = verify(&env, &keys, "10001", uuid, 1000, &never, Os::Linux).unwrap_err();
            assert_eq!(r.reason, reason, "{action}");
        }
    }
}
