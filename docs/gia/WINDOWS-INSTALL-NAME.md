# Windows install name ("GIARD") vs display name ("GIA RD")

Regression from 2026-12-08. The published Windows builds were rolled back.

## Owner report

- **(a)** Double-clicking the portable `.exe` shows the Install page with the buttons greyed
  and a progress bar. It then fails with: "Installation failed: Application name must start
  with a letter, number, underscore, or hyphen and contain only letters, numbers, hyphens,
  and underscores.!"
- **(b)** After an MSI install, starting the app from the Start menu shows the same Install
  page instead of the app.

## Root cause

On Windows, two names are in play:

| | Fleet / Setup | Admin |
|---|---|---|
| rdgen appname: exe, MSI product, `C:\Program Files\<name>\<name>.exe`, service, `HKLM\Software\<name>\InstallState\<name>` | `GIARD` | `GIARDAdmin` |
| custom config `app-name`, which `crate::get_app_name()` returns at runtime | `GIA RD` | `GIA RD Admin` |

Stock code uses `get_app_name()` for both the display name and the install name.

- **(a)** 403d9e484 made a no-arg launch of a non-installed exe take the click-setup
  `--install` path, and the install page started `installInstallMe` by itself.
  `installer_handoff::run_cmds` rejects "GIA RD" through upstream's
  `validate_install_app_name`. Even without that check, `install_me` would have targeted
  `C:\Program Files\GIA RD\GIA RD.exe` while XCOPY only copies `GIARD.exe`, and its
  `sc`/`reg`/`taskkill` lines are unquoted.
- **(b)** `is_installed()` looked for `...\GIA RD\GIA RD.exe` under
  `Software\GIA RD\InstallState\GIA RD`. An MSI install never has that file, so the
  click-setup gate sent every launch to `--install`.
- **RCOS-33.** The Admin sibling cleanup stopped service "GIA RD", but the real service is
  `GIARD`.

## Fix (ungated, also in gia-bg.patch)

- **`gia_bg::install_name(app_name)`** drops every character `validate_install_app_name`
  rejects: "GIA RD" → `GIARD`, "GIA RD Admin" → `GIARDAdmin`, "RustDesk" is unchanged. It
  has unit tests on every OS. On Windows it is wrapped as `platform::windows::install_app_name()`.
- **Install name everywhere the install is named on disk, in the registry or in SCM:**
  - `get_valid_subkey`, `get_default_install_info`, `get_default_install_path`, the exe in
    `get_install_info_with_subkey`;
  - the HKCR `.giard` / `giard` keys (install options, after-install, before-uninstall,
    `update_install_option`, verified MSI update);
  - `rename_exe_cmd`, every `taskkill /IM`, `sc create/start/stop/delete`, and
    `--service-control ... "GIARD"`;
  - `.vbs` file names, MSI product lookup by DisplayName, `is_self_service_running`, the
    main-window process check, the `run_cmds` name check, and the RCOS-33 sibling
    (`GIARDAdmin` → `GIARD`).

  These now equal what the MSI writes: Product/DisplayName, `INSTALLFOLDER`, service name and
  "`GIARD Service`" display name, `.giard`, and the InstallState key.
- **Display name kept** where it is quoted, user-visible text: ARP `DisplayName`/`Publisher`,
  the `GIA RD.lnk` / `Uninstall GIA RD.lnk` / `GIA RD Tray.lnk` shortcuts, the Start-menu
  folder, the firewall rule name, and the "is not installed" message. The service
  dispatcher name and the tray mutex are unchanged.
- **`platform::windows::gia_is_installed()`** gates click-setup in `core_main`. It is true
  when any of these holds:
  - `is_installed()`;
  - a service named `install_app_name()` exists (SCM `OpenService`, no shell);
  - the running exe sits in the install dir.

  An installed launch therefore opens the normal app window.
- **Install page:** the post-frame auto-install is removed, and `install_page.dart` is
  byte-identical to stock again. The user clicks "Accept and install". The default path is
  `C:\Program Files\GIARD` (Admin: `GIARDAdmin`). "Run without install" is stock.
- **Install failure:** stock `ui_interface::install_me` shows the error box and then exits
  the process; a cancelled UAC prompt exits without a box. No greyed page is left behind, and
  the next launch shows the page with its buttons enabled.

## Known limits (unchanged, not part of this fix)

- The remote-printer name still uses the display name ("GIA RD Printer"), while an MSI
  install's printer is "GIARD Printer". The printer is off by default.
- `server/portable_service.rs` matches the portable-service process as `gia rd.exe`.
- `get_uri_prefix()` is `gia rd://`, while the registered URL protocol is `giard` (same as
  the MSI).
- "Change path" on the install page appends the display name (`...\GIA RD`). The exe inside
  is still `GIARD.exe`.

## How to verify on Windows

1. Run a fresh portable `GIARD.exe` with no install. The Install page shows "Accept and
   install" and "Run without install" enabled and `C:\Program Files\GIARD`, and does not
   start by itself.
   - Click "Accept and install" and accept UAC. You get `C:\Program Files\GIARD\GIARD.exe`,
     service `GIARD` ("GIARD Service", running), `HKLM\...\Uninstall\GIARD`, and
     `HKCR\.giard`. The app window opens.
2. After an MSI install, start the app from the Start menu. The normal app window opens.
   Run `sc query GIARD` to check the service is RUNNING.
3. Admin: install `GIARDAdmin`. `sc qc GIARD` shows `START_TYPE: DISABLED` and
   `sc query GIARD` shows STOPPED. Admin's own `GIARDAdmin` service runs.
