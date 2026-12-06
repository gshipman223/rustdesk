use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::Value;
use sodiumoxide::crypto::{hash::sha256, sign::ed25519};
use std::collections::HashSet;

/// Verify a read-only ping, status, or network job. Callers supply their own clock and replay snapshot.
pub fn verify_read_only(
    envelope: &Value,
    key: &ed25519::PublicKey,
    id: &str,
    uuid: &str,
    now: i64,
    seen: &HashSet<String>,
) -> Result<String, &'static str> {
    let digest = sha256::hash(key.as_ref());
    let kid = digest.0[..4]
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>();
    if envelope["kid"].as_str() != Some(&kid) {
        return Err("bad_signature");
    }
    let decode = |field: &str| {
        STANDARD
            .decode(envelope[field].as_str().ok_or("bad_signature")?)
            .map_err(|_| "bad_signature")
    };
    let raw = decode("payload")?;
    let signature = ed25519::Signature::from_bytes(&decode("sig")?).map_err(|_| "bad_signature")?;
    if !ed25519::verify_detached(&signature, &raw, key) {
        return Err("bad_signature");
    }
    let job: Value = serde_json::from_slice(&raw).map_err(|_| "bad_params")?;
    if job["v"].as_u64() != Some(1) {
        return Err("bad_version");
    }
    if job["device_id"].as_str() != Some(id) || job["device_uuid"].as_str() != Some(uuid) {
        return Err("wrong_device");
    }
    if now
        < job["issued_at"]
            .as_i64()
            .ok_or("bad_params")?
            .saturating_sub(300)
    {
        return Err("not_yet_valid");
    }
    if now > job["expires_at"].as_i64().ok_or("bad_params")? {
        return Err("expired");
    }
    let job_id = job["job_id"].as_str().ok_or("bad_params")?;
    if seen.contains(job_id) {
        return Err("replay");
    }
    if !matches!(
        job["action"].as_str(),
        Some("agent.ping" | "status.refresh" | "net.info")
    ) {
        return Err("unsupported_action");
    }
    if job["params"] != serde_json::json!({}) {
        return Err("bad_params");
    }
    Ok(job_id.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn console_vectors() {
        sodiumoxide::init().unwrap();
        let vectors: Value =
            serde_json::from_str(include_str!("../../../docs/gia/mgmt-test-vectors.json")).unwrap();
        let (pk, sk) = ed25519::keypair_from_seed(&ed25519::Seed([0x42; 32]));
        assert_eq!(vectors["public_key"], STANDARD.encode(pk.as_ref()));
        let seen = serde_json::from_value(vectors["seen_job_ids"].clone()).unwrap();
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
            let expires = issued + 600;
            let payload = format!(
                r#"{{"v":1,"job_id":"01JF8{index:021}","device_id":"{device}","device_uuid":"Z2lhLXZlY3Rvci1kZXZpY2U=","action":"{action}","params":{{}},"issued_at":{issued},"expires_at":{expires},"issuer":"vector"}}"#
            );
            let mut signature = ed25519::sign_detached(payload.as_bytes(), &sk).to_bytes();
            if index == 4 {
                signature[0] ^= 1;
            }
            let delivered = if index == 3 {
                payload.replace("vector", "edited")
            } else {
                payload
            };
            assert_eq!(
                vectors["cases"][index]["envelope"],
                json!({
                    "kid":"3097e2de","payload":STANDARD.encode(delivered),"sig":STANDARD.encode(signature)
                })
            );
        }
        for case in vectors["cases"].as_array().unwrap() {
            let result = verify_read_only(
                &case["envelope"],
                &pk,
                vectors["device_id"].as_str().unwrap(),
                vectors["device_uuid"].as_str().unwrap(),
                vectors["now"].as_i64().unwrap(),
                &seen,
            );
            assert_eq!(
                result.err().unwrap_or("valid"),
                case["expected"],
                "{}",
                case["name"]
            );
        }
    }

    #[test]
    fn fixed_seed_ping_verdicts() {
        sodiumoxide::init().unwrap();
        let (pk, sk) = ed25519::keypair_from_seed(&ed25519::Seed([0x42; 32]));
        let id = "01ARZ3NDEKTSV4RRFFQ69G5FAV";
        let payload = json!({"v":1,"device_id":"123","device_uuid":"eA==","job_id":id,
            "issued_at":1000,"expires_at":1120,"issuer":"test","action":"agent.ping","params":{}});
        let raw = serde_json::to_vec_pretty(&payload).unwrap();
        let kid = sha256::hash(pk.as_ref()).0[..4]
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>();
        let env = json!({"kid":kid,"payload":STANDARD.encode(&raw),
            "sig":STANDARD.encode(ed25519::sign_detached(&raw,&sk).to_bytes())});
        let empty = HashSet::new();
        let check = |e, device, now, seen| verify_read_only(e, &pk, device, "eA==", now, seen);
        assert_eq!(check(&env, "123", 700, &empty), Ok(id.into()));
        assert_eq!(check(&env, "123", 1120, &empty), Ok(id.into()));
        assert_eq!(check(&env, "123", 699, &empty), Err("not_yet_valid"));
        assert_eq!(check(&env, "123", 1121, &empty), Err("expired"));
        assert_eq!(check(&env, "321", 1121, &empty), Err("wrong_device"));
        assert_eq!(
            check(&env, "123", 1000, &HashSet::from([id.into()])),
            Err("replay")
        );
        for (key, replacement) in [
            ("kid", "deadbeef".into()),
            ("sig", STANDARD.encode([0; 64])),
            ("payload", STANDARD.encode(payload.to_string())),
        ] {
            let mut changed = env.clone();
            changed[key] = Value::String(replacement);
            assert_eq!(
                verify_read_only(&changed, &pk, "321", "eA==", 1121, &empty),
                Err("bad_signature")
            );
        }
    }
}
