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

## 3. Windows 11 Pro x64 as SYSTEM (VM giard-win-build, device 900000003)

VM 192.168.0.76 (shared with the installer build workstream; no build process was running at
any point checked). Staging listens on 127.0.0.1 only, so a TEST-ONLY forwarder ran on this Mac
for the duration (`e2e/fwd.py`: asyncio, bound to 192.168.0.79:18480 -> 127.0.0.1:18480,
accepting only 192.168.0.76; killed afterwards). Everything on the VM lived in
`C:\gia-mgmt-test\` and was removed at the end (see Cleanup).

Staging glitch, worked around without touching the console: `php artisan` in `gia-mgmt-stg`
failed with `require(/app/bootstrap/providers.php): Failed to open stream`. The compose file
bind-mounts that single file, and the host file was replaced (renamed over) by the console
session at 22:47, so the container still points at the deleted inode. The web process kept
working. For tinker I used `e2e/gia-artisan.php` (copied to `/tmp` in the container): it is
`artisan`, plus `RegisterProviders::merge([], '/tmp/gia-boot/providers.php')` pointing at the
provider list the running web process loaded (console commit 2b87613). Restarting the container
would fix it (left to the console owner; noted in CONSOLE-ISSUES.md).

Run as SYSTEM through a scheduled task (`C:\gia-mgmt-test\run.cmd` wraps the exe and appends
stdout/stderr to `C:\gia-mgmt-test\agent.log`):

```
gia-mgmt-agent.exe --api http://192.168.0.79:18480 --id 900000003 --uuid Z2lhLWUyZS13aW4tOTAwMDAwMDAz
    --pubkey yBxYsO735zw3phb+4+D4fT8rjaYxxSE/VYsBWZgDZmk= --state C:\gia-mgmt-test\state
    --audit C:\gia-mgmt-test\state\audit.log --interval 5
schtasks /create /tn GiaMgmtE2E /ru SYSTEM /sc onstart /rl HIGHEST /tr C:\gia-mgmt-test\run.cmd /f
(ExecutionTimeLimit PT0S, DisallowStartIfOnBatteries false); schtasks /run /tn GiaMgmtE2E
INFO gia-mgmt-agent 0.1.0 id=900000003 api=http://192.168.0.79:18480 elevated=true audit=C:\gia-mgmt-test\state\audit.log
INFO sysinfo updated
INFO gia_mgmt: enrolled for management
```

```
C:\gia-mgmt-test\state BUILTIN\Administrators:(OI)(CI)(F)
                       NT AUTHORITY\SYSTEM:(OI)(CI)(F)
C:\gia-mgmt-test\state\gia_mgmt_state.json BUILTIN\Administrators:(I)(F)
                                           NT AUTHORITY\SYSTEM:(I)(F)
