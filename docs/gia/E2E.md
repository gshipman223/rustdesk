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

**Interop bug 1, fixed (5380601c4):** the first `mgmt_telemetry_latest.data.nics` held MACs such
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

## 2. Linux x86_64 in a throwaway debian:12 container (root, device 900000002)

Container: `debian:12` (linux/amd64 under Rosetta on this Mac), no systemd, no iproute2.

```
$ docker run -d --name gia-e2e-deb --platform linux/amd64 --add-host host.docker.internal:host-gateway \
    -v ~/code/gia-mgmt/dist-agent:/agent:ro debian:12 sleep infinity
# dummy package, built in the container:
$ mkdir -p /tmp/pkg/DEBIAN /tmp/pkg/usr/share/gia-e2e-dummy
$ printf "Package: gia-e2e-dummy\nVersion: 1.0\nArchitecture: all\nMaintainer: GIA E2E <e2e@example.invalid>\nDescription: GIA RD E2E dummy package\n" > /tmp/pkg/DEBIAN/control
$ echo installed-by-gia-mgmt > /tmp/pkg/usr/share/gia-e2e-dummy/README
$ dpkg-deb --root-owner-group --build /tmp/pkg /tmp/gia-e2e-dummy_1.0_all.deb     # 772 bytes
# agent, as root:
$ /agent/gia-mgmt-agent-linux-x86_64 --api http://host.docker.internal:18480 --id 900000002 \
    --uuid Z2lhLWUyZS1kZWItOTAwMDAwMDAy --pubkey yBxYsO735zw3phb+4+D4fT8rjaYxxSE/VYsBWZgDZmk= \
    --state /var/lib/gia-rd-mgmt --interval 5
INFO gia-mgmt-agent 0.1.0 id=900000002 api=http://host.docker.internal:18480 elevated=true audit=/var/log/gia-rd-mgmt.log
INFO sysinfo updated
INFO gia_mgmt: enrolled for management
```

Device id 5, `os "debian / Linux 12 Debian GNU/Linux"`; state dir `drwx------ root`, state file
`-rw------- root`, audit `/var/log/gia-rd-mgmt.log` `-rw-r----- root`. Telemetry:
`elevated true, agent_user root, gateway 172.17.0.1, dns [192.168.65.7], nics [eth0 a6:28:73:99:1e:87 172.17.0.5]`.
(The container's disk list shows the bind-mounted files `/etc/hosts` etc. and not the overlay
root: a container artefact, as on a real host `/` is a normal filesystem.)

Batch 1 (`queue-deb.php`, binary from dad35b209):

```
26 agent.ping       succeeded  res={"paused":false,"version":"0.1.0","elevated":true,"agent_user":"root"}
27 status.refresh   succeeded  res={"telemetry":"sent"}
28 proc.list        succeeded  res={"processes":[{"cpu":16.6,"mem":11476992,"pid":40,"name":"gia-mgmt-agent-","user":"root"},...
29 svc.list         failed     exit=127 reason=exit_code          <- see bug 2
30 logs.query       failed     exit=127 reason=exit_code          (journal; no journalctl)
31 software.list    succeeded  res={"software":[{"name":"adduser","source":"dpkg","version":"3.134",...
32 net.info         succeeded  res={"dns":["192.168.65.7"],"nics":[...],"routes":null,"gateway":"172.17.0.1"}  (no `ip`)
33 script.run (sh)  succeeded  exit=0 out=hi from root on Linux
34 file.push        succeeded  res={"path":"/root/e2e.txt","size":16,"sha256":"e6d21ff3..."}   (-rw------- root)
35 wol.send         succeeded  res={"sent":1}
36 software.install succeeded  exit=0 out=Reading package lists...\n...The following NEW ... res={"exit":0,"log_path":null,"package_id":"4"}
37 svc.control      failed     exit=127 reason=exit_code          (no systemd)
38 user.message     succeeded  res={"shown":true}                 (wall)
39 session.lock     failed     exit=127 reason=exit_code          (no loginctl)
40 power.restart    failed     exit=127 reason=exit_code res={"delay":0,"user_notified":false}  (no shutdown)
```
```
$ dpkg -l gia-e2e-dummy | tail -1
ii  gia-e2e-dummy  1.0          all          GIA RD E2E dummy package
$ cat /usr/share/gia-e2e-dummy/README
installed-by-gia-mgmt
```

The install went: download `/api/mgmt/download/<job>` with the bearer -> size + sha256 checked
against the signed payload -> `apt-get install -y /var/lib/gia-rd-mgmt/work/pkg-<job>/gia-e2e-dummy_1.0_all.deb`.
Package staged with the console's `FileStore` + `MgmtPackage` (platform linux, kind deb),
job params `{package_id, sha256, size, kind: deb, filename}` (`url_path` added by JobService).

**Interop bug 2, fixed (23b782a5d):** a missing program came back as `exit 127` with no
output instead of `reason spawn_failed`. Under emulation, glibc's `posix_spawn` lets the child
`_exit(127)` without passing the exec error back, so `Command::spawn` succeeds. The executor now
refuses an absolute program path that does not exist before spawning.

