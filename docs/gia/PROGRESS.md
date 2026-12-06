# Agent progress (GIA RD remote management, client side)

Branch `gia-mgmt`. Wire contract: `mgmt-protocol.md` (incl. §9). Deviations/proposals:
`PROTOCOL-NOTES.md`. Process/privilege design: `PRIVILEGE.md`. Upstream edits: `UPSTREAM-EDITS.md`.

## Done

- `libs/gia_mgmt` crate (Rust 1.81, deps already in the lock except ed25519-dalek 2.2 /
  ed25519 2.2 and, for `standalone` only, ureq 2.12):
  - `envelope`: kid, Ed25519 `verify_strict` over raw payload bytes, §2 order, key rotation
    (comma-separated `GIA_MGMT_PUBKEY`).
  - `params`: every §6 action, strict validation (see PROTOCOL-NOTES 7).
  - `argv`: fixed argv per OS (pure, tested on any host); `exec`: no shell, timeout kills the
    process group (Unix) / tree (Windows), output capped to the last 64 KiB. Design choice:
    one `Executor` trait with a single `SystemExecutor` whose few OS differences are `cfg`
    blocks (raw_arg + CREATE_NO_WINDOW + taskkill on Windows, process groups on Unix); the
    per-OS behaviour lives in the pure `argv` builders keyed by `Os`, so every OS's command
    lines are unit-tested on every host. Tests use mock executors.
  - `agent`: enrolment with nonce, §9 re-delivery, persistent seen set, received ->
    running/downloading/verifying/installing -> terminal, worker thread per job, installs
    serialised, retries of undelivered reports, interrupted-job recovery, pause (inline,
    reply order), poll hint.
  - `state` (0600 / icacls SYSTEM+Admins, atomic write, single-instance lock), `audit`
    (JSON lines, §7 path with fallback), `telemetry` (§5 fields), `wol`, `spool`
    (macOS/Linux user -> root hand-off), `runner` (control thread for the client).
  - Actions P1: ping, status.refresh, power.restart/shutdown, session.lock/logoff,
    user.message, wol.send, agent.pause. P2: logs.query, proc.list/kill, svc.list/control,
    software.list, net.info, script.run, file.push/pull, software.install msi/exe/pkg/deb/rpm
    with progress. P3: dmg install, pkgmgr winget/choco/brew/apt/dnf, software.uninstall
    recipes, fast-poll hint (agent side).
  - `gia-mgmt-agent` binary (feature `standalone`): heartbeat body identical to the client's
    (`id, uuid, ver, modified_at`), `/api/sysinfo` introduction (same fields as
    `crate::get_sysinfo`) at start and on `sysinfo` in the reply, `--once` (polls while jobs
    keep coming), `--pause on|off`.
  - `tests/mock_console.py`: TEST-ONLY mock API signing with the 0x42 seed (python
    `cryptography`), used for the end-to-end runs below.
- Client glue `src/gia_mgmt/mod.rs` + hooks (UPSTREAM-EDITS.md): Windows agent in the
  SYSTEM `--server`; macOS/Linux agent in the root service fed through the spool.
- Headless Linux (2026-12-07, live finding on Ubuntu 24.04 server): with nobody logged in
  only the root `--service` runs, no `--server`, so no heartbeat and no job delivery. The
  root service now sends the heartbeat itself while no `--server` descending from it is
  alive (`/proc` scan every 3 s, resumes 30 s after the last one is gone, 30 s grace at
  start), feeding `gia_mgmt` into the agent thread; sysinfo on request. Linux only, no
  upstream file touched. Design and overlap argument: PRIVILEGE.md "Headless Linux".
  Tests: 3 unit tests (`headless.rs`); full crate `cargo check`/`clippy --features
  gia_mgmt,linux-pkg-config` on linux/arm64 (docker `rust:1.81`), stock check too; real
  client binary run headless -> login -> logout against staging (E2E.md section 6).
- About dialog line "Managed by GIA Consulting" + link to the exact source commit
  (`build.rs` records `git rev-parse HEAD`, override with `GIA_MGMT_SOURCE_COMMIT`).

## Tests

`CARGO_TARGET_DIR=~/code/gia-mgmt/target cargo test -p gia_mgmt --features standalone`:
66 tests, < 1 s. Covers: repo + console vector files (and an independent regeneration of
all 7 envelopes from the seed), bad sig, tampered payload, unknown kid, replay (incl. §9
re-delivery and state loss), expiry/not-yet-valid boundaries, wrong device, bad version,
every action's accept/reject cases incl. injection strings (`svc; rm -rf /`, `$(id)`, `-rf`,
`../..`, NUL, newline), argv per OS, output capping, timeouts, state perms 0600/0700, single
instance lock, WoL packet bytes and loopback send, sha256/size mismatch refusal (nothing
executed), 3010/1641 -> reboot_required, pause ordering, report retry, spool symlink safety,
critical-process refusal, restart-recovery audit, macOS hardware-port MAC parsing.

