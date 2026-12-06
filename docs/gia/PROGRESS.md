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
- About dialog line "Managed by GIA Consulting" + link to the exact source commit
  (`build.rs` records `git rev-parse HEAD`, override with `GIA_MGMT_SOURCE_COMMIT`).

## Tests

`CARGO_TARGET_DIR=~/code/gia-mgmt/target cargo test -p gia_mgmt --features standalone`:
65 tests, < 1 s. Covers: repo + console vector files (and an independent regeneration of
all 7 envelopes from the seed), bad sig, tampered payload, unknown kid, replay (incl. §9
re-delivery and state loss), expiry/not-yet-valid boundaries, wrong device, bad version,
every action's accept/reject cases incl. injection strings (`svc; rm -rf /`, `$(id)`, `-rf`,
`../..`, NUL, newline), argv per OS, output capping, timeouts, state perms 0600/0700, single
instance lock, WoL packet bytes and loopback send, sha256/size mismatch refusal (nothing
executed), 3010/1641 -> reboot_required, pause ordering, report retry, spool symlink safety.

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

## Builds

`~/code/gia-mgmt/dist-agent/` (outside the repo), all three rebuilt from 6f3a35c90 with
`--release -p gia_mgmt --features standalone`; Linux/Windows in docker `rust:1.81`
(linux/amd64, mingw-w64 for Windows) via `dist-agent/build-cross.sh`:

```
2e566191efda0ca9249162531dc96c987d4b9d9426b2ea00a2982c0d81223b90  gia-mgmt-agent-linux-x86_64
e6b1cf70bdda63e9ce885dabb25c1c0ee42a8c7a0f4d66ab58aee5f73eb62d1e  gia-mgmt-agent-macos-arm64
2c1514bebb588fd68a8d569e3a18cf41a7a7c8f128cfd4798f11ed848f17f004  gia-mgmt-agent-windows-x86_64.exe
```

Linux: ELF x86-64, glibc (bookworm), 3.0 MB. Windows: PE32+ console, 2.8 MB. macOS: arm64,
2.3 MB. Not signed/notarised. The docker build caches (`target/docker-x86_64`, volume
`gia-cargo-registry`) were deleted afterwards to save disk; the next cross-build refetches.

## Not verified / known gaps

- The full client with `--features gia_mgmt` has NOT been compiled: that needs vcpkg
  native libs (not installed here) and disk was 16-20 GB. Instead `src/gia_mgmt/mod.rs` was
  type-checked (no errors, no warnings) for aarch64-apple-darwin, x86_64-pc-windows-gnu and
  x86_64-unknown-linux-gnu in a throwaway harness (/tmp/gia-glue-check) that stubs the five
  client APIs it calls with their real signatures (`Config::{get_option,get_id,path}`,
  `hbb_common::{get_uuid,throttled_log!}`, `common::{get_api_server,API_LOG_INTERVAL}`,
  `hbbs_http::create_http_client_with_url`, `is_public`, `encode64`). The hook lines in
  upstream files are not compiled. First thing on a build host:
  `cargo check --features gia_mgmt` (and with `flutter`).
- No Windows run at all, and no macOS root run: msg.exe, msi/exe/pkg/dmg installers,
  winget/choco/brew, real power/lock/logoff and the spool hand-off are covered only by argv
  tests. Linux root ran in a container without systemd (see above).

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
2. Run the binaries as root/SYSTEM on test VMs (Windows 11, macOS, a systemd Linux) against
   the staging console: power with countdown, lock, logoff, msg.exe, installs of every
   kind, winget/choco/brew/dnf, the macOS/Linux spool hand-off inside the real client.
3. Console side: accept the `paused` reason and the `poll` hint (PROTOCOL-NOTES 2, 3), or
   tell the agent side to drop them.