Batch 2 (`queue-deb2.php`, binary from 23b782a5d):

```
44 svc.list          failed     reason=spawn_failed  out=failed to start /usr/bin/systemctl: not found
45 logs.query        failed     reason=spawn_failed  out=failed to start /usr/bin/journalctl: not found
46 svc.control       failed     reason=spawn_failed  out=failed to start /usr/bin/systemctl: not found
47 session.lock      failed     reason=spawn_failed  out=failed to start /usr/bin/loginctl: not found
48 power.restart     failed     reason=spawn_failed  out=failed to start /sbin/shutdown: not found
49 power.shutdown    failed     reason=spawn_failed  out=failed to start /sbin/shutdown: not found
50 session.logoff    failed     reason=no_user       out=nobody is logged in
51 pkgmgr.install    failed     exit=100 reason=exit_code out=Get:1 http://deb.debian.org/debian bookworm InRelease ... res={"exit":100,"manager":"/usr/bin/apt-get"}   (id gia-e2e-no-such-package)
52 software.uninstall succeeded exit=0  out=...The following packages will be REMOVED: gia-e2e-dummy   (kind deb, pkg_id gia-e2e-dummy)
53 proc.kill         failed     reason=refused       out=refusing to kill a system process or the agent   (pid 1)
```

Batch 3: systemd is not available in the container, so `/sbin/shutdown`, `/usr/bin/loginctl` and
`/usr/bin/systemctl` were replaced by stubs that log their argv
(`echo "$0 $*" >> /tmp/stub-calls.log`). This checks the real argv end to end, not systemd.

```
54 power.restart   succeeded exit=0 out=stub /sbin/shutdown ok res={"delay":0,"user_notified":false}
55 power.shutdown  succeeded exit=0 out=stub /sbin/shutdown ok res={"delay":120,"user_notified":false}
56 session.lock    succeeded exit=0 out=stub /usr/bin/loginctl ok
57 svc.control     succeeded exit=0 out=stub /usr/bin/systemctl ok     (gia-e2e-dummy.service restart)
58 pkgmgr.install  succeeded exit=0 out=Hit:1 http://deb.debian.org/debian bookworm InRelease ... (apt, id hello)
59 agent.pause     succeeded res={"paused":true,"local_pause":false}
60 agent.ping      succeeded res={"paused":true,...}
61 script.run      rejected  reason=paused out=management is paused on this device
62 agent.pause     succeeded res={"paused":false,"local_pause":false}
$ cat /tmp/stub-calls.log
/sbin/shutdown -r now
/usr/bin/loginctl lock-sessions
/sbin/shutdown -h +2 E2E shutdown test
/usr/bin/systemctl restart -- gia-e2e-dummy.service
$ hello
Hello, world!
```

Jobs 59-62 arrived in one heartbeat and were applied in reply order (pause inline).

Local kill switch:

```
$ gia-mgmt-agent-linux-x86_64 --state /var/lib/gia-rd-mgmt --pause on
management paused
63 agent.pause {paused:false}  succeeded res={"paused":false,"local_pause":true}   <- remote unpause cannot clear it
64 net.info                    rejected  reason=paused
$ gia-mgmt-agent-linux-x86_64 --state /var/lib/gia-rd-mgmt --pause off
management unpaused
```

Agent killed mid-job (`script.run` "sleep 60", `kill -9` of the agent and its child, restart):

```
65/66 script.run  running  ->  failed reason=interrupted out=the agent stopped before the job finished
```

A second agent on the same state dir refuses to start: `another agent holds /var/lib/gia-rd-mgmt/gia_mgmt.lock`.

**Bug 3, fixed (6f3a35c90):** restart recovery reported the job but wrote no audit line
(spec §7: one line per job with its verdict). Now:

```
{"action":"script.run","issuer":"system","job_id":"01M95J24DCHQ08HXME8M5VS0ET","time":1796556793,"verdict":"accepted"}
{"action":"script.run","issuer":"","job_id":"01M95J24DCHQ08HXME8M5VS0ET","time":1796556818,"verdict":"failed:interrupted"}
```

Not covered on Linux: a real systemd unit / journal / reboot (no systemd in the container;
argv covered by stubs above and by unit tests), `rpm`/`dnf`, a desktop session for
`user.message` beyond `wall` and for `session.logoff`.

## Binaries used last

`~/code/gia-mgmt/dist-agent/SHA256SUMS` (all three rebuilt from the final commit of this run):

```
2e566191efda0ca9249162531dc96c987d4b9d9426b2ea00a2982c0d81223b90  gia-mgmt-agent-linux-x86_64
e6b1cf70bdda63e9ce885dabb25c1c0ee42a8c7a0f4d66ab58aee5f73eb62d1e  gia-mgmt-agent-macos-arm64
2c1514bebb588fd68a8d569e3a18cf41a7a7c8f128cfd4798f11ed848f17f004  gia-mgmt-agent-windows-x86_64.exe
```

The Windows binary has not been run (no Windows host in this session).
