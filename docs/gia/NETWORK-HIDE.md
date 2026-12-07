# Network settings are Admin-only

Owner request: "hide the network details on all versions of the apps. These are internal
settings clients should never see them only admin."

Build identity comes from the custom config's app name:

- **Admin:** "GIA RD Admin", whose name contains "Admin".
- **Non-Admin:** "GIA RD". This covers Fleet and the public Setup, which is stock 1.5.3
  plus `gia-bg.patch`.

Ungated: the policy ships in `gia-mgmt.patch` and in `gia-bg.patch`.

## What the code does (`src/gia_bg.rs`)

`apply_network_policy()` runs at the end of `read_custom_client()`, so it runs in every
process that loads the custom config: `core_main`, the macOS root `service`, Flutter
`initialize`, and the Windows staged `custom.txt`.

| | Non-Admin (Fleet, Setup) | Admin |
|---|---|---|
| builtin `hide-network-settings`, `hide-server-settings`, `hide-proxy-settings`, `hide-websocket-settings` | `Y` | `N` |
| `custom-rendezvous-server`, `relay-server`, `api-server`, `key` given only as `default-settings` | copied into `override-settings`, so they can't be changed | unchanged (editable) |
| `--config <licence-string>` | refused ("Settings are disabled!") | unchanged |
| server settings in the exe name (`…host=…,key=….exe`, Windows) | ignored (`get_license_from_exe_name` errors) | unchanged |

Admin's other options (`hide-security-settings`, `disable-settings`, …) are left alone.

The lock fails closed. `is_network_locked()` is true unless the loaded app name contains
"Admin", so it also holds before the custom config has loaded, when the name reads
"RustDesk".

## Why this covers every entry point

- **Desktop Flutter UI** (Windows, macOS, Linux). `desktop_setting_page.dart` only shows
  the Network tab when `hide-network-settings != 'Y'`, and settings aren't disabled. Every
  server-related control lives in that tab:
  - the ID/relay server dialog (`showServerSettings`), with ID, relay, API server and key;
  - import/export server config (`ServerConfigImportExportWidgets`), including paste from
    the clipboard;
  - the proxy and websocket sections.

  No other desktop page opens them. The `rustdesk://config` deep link is handled only on
  Android/iOS, and `setup_server_tip` only links to a web page. No Dart change was needed.
- **Writes to the four server values.** `Config::set_option` refuses any key present in
  the override settings, and `Config::get_option` reads the override first. That covers
  `--option`, IPC `set_option` from the GUI, strategy sync, the UI, and `Config2` imported
  by `--import-config` or root sync.
- **`--import-config` stays.** The Windows installer uses it to copy the user's config into
  the service, and the override already masks any network values it carries.

## How to verify by eye

1. **Setup** (stock 1.5.3 + `gia-bg.patch`, "GIA RD"): open Settings. There is no Network
   tab, so no ID/relay server, API server, key, import/export or proxy. The device still
   connects to the GIA server.
   - Run `"GIA RD.exe" --config <any-licence-string>`. It prints "Settings are disabled!".
   - Set a different `custom-rendezvous-server` in the user's `…2.toml` and restart. The
     app still uses the GIA server.
2. **Fleet:** same as Setup. Settings are also disabled entirely, as before.
3. **Admin:** the Network tab is visible. The ID/relay server dialog opens and can be
   edited and saved.
