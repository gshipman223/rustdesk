# Manage UI issues found by the real-click E2E run (staging)

> **Status (2026-12-07):** #1-#4 are fixed on console branch `gia-mgmt` in `cd3d4c7`
> (MANIFEST `3f10d1a`, pushed at `34f0126`). Verified by `tests/Feature/Mgmt/UiIssuesTest.php`, the full suite
> (1252 passed) and staging screenshots. Not deployed to production yet.

Found on 2026-12-07 (AEDT) while clicking through the console's Manage UI in headless Chromium
(Playwright) against the STAGING console `gia-mgmt-stg` (`http://127.0.0.1:18480`, console
branch `gia-mgmt` at 17cbb69, clean working tree), with two real agents:

- device 8 / `900000011` `gia-e2eui-deb`: debian:12 with systemd as PID 1 (privileged container on
  the Mac), `gia-mgmt-agent-linux-aarch64` (sha256 02491402...), root, a real logind session.
- device 9 / `900000010` `GIARD-WIN-BUILD`: Windows 11 VM 192.168.0.76, agent
  `gia-mgmt-agent-windows-x86_64.exe` (sha256 df1063ca...) as SYSTEM, nobody logged on.

Full run, per-button results and screenshots: `~/code/gia-mgmt/e2e-ui/REPORT.md`
(screenshots in `~/code/gia-mgmt/e2e-ui/shots/`). The console repo belongs to another
session and was not edited; everything below is for that session to fix.

Every button reached the agent and back. 60 of 62 checks passed; the 2 failures are both
issue 1 (alert mail). The rest are display bugs and rough edges.

## 1. Alert emails are silently not sent when SMTP is off (HIGH)

**FIXED in console `cd3d4c7`**: mail-off banner on `/mgmt/alerts`, "not sent (mail off)" in history, one
`Log::warning` a day, OPERATOR-GUIDE updated. The env fallback stays off by design; the staging-compose
suggestion was **not** applied (`MGMT_MAIL_ENV_FALLBACK=true` stays an explicit opt-in).

Since console commit 2fde704 ("alerts only via CortenDesk mail settings"), `config/mgmt.php` has
`'use_env_mailer_when_smtp_off' => (bool) env('MGMT_MAIL_ENV_FALLBACK', false)`. On staging,
Settings → SMTP is off, so `AlertService::mail()` returns `false` before trying any mailer.
Nothing is logged, and nothing in the UI says that mail is off. (Staging only picked this up when
the container was restarted at 13:10 UTC for the stale `providers.php` mount: the config cache is
rebuilt on start. Before that, alert mails were written to `laravel.log` through `MAIL_MAILER=log`.)

Repro (staging):
1. `/mgmt/alerts` → **New rule**: Device offline, scope One device (any enrolled test device),
   minutes 1, recipients `e2e-alerts@example.invalid`, Save.
2. Stop that device's agent. After about 2 minutes the event opens in **Alert history**
   (`mgmt_alert_events` 424, `state open`).
3. Expected: one mail in `storage/logs/laravel.log` (`MAIL_MAILER=log`). Actual: no new lines at all,
   `notified_at` stays NULL, and the history row's **Email** column shows `—`, which looks the
   same as "nothing to send". Rules 3 and 4 (job failed, device enrolled) had the same problem
   for every event after 13:10 UTC (events 311 to 393).
4. **Send test** on the rule says "The test email could not be sent (no recipients or mail is
   off). Check Settings → Email." That is the only place the operator is told.

The mail itself is fine. With the fallback forced in memory only (one tinker call,
`config([...=>true])`, then `AlertService::mail()` for event 424), the log got
`From: GIA RD <rd@giaconsulting.com.au>`, `Subject: [GIA RD] gia-e2eui-deb (900000011) - Device
offline`, with a correctly rendered body (e2e-ui `shots/fleet-30-alert-mail-rendered.png`).

Suggested fixes:
- On `/mgmt/alerts`, show a banner such as "Email delivery is off (Settings → SMTP disabled):
  alerts are recorded but not mailed" when `MailSettings::isEnabled()` is false and the fallback is off.
- In Alert history, show "not sent (mail off)" instead of `—`, and `Log::warning` once per tick.
- OPERATOR-GUIDE.md §1 step 5 and the §10 "No alert mail" row still say alerts fall back to the
  `.env` mailer. Update them (or document `MGMT_MAIL_ENV_FALLBACK`).
- Staging compose: set `MGMT_MAIL_ENV_FALLBACK: "true"` so `MAIL_MAILER=log` works again for tests.

## 2. Network panel: routes table is always empty (MEDIUM, both OSes)

**FIXED in console `cd3d4c7`**: a raw-text `routes` value is shown in a scrollable `<pre>`, and the gateway is shown too.

`device-manage.blade.php` (Network panel) loops over `$r['routes']` expecting
`[{dest|destination, gateway, iface|interface}]`. The agent sends `routes` as **raw text** (the
`ip route` output on Linux, `route print` on Windows; `actions.rs` `net_info`, capped tail).
`(array) "text"` makes one string element, `$rt['dest'] ?? ''` is empty, and the table shows only
its header. The protocol (`mgmt-protocol.md` §net.info: "nics, routes, dns") does not pin down the
shape, so neither side is strictly wrong.

