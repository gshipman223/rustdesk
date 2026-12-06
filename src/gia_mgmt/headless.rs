//! Linux root service: send the client's heartbeat while no `--server` runs (headless boot,
//! nobody logged in), so queued management jobs still arrive. Modified by GIA Consulting
//! (AGPL-3.0). Hand-over rules: `::gia_mgmt::headless`; docs/gia/PRIVILEGE.md.
//!
//! Mirrors `hbbs_http::sync` (same URL, body, interval, sysinfo upload and HTTP stack via
//! `crate::post_request`). Only `sysinfo` and `gia_mgmt` in the reply are acted on: strategy
//! and `modified_at` are left to `--server`, so `strategy_timestamp` is never advanced here.

use ::gia_mgmt::headless::{self, Decision, Handover};
use base::config::keys;
use hbb_common::{
    config::{self, Config, LocalConfig},
    log,
    tokio::{self, time::Instant},
};
use serde_json::{json, Value};
use std::{collections::HashMap, sync::mpsc, time::Duration};

// Same values as hbbs_http::sync.
const TIME_HEARTBEAT: Duration = Duration::from_secs(15);
const UPLOAD_SYSINFO_TIMEOUT: Duration = Duration::from_secs(120);
const TIME_CONN: Duration = Duration::from_secs(3);

pub(super) fn start(tx: mpsc::Sender<Value>) {
    if let Err(e) = std::thread::Builder::new()
        .name("gia-mgmt-heartbeat".into())
        .spawn(move || run(tx))
    {
        log::error!("gia_mgmt: cannot start the headless heartbeat thread: {e}");
    }
}

#[tokio::main(flavor = "current_thread")]
async fn run(tx: mpsc::Sender<Value>) {
    let mut handover = Handover::new(TIME_HEARTBEAT, std::time::Instant::now());
    let mut interval = tokio::time::interval(TIME_CONN);
    let mut active = false;
    // (url, id, username) the sysinfo was uploaded for, and when the last attempt failed.
    let mut uploaded: Option<(String, String, String)> = None;
    let mut last_try: Option<Instant> = None;
    loop {
        interval.tick().await;
        let decision = handover.tick(std::time::Instant::now(), headless::server_alive());
        if (decision != Decision::Defer) != active {
            active = !active;
            if active {
                log::info!("gia_mgmt: no --server running, the service sends the heartbeat");
            } else {
                log::info!("gia_mgmt: --server is running, the service stops its heartbeat");
                uploaded = None;
            }
        }
        if decision != Decision::Send {
            continue;
        }
        let Some(base) = super::api_base() else {
            continue;
        };
        if config::option2bool("stop-service", &Config::get_option("stop-service")) {
            continue;
        }
        let url = format!("{base}/api/heartbeat");
        let id = Config::get_id();
        let uuid = crate::encode64(hbb_common::get_uuid());
        let mut info = crate::get_sysinfo();
        let username = info["username"].as_str().unwrap_or_default().to_owned();
        let current = (url.clone(), id.clone(), username);
        let need_upload = uploaded.as_ref() != Some(&current)
            && last_try.map(|t| t.elapsed() >= UPLOAD_SYSINFO_TIMEOUT).unwrap_or(true);
        if need_upload {
            add_sysinfo_fields(&mut info, &id, &uuid);
            match crate::post_request(url.replace("heartbeat", "sysinfo"), info.to_string(), "").await {
                Ok(x) if x == "SYSINFO_UPDATED" => {
                    log::info!("gia_mgmt: sysinfo updated by the service");
                    uploaded = Some(current);
                    last_try = None;
                }
                Ok(x) if x == "ID_NOT_FOUND" => last_try = None,
                _ => last_try = Some(Instant::now()),
            }
        }
        let modified_at = LocalConfig::get_option("strategy_timestamp").parse::<i64>().unwrap_or(0);
        let body = json!({
            "id": id,
            "uuid": uuid,
            "ver": hbb_common::get_version_number(crate::VERSION),
            "modified_at": modified_at,
        });
        let s = match crate::post_request(url, body.to_string(), "").await {
            Ok(s) => s,
            Err(err) => {
                hbb_common::throttled_log!(crate::common::API_LOG_INTERVAL, warn, "gia_mgmt: service heartbeat failed: {err:?}");
                continue;
            }
        };
        let Ok(mut rsp) = serde_json::from_str::<HashMap<String, Value>>(&s) else {
            continue;
        };
        if rsp.remove("sysinfo").is_some() {
            uploaded = None;
            last_try = None;
        }
        if let Some(v) = rsp.remove("gia_mgmt") {
            // The agent thread handles these one at a time together with the spool, so a job
            // that also arrives through --server is deduplicated by its seen set.
            tx.send(v).ok();
        }
    }
}

/// The fields `hbbs_http::sync` adds to the sysinfo body.
fn add_sysinfo_fields(v: &mut Value, id: &str, uuid: &str) {
    use crate::ui_interface::get_builtin_option;
    v["version"] = json!(crate::VERSION);
    v["id"] = json!(id);
    v["uuid"] = json!(uuid);
    for key in [
        keys::OPTION_PRESET_ADDRESS_BOOK_NAME,
        keys::OPTION_PRESET_ADDRESS_BOOK_TAG,
        keys::OPTION_PRESET_ADDRESS_BOOK_ALIAS,
        keys::OPTION_PRESET_ADDRESS_BOOK_PASSWORD,
        keys::OPTION_PRESET_ADDRESS_BOOK_NOTE,
    ] {
        let value = Config::get_option(key);
        if !value.is_empty() {
            v[key] = json!(value);
        }
    }
    for key in [
        keys::OPTION_PRESET_USERNAME,
        keys::OPTION_PRESET_STRATEGY_NAME,
        keys::OPTION_PRESET_DEVICE_GROUP_NAME,
    ] {
        let value = get_builtin_option(key);
        if !value.is_empty() {
            v[key] = json!(value);
        }
    }
    let device_username = Config::get_option(keys::OPTION_PRESET_DEVICE_USERNAME);
    if !device_username.is_empty() {
        v["username"] = json!(device_username);
    }
    let device_name = Config::get_option(keys::OPTION_PRESET_DEVICE_NAME);
    if !device_name.is_empty() {
        v["hostname"] = json!(device_name);
    }
    let note = Config::get_option(keys::OPTION_PRESET_NOTE);
    if !note.is_empty() {
        v[keys::OPTION_PRESET_NOTE] = json!(note);
    }
}
