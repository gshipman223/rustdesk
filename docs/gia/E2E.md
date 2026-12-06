# End-to-end runs against the real staging console

Console: CortenDesk/GIA staging, docker container `gia-mgmt-stg`
(`~/code/gia-mgmt/console/gia/staging`), `http://127.0.0.1:18480`. The console code was only
read; jobs were created through its own `App\Services\Mgmt\JobService` via
`php artisan tinker` (helper below). Agent: `gia-mgmt-agent` (`--features standalone`).

## Setup

```
$ docker exec gia-mgmt-stg php artisan mgmt:pubkey
yBxYsO735zw3phb+4+D4fT8rjaYxxSE/VYsBWZgDZmk=
kid: 6053085c
```

Tinker helper `~/code/gia-mgmt/e2e/q.php`, copied to `/tmp/q.php` in the container
(`docker cp`; nothing in the console tree is touched). It wraps:

- `q($id, $action, $params)` = `JobService::create(Device, action, params, null, ['system'=>true])`
- `push($id, $content, $name, $dest)` = `FileStore::startUpload/appendChunk/finish` +
  `MgmtFile` (direction push) + `q(..., 'file.push', {sha256,size,dest_path})`, linking the
  file to the job exactly like `DeviceManage::pushFile`
- `package($content, $name, $platform, $kind)` = `FileStore` + `MgmtPackage::create` like
  `Packages::save`
- `jobs($id)` prints `mgmt_jobs` rows (state, exit, reason, output, result, truncated)

## 1. macOS arm64 (this Mac, unprivileged, device 900000001)

No power/lock/logoff actions were sent to this Mac.

Introduction + enrolment (first run, `--once`):

```
$ UUID=$(printf 'gia-e2e-mac-900000001' | base64)   # Z2lhLWUyZS1tYWMtOTAwMDAwMDAx
$ gia-mgmt-agent --api http://127.0.0.1:18480 --id 900000001 --uuid $UUID \
    --pubkey yBxYsO735zw3phb+4+D4fT8rjaYxxSE/VYsBWZgDZmk= --state mac-state \
    --audit mac-state/audit.log --once
... response 200 to POST http://127.0.0.1:18480/api/heartbeat
... response 200 to POST http://127.0.0.1:18480/api/mgmt/enroll
INFO gia_mgmt: enrolled for management
... response 200 to POST http://127.0.0.1:18480/api/mgmt/telemetry
```

Console side: `/api/sysinfo` created device id 4, `rustdesk_id 900000001`, `status active`
(approval gate off on staging), `os "macos / MacOS 27.0.1"`, `version 1.5.3`. The heartbeat
reply carried `gia_mgmt: {v:1, jobs:[], enroll:1}`; `mgmt_device_tokens` row 4 created
(`agent_version 0.1.0, os macos, arch aarch64`, nonce hash stored). State dir `0700`, state file
`0600`, audit `{"action":"enroll",...,"verdict":"enrolled"}`.

**Interop bug found and fixed:** the first `mgmt_telemetry_latest.data.nics` held MACs such
as `en0 = 08:00:06:03:06:00` (real: `20:a5:cb:d4:2b:32`). default-net 0.14 reads the
`sockaddr_dl` at the wrong offset on macOS (`index, type, nlen, alen, slen` bytes), and
macOS 27 also returns a redacted `02:00:00:00:00:00` from `getifaddrs` to unprivileged
processes (checked with a C program). Fix: on macOS the MACs come from
`networksetup -listallhardwareports` (33 ms). After the fix:

```
["en0=20:a5:cb:d4:2b:32 ","en6=24:5e:be:81:bd:4d 192.168.0.79","en1=48:2a:e3:67:fc:cf ","en8=20:a5:cb:d0:8d:25 192.168.0.169"]
{"gw":"192.168.0.1","users":[{"name":"gshipman","since":0,"session":"console"},{"name":"gshipman","since":0,"session":"ttys000"}]}
```

