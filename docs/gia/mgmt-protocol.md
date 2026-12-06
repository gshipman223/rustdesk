# GIA RD management protocol v1 (gia_mgmt)

Shared contract between the CortenDesk console (PHP, `app/Services/Mgmt`) and the
GIA RD client agent (Rust, `libs/gia_mgmt` + `src/gia_mgmt`). Both sides MUST pass
the vectors in `mgmt-test-vectors.json`. Licence: AGPL-3.0 (same as both upstreams).

## 1. Principles
- The console is the only party that can issue commands: every job is Ed25519-signed
  with a dedicated management key (NOT the hbbs key). The agent holds only the public key,
  compiled in at build time (`GIA_MGMT_PUBKEY`, base64 of the 32-byte key). If the key is
  absent the agent is fully disabled.
- No free shell. Every action maps to a fixed template with validated params, executed
  without a shell (argv only). Scripts (`script.run`) are the one exception and carry a
  sha256 of their content inside the signed payload.
- The tokenless heartbeat is only a delivery pipe. Results/telemetry authenticate with a
  per-device bearer token issued by trust-on-first-use enrolment.
- Additive: stock RustDesk clients ignore the new `gia_mgmt` key; the console reply is
  byte-identical for devices with nothing queued.

## 2. Signed job envelope
Delivered in the heartbeat reply (`POST /api/heartbeat`) as:
```json
{ "gia_mgmt": { "v": 1, "jobs": [ { "kid": "k1", "payload": "<b64>", "sig": "<b64>" } ], "enroll": 1 } }
```
- `payload` = standard base64 (RFC 4648, with padding) of the UTF-8 JSON bytes of the job.
- `sig` = standard base64 of the 64-byte Ed25519 detached signature over the RAW decoded
  payload bytes (NOT over re-serialised JSON, so no canonicalisation is needed).
- `kid` = key id (first 8 hex chars of sha256(pubkey)). Agent rejects unknown kid.
- `enroll: 1` is present when the console has no token for this device (agent should enrol, §4).
- Max 10 jobs per reply; oldest first.

Payload JSON:
```json
{
  "v": 1,
  "job_id": "01JF8Z...",          // ULID, 26 chars, idempotency key
  "device_id": "123456789",       // rustdesk id
  "device_uuid": "<base64 uuid exactly as the client sends in heartbeat>",
  "action": "power.restart",
  "params": { "delay": 60, "message": "..." },
  "issued_at": 1796500000,        // unix seconds
  "expires_at": 1796500120,
  "issuer": "gavin"
}
```
Agent verification order (any failure -> report state `rejected` with `reason`, never run):
1. kid known, signature valid over payload bytes (`bad_signature`).
2. `v == 1` (`bad_version`), `device_id` == own id and `device_uuid` == own encoded uuid (`wrong_device`).
3. `issued_at - 300 <= now <= expires_at` (`expired` / `not_yet_valid`, 5 min clock skew allowed).
4. `job_id` not seen before (`replay`). The agent keeps a seen-set of job ids (persisted,
   pruned after expires_at + 1 day) in its state file.
5. `action` known and `params` valid for it (`bad_params` / `unsupported_action`).
Default expiry: power/session actions 120 s, info actions 10 min, deploy/script 24 h.

## 3. Job lifecycle and reporting
States: `queued` (console only) -> `sent` (console marks when included in a heartbeat reply)
-> `received` -> `running` | `downloading` -> `verifying` -> `installing` -> terminal:
`succeeded`, `failed`, `timed_out`, `rejected`, `reboot_required`, `expired` (console only, never delivered).
- Console re-sends a job in every heartbeat reply until it gets any report for it
  (at least `received`), or it expires.
