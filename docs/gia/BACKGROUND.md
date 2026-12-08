# Background service: stays online after the window or tray is closed

Goal: after install, the background service is installed, starts at boot/login, and
keeps the device online when the user closes the window or the tray, on every OS,
with as few clicks as the OS allows.

## Root causes (verified on real machines)

1. **macOS agent path.** `src/platform/privileges_scripts/agent.plist` runs
   `/Applications/RustDesk.app/Contents/MacOS/RustDesk --server`. `correct_app_name()`
   rewrote `RustDesk` to the app name, giving `.../MacOS/GIA RD Admin`, but the binary is
   `GIARDAdmin` (`CFBundleExecutable`). The per-user LaunchAgent could never start, so the
   backend only lived inside the GUI and died on quit. The LaunchDaemon
   (`.../MacOS/service`) was fine.
2. **macOS prompt order.** The `install_daemon_tip` card appeared only after screen
   recording, accessibility and input monitoring were all granted
   (`desktop_home_page.dart`). Users who skipped the permissions never installed the
   daemon and agent.
3. **Windows portable.** The `.exe` is the portable wrapper. Unless its name ends in
   `install.exe` it runs portable with no service, so closing it takes the device
   offline. Only the `.msi` installed the service unattended.
4. **Tray "Stop service" (all OSes).** The tray's second item called
   `crate::platform::uninstall_service()`. Users picked it to "close the tray", and the
   service was stopped or uninstalled.

## What changed

These fixes are **not** gated on the `gia_mgmt` feature: the same sources also build the
public GIA RD Setup installers (stock 1.5.3 plus `mgmt-build/gia-bg.patch`, without
`gia_mgmt`), and these sources are only ever built for GIA RD products. Both Dart hooks
check `mainGetCommon('gia-bg') == 'Y'`, which any build with these fixes returns; a build
without them gets `""` and the hooks do nothing. Every edit to an existing file is additive (no
upstream line was modified or removed).

### macOS

- `src/platform/macos.rs`, `correct_app_name()`: before the generic rename, replace
  `/Contents/MacOS/RustDesk<` with `/Contents/MacOS/<exe><`. `<exe>` is
  `NSBundle.mainBundle`'s `CFBundleExecutable`, or the app name without spaces when that
  is empty, missing or `service`. The fallback covers the root `service` binary, which
  `--write-plists` runs from the same bundle's `Contents/MacOS`. Only the agent's
  `ProgramArguments` matches this pattern; the daemon's `.../MacOS/service` and the
  `WorkingDirectory` (`.../MacOS/</string>`) do not.
  Every place that writes the agent plist goes through `correct_app_name`:
  - first install: `is_installed_daemon(true)` → `install.scpt`;
  - silent update: `update.scpt` runs `service --write-plists` → `write_plists()`;
  - root update: the generated script runs `service --write-plists` from the new bundle.
- `desktop_home_page.dart`, `_autoInstallDaemon()`: runs once per GUI process, 2 s after
  the home page's first frame. It calls `mainIsInstalledDaemon(prompt: true)` (the one
  admin-password prompt) when all of these hold:
  - the app is installed in `/Applications`;
  - the app is not outgoing-only and `stop-service` is not set;
  - either the daemon or agent plist is missing, or the agent plist is stale.

  It does not wait for the permission cards. A cancel is not retried in the same process.
  The existing `install_daemon_tip` card stays as the fallback.
- Stale agent: `gia_is_agent_plist_stale()` is exposed as
  `mainGetCommon('gia-mac-agent-stale')`, so no bridge regeneration is needed. It is true
  when `/Library/LaunchAgents/<full name>_server.plist` still names the nonexistent
  `.../MacOS/<app name>`. Machines installed before this fix therefore get the prompt
  once and are repaired.
- In `is_installed_daemon(true)`, the user's agent job is unloaded before the existing
  `launchctl load -w`. A stale, already-loaded agent then picks up the new
  `ProgramArguments` right away instead of at the next login.

### Windows

- `src/core_main.rs`: a launch with no arguments of a client that is not installed is
  treated like the `install.exe` click-setup path, so it opens the install page
  (`--install`). Excluded, and so unchanged:
  - quick-support (`--quick_support`, `-qs-`/`-qs.exe`/`_qs.exe` names,
    `pre-elevate-service=Y`);
  - `--elevate` and `--run-as-system`;
  - outgoing-only clients;
  - any explicit argument (`--noinstall`, `--silent-install`, `--portable-service…`,
    `--cm`, `--tray`, …).

  `disable-installation` still strips `--install` afterwards, exactly as before. This
  lives in Rust rather than the Dart home page because only `core_main` can tell those
  cases apart (Dart never sees `--noinstall` or the quick-support state).
