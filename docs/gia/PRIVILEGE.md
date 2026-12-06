# Which process sends the heartbeat, and where the agent runs

Source inspection of RustDesk 1.5.3 (this fork), plus the design the `gia_mgmt` glue uses.
Not yet measured on live installs (see PROGRESS.md, "Not verified").

## Call chain

`--server` -> `core_main.rs` -> `crate::start_server(true, false)` (src/server.rs) ->
`RendezvousMediator::start_all()` (src/rendezvous_mediator.rs) -> `hbbs_http::sync::start()` ->
`start_hbbs_sync_async()` (src/hbbs_http/sync.rs), a current-thread Tokio runtime on its own
thread that POSTs `/api/heartbeat` every 15 s (3 s while connections are active). So the
heartbeat (and the `gia_mgmt` key in its reply) always arrives in the `--server` process.
Exception with `gia_mgmt` on headless Linux: see "Headless Linux" below.

## Per OS

| OS | `--server` (heartbeat) runs as | privileged process | agent runs in |
|---|---|---|---|
| Windows (installed) | LocalSystem, in the active console session | same | `--server`, in process |
| Windows (portable / unelevated) | the logged-in user | none | nowhere (management off) |
| macOS | the logged-in user (LaunchAgent `agent.plist`; LoginWindow context before login) | `service` binary, root (LaunchDaemon `daemon.plist`) | root `service` |
| Linux | the desktop session user (root only as greeter fallback) | `rustdesk --service`, root (systemd `res/rustdesk.service`) | root `--service` |

- Windows: the service (`--service`, LocalSystem, session 0) starts `--server` in the console
  session with a SYSTEM token through `launch_server` / `launch_privileged_process`
  (src/platform/windows.rs). The glue checks the process token (`TokenElevation` /
  LocalSystem SID) and starts the agent only when elevated; a portable or manually started
  unelevated client never runs it and logs that once.
- macOS: `start_os_service` (src/platform/macos.rs) runs in the root `service` binary
  (src/service.rs) and blocks in `ipc::start("_service")`. `--server` is a per-user
  LaunchAgent. Config (`Config`, `Config2`, i.e. id and `api-server`) is synced from the user
  server into the root service by `sync_and_watch_config_dir` (src/server.rs), so the root
  side knows the same id and API server.
- Linux: `start_os_service` (src/platform/linux.rs) is the root systemd service; it spawns
  `--server` as the seat0 session user via `run_as_user`, falling back to a root `--server`
  at a greeter. Config is synced the same way as on macOS.

## Hand-off on macOS and Linux

Because the heartbeat lands in an unprivileged process there, the glue splits the work:

1. Root service: a hook at the top of `start_os_service` calls
   `gia_mgmt::start_service_agent()`, which creates the drop directory
   `/var/run/gia-rd-mgmt` (macOS) or `/run/gia-rd-mgmt` (Linux), root-owned, mode `1733`
   (anyone may create a file, only root may list or read, sticky), and starts the agent's
   control thread. That thread drains the directory every 2 s, runs the 60 s telemetry tick,
   and does all HTTP itself (enrol, reports, telemetry, downloads) with the bearer token kept
   in the root-only state file.
2. User `--server`: the sync.rs hook passes the reply's `gia_mgmt` value to
   `gia_mgmt::on_heartbeat`, which writes it (0600, temp name then rename) into that
   directory only if the directory is a real directory owned by uid 0. Nothing else
   happens in the user process; it never sees the token.

Security of the drop directory: its contents are untrusted. Every job is still verified by
the root agent (Ed25519 signature, device id/uuid binding, expiry, seen set), so a local
user writing there can only re-deliver genuine jobs (which the seen set de-duplicates) or
set `enroll: 1`, which costs at most one `/api/mgmt/enroll` call per 60 s that the console
answers `already_enrolled`. Symlinks, non-regular and oversized (>16 MiB) files are deleted
unread (`O_NOFOLLOW`); at most 20 files are processed per drain.

Known limits (documented, not fixed):
- Windows: the service relaunches `--server` (and with it the agent) when the console
  session changes (logon, logoff, fast user switching). A job running at that moment is
  reported `failed` / `interrupted` after the restart, although a child it started (e.g.
  msiexec) may still finish. `session.logoff` is reported `succeeded` in that case, since
  the restart is its expected effect. Avoid scheduling installs while users log on/off.
- On macOS/Linux the logged-in user's `--server` process receives the job payloads in
  plain text, including `script.run` content, before handing them on. It cannot alter or
  forge them, but it can read or drop them. Do not put secrets in scripts.
- If the root service is not running (portable runs), there is no agent.

## Headless Linux (no `--server`)