End-to-end (macOS arm64, unprivileged, mock console): enrol, 18 jobs over two runs: ping,
status.refresh, wol, zsh script (exit 3 -> failed/exit_code), file.push ok and with a bad
sha256 (failed/sha256_mismatch, no file written), file.pull upload, proc.list, svc.list,
net.info, logs.query unified, software.list, tampered (bad_signature), injection
(bad_params), wrong device, pause/unpause with a job rejected `paused` in between, proc.kill
of pid 1 refused. Telemetry posted with gateway, DNS, NICs, disks, users.

## Staging E2E (real console, 2026-12-06) — see E2E.md

Against the real staging console (`gia-mgmt-stg`, 127.0.0.1:18480, jobs created via its
`JobService` in tinker, console files untouched):
- macOS arm64 (this Mac, unprivileged, device 900000001): sysinfo introduction, enrolment,
  telemetry, 11 jobs all `succeeded` (ping, status.refresh, user.message, proc.list,
  svc.list, logs.query, software.list, net.info, zsh script "hi", file.push, wol.send) and a
  tampered job `rejected/bad_signature`. No power/lock/logoff on this Mac.
- Linux x86_64 in debian:12 as root (device 900000002): the above plus software.install of a
  dummy .deb (installed, then software.uninstall), pkgmgr apt (real `hello` package and a
  missing one, exit 100), proc.kill pid 1 refused, logoff `no_user`, remote and local pause,
  kill-mid-job recovery (`failed/interrupted`), and power.restart/shutdown, session.lock and
  svc.control against argv-recording stubs (no systemd in the container).
- Agent bugs found and fixed: macOS MACs wrong in telemetry (default-net offset bug +
  macOS 27 redaction; now from `networksetup`), missing program reported as exit 127
  instead of `spawn_failed` (posix_spawn under emulation), restart recovery not audited.
- Console observations: CONSOLE-ISSUES.md (tampered known job raises no security event;
  `users[].since` null -> 0). No interop break on the console side.

## Staging E2E, round 2 (2026-12-06): Windows and real systemd — see E2E.md 3-5

- Windows 11 Pro VM (giard-win-build) as SYSTEM via a scheduled task, device 900000003: enrol,
  telemetry (elevated, SYSTEM, disk, MAC, pending_reboot correct), 45 jobs. Pass: ping,
  status.refresh, proc.list, proc.kill, svc.list, svc.control (Spooler restart, W32Time
  start/stop, unknown service fails cleanly), logs.query system/application/security,
  software.list (detects MSI product code), net.info, script.run powershell + cmd (as
  SYSTEM), file.push, file.pull, wol.send, tampered job rejected, pause/unpause,
  power.restart/shutdown with delay 600 (real shutdown.exe, aborted with `shutdown /a`),
  software.install msi (7-Zip) + uninstall by product code, exe `/S` + uninstall_cmd,
  1641 -> reboot_required, winget install/uninstall 7zip.7zip; user.message / lock / logoff
  -> `no_user` (nobody logged on). One real restart (msiexec `REBOOT=Force` overrode
  `/norestart`): agent resumed at boot, no re-run, boot_time moved. Everything removed after.
- Linux aarch64 under systemd (privileged container), device 900000004: agent as a systemd
  unit; svc.list/svc.control on a dummy unit, journal logs, wall, lock + logoff of a real
  logind session, .deb install/uninstall, apt hello, WoL, real `shutdown -r now` /
  `shutdown -h now` (container restarted; agent back, no replay; job ends
  `failed/interrupted` because a container keeps the host boot time), delayed restart
  reported then cancelled with `shutdown -c`.
- macOS root: not run (sudo needs a password); differences in PRIVILEGE.md, manual steps in
  E2E.md section 5.
- Agent bugs fixed: proc.kill could target critical processes (lsass reached
  TerminateProcess); message/lock reported success with nobody logged in; LockWorkStation
  from session 0 failed with access denied (now `no_user` when no session); winget under
  SYSTEM failed on the msstore source (now `--source winget`).