- `POST /api/mgmt/report`, header `Authorization: Bearer <device token>`, JSON body:
```json
{ "id": "123456789", "uuid": "<b64>", "job_id": "01JF...", "state": "succeeded",
  "exit_code": 0, "reason": null, "output": "<last 64 KiB, utf-8 lossy>",
  "result": { ... action-specific structured data ... },
  "progress": { "done": 1024, "total": 4096 }, "started_at": 1796500001, "finished_at": 1796500009 }
```
  Response `{"ok":true}`; `{"error":"..."}` with 401 for bad token. Reports are idempotent per
  (job_id, state). A `rejected` report for an unknown/forged job is accepted and logged
  (security event) when the bearer is valid.
- Exit codes 3010 / 1641 from installers map to `reboot_required`.

## 4. Enrolment (TOFU per-device token)
`POST /api/mgmt/enroll` body `{ "id", "uuid", "agent_version", "os", "arch" }` (no bearer).
- If the device exists, is not trashed, uuid matches (same rule as heartbeat), and has NO
  active token: console generates 32 random bytes, returns `{"token":"<b64url>"}` once and
  stores only sha256(token). Writes a ConsoleAudit/security event "device enrolled for management".
- If a token already exists: `{"error":"already_enrolled"}` (an admin can reset it in the
  Manage tab, which makes the next heartbeat carry `enroll: 1`).
- Agent stores the token in its state file, mode 0600 (Windows: ACL SYSTEM+Administrators).

## 5. Telemetry
`POST /api/mgmt/telemetry` every 60 s (bearer). Body:
```json
{ "id": "...", "uuid": "...", "ts": 1796500000, "agent_version": "1.0.0",
  "os": "windows|macos|linux", "os_version": "...", "arch": "x86_64|aarch64", "hostname": "...",
  "uptime": 12345, "boot_time": 1796400000, "cpu_pct": 12.5, "cpu_count": 8,
  "mem_total": 17179869184, "mem_used": 8589934592,
  "disks": [ { "mount": "C:\\", "fs": "NTFS", "total": 0, "free": 0 } ],
  "users": [ { "name": "gavin", "session": "console", "since": 1796400100 } ],
  "nics":  [ { "name": "en0", "mac": "aa:bb:cc:dd:ee:ff", "ipv4": ["192.168.0.20"], "ipv6": [] } ],
  "gateway": "192.168.0.1", "dns": ["1.1.1.1"],
  "elevated": true, "agent_user": "SYSTEM|root|gavin", "pending_reboot": false,
  "mgmt_paused": false }
```
Console keeps the latest snapshot per device plus 5-minute history for 24 h (pruned nightly).

## 6. Actions (params are validated on BOTH sides)
| action | phase | params | result |
|---|---|---|---|
| `agent.ping` | P1 | {} | {version, elevated} |
| `status.refresh` | P1 | {} | triggers immediate telemetry |
| `power.restart` | P1 | {delay: 0..3600 s (default 60 if a user is logged in, else 0), message?: string<=256, force?: bool} | |
| `power.shutdown` | P1 | same as restart | |
| `session.lock` | P1 | {} | |
| `session.logoff` | P1 | {user?: string, delay?: 0..600, message?} | |
| `user.message` | P1 | {title?: <=64, message: <=1024} | |
| `wol.send` | P1 | {macs: ["aa:bb:cc:dd:ee:ff"], broadcast?: "192.168.0.255", port?: 9} | sent count |
| `logs.query` | P2 | {source: "system|application|security|journal|unified", level?: "critical|error|warning|info", since_minutes: 1..1440 (default 60), limit: 1..500 (default 100), unit?: string} | entries[] |
| `proc.list` | P2 | {} | processes[] {pid, name, user, cpu, mem} |
| `proc.kill` | P2 | {pid: int, name: string (must match current name of pid)} | |
| `svc.list` | P2 | {} | services[] {name, display, state, start} |
| `svc.control` | P2 | {name: ^[A-Za-z0-9_.@-]{1,128}$, op: start|stop|restart} | |
| `software.list` | P2 | {} | software[] {name, version, publisher, source} |
| `net.info` | P2 | {} | nics, routes, dns, public ip from console |
| `script.run` | P2 | {interpreter: powershell|cmd|bash|zsh|sh, content_b64, sha256, timeout: 1..3600, run_as?: system|user} | exit, output |
| `file.push` | P2 | {url_path, sha256, size, dest_path} | |
| `file.pull` | P2 | {path, max_bytes<=100MiB} | uploaded to /api/mgmt/upload/{job_id} |
| `software.install` | P2 | {package_id, url_path, sha256, size, kind: msi|exe|pkg|deb|rpm|dmg, args?: string, filename} | exit, log path |
| `software.uninstall` | P3 | {kind, product_code?/uninstall_cmd?/pkg_id?/app_path?} | |
| `pkgmgr.install` / `pkgmgr.uninstall` | P3 | {manager: winget|choco|brew|apt|dnf, id: ^[A-Za-z0-9._+@/-]{1,128}$} | |
| `agent.pause` | P1 | {paused: bool} | local kill switch, can also be toggled locally by root/admin with `--gia-mgmt-pause` |
Downloads (`url_path`) are relative to the API server, `GET /api/mgmt/download/{job_id}` with
bearer; the agent checks size and sha256 from the SIGNED payload before executing anything.