- **Removed on 2026-12-08** (WINDOWS-INSTALL-NAME.md): the page no longer installs by itself,
  and `install_page.dart` is stock again. The user clicks "Accept and install". The gate
  above now uses `gia_is_installed()`, so an installed launch (MSI or `.exe`) opens the
  app. The text below describes the old behaviour.
- `install_page.dart`, `_autoInstall()`: runs once per process after the first frame
  (after the printer-status check, if any). If the path is still the default
  `installInstallPath()`, it starts the install with the page's options: start menu,
  desktop icon, and printer as the page already decided. It skips the
  non-empty-directory confirmation only in that default-path case. "Accept and Install"
  is unchanged and still confirms.
- MSI: unchanged.

### Tray (all OSes)

- `src/tray.rs`: the menu behaves as if `hide-stop-service=Y`, so it only
  offers "Open". Settings > General > Service Start/Stop is unchanged: Admin can still
  stop the service deliberately, and Fleet has settings disabled.

### Linux (checked, nothing else to fix)

- deb `postinst` and the rpm specs run `systemctl enable` and `systemctl start` on the
  unit. The root `--service` starts `--server` per session (`linux.rs`), and `--server`
  starts `--tray`.
- Closing the main window calls `main_on_main_window_close()`, which does nothing on
  Linux. No GUI path kills `--server`. Killing or closing `--tray` does not affect
  `--server`: the next `--server` start simply respawns the tray.
- The tray's "Stop service" was the only GUI action that ran
  `systemctl disable; systemctl stop` (`linux::uninstall_service`). It is now hidden.
- AppImage: stays portable with no service, by design. Use the deb or rpm for managed
  devices.
- Not changed, for the record: `res/rustdesk.service` has no `Restart=`, so a crash of
  the root `--service` is not restarted until reboot. This is unrelated to closing the
  GUI.

### Admin beside the GIA RD client: same ID, different keys (RCOS-33)

GIA RD Admin and the GIA RD client (Fleet or the public Setup, both "GIA RD") on one
machine get the same RustDesk ID, because it is derived from the machine, but each app
has its own config and key pair. hbbs keeps the public key it saw last. A client whose
`key_confirmed` is still true never sends `RegisterPk` again, so the web client fails with
"bad SignedId signature".

- **Key re-registration, all OSes (`src/gia_bg.rs`, hook in `server.rs`).** Just before
  `RendezvousMediator::start_all()` in `start_server(true)`, the registering process
  compares LocalConfig `gia-key-reg-build` with `VERSION BUILD_DATE`. That process is the
  Windows service's `--server` (SYSTEM config), the macOS/Linux per-session `--server`, or a
  portable run. On the first start of a new build it calls `Config::set_key_confirmed(false)`
  (which also clears `keys_confirmed`) and stores the marker, so the next registration
  sends `RegisterPk` with this app's key.
  - On macOS/Linux this runs after `wait_initial_config_sync()`, so root's
    `key_confirmed = true` can't overwrite it. The watch loop then syncs the reset back to
    root.
  - The marker is in LocalConfig because neither `--import-config` (Windows install) nor
    the root sync copies it.
