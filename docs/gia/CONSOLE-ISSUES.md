# Console-side observations from the staging E2E run

Found while running `gia-mgmt-agent` against the staging console (`gia-mgmt-stg`, see
E2E.md). The console repo belongs to another session and was not edited. None of these
broke interop: every job of the run reached the right terminal state in `mgmt_jobs`.

1. **A tampered known job raises no security event** (suggestion, not a spec violation).
   When the agent rejects a job the console knows with `bad_signature` (or `wrong_device`),
   `AgentApiController::report` -> `JobService::applyReport` just stores `rejected`, and
   `AlertService::jobFinished` only fires the generic `job_failed` rule if one exists. The
   security event (`ConsoleAudit::system('mgmt.security', ...)` + `securityEvent`) is raised
   only for unknown job ids. A `bad_signature` on a job the console itself signed means its
   stored payload was altered (DB write) or the key changed, which is at least as serious.
   Reproduce: queue `agent.ping`, rewrite the `action` inside `mgmt_jobs.payload`, keep `sig`
   (E2E.md section 1); the job shows `rejected / bad_signature`, and no `mgmt.security`
   audit row or alert is created. Suggested: in `report()`, when a known job is rejected with
   `bad_signature` / `wrong_device`, also call the same security-event path.

2. **`users[].since` is coerced to 0** (`TelemetryService` `self::n($u['since'] ?? 0)`). The
   agent sends `null` when it does not know the login time (always, currently). Harmless
   while the console does not display it; if it ever does, keep `null` instead of 0
   (1970-01-01).

Nothing else found: enrolment (with nonce), heartbeat `gia_mgmt` injection, delivery of up to
10 jobs per heartbeat, `sent` -> agent states -> terminal, download with the bearer and the
per-job download budget, `file.push` / `software.install` file lookup, telemetry latest +
history (300 s), and the `rejected` path all worked as specified.

3. **Staging: single-file bind mount of `bootstrap/providers.php` goes stale.**
   `gia/staging` compose mounts `../../bootstrap/providers.php:/app/bootstrap/providers.php:ro`.
   When the host file is replaced by rename (git checkout/merge, editors), the container keeps
   the deleted inode: every new `php artisan` fails with `require(/app/bootstrap/providers.php):
   Failed to open stream` while the running web process keeps working. Seen 2026-12-06 after
   the merge that added GiaEnrolServiceProvider (1e5f1b5). Fix: `docker restart gia-mgmt-stg`
   (not done here; the container belongs to the console session), or mount `bootstrap/` as a
   directory. For this run tinker went through `~/code/gia-mgmt/e2e/gia-artisan.php`.
