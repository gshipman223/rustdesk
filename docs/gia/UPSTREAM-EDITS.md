# Edits to upstream RustDesk files

Everything is behind the Cargo feature `gia_mgmt` (not in `default`), except the
background-service fixes (BACKGROUND.md), which are always on. With the feature off, every
other Rust hook below compiles out and the old code runs unchanged.

| file | lines | what and why |
|---|---|---|
| `Cargo.toml` | +3 | `libs/gia_mgmt` in workspace members (earlier commit); `gia_mgmt = { path = "libs/gia_mgmt", optional = true }`; feature `gia_mgmt = ["dep:gia_mgmt"]`. |
| `Cargo.lock` | | lock entries for `gia_mgmt`, `ed25519-dalek 2.2.0`, `ed25519 2.2.3`, `ureq 2.12.1` (ureq only with the crate's `standalone` feature). |
| `src/lib.rs` | +2 | `#[cfg(feature = "gia_mgmt")] mod gia_mgmt;` |
| `src/hbbs_http/sync.rs` | +2 | `crate::gia_mgmt::on_heartbeat(rsp.remove("gia_mgmt"))` after `sysinfo`/`disconnect` and before `strategy`. Placed before `strategy` because a rejected strategy update `continue`s the loop, which would otherwise starve management. Non-blocking (channel send or one small file write). |
| `src/platform/macos.rs` | +2 | `crate::gia_mgmt::start_service_agent()` at the top of `start_os_service` (root LaunchDaemon). Must precede `ipc::start("_service")`, which blocks. See PRIVILEGE.md. |
| `src/platform/linux.rs` | +2 | same hook at the top of `start_os_service` (root systemd service). |
| `src/flutter_ffi.rs` | +4 | `main_get_common("gia-mgmt-about")` returns the About line and source link. Without the feature the existing `else` branch returns `""`. |
| `flutter/lib/desktop/pages/desktop_setting_page.dart` | +2 | import and `const GiaMgmtAbout()` after the Website link in the About card. |
| `src/platform/macos.rs` | +122 | Background service (BACKGROUND.md): `correct_app_name()` points the agent at `CFBundleExecutable` (`gia_correct_agent_exe`, `get_bundle_executable`, tests); `gia_is_agent_plist_stale()`; `launchctl unload` of the agent before the existing `load -w` in `is_installed_daemon(true)`. |
| `src/flutter_ffi.rs` | +8 | `main_get_common("gia-bg")` → `"Y"` (Dart gate) and `"gia-mac-agent-stale"` (macOS). Not feature-gated. |
| `src/core_main.rs` | +11 | Windows: a no-argument, non-installed, non-quick-support launch takes the click-setup (`--install`) path. |
| `src/tray.rs` | +2 | `hide_stop_service \|\| true`: no "Stop service" item. |
| `flutter/lib/desktop/pages/desktop_home_page.dart` | +24 | macOS `_autoInstallDaemon()`, once per process, gated on `mainGetCommon('gia-bg')`. |
| `flutter/lib/desktop/pages/install_page.dart` | +28 | Windows `_autoInstall()` after the first frame with the default path, gated the same way. |
| `src/lib.rs` | +1 | `mod gia_bg;` (RCOS-33, ungated). |
| `src/server.rs` | +1 | `crate::gia_bg::reset_key_confirmed_on_new_build()` before `RendezvousMediator::start_all()` in `start_server(true)`. |
| `src/platform/macos.rs` | +12 | `gia_sibling_plists()` passed as `install.scpt`'s 4th argument (Admin only). |
| `src/platform/privileges_scripts/install.scpt`, `uninstall.scpt` | replaced | byte-identical to rdgen `macsvc` (quoted paths, sibling cleanup). |
| `src/platform/windows.rs` | +15 | `gia_stop_sibling_service_cmds()` in the `install_me` script (Admin only). |
| `res/msi/preprocess.py`, `Package/Components/RustDesk.wxs`, `CustomActions/CustomActions.cpp`, `.def` | +6, +12, +90, +1 | Admin MSI: `GiaSibling` define and deferred `GiaStopDisableSibling` custom action (stop + disable the GIARD service, as install_me). Admin only. |
| `src/common.rs` | +1 | `crate::gia_bg::apply_network_policy()` at the end of `read_custom_client()` (NETWORK-HIDE.md, ungated). |
| `src/core_main.rs` | +4 | `--config` refused when `gia_bg::is_network_locked()` (non-Admin). |
| `src/platform/windows.rs` | +4 | `get_license_from_exe_name()` errors when the network is locked (non-Admin). |
| `src/platform/windows.rs`, `windows/installer_handoff.rs`, `windows/verified_update.rs` | ~30 lines changed, +35 | `install_app_name()` ("GIARD") replaces `get_app_name()` ("GIA RD") wherever the install dir, exe, service or registry key is named; `gia_is_installed()` (WINDOWS-INSTALL-NAME.md). |
| `src/core_main.rs` | 1 changed | the click-setup gate uses `gia_is_installed()`. |
| `flutter/lib/desktop/pages/install_page.dart` | back to stock | `_autoInstall()` removed. |

New files (no upstream counterpart): `src/gia_mgmt/mod.rs` (glue),
`flutter/lib/desktop/widgets/gia_mgmt_about.dart`, `libs/gia_mgmt/**`, `docs/gia/**`.

## Regression surface

- Feature off (stock build): no Rust change is compiled. In Flutter, the About card renders
  one extra `FutureBuilder` that resolves to `SizedBox.shrink()` because
  `mainGetCommon('gia-mgmt-about')` returns `""`; on Web `mainGetCommon` throws
  `UnimplementedError`, which the widget catches. No `flutter_rust_bridge` change: the
  existing `mainGetCommon` FFI is reused, so no codegen is needed.
  Exception: the background-service fixes (BACKGROUND.md: macOS agent path and auto
  install, Windows auto install, tray without "Stop service") are deliberately not gated,
  so they are also active without the feature. They ship to the GIA RD Setup builds as
  `mgmt-build/gia-bg.patch`.
- Feature on: the heartbeat loop gains one non-blocking call per reply; the macOS/Linux
  root service gains one thread at start (Linux: two, the second is the headless heartbeat,
  `src/gia_mgmt/headless.rs`, started from the existing `start_os_service` hook; no new
  upstream edit); the Windows `--server` gains one thread on first
  heartbeat when elevated. The `--server` process never runs jobs on macOS/Linux.