## 7. Local safety
- Append-only local audit log: Windows `%ProgramData%\GIA RD\mgmt-audit.log`, macOS/Linux
  `/var/log/gia-rd-mgmt.log` (fallback to config dir). One JSON line per job: time, job_id,
  action, issuer, verdict, exit.
- State file (token, seen job ids, paused flag): config dir `gia_mgmt_state.json`, 0600.
- Kill switches: build-time `GIA_MGMT_ENABLED=0` / no pubkey; local pause flag.
- Power/logoff with a logged-in user default to a 60 s countdown message.

## 8. Console data model (MySQL, additive migrations only, `mgmt_` prefix)
`mgmt_jobs` (ulid, device_id FK, action, params json, params_hash, state, issuer user_id,
issued_at, expires_at, sent_at, received_at, finished_at, exit_code, reason, output text,
result json, progress json, batch_id nullable), `mgmt_job_batches`, `mgmt_device_tokens`
(device_id, token_hash, created_at, revoked_at), `mgmt_telemetry_latest`, `mgmt_telemetry_history`,
`mgmt_packages` (name, version, platform, arch, kind, filename, size, sha256, storage_path,
silent_args, uninstall recipe json, detect rule json, uploaded_by), `mgmt_scripts`,
`mgmt_alert_rules`, `mgmt_alert_events`, `mgmt_settings` (or the existing settings table, keys `mgmt.*`).
Package storage root is configurable: `MGMT_PACKAGE_PATH` (default `/data/mgmt/packages`).
Signing key: `MGMT_SIGNING_KEY_PATH` (default `/data/mgmt/signing.key`, 0600, 64-byte sodium
secret key, base64). Generate with `php artisan mgmt:keygen` (refuses to overwrite).

## 9. Resolutions (v1.1, from PROTOCOL-NOTES.md, binding for both sides)
- Seen job re-delivered: if a job_id is already in the seen-set and the signature is valid, the agent
  does NOT report `rejected/replay`; it re-posts its latest known state for that job (e.g. `running`,
  or the stored terminal report). `rejected/replay` is only used if the agent has no record of having
  accepted the job (e.g. state file lost) AND the job id appears in the seen-set from a prior run.
- Report precedence on the console: terminal states are final (a later non-terminal report for a
  terminal job is ignored); among non-terminal reports last-write-wins by arrival; `progress` is
  overwritten by each report. A `rejected` report never overrides a terminal success.
- Enrolment loss: the enroll body carries `nonce` (32 random bytes, b64url) generated once and kept
  in the agent state file. The console stores sha256(nonce) with the token. If an enroll arrives for a
  device that already has a token AND the same nonce hash AND the token was created < 15 min ago and
  never used, the console rotates (new token, returned once). Otherwise `already_enrolled`.