Found live (2026-12-07, Ubuntu 24.04 server, no display manager): after a reboot with nobody
logged in only the root `--service` runs. The service spawns `--server` only for a logind
session, so no heartbeat was sent and queued jobs never arrived (telemetry still flowed,
the agent posts it itself). An SSH login created a session, `--server` started, the job ran.

Fix (feature `gia_mgmt`, Linux only; `src/gia_mgmt/headless.rs`, rules in
`libs/gia_mgmt/src/headless.rs`): the root service sends the heartbeat itself while no
`--server` runs.

- Same as `hbbs_http::sync`: URL (`<api>/api/heartbeat`, nothing for public/empty API
  servers, nothing while `stop-service`), body `id, uuid, ver, modified_at` (no `conns`; the
  service has no connections), 15 s interval, HTTP through `crate::post_request` (same
  proxy, TLS and TCP-proxy fallback). Sysinfo: uploaded on the first own heartbeat, again
  when the reply carries `sysinfo` or the username changes, retried after 120 s on failure;
  body = `crate::get_sysinfo()` plus the same preset fields sync.rs adds.
- The reply's `gia_mgmt` goes into the agent's control-thread channel, the same thread that
  drains the spool. `strategy`, `disconnect` and `modified_at` are ignored, and
  `strategy_timestamp` is never written, so `--server` still applies a pending strategy
  when it starts.
- Liveness signal: every 3 s the service scans `/proc` for a process whose argv[1] is
  `--server` and that descends from the service's own pid (directly, or through the
  `sudo`/`env` that `run_as_user` uses). Only the service spawns those, so a local user
  cannot fake one to silence the service. Every such process runs the client's heartbeat
  loop. No marker file, no new upstream hook.
- Hand-over: while such a process is alive the service sends nothing. It resumes only after
  none was seen for 2 intervals (30 s), so a `--server` restart (display change, session
  switch) does not let it slip in. The same 30 s grace applies after the service starts,
  because it spawns `--server` right after starting the agent.
- Overlap: the only window is a `--server` started just after the service sent (its first
  heartbeat follows about 3 s later). The console may then put the same job into both
  replies. That cannot execute it twice: both replies are handled one after the other on the
  single agent thread, and a job id is recorded in the persistent seen set (saved to disk
  before the job starts; not run if the save fails) before the next reply is looked at. A
  repeat only re-sends the job's latest report.

Known limits: a strategy pushed while the machine is headless is applied only once
`--server` runs. The fast-poll hint is not honoured by the service heartbeat either (same
fixed 15 s as the client). Windows and macOS are unchanged (`#[cfg(target_os = "linux")]`).

## macOS as root vs. the unprivileged test run

Only the unprivileged path was run on macOS (E2E.md section 1; section 5 lists the manual
root steps). In the real client the agent runs as root in the `service` LaunchDaemon; as root:
- audit goes to `/var/log/gia-rd-mgmt.log` (unprivileged: falls back to the state dir);
- `user.message` runs `launchctl asuser <console uid> /usr/bin/sudo -n -u #<uid> -- osascript ...`
  so the dialog appears in the console user's GUI session as that user (unprivileged: plain
  osascript in the caller's own session);
- `script.run` with `run_as: user` drops to the console user via sudo from a `/tmp` directory
  chowned to them; `run_as: system` (default) runs as root;
- `pkgmgr` brew runs as the Homebrew prefix owner (`sudo -n -H -u <owner>`; brew refuses root);
- installers (`installer -pkg`, dmg + `ditto` into /Applications), `launchctl kickstart/kill
  system/<label>`, `launchctl bootout user/<uid>` (logoff) and `/sbin/shutdown` need root and
  fail with permission errors in the unprivileged run;
- telemetry `elevated: true`, `agent_user: root`; MACs come from `networksetup` either way
  (getifaddrs is redacted for unprivileged processes on macOS 27 and misread by default-net).

## Reported privilege

Telemetry `elevated` is `geteuid() == 0` on Unix and the process token's elevation (or
LocalSystem) on Windows, measured in the process that runs the agent. `agent_user` is
`root`, `SYSTEM`, or the account name.

## Local kill switch

Two switches stop all non-informational jobs (ping, status.refresh and pause still answer):
- remote: the `agent.pause` action (stored in the state file);
- local: a file `gia_mgmt.pause` in the agent's state directory
  (`<config dir>/gia_mgmt/`, root/Administrators only). The standalone binary toggles it
  with `gia-mgmt-agent --state DIR --pause on|off`. The local switch wins: a remote
  unpause cannot clear it. (A `--gia-mgmt-pause` flag in the client would need another hook
  in `core_main.rs`; creating the file is the supported way.)
- build time: no `GIA_MGMT_PUBKEY`, or `GIA_MGMT_ENABLED=0`, compiles the agent inert.