audit: {"action":"enroll","exit":null,"issuer":"","job_id":"-","time":1796560115,"verdict":"enrolled"}
```

Console device id 6, `os "windows / Windows 11 Pro - 11 (26200)"`. Telemetry:
`elevated true, agent_user SYSTEM, os_version "Windows 11 Pro", disks [C:\ NTFS 123.5/159.9 GB free],
nics [Ethernet bc:24:11:91:b4:44 192.168.0.76 + 3 IPv6] (= Get-NetAdapter BC-24-11-91-B4-44),
gateway 192.168.0.1, dns [1.1.1.1, 8.8.8.8], users [] (nobody logged on; quser "No User exists"),
pending_reboot true`. `pending_reboot` was correct: PendingFileRenameOperations held 4 entries
from a Visual Studio bootstrapper run at 23:25 (CBS / WU keys absent); it became false after
the restart below.

### Jobs (binary 6f3a35c90 unless marked *, * = f94bd504c + 5d21a991f rebuild)

```
67  agent.ping        succeeded res={"paused":false,"version":"0.1.0","elevated":true,"agent_user":"SYSTEM"}
68  status.refresh    succeeded res={"telemetry":"sent"}
69  user.message      succeeded res={"shown":true}          <- wrong, nobody logged on (bug 5)
70  proc.list         succeeded res={"processes":[{"cpu":140.7,"mem":362336256,"pid":3024,"name":"MsMpEng.exe",...
71  proc.kill         succeeded res={"pid":3856}            (PING.EXE -n 3600, started via Win32_Process.Create)
72  proc.kill lsass   failed    reason=kill_failed out=could not kill 1036   <- bug 4
73  svc.list          succeeded res={"services":[{"name":"ADPSvc","start":"Manual","state":"Stopped",...
74  logs.query system      succeeded res={"entries":[{"id":10016,"level":"Warning","source":"Microsoft-Windows-DistributedCOM",...
75  logs.query application succeeded res={"entries":[{"id":10001,"source":"Microsoft-Windows-RestartManager",...
76  logs.query security    succeeded res={"entries":[{"id":4634,"source":"Microsoft-Windows-Security-Auditing",...
77  software.list     succeeded res={"software":[{"name":"Git","source":"registry","version":"2.56.1.2",...
78  net.info          succeeded res={"dns":["1.1.1.1","8.8.8.8"],"nics":[{"mac":"bc:24:11:91:b4:44",...
79  script.run powershell (run_as system) succeeded exit=0 out=2026-12-06T23:30:21.8012183+11:00\nnt authority\system
80  script.run cmd    succeeded exit=0 out=hi from cmd\nnt authority\system
81  file.push         succeeded res={"path":"C:\\gia-mgmt-test\\pushed.txt","size":19,...}   (content verified)
82  file.pull         succeeded res={"path":"C:\\gia-mgmt-test\\pull-me.txt","size":32,...} (mgmt_files pull row, same sha256)
83  wol.send          succeeded res={"sent":1}  (02:00:00:aa:bb:cc -> 127.0.0.1)
84  session.lock      failed    reason=lock_failed out=Access is denied. (os error 5)   <- bug 5
85  session.logoff    failed    reason=no_user out=no matching Windows session
86  agent.ping (tampered: action rewritten to proc.list) rejected reason=bad_signature
87  agent.pause true  succeeded res={"paused":true,"local_pause":false}
88  net.info          rejected  reason=paused
89  agent.pause false succeeded
90  agent.ping        succeeded res={"paused":false,...}
```

`svc.control` was run after the first cleanup in a short second session (rebuilt binary,
fresh state dir). Because the state (and token) had been deleted, the heartbeat carried no
`enroll: 1` and the agent sat idle (correct per §4); `TokenService::reset(device, admin)` (what
the Manage tab's reset does) revoked the token and the agent re-enrolled on the next heartbeat.

```
108 svc.control Spooler restart  succeeded exit=0  (spoolsv start time 23:42:37 = job time)
    runs [".../powershell.exe", "-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-Command",
          "$ErrorActionPreference='Stop';[Console]::OutputEncoding=[Text.Encoding]::UTF8;Restart-Service -Name 'Spooler' -Force"]
109 svc.control W32Time start    succeeded exit=0  (Get-Service: Running)
110 svc.control W32Time stop     succeeded exit=0  (back to Stopped/Manual, its original state)
111 svc.control NoSuchSvcGia start failed exit=1 reason=exit_code
    out=Start-Service : Cannot find any service with service name 'NoSuchSvcGia'. ...
```

### Power: real commands, aborted

```
91 power.restart  {delay:600, message}  succeeded exit=0 res={"delay":600,"user_notified":false}
   agent.log: runs ["C:\\WINDOWS\\System32\\shutdown.exe", "/r", "/t", "600", "/c", "GIA RD E2E restart test - will be aborted", "/d", "p:4:1"]
   shutdown /a -> exit 0; shutdown /a again -> 1116 (no shutdown in progress)
92 power.shutdown {delay:600, message}  succeeded exit=0 res={"delay":600,"user_notified":false}
   agent.log: runs ["C:\\WINDOWS\\System32\\shutdown.exe", "/s", "/t", "600", "/c", "GIA RD E2E shutdown test - will be aborted", "/d", "p:4:1"]
   shutdown /a -> exit 0; again -> 1116
System event 1074 for both: "shutdown.exe ... on behalf of NT AUTHORITY\SYSTEM ... Application:
Maintenance (Planned) ... Comment: GIA RD E2E ... - will be aborted".
```

The audit log records verdict and exit (spec §7), not argv; the argv is in the agent's log.

### Software

```
93 software.install msi 7z2501-x64.msi (1996800 B, sha256 e7eb0b7e...ef57, package 6, no args)
   succeeded exit=0 res={"log_path":"C:\\gia-mgmt-test\\state\\work\\install-<job>.log"}
   runs ["C:\\WINDOWS\\System32\\msiexec.exe", "/i", "...\\pkg-<job>\\7z2501-x64.msi", "/qn", "/norestart", "/l*v", "...\\install-<job>.log"]
   registry: 7-Zip 25.01 (x64 edition) 25.01.00.0 {23170F69-40C1-2702-2501-000001000000}
94 software.list   detect: {"name":"7-Zip 25.01 (x64 edition)","source":"registry","version":"25.01.00.0",
                   "uninstall":"MsiExec.exe /I{23170F...}","product_code":"{23170F69-40C1-2702-2501-000001000000}"}
95 software.uninstall msi {product_code}   succeeded exit=0 (7z.exe gone)
96 software.install msi, args "REBOOT=Force"   reboot_required exit=1641
   reports: received, downloading, verifying, installing, running, reboot_required(1641)
```

**Real restart (unplanned):** `REBOOT=Force` under `/qn` overrides `/norestart`; msiexec
restarted the VM immediately (event 1074 23:33:20 "msiexec.exe has initiated the restart ...
on behalf of NT AUTHORITY\SYSTEM", boot 23:33:29). The build check two minutes earlier had shown
nothing running and nothing was running after boot. I counted this as the one allowed real
restart and did not send a `power.restart` with a short delay. What the restart proved:
- the report (`reboot_required`, exit 1641) was posted before the restart;
- the agent came back by itself (task onstart, process start 23:33:36), state file intact,
  token kept (no new enrolment), no job re-run or re-reported (30 jobs before and after);
- telemetry `boot_time` 1796559464 -> 1796560409, `uptime` 8, `pending_reboot` true -> false.
Lesson (PROTOCOL-NOTES candidate): `args` can force a reboot; operators must not pass
`REBOOT=Force`.

```
97  software.uninstall msi (reinstalled copy)  succeeded
98  pkgmgr.install winget 7zip.7zip  failed exit=-1978335138 (0x8A15005E)   <- bug 6
    "Failed when searching source: msstore ... 0x8a15005e : The server certificate did not match
     any of the expected values. The following packages were found among the working sources.
     Please specify one of them using the --source option to proceed."
99  software.install exe 7z2501-x64.exe args "/S" (package 7)  succeeded exit=0
    runs ["C:\\gia-mgmt-test\\state\\work\\pkg-<job>\\7z2501-x64.exe", "/S"]; registry "7-Zip 25.01 (x64)"
100 software.uninstall exe uninstall_cmd "\"C:\Program Files\7-Zip\Uninstall.exe\" /S"  succeeded exit=0 (7z.exe gone)
```

### Bugs found and fixed (Windows)

4. **proc.kill reached a critical process** (f94bd504c). `proc.kill` of `lsass.exe` from the SYSTEM
   agent called TerminateProcess; only PPL protection stopped it. Killing csrss/wininit/... would
   blue-screen the machine. Now refused by name before anything else (Windows: System, Registry,
   smss, csrss, wininit, winlogon, services, lsass, lsaiso, svchost, Memory Compression; Unix:
   init, systemd, launchd, kernel_task), unit test added.
5. **user.message / session.lock without a session** (f94bd504c). `msg.exe *` (and `wall` on
   Linux) exit 0 with nobody logged on, so the job said `shown: true`; `LockWorkStation` from
   session 0 failed with "Access is denied". Both now report `failed / no_user` when no user
   session exists. (With a user session, LockWorkStation works only from a process on the user's
   desktop: the client's `--server` in the console session, not this session-0 scheduled task.)
6. **winget under SYSTEM** (5d21a991f). The `msstore` source fails certificate pinning for
   SYSTEM, which made winget refuse an ambiguous match. The agent now passes
   `--source winget`.

Retest with the rebuilt binary (sha256 df1063ca...6557931):

```
101 user.message     failed    reason=no_user  out=nobody is logged in
102 session.lock     failed    reason=no_user  out=nobody is logged in
103 session.logoff   failed    reason=no_user  out=no matching Windows session
104 proc.kill lsass  failed    reason=refused  out=refusing to kill a system process or the agent
105 proc.kill PING   succeeded res={"pid":1136}
106 pkgmgr.install   winget 7zip.7zip  succeeded exit=0 ("Found 7-Zip [7zip.7zip] Version 26.06 ...
                     Successfully verified installer hash ... Successfully installed"; registry 7-Zip 26.06 (x64))
107 pkgmgr.uninstall winget 7zip.7zip  succeeded exit=0 (7z.exe gone)
```

Audit log: 81 lines (accepted + verdict per job, enrol, rejections). Nothing was written outside
`C:\gia-mgmt-test` (`C:\ProgramData\GIA RD` absent because `--audit` was given).

### Host power-off during cleanup

At 23:39:55 the VM was powered off and on again by `qemu-ga.exe` ("has initiated the power off
... Other (Planned)"), i.e. from the hypervisor side, not by the agent or by me (no power job was
queued; the transient SSH "Permission denied" at 23:39 coincides). Boot 23:40:10.

### Cleanup (verified)

```
schtasks /end + Stop-Process gia-mgmt-agent; schtasks /delete /tn GiaMgmtE2E /f; Remove-Item -Recurse C:\gia-mgmt-test
dir=False task=False agent=False ping=0 7zip=False shutdown /a -> 1116 (nothing pending)
(after the svc.control session) dir=False task=False agent=False 7zip=False W32Time=Stopped Spooler=Running
forwarder on 192.168.0.79:18480 killed (both times)
```

Not covered on Windows: a logged-on user (msg.exe delivery, LockWorkStation, logoff of a real
session, power countdown with user_notified), choco (not installed), the agent inside the real
client's SYSTEM `--server` (this run used the standalone binary in session 0).

## 4. Linux aarch64 under real systemd (privileged container, device 900000004)

No Linux VM was available, so: a `debian:12` image with `systemd systemd-sysv dbus iproute2
procps` and `CMD /sbin/init` (`e2e/systemd/Dockerfile`), run natively (arm64) and privileged,
with a Docker restart policy so a reboot/poweroff from inside comes back:

```
docker build -t gia-e2e-systemd:12 e2e/systemd
docker run -d --name gia-e2e-systemd --hostname gia-e2e-systemd --restart always --privileged \
  --cgroupns=host -v /sys/fs/cgroup:/sys/fs/cgroup:rw --tmpfs /run --tmpfs /run/lock \
  --add-host host.docker.internal:host-gateway gia-e2e-systemd:12
$ ps -p 1 -o comm= ; systemctl is-system-running
systemd
running            (dbus, journald, logind, getty running)
```

New build `gia-mgmt-agent-linux-aarch64` (native `rust:1.81` linux/arm64,
`dist-agent/build-arm64.sh`). Installed as a real unit `/etc/systemd/system/gia-mgmt-agent.service`
(`ExecStart=/usr/local/sbin/gia-mgmt-agent --api http://host.docker.internal:18480 --id 900000004
--uuid Z2lhLWUyZS1zeXN0ZW1kLTkwMDAwMDAwNA== --pubkey ... --state /var/lib/gia-rd-mgmt --interval 5`,
`Restart=always`, `WantedBy=multi-user.target`) plus a dummy `gia-e2e-dummy.service`
(`sh -c 'echo gia-e2e-dummy started; exec sleep infinity'`):

```
$ systemctl enable --now gia-e2e-dummy gia-mgmt-agent; journalctl -u gia-mgmt-agent -o cat
INFO gia-mgmt-agent 0.1.0 id=900000004 api=http://host.docker.internal:18480 elevated=true audit=/var/log/gia-rd-mgmt.log
INFO sysinfo updated
INFO gia_mgmt: enrolled for management
```

A real logind session: `libpam-systemd` installed, user `e2euser`,
`sleep 100000 | script -qfc "login -f e2euser" /dev/null` ->
`who: e2euser pts/0`, `loginctl list-sessions: 2 1000 e2euser pts/0`, State=active.

```
112 agent.ping       succeeded res={"elevated":true,"agent_user":"root",...}
113 status.refresh   succeeded
114 svc.list         succeeded res={"services":[{"name":"apt-daily-upgrade.service","start":"static","state":"dead","display":"Daily apt upgrade and clean activities"},...
115 svc.control gia-e2e-dummy.service restart  succeeded exit=0
    runs ["/usr/bin/systemctl", "restart", "--", "gia-e2e-dummy.service"]
116 logs.query journal unit=gia-e2e-dummy.service  succeeded
    entries: {"source":"init.scope","message":"Stopped gia-e2e-dummy.service - GIA E2E dummy unit."},
             {"source":"init.scope","message":"gia-e2e-dummy.service: Deactivated successfully."}, ...
             {"source":"gia-e2e-dummy.service","message":"gia-e2e-dummy started"}, ...
117 logs.query journal level=warning  succeeded  entries: {"level":"error","source":"init.scope","message":"pam_env(login:session): Unable to open env file: /etc/default/locale ..."}
118 user.message     succeeded res={"shown":true}   (wall; e2euser logged in on pts/0)
119 net.info         succeeded res={"dns":["192.168.65.7"],"nics":[{"mac":"f2:47:35:47:4d:f6","ipv4":["172.17.0.6"],...}],"routes":"default via 172.17.0.1 dev eth0 ..."}
120 wol.send         succeeded res={"sent":1}
121 software.install deb (package 4, gia-e2e-dummy_1.0_all.deb)  succeeded exit=0 (apt-get install -y <file>; dpkg -l: ii gia-e2e-dummy 1.0)
122 session.lock     succeeded exit=0   (loginctl lock-sessions)
123 session.logoff {user: e2euser}  succeeded exit=0   (loginctl terminate-user e2euser)
    journal: "Stopped session-2.scope - Session 2 of User e2euser." "Removed session 2."; afterwards: No sessions.
```

Power, for real (PID 1 is systemd; the container stopping is the reboot):

```
124 power.restart {delay:0}   container StartedAt 12:44:51 -> 12:49:54, RestartCount 0 -> 1
    reports: received, running, failed/interrupted (posted by the restarted agent)
125 power.shutdown {delay:0}  container exited 0, Docker restarted it (RestartCount 2)
    reports: received, running, failed/interrupted
126 agent.ping after both     succeeded  (agent back via its unit, same token: no re-enrol)
audit: {"action":"power.restart",...,"verdict":"accepted"} then {"...","verdict":"failed:interrupted"};
the job ids appear once as accepted: no replay after either restart.
127 power.restart {delay:120, message}  succeeded exit=0
    runs ["/sbin/shutdown", "-r", "+2", "E2E delayed restart, will be cancelled"]
    out=Reboot scheduled for Sun 2026-12-06 12:53:30 UTC, use 'shutdown -c' to cancel.
    logind ScheduledShutdown "reboot" 1796561610572221 -> `shutdown -c` (exit 0) -> "" ; no restart after 130 s
```

Known limit (container only): with `delay 0`, systemd stops the agent before it can post
`succeeded`, so the restarted agent's recovery decides. It counts a `power.*` job as succeeded
only when `boot_time` moved past the job's start; a container shares the host kernel, so
`boot_time` does not change and the job is reported `failed/interrupted`. On a real host (and on
the Windows VM above) the boot time changes and the job is reported `succeeded`. Not changed:
treating every interrupted power job as success would also hide an agent crash.

```
128 pkgmgr.install apt hello     succeeded exit=0
129 pkgmgr.uninstall apt hello   succeeded exit=0
130 software.uninstall deb pkg_id gia-e2e-dummy  succeeded exit=0   (dpkg -l: no packages found for either)
```

Container and image removed afterwards.

## 5. Not run: macOS as root

`sudo` on this Mac needs a password, so the root path was not run. What differs from the
unprivileged run in section 1 (see PRIVILEGE.md, "macOS as root"), and the steps to run it by
hand on a test Mac (not Gavin's working machine for the power steps):

```
# 1. staging reachable from the Mac (here: 127.0.0.1:18480); fresh state, root-owned
sudo mkdir -p /var/root/gia-mgmt-test && sudo chmod 700 /var/root/gia-mgmt-test
sudo ./gia-mgmt-agent-macos-arm64 --api http://127.0.0.1:18480 --id 900000005 \
    --uuid "$(printf gia-e2e-macroot-900000005 | base64)" --pubkey "$(docker exec gia-mgmt-stg php artisan mgmt:pubkey | head -1)" \
    --state /var/root/gia-mgmt-test --interval 5
#    expect: elevated=true, audit=/var/log/gia-rd-mgmt.log, "enrolled for management";
#    ls -l /var/log/gia-rd-mgmt.log -> -rw-r----- root
# 2. queue (tinker, e2e/q.php) and check in mgmt_jobs:
#    user.message      -> dialog appears in the console user's session (launchctl asuser <uid> sudo -u #<uid> osascript),
#                         result shown:true; with nobody at the console: failed/no_user
#    session.lock      -> /usr/bin/pmset displaysleepnow (locks only if "require password immediately" is on)
#    software.install pkg (tiny signed .pkg) -> installer -pkg <file> -target / ; software.list shows the receipt
#    software.install dmg (app in a .dmg)    -> hdiutil attach, ditto <App>.app /Applications/, detach
#    software.uninstall pkg_id [+ app_path]  -> remove the .app bundle if given (symlinks refused), then pkgutil --forget
#    pkgmgr.install brew <tiny formula>      -> runs as the Homebrew owner via sudo -n -H -u <owner> (brew refuses root)
#    script.run zsh run_as user              -> runs as the console user from a /tmp dir chowned to them
#    svc.control on a test LaunchDaemon      -> launchctl kickstart [-k] system/<label> / kill SIGTERM system/<label>
#    proc.kill launchd (pid 1)               -> refused
#    power.restart {delay:600}               -> /sbin/shutdown -r +10 <msg>; cancel: sudo killall shutdown
#                                               (macOS shutdown has no -c)
#    session.logoff                          -> launchctl bootout user/<uid>  (ends the user's GUI session!)
# 3. spool hand-off (client build with --features gia_mgmt only): the root `service` creates
#    /var/run/gia-rd-mgmt (drwx-wx-wt root); the user --server drops heartbeat replies there.
# 4. cleanup: sudo rm -rf /var/root/gia-mgmt-test /var/log/gia-rd-mgmt.log
```

## 6. Headless Linux: the real client `--service` with no session (device 502325109)

First run of the real client with `--features gia_mgmt` (2026-12-07). Built in docker
`rust:1.81` linux/arm64 from this branch: `cargo build --locked --bin rustdesk --features
gia_mgmt,linux-pkg-config`, `GIA_MGMT_PUBKEY` = the staging key, codec libs from Debian
(`libvpx-dev libaom-dev libyuv-dev libopus-dev`; Debian ships no `libyuv.pc`, so a
hand-written one was put on `PKG_CONFIG_PATH`). Debug build, sciter UI (not flutter).
Run as `/usr/bin/rustdesk --service` (systemd unit, root) in a privileged debian:12
container with systemd as PID 1 and no logind session. Root `RustDesk2.toml` options:
`custom-rendezvous-server = host.docker.internal`, `api-server = http://host.docker.internal:18480`.

| phase | observed |
|---|---|
| boot, no session | `gia_mgmt agent started`; 30 s later `no --server running, the service sends the heartbeat`, `sysinfo updated by the service` (device created), `enrolled`. Jobs `agent.ping` and `script.run` (`uid=0`) delivered by the service heartbeat and `succeeded`. strace over 46 s: service 2 `POST /api/heartbeat`. |
| SSH login (logind session 1000 `gia`) | service spawned `sudo -E XDG_RUNTIME_DIR=/run/user/1000 -u gia /usr/bin/rustdesk --server`; 3 s later `--server is running, the service stops its heartbeat`. strace over 50 s: service 0, `--server` 3 heartbeats. A `script.run` queued now came through `--server` -> spool -> root agent, `uid=0`, `succeeded` (first run of the spool hand-off in the real client). |
| logout | `--server` stopped at 18:48:54Z, service resumed at 18:49:25Z (grace 2 x 15 s) with a fresh sysinfo upload; the next `script.run` was delivered by the service, `succeeded`. |

Test-setup artifact, not from this change: on the first login the user `--server` did not
get "sync config from root" in time, generated its own id and pushed its empty config to
root ("config updated, sync to root"), which erased the hand-written `api-server` in root's
config. The run above was repeated with the same options and `RustDesk.toml` in both
configs; on that login `sync config from root` happened normally. A real install configures
the server through the installer/custom client, so this did not occur on the live Ubuntu box.

## Binaries used last

`~/code/gia-mgmt/dist-agent/SHA256SUMS` (code as of 5d21a991f):

```
02491402295da6603073048f747e7fd2491a9d323e99e10169930859594a94dd  gia-mgmt-agent-linux-aarch64
b7e09cc91aa6eb78c6bc0e04a7a1e56a24f3382a7a29be0ab60f38ee51cfecc3  gia-mgmt-agent-linux-x86_64
a5ba5cfbadfa4ffbea7d2e9b4ec71cea7e6e1df52aa291e00a6a8dc70080e784  gia-mgmt-agent-macos-arm64
df1063ca085995588a6af505d186c709924bbfba0d27eb976f8909ed46557931  gia-mgmt-agent-windows-x86_64.exe
```

The x86_64 Linux binary was last run (in section 2) before fixes 4-6; it shares their code
with the aarch64 binary run in section 4.