- Staging note: `php artisan` broke in `gia-mgmt-stg` (stale single-file bind mount of
  bootstrap/providers.php); worked around with `e2e/gia-artisan.php`, see CONSOLE-ISSUES 3.

## Builds

`~/code/gia-mgmt/dist-agent/` (outside the repo), code as of 5d21a991f,
`--release -p gia_mgmt --features standalone`. Linux x86_64 / Windows: docker `rust:1.81`
linux/amd64 + mingw (`build-cross.sh`); Linux aarch64: docker `rust:1.81` linux/arm64
(`build-arm64.sh`); macOS arm64: native.

```
02491402295da6603073048f747e7fd2491a9d323e99e10169930859594a94dd  gia-mgmt-agent-linux-aarch64
b7e09cc91aa6eb78c6bc0e04a7a1e56a24f3382a7a29be0ab60f38ee51cfecc3  gia-mgmt-agent-linux-x86_64
a5ba5cfbadfa4ffbea7d2e9b4ec71cea7e6e1df52aa291e00a6a8dc70080e784  gia-mgmt-agent-macos-arm64
df1063ca085995588a6af505d186c709924bbfba0d27eb976f8909ed46557931  gia-mgmt-agent-windows-x86_64.exe
```

Not signed/notarised. Docker build caches are deleted after each build to save disk.

## Not verified / known gaps

- Update 2026-12-07: the full client (`--features gia_mgmt,linux-pkg-config`, no flutter)
  now compiles, passes clippy without findings in the glue, and ran on Linux arm64 (E2E.md
  section 6). Still not compiled with `flutter`, nor for Windows/macOS. Earlier note:
- The full client with `--features gia_mgmt` had NOT been compiled: that needs vcpkg
  native libs (not installed here) and disk was 16-20 GB. Instead `src/gia_mgmt/mod.rs` was
  type-checked (no errors, no warnings) for aarch64-apple-darwin, x86_64-pc-windows-gnu and
  x86_64-unknown-linux-gnu in a throwaway harness (/tmp/gia-glue-check) that stubs the five
  client APIs it calls with their real signatures (`Config::{get_option,get_id,path}`,
  `hbb_common::{get_uuid,throttled_log!}`, `common::{get_api_server,API_LOG_INTERVAL}`,
  `hbbs_http::create_http_client_with_url`, `is_public`, `encode64`). The hook lines in
  upstream files are not compiled. First thing on a build host:
  `cargo check --features gia_mgmt` (and with `flutter`).
- No macOS root run (pkg/dmg installers, brew, launchctl, real power/logoff, dialogs as
  root); no Windows run with a logged-on user (msg.exe delivery, LockWorkStation, logoff of
  a real session); no choco/dnf/rpm; the spool hand-off and the agent inside the real client
  (`--features gia_mgmt`) are untested.

## Binaries (`~/code/gia-mgmt/dist-agent/`, not committed; SHA256SUMS alongside)

- `gia-mgmt-agent-macos-arm64`: native `cargo build --locked --release`.
- `gia-mgmt-agent-linux-x86_64` (glibc, needs >= Debian 12-era glibc) and
  `gia-mgmt-agent-windows-x86_64.exe` (mingw): `dist-agent/build-cross.sh` inside
  `rust:1.81` (linux/amd64), repo mounted read-only, target dir
  `~/code/gia-mgmt/target/docker-x86_64`. Command:
  `docker run --rm --platform linux/amd64 -v "$PWD":/src:ro -v ~/code/gia-mgmt/target/docker-x86_64:/target -v ~/code/gia-mgmt/dist-agent:/out -v gia-cargo-registry:/usr/local/cargo/registry -e GIA_MGMT_SOURCE_COMMIT=$(git rev-parse HEAD) rust:1.81 sh /out/build-cross.sh`
- Linux binary run as root in that container against the mock console: enrolment, ping
  (`elevated: true`, `agent_user: root`), bash script (uid=0), file.push, software.list
  (dpkg), net.info, telemetry. Windows binary not executed yet (no Windows host used).

## Next

1. On a build host with vcpkg: `cargo check --features gia_mgmt` and
   `--features gia_mgmt,flutter`; fix anything the hook lines reveal.
2. macOS as root on a test Mac (E2E.md section 5), and Windows with a user logged on
   (msg.exe, lock, logoff, power countdown), against the staging console.
3. The real client with `--features gia_mgmt` on each OS: SYSTEM `--server` agent on
   Windows, spool hand-off to the root service on macOS/Linux.
4. Console side: accept the `paused` reason and the `poll` hint (PROTOCOL-NOTES 2, 3), or
   tell the agent side to drop them.
