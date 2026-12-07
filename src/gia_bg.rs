// GIA RD fixes shared by Admin, Fleet and the public Setup (also shipped as gia-bg.patch).
//
// Key re-registration (RCOS-33): Admin and the GIA RD client (Fleet or Setup) on one
// machine get the same ID but different key pairs. hbbs keeps the public key of whichever
// registered last, so a client that still believes its key is confirmed never re-sends it
// and peers fail with "bad SignedId signature".
use base::config::keys;
use hbb_common::{
    config::{self, Config, LocalConfig},
    log,
};
use std::collections::HashMap;

// Kept in LocalConfig: it is neither copied by `--import-config` (Windows install) nor
// overwritten by the root config sync (macOS/Linux), so it records what this process saw.
const KEY_REG_BUILD: &str = "gia-key-reg-build";

fn current_build() -> String {
    format!("{} {}", crate::VERSION, crate::BUILD_DATE)
}

fn needs_key_reg(stored: &str, current: &str) -> bool {
    stored != current
}

/// On the first start of a new build, make the rendezvous loop send RegisterPk again.
/// Call after the initial config sync from root and before `RendezvousMediator::start_all`.
pub fn reset_key_confirmed_on_new_build() {
    let current = current_build();
    if !needs_key_reg(&LocalConfig::get_option(KEY_REG_BUILD), &current) {
        return;
    }
    log::info!("first start of build {current}: re-registering the public key");
    Config::set_key_confirmed(false);
    LocalConfig::set_option(KEY_REG_BUILD.to_owned(), current);
}

/// "GIA RD Admin" -> "GIA RD", "GIARDAdmin" -> "GIARD"; `None` for any non-Admin build.
#[cfg(any(target_os = "macos", target_os = "windows", test))]
pub fn sibling_app_name(app_name: &str) -> Option<String> {
    if !app_name.contains("Admin") {
        return None;
    }
    let sibling = app_name.replace("Admin", "").trim().to_owned();
    if sibling.is_empty() {
        None
    } else {
        Some(sibling)
    }
}

/// Windows install name: the app name without the characters `validate_install_app_name`
/// rejects. rdgen builds the exe, MSI, install dir and service as "GIARD" / "GIARDAdmin",
/// while the custom config's display name is "GIA RD" / "GIA RD Admin".
#[cfg(any(target_os = "windows", test))]
pub fn install_name(app_name: &str) -> String {
    app_name
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .collect()
}

// Network settings are internal: only Admin builds may see or change them.
const HIDE_NETWORK_KEYS: [&str; 4] = [
    keys::OPTION_HIDE_NETWORK_SETTINGS,
    keys::OPTION_HIDE_SERVER_SETTINGS,
    keys::OPTION_HIDE_PROXY_SETTINGS,
    keys::OPTION_HIDE_WEBSOCKET_SETTINGS,
];
const LOCKED_NETWORK_KEYS: [&str; 4] = [
    keys::OPTION_CUSTOM_RENDEZVOUS_SERVER,
    keys::OPTION_RELAY_SERVER,
    keys::OPTION_API_SERVER,
    keys::OPTION_KEY,
];

fn is_admin_app(app_name: &str) -> bool {
    app_name.contains("Admin")
}

fn forced_hide_value(app_name: &str) -> &'static str {
    if is_admin_app(app_name) {
        "N"
    } else {
        "Y"
    }
}

// Network values the custom config only sets as editable defaults; non-Admin builds pin
// them as overrides so no local file, CLI, IPC or UI write can change them.
fn network_values_to_lock(
    app_name: &str,
    defaults: &HashMap<String, String>,
    overrides: &HashMap<String, String>,
) -> Vec<(String, String)> {
    if is_admin_app(app_name) {
        return Vec::new();
    }
    LOCKED_NETWORK_KEYS
        .iter()
        .filter(|k| !overrides.contains_key(**k))
        .filter_map(|k| defaults.get(*k).map(|v| (k.to_string(), v.clone())))
        .collect()
}