Jobs (agent running with `--interval 5`; tinker script `queue-mac.php`):

```
q($id,'agent.ping'); q($id,'status.refresh');
q($id,'user.message',['title'=>'GIA RD E2E','message'=>'Staging end-to-end test of GIA RD management. Click OK.']);
q($id,'proc.list'); q($id,'svc.list');
q($id,'logs.query',['source'=>'unified','level'=>'error','since_minutes'=>5,'limit'=>20]);
q($id,'software.list'); q($id,'net.info');
q($id,'script.run',['interpreter'=>'zsh','content_b64'=>base64("echo hi\n"),'sha256'=>sha256("echo hi\n"),'timeout'=>30]);
push($id,"hello from the GIA staging console\n",'e2e-hello.txt','.../e2e/pushdest/e2e-hello.txt');
q($id,'wol.send',['macs'=>['02:00:00:aa:bb:cc'],'broadcast'=>'127.0.0.1','port'=>9]);
```

Result (`jobs('900000001')`, output/result truncated):

```
11 agent.ping     succeeded  res={"paused":false,"version":"0.1.0","elevated":false,"agent_user":"gshipman"}
12 status.refresh succeeded  res={"telemetry":"sent"}
13 user.message   succeeded  res={"shown":true}
14 proc.list      succeeded  res={"processes":[{"cpu":0,"mem":1585725440,"pid":12410,"name":"com.apple.Virtualization.VirtualMachine",...
15 svc.list       succeeded  res={"services":[{"name":"com.gavin.sleepfocus","start":null,"state":"running",...
16 logs.query     succeeded  exit=0 res={"entries":[{"time":"2026-12-06 22:13:55.647977+1100","level":"Error","source":"com.apple.Biome",...
17 software.list  succeeded  res={"software":[{"name":"PdfCraft","path":"/Applications/Adobe Acrobat.app","source":"app",...
18 net.info       succeeded  res={"dns":["1.1.1.1","8.8.8.8"],"nics":[{"mac":"20:a5:cb:d4:2b:32",...
19 script.run     succeeded  exit=0 out=hi res={"exit":0,"run_as":null}
20 file.push      succeeded  res={"path":".../e2e/pushdest/e2e-hello.txt","size":35,"sha256":"e59927ab..."}
21 wol.send       succeeded  res={"sent":1}
```

The first 10 jobs came in one heartbeat (console `max_jobs` 10), `wol.send` in the next one.
The pushed file holds the expected text, mode `0600`. (The `software.list` row is right:
that bundle's Info.plist really says PdfCraft / `ai.storyteller.pdfcraft`.)

Tampered job: queue `agent.ping`, then rewrite its stored payload's `action` to
`proc.list` while keeping the console's signature:

```
$u=q("900000001","agent.ping"); $j=MgmtJob::where("ulid",$u)->first();
$p=json_decode(base64_decode($j->payload),true); $p["action"]="proc.list";
$j->payload=base64_encode(json_encode($p,JSON_UNESCAPED_SLASHES)); $j->save();
```
```
agent: WARN gia_mgmt: rejected job 01M95GZGD0XTW7CAGQ2KG104QJ: bad_signature (signature mismatch)
audit: {"action":"-","job_id":"01M95GZGD0XTW7CAGQ2KG104QJ","verdict":"rejected:bad_signature",...}
console: 22 agent.ping rejected reason=bad_signature out=signature mismatch
```

Telemetry: `mgmt_telemetry_latest` (one row, refreshed on every post) and
`mgmt_telemetry_history` (one sample per 300 s, console setting) both populated with
cpu/mem/disk/uptime/elevated=0/pending_reboot=0/mgmt_paused=0, gateway, DNS, NICs and users.

Known limit: `users[].since` is sent as `null` (neither `who` nor sysinfo give a reliable
login epoch across OSes); the console stores 0 and does not display it.
