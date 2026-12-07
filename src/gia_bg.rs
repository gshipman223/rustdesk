// GIA RD: Admin and the GIA RD client (Fleet or Setup) on one machine get the same ID but
// different key pairs. hbbs keeps the public key of whichever registered last, so a client
// that still believes its key is confirmed never re-sends it and peers fail with
// "bad SignedId signature".
use hbb_common::{
    config::{Config, LocalConfig},
    log,
};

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

#[cfg(test)]
mod tests {
    use super::*;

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
}