/// True unless this is an Admin build. Fails closed: before the custom config has set the
/// app name it reads "RustDesk", which is locked too.
pub fn is_network_locked() -> bool {
    !is_admin_app(&crate::get_app_name())
}

/// Hides the Network settings (tab, ID/relay/API server, key, import/export, proxy,
/// websocket) and pins the server values for non-Admin builds; shows them for Admin.
/// Call after the custom client config is read, in every process.
pub fn apply_network_policy() {
    let app_name = crate::get_app_name();
    let hide = forced_hide_value(&app_name);
    {
        let mut builtin = config::BUILTIN_SETTINGS.write().unwrap();
        for k in HIDE_NETWORK_KEYS {
            builtin.insert(k.to_owned(), hide.to_owned());
        }
    }
    let lock = network_values_to_lock(
        &app_name,
        &config::DEFAULT_SETTINGS.read().unwrap(),
        &config::OVERWRITE_SETTINGS.read().unwrap(),
    );
    if !lock.is_empty() {
        config::OVERWRITE_SETTINGS.write().unwrap().extend(lock);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn map(kv: &[(&str, &str)]) -> HashMap<String, String> {
        kv.iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    #[test]
    fn network_hidden_except_in_admin() {
        assert_eq!(forced_hide_value("GIA RD Admin"), "N");
        assert_eq!(forced_hide_value("GIA RD"), "Y");
        assert_eq!(forced_hide_value("RustDesk"), "Y");
    }

    #[test]
    fn setup_defaults_are_pinned_fleet_overrides_kept() {
        let defaults = map(&[
            ("custom-rendezvous-server", "rd.example"),
            ("relay-server", "relay.example"),
            ("api-server", "https://api.example"),
            ("key", "PUBKEY"),
            ("enable-audio", "N"),
        ]);
        let mut lock = network_values_to_lock("GIA RD", &defaults, &HashMap::new());
        lock.sort();
        assert_eq!(
            lock,
            vec![
                ("api-server".to_owned(), "https://api.example".to_owned()),
                (
                    "custom-rendezvous-server".to_owned(),
                    "rd.example".to_owned()
                ),
                ("key".to_owned(), "PUBKEY".to_owned()),
                ("relay-server".to_owned(), "relay.example".to_owned()),
            ]
        );
        let overrides = map(&[("custom-rendezvous-server", "fleet.example"), ("key", "K")]);
        let mut lock = network_values_to_lock("GIA RD", &defaults, &overrides);
        lock.sort();
        assert_eq!(
            lock,
            vec![
                ("api-server".to_owned(), "https://api.example".to_owned()),
                ("relay-server".to_owned(), "relay.example".to_owned()),
            ]
        );
        assert!(network_values_to_lock("GIA RD Admin", &defaults, &HashMap::new()).is_empty());
    }

    #[test]
    fn key_reg_runs_once_per_build() {
        let current = current_build();
        assert!(needs_key_reg("", &current));
        assert!(needs_key_reg("1.5.2 2026-11-01 10:00", &current));
        assert!(!needs_key_reg(&current, &current));
    }

    #[test]
    fn sibling_only_for_admin() {
        assert_eq!(sibling_app_name("GIA RD Admin").as_deref(), Some("GIA RD"));
        assert_eq!(sibling_app_name("GIARDAdmin").as_deref(), Some("GIARD"));
        assert_eq!(sibling_app_name("GIA RD"), None);
        assert_eq!(sibling_app_name("RustDesk"), None);
        assert_eq!(sibling_app_name("Admin"), None);
    }

    #[test]
    fn install_name_matches_the_msi() {
        assert_eq!(install_name("GIA RD"), "GIARD");
        assert_eq!(install_name("GIA RD Admin"), "GIARDAdmin");
        assert_eq!(install_name("RustDesk"), "RustDesk");
        assert_eq!(install_name("my-app_2"), "my-app_2");
        assert_eq!(
            sibling_app_name(&install_name("GIA RD Admin")).as_deref(),
            Some("GIARD")
        );
    }
}
