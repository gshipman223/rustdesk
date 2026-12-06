# Protocol v1 observations

## Resolved by spec §9 (kept for history)

- An enrolled token whose response is lost cannot be retrieved. The console holds its hash and the documented recovery requires an admin reset. (§9: nonce-based rotation within 15 min.)
- A lost received report can cause a retry to be rejected as replay while the first execution is still running. The precedence of those reports is unspecified. (§9: re-post latest state; terminal is final.)

## Still open, and what the agent does meanwhile

1. **Rejection without a job id.** §3 requires a `job_id` on every report. A payload that
   is not base64/JSON, or whose `job_id` is not a ULID, yields no id. The agent then only
   writes its local audit line. For a bad signature it reports the payload's `job_id` if
   it is a well-formed ULID; that id is untrusted, so the console should log it as a
   security event and, per §9, never let it override a terminal state. Side effect: an
   on-path attacker who can rewrite heartbeat replies could make a queued job show
   `rejected` (a denial of service it could also cause by dropping the job).
2. **Pause precedence.** §7 calls pause local, §6 lets a job set it. The agent keeps both:
   a remote flag (`agent.pause`, state file) and a local file `gia_mgmt.pause` in the
   state dir. Paused if either is set; a remote unpause cannot clear the local file.
   While paused only `agent.ping`, `status.refresh` and `agent.pause` run; anything else is
   `rejected` with reason **`paused`**, a code not listed in §2. Proposed: add it.
   `agent.pause` is applied in reply order, before later jobs in the same reply.
3. **Fast-poll hint (P3).** Undefined in the contract. Proposed, and implemented on the
   agent side: `gia_mgmt.poll` = integer seconds, clamped to 3..15, valid for 120 s after the
   reply that carried it. The standalone agent honours it. The RustDesk client's heartbeat
   cadence is fixed in `hbbs_http/sync.rs` (15 s idle, 3 s with connections) and honouring
   the hint there needs another upstream hook, not added (would change existing timing).
4. **Jobs before enrolment.** The agent ignores jobs (does not mark them seen) until it has
   a token, since it cannot report. They are processed on the first heartbeat after
   enrolment while still valid.
5. **Interrupted jobs.** On start, any job whose last state is non-terminal becomes
   `failed` with reason `interrupted`, except `power.*` jobs followed by a newer boot time,
   which become `succeeded`. Undelivered reports are retried with each telemetry tick
   (max 10 per tick) until the seen entry is pruned (expires_at + 1 day).
6. **Reason codes.** Rejections use the §2 codes plus `paused`. Terminal `failed`/`timed_out`
   reports use: `exit_code`, `timeout`, `spawn_failed`, `sha256_mismatch`, `size_mismatch`,
   `download_failed`, `upload_failed`, `too_large`, `not_a_file`, `not_found`,
   `name_mismatch`, `refused`, `kill_failed`, `no_user`, `notify_failed`, `lock_failed`,
   `send_failed`, `unsupported`, `manager_missing`, `empty_dmg`, `io`, `interrupted`.
   Details go in `output`. Proposed: list these in §3 so the console can localise them.
7. **Validation stricter than §6** (both sides should agree):
   - unknown keys in `params` are refused (`bad_params`); `params: null` equals `{}`;
   - `pkgmgr.*` `id`: the §6 regex, plus no `..`, no leading `.` or `/`, no trailing `/`
     (apt treats a path-like id as a local .deb file);
   - `svc.control` `name` and `logs.query` `unit` must not start with `-`;
   - paths (`dest_path`, `path`): absolute, no `.`/`..` components, no control chars;
     Windows needs a drive letter, UNC paths and `* ? " < > |` and ADS `:` are refused;
   - `url_path` must start with `/api/mgmt/download/`, charset `[A-Za-z0-9/._-]`, no `..`/`//`;
   - `script.run`: content 1 byte..1 MiB; `interpreter` must exist on that OS
     (powershell/cmd on Windows, bash/zsh/sh elsewhere); `sha256` checked at validation;
   - `software.install` `filename`: `[A-Za-z0-9._()+ -]{1,128}`, no leading `.`/`-`, extension
     must match `kind`; `kind` must match the OS (msi/exe Windows, pkg/dmg macOS, deb/rpm Linux);
     `args` charset `[A-Za-z0-9 _.,:=/\\"'@+\-{}()#~]`, max 1024, balanced quotes;
   - `software.uninstall` recipes: msi -> `product_code` `{GUID}`; exe -> `uninstall_cmd`
     whose program is an absolute `.exe` path, rest as `args`; pkg -> `pkg_id` (+ optional
     `app_path`); dmg -> `app_path` = `/Applications/<name>.app`; deb/rpm -> `pkg_id` (a
     package name). Exactly one recipe key except pkg.
   - `user.message` `message` must not be blank; texts refuse control chars except `\n`,`\t`.
8. **Telemetry gaps.** `users[].since` is always `null` (`who`/`quser` print localised
   dates). `nics` lists interfaces with an IPv4, a routable IPv6 or a burned-in MAC.
9. **Platform limits.** Unix `shutdown` takes whole minutes, so power delays round up to the
   next minute there (Windows uses seconds); `force` only applies on Windows.
   `script.run` with `run_as: user` is refused on Windows (`unsupported`). macOS
   `software.uninstall` of a pkg only forgets the receipt (and removes `app_path` if given);
   it never deletes loose files listed in the receipt. `user.message` on Windows uses
   `msg.exe`, absent on Home editions (`notify_failed`).
10. **Unknown reply version.** A `gia_mgmt` object whose `v` is not 1 is ignored entirely.
11. **Found in the staging E2E runs (E2E.md).**
    - `no_user`: `user.message` and `session.lock` now fail with reason `no_user` when nobody
      is logged in (`msg.exe *` and `wall` exit 0 with no audience, so "shown" was a lie).
      (`no_user` is already in the list of note 6.)
    - `proc.kill` refuses critical processes by name (Windows: System, Registry, smss, csrss,
      wininit, winlogon, services, lsass, lsaiso, svchost, Memory Compression; Unix: init,
      systemd, launchd, kernel_task), as well as pid <= 4 and the agent: reason `refused`.
      The console could hide these from the kill button.
    - `software.install` `args` can defeat the agent's `/norestart`: MSI `REBOOT=Force` under
      `/qn` restarts the machine at once (exit 1641, reported `reboot_required` just before).
      The console should warn on, or refuse, `REBOOT=Force` in package args.
    - `logs.query` entry `time` is an epoch number on Linux (journal) but a string on Windows
      (RFC 3339 from Get-WinEvent) and macOS (`log show` local time). The console renders both;
      the contract should pick one (proposal: epoch seconds).
    - Power with `delay: 0` on Linux usually stops the agent before it reports; the restarted
      agent then reports `succeeded` if the boot time moved past the job start, otherwise
      `failed/interrupted` (seen in a container, which shares the host's boot time).
    - winget is always called with `--source winget`: the `msstore` source fails certificate
      pinning for SYSTEM (0x8A15005E).