- **macOS sibling cleanup (Admin only).** `is_installed_daemon(true)` passes
  `install.scpt` a 4th argument. For an app name containing "Admin", that argument lists
  `/Library/LaunchDaemons/com.carriez.<sibling>_service.plist` and
  `/Library/LaunchAgents/com.carriez.<sibling>_server.plist`, with "GIA RD Admin" → "GIA RD".
  In the same admin prompt the script boots out (system and the user's gui domain),
  unloads and removes each plist that exists. The other app's bundle stays.
  - The script is rdgen's `.github/patches/macsvc/install.scpt` (rdgen `f12a85d`). The
    client's `install.scpt` and `uninstall.scpt` are now byte-identical copies, so
    `giaMacService.py` reports "already fixed".
  - The Setup build gets the quoted scripts through `gia-bg.patch`. Without them, its
    daemon install wrote a file named `com.carriez.GIA`.
- **Windows sibling cleanup (Admin only).** Inside the already elevated `install_me`
  script, it runs `sc query "<sibling>" && sc stop` and then `sc config "<sibling>" start= disabled`,
  with `GIARDAdmin` → `GIARD`. Nothing is uninstalled.
  The Admin **MSI** does the same (8 Dec 2026): `res/msi/preprocess.py` defines `GiaSibling`
  (Admin builds only), and `RustDesk.wxs` then schedules the deferred, elevated custom action
  `GiaStopDisableSibling` (`CustomActions.cpp`) before `CreateStartService` on install, upgrade
  and repair, never on uninstall. It stops the sibling service and sets it to Disabled through
  the SCM API; a missing service is logged and ignored. Fleet and Setup MSIs get no define,
  so their MSI tables are unchanged.
- **Linux.** Documented only: deb/rpm `postinst` can't know about the other package. To
  keep Admin's key, stop the client's service by hand:
  find its unit with `systemctl list-unit-files | grep -i -e gia -e rustdesk`, then run
  `sudo systemctl disable --now <unit>`.

## What the user still sees

- **macOS:** one admin-password prompt ("… wants to install daemon and agent") about 2 s
  after the first launch of the app from `/Applications`. Machines that already have the
  old broken agent plist see it once more after updating. If cancelled, it is asked again
  at the next launch, and the card offers it meanwhile. Screen-recording, accessibility
  and input-monitoring permissions are still needed for remote control, but the device
  is online without them.
- **Windows:** the first run of the `.exe` shows the install page. Since 2026-12-08
  the user clicks "Accept and install", followed by the UAC prompt (WINDOWS-INSTALL-NAME.md). If UAC is declined or the install
  fails, the window closes. Stock `install_me` exits the process on any outcome, so
  leaving the page usable would need new state in the shared install path; this is a
  known limit. Running the `.exe` again retries. `--noinstall` still runs portable.
- **Linux:** nothing new. deb and rpm already installed and started the service.
- **All OSes:** the tray menu only has "Open".

## How to verify

macOS (installed in `/Applications`):

```sh
plutil -p /Library/LaunchAgents/*_server.plist | grep -A2 ProgramArguments  # .../MacOS/GIARDAdmin
ls -l "/Applications/GIA RD Admin.app/Contents/MacOS/"                      # that file exists
launchctl list | grep _server                                               # PID column is a number
pgrep -fl -- '--server'
```

Quit the app (Cmd-Q). `pgrep -fl -- '--server'` still lists the agent, and the device stays
online in the console. Log out and in, or reboot: the agent starts again.

Windows: rename nothing and run the downloaded `.exe`. Click "Accept and install" on the
install page, then accept UAC. Afterwards:

```powershell
Get-Service | Where-Object DisplayName -like 'GIA RD*'   # Running, StartType Automatic
```

Close the window and the tray: the device stays online. `GIARD.exe --noinstall` still runs
portable.

Linux (deb/rpm): `systemctl is-enabled <app>` and `systemctl is-active <app>`. Close the
window and the tray: `pgrep -fa -- '--server'` still lists the process.

Tray, all OSes: the menu shows only "Open".

Unit tests: `cargo test --features flutter --lib gia_agent_exe` (agent rewrite,
`service` fallback, daemon plist untouched).

## Known limits / not done here

- RCOS-33: whichever app registers last owns the shared ID's key. Cleanup runs only in
  Admin installs. It runs on macOS only when the Admin daemon install prompt runs (first
  install, missing or stale plists), and on Windows only during the `.exe` install (not the
  MSI or `update_me`). A GIA RD client installed or started after Admin re-registers its
  own key and takes the ID back.
- RCOS-33, macOS/Linux: if the initial config sync from root times out and root's config
  (with `key_confirmed = true`) arrives only after the reset, that start skips
  `RegisterPk`. This is rare; the next new build resets again.
- The Windows sibling commands and `windows.rs` were not compiled here (no msvc target).

- `update.scpt`'s `kill_others` uses `pgrep -x 'RustDesk'`, which `correct_app_name`
  turns into `pgrep -x 'GIA RD Admin'` and never matches `GIARDAdmin`. It has the same
  exe-name mismatch, but it does not affect staying online; it is left for a separate
  change.
- Windows auto-install could not be compiled here (no `x86_64-pc-windows-msvc` target);
  it was reviewed by hand against `core_main`'s existing quick-support logic.

See also NETWORK-HIDE.md: network settings are Admin-only (same `src/gia_bg.rs`, also in
`gia-bg.patch`).