Repro: Manage → Network → Load, on any agent. Job 143 (Linux) and 173 (Windows) hold
`"routes": "default via 172.17.0.1 dev eth0 \n172.17.0.0/16 dev eth0 ..."` and
`"routes": "=====...Interface List\r\n  5...bc 24 11 91 b4 44 ......Red Hat VirtIO..."`;
the table is empty (`shots/lnx-29-network-result.png`, `shots/win-29-network-result.png`).

Fix: render a string `routes` in a `<pre>` (simplest; works for every OS), or agree on a
structured shape in the protocol and have the agent parse it. The Network panel also never shows
the default gateway, which `net.info` returns as `gateway`; the Status tile does show it.

## 3. Pause / Resume reflects the old state for up to one telemetry interval (MEDIUM)

**FIXED in console `cd3d4c7`**: `applyReport` sets `mgmt_paused` from the `agent.pause` result. The newest job outcome
wins over older telemetry. While a job is pending the button is disabled and the server refuses a second toggle.

The banner, the button label (Pause / Resume) and `togglePause()` all read
`mgmt_telemetry_latest.mgmt_paused`. That only changes on the agent's next telemetry post, not
when the `agent.pause` job reports. Observed on both devices: `agent.pause {paused:true}`
succeeded (`res {"paused":true}`), but more than 11 s later the tab still had no banner and still
said **Pause management** (`shots/lnx-56-paused-banner.png`). The banner and **Resume** appeared
only after the next telemetry, about 60 s later (`shots/lnx-58-resume-modal.png`).

Risk: in that window, clicking the button again sends `paused: true` again (the toggle reads the
same stale flag), so an operator who meant "undo" does not resume the agent.

Fix: when the newest `agent.pause` job succeeded after `received_at`, use its `result.paused`.
Or have `JobService::applyReport` set `mgmt_telemetry_latest.mgmt_paused` from that report.

## 4. Smaller display bugs (LOW)

**All FIXED in console `cd3d4c7`** (each row is marked).

| # | Where | What | Repro / evidence |
|---|---|---|---|
| 4a ✅ fixed `cd3d4c7` | Alerts page, flash | A **failed** "Send test" renders in green (`text-success`) with the mail-sent icon: `alerts.blade.php` line 3 never uses a danger class. It also says "Check Settings → Email" while the guide says Settings → SMTP. | Send test with SMTP off; `shots/fleet-28-alert-send-test.png` |
| 4b ✅ fixed `cd3d4c7` | Alerts → Alert history | Filter select is too narrow: "Open only" is cut to "Oper" (`rd-toolbar-narrow`). | `shots/fleet-28-alert-send-test.png`, bottom right |
| 4c ✅ fixed `cd3d4c7` | Manage → Files table | Size shows **0 MB** for small files: the tab's `$fmtBytes` has no KB/B branch (70 B push, 267 B and 824 B pulls). The Packages page formatter does have KB. | `shots/lnx-38-files-pull-result.png` |
| 4d ✅ fixed `cd3d4c7` | Manage → Files, pull hint | `pull_hint` says "Up to 100 MB", but the Max MB input has `max=32` and `pullFile()` clamps to 32 MiB. | Files panel |
| 4e ✅ fixed `cd3d4c7` | Step-up modal | The text is always "This action can change or remove software on devices", including for ad-hoc scripts. Make it per action, or generic ("This is a sensitive action..."). | `shots/lnx-33-script-adhoc-stepup.png` |
| 4f ✅ fixed `cd3d4c7` | Paused banner, pause modal | `banner_agent_paused` says "(local kill switch)" even for a remote pause (`local_pause:false`). `resume_explain` shows protocol text ("Sends agent.pause with paused = false"). | `shots/lnx-58-resume-modal.png` |
| 4g ✅ fixed `cd3d4c7` | Service confirm | `svc_confirm` is ":op the service :name?", which renders as "restart the service Spooler?" (lower-case start). | `shots/win-22-svc-restart-confirm.png` |
| 4h ✅ fixed `cd3d4c7` | Status chart | "1 samples, every 5 minutes": `chart_sub` should use `trans_choice`. | `shots/lnx-06-message-result.png` |
| 4i ✅ fixed `cd3d4c7` | Job tables | **Finished** can be earlier than **Created** ("Created 6 seconds ago / Finished 7 seconds ago"): `finished_at` comes from the agent clock (the VM ran about 1 s behind). Clamp to `>= received_at`, or show the console's receipt time. | `shots/win-13-logoff-result.png` |

## 5. Observations, not bugs

- **Step-up is session-wide for 600 s.** A step-up confirmed for an ad-hoc script on Windows also
  covered a `software.uninstall` on Windows 2 minutes later, without a prompt. After 10 minutes the
  Linux uninstall did prompt, and no job existed until the password was confirmed. This matches the
  guide ("valid for 10 minutes"). Worth knowing if per-action confirmation was intended.
- **Session actions with nobody logged on** (hint added in console `cd3d4c7`) (Windows VM): Lock, Log off and Message user are offered,
  are delivered, and come back `failed / no_user` with "nobody is logged in" / "no matching Windows
  session", shown correctly in the job table. A "Nobody logged in" hint in their confirm dialogs
  would save a round trip.
- `ping`, `status.refresh` and `agent.pause` are accepted while paused, by design
  (`params.rs allowed_while_paused`); `net.info` was rejected with `paused`.
- Staging artifacts, not UI bugs: both agents reach the console through Docker NAT, so both show
  public IP 172.18.0.1 and Wake-on-LAN picks the other device as a "same public IP" relay. The
  container's disk tile lists bind-mounted files and the host's uptime.
