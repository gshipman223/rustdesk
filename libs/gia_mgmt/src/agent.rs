//! Agent runtime: heartbeat `gia_mgmt` handling, enrolment, job workers, reports, telemetry.

use serde_json::{json, Value};
use std::{
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};

use crate::{
    actions::{self, Ctx, Outcome},
    audit::AuditLog,
    envelope::{self, Job, PublicKeys, Rejection},
    exec::Executor,
    params::Action,
    report::{JobState, Progress, Report},
    state::{InstanceLock, SeenJob, State, StateStore},
    telemetry::{self, Collector},
    transport::{Transport, TransportError},
    Os, AGENT_VERSION,
};

pub const MAX_JOBS_PER_REPLY: usize = 10;
const ENROLL_RETRY: Duration = Duration::from_secs(60);
/// Fast-poll hint bounds and lifetime (see PROTOCOL-NOTES.md, proposal P3-1).
pub const POLL_MIN: u64 = 3;
pub const POLL_MAX: u64 = 15;
pub const POLL_HINT_TTL: Duration = Duration::from_secs(120);

pub struct AgentConfig {
    pub id: String,
    /// Base64 uuid exactly as the client sends it in the heartbeat.
    pub uuid: String,
    pub keys: PublicKeys,
    pub state_dir: PathBuf,
    /// `None`: spec §7 default location, falling back to `state_dir`.
    pub audit_path: Option<PathBuf>,
    pub os: Os,
}

#[derive(Clone)]
pub struct Agent {
    inner: Arc<Inner>,
}

struct Inner {
    cfg: AgentConfig,
    transport: Arc<dyn Transport>,
    exec: Arc<dyn Executor>,
    store: StateStore,
    state: Mutex<State>,
    audit: AuditLog,
    collector: Collector,
    install_lock: Mutex<()>,
    telemetry_requested: AtomicBool,
    running: AtomicUsize,
    last_enroll: Mutex<Option<Instant>>,
    poll_hint: Mutex<Option<(Instant, Duration)>>,
    failures: AtomicUsize,
    _lock: InstanceLock,
}

impl Agent {
    pub fn new(cfg: AgentConfig, transport: Arc<dyn Transport>, exec: Arc<dyn Executor>) -> Result<Self, String> {
        let lock = InstanceLock::acquire(&cfg.state_dir)?;
        let store = StateStore::new(cfg.state_dir.clone());
        let mut state = match store.load() {
            Ok(s) => s,
            Err(e) => {
                // Keep the evidence, start clean: spec §9 covers a lost seen set.
                log::error!("gia_mgmt: {e}; moving it aside");
                let _ = std::fs::rename(store.path(), store.path().with_extension("json.corrupt"));
                State::default()
            }
        };
        let collector = Collector::new(cfg.os);
        let now = crate::now();
        state.prune(now);
        let closed = mark_interrupted(&mut state, collector.boot_time(), now);
        store.save(&state)?;
        let audit_path = cfg.audit_path.clone().unwrap_or_else(|| crate::audit::default_path(&cfg.state_dir));
        let audit = AuditLog::new(audit_path);
        for (job_id, action, verdict) in &closed {
            audit.record(job_id, action, "", verdict, None);
        }
        Ok(Self {
            inner: Arc::new(Inner {
                audit,
                store,
                state: Mutex::new(state),
                collector,
                transport,
                exec,
                install_lock: Mutex::new(()),
                telemetry_requested: AtomicBool::new(true),
                running: AtomicUsize::new(0),
                last_enroll: Mutex::new(None),
                poll_hint: Mutex::new(None),
                failures: AtomicUsize::new(0),
                _lock: lock,
                cfg,
            }),
        })
    }

    pub fn is_paused(&self) -> bool {
        self.inner.store.locally_paused() || self.inner.state.lock().unwrap().paused_remote
    }

    pub fn is_enrolled(&self) -> bool {
        self.inner.state.lock().unwrap().token.is_some()
    }

    pub fn audit_path(&self) -> PathBuf {
        self.inner.audit.path().to_path_buf()
    }

    /// Jobs still running on worker threads.
    pub fn running_jobs(&self) -> usize {
        self.inner.running.load(Ordering::SeqCst)
    }

    pub fn wait_idle(&self, timeout: Duration) -> bool {
        let start = Instant::now();
        while self.running_jobs() > 0 {
            if start.elapsed() > timeout {
                return false;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        true
    }

    /// True once after `status.refresh` (or at start): send telemetry now.
    pub fn take_telemetry_request(&self) -> bool {
        self.inner.telemetry_requested.swap(false, Ordering::SeqCst)
    }

    /// Heartbeat interval the console asked for, while the hint is fresh.
    pub fn poll_interval(&self) -> Option<Duration> {
        let hint = self.inner.poll_hint.lock().unwrap();
        hint.filter(|(at, _)| at.elapsed() < POLL_HINT_TTL).map(|(_, d)| d)
    }

    /// Handle the `gia_mgmt` value of a heartbeat reply. Blocking network calls (enrolment,
    /// `received`/`rejected` reports) happen here; jobs run on their own threads.
    pub fn on_heartbeat_reply(&self, reply: &Value) {
        if reply.get("v").and_then(Value::as_u64) != Some(1) {
            log::warn!("gia_mgmt: ignoring reply with unknown version");
            return;
        }
        if let Some(p) = reply.get("poll").and_then(Value::as_u64) {
            let secs = p.clamp(POLL_MIN, POLL_MAX);
            *self.inner.poll_hint.lock().unwrap() = Some((Instant::now(), Duration::from_secs(secs)));
        }
        if reply.get("enroll").and_then(Value::as_u64) == Some(1) {
            self.enroll();
        }
        let Some(token) = self.inner.state.lock().unwrap().token.clone() else {
            log::trace!("gia_mgmt: not enrolled, jobs wait");
            return;
        };
        if let Some(jobs) = reply.get("jobs").and_then(Value::as_array) {
            for env in jobs.iter().take(MAX_JOBS_PER_REPLY) {
                self.handle_envelope(env, &token);
            }
        }
    }

    fn enroll(&self) {
        {
            let mut last = self.inner.last_enroll.lock().unwrap();
            if last.map(|t| t.elapsed() < ENROLL_RETRY).unwrap_or(false) {
                return;
            }
            *last = Some(Instant::now());
        }
        let nonce = {
            let mut st = self.inner.state.lock().unwrap();
            if st.nonce.is_none() {
                match crate::random_b64url(32) {
                    Ok(n) => st.nonce = Some(n),
                    Err(e) => {
                        log::error!("gia_mgmt: no randomness for the enrolment nonce: {e}");
                        return;
                    }
                }
                if let Err(e) = self.inner.store.save(&st) {
                    log::error!("gia_mgmt: {e}");
                    return;
                }
            }
            st.nonce.clone().unwrap_or_default()
        };
        let cfg = &self.inner.cfg;
        let body = json!({
            "id": cfg.id, "uuid": cfg.uuid, "agent_version": AGENT_VERSION,
            "os": cfg.os.as_str(), "arch": crate::arch(), "nonce": nonce,
        });
        let reply = match self.inner.transport.post_json("/api/mgmt/enroll", &body, None) {
            Ok(v) => v,
            Err(TransportError::Status(_, b)) => crate::transport::parse_body(&b),
            Err(e) => {
                log::warn!("gia_mgmt: enrolment failed: {e}");
                return;
            }
        };
        match reply.get("token").and_then(Value::as_str) {
            Some(token) if !token.is_empty() && token.len() <= 256 => {
                let mut st = self.inner.state.lock().unwrap();
                st.token = Some(token.to_owned());
                if let Err(e) = self.inner.store.save(&st) {
                    log::error!("gia_mgmt: enrolled but could not store the token: {e}");
                }
                drop(st);
                self.inner.audit.record("-", "enroll", "", "enrolled", None);
                log::info!("gia_mgmt: enrolled for management");
                self.inner.telemetry_requested.store(true, Ordering::SeqCst);
            }
            _ => {
                let err = reply.get("error").and_then(Value::as_str).unwrap_or("unexpected reply");
                log::info!("gia_mgmt: enrolment not granted: {err}");
            }
        }
    }

    fn base_report(&self, job_id: &str, state: JobState) -> Report {
        Report {
            id: self.inner.cfg.id.clone(),
            uuid: self.inner.cfg.uuid.clone(),
            job_id: job_id.to_owned(),
            state,
            exit_code: None,
            reason: None,
            output: None,
            result: None,
            progress: None,
            started_at: None,
            finished_at: None,
        }
    }

    fn post_report(&self, report: &Report, token: &str) -> bool {
        let body = match serde_json::to_value(report) {
            Ok(b) => b,
            Err(_) => return false,
        };
        match self.inner.transport.post_json("/api/mgmt/report", &body, Some(token)) {
            Ok(_) => {
                self.inner.failures.store(0, Ordering::Relaxed);
                true
            }
            Err(e) => {
                // One line per ten consecutive failures: a console outage must not flood the log.
                if self.inner.failures.fetch_add(1, Ordering::Relaxed) % 10 == 0 {
                    log::warn!("gia_mgmt: report for {} not delivered: {e}", report.job_id);
                }
                false
            }
        }
    }

    /// Store `report` as the job's latest state and send it.
    fn report(&self, report: Report) {
        let Some(token) = self.inner.state.lock().unwrap().token.clone() else {
            return;
        };
        let delivered = self.post_report(&report, &token);
        let mut st = self.inner.state.lock().unwrap();
        if let Some(seen) = st.seen.get_mut(&report.job_id) {
            // Never let a late progress report overwrite a terminal one.
            let terminal = seen.last.as_ref().map(|r| r.state.is_terminal()).unwrap_or(false);
            if !terminal || report.state.is_terminal() {
                seen.last = Some(report);
                seen.delivered = delivered;
            }
            if let Err(e) = self.inner.store.save(&st) {
                log::error!("gia_mgmt: {e}");
            }
        }
    }

    fn reject(&self, r: &Rejection, action: &str, issuer: &str, token: &str) {
        let jid = r.job_id.clone().unwrap_or_else(|| "-".into());
        self.inner.audit.record(&jid, action, issuer, &format!("rejected:{}", r.reason), None);
        log::warn!("gia_mgmt: rejected job {jid}: {} ({})", r.reason, r.detail);
        if r.job_id.is_some() {
            let mut rep = self.base_report(&jid, JobState::Rejected);
            rep.reason = Some(r.reason.to_owned());
            rep.output = Some(r.detail.clone());
            rep.finished_at = Some(crate::now());
            self.post_report(&rep, token);
        }
    }

    fn handle_envelope(&self, env: &Value, token: &str) {
        let cfg = &self.inner.cfg;
        let now = crate::now();
        let job = match envelope::check_envelope(env, &cfg.keys, &cfg.id, &cfg.uuid, now) {
            Ok(j) => j,
            Err(r) => return self.reject(&r, "-", "", token),
        };
        // Step 4 with the spec §9 resolution: a re-delivered job gets its latest report again.
        let previous = self.inner.state.lock().unwrap().seen.get(&job.job_id).cloned();
        if let Some(seen) = previous {
            match seen.last {
                Some(last) => {
                    if self.post_report(&last, token) {
                        if let Some(s) = self.inner.state.lock().unwrap().seen.get_mut(&job.job_id) {
                            s.delivered = true;
                        }
                    }
                }
                None => self.reject(
                    &Rejection { reason: "replay", job_id: Some(job.job_id.clone()), detail: "seen in an earlier run".into() },
                    &job.action,
                    &job.issuer,
                    token,
                ),
            }
            return;
        }
        let verdict = envelope::check_action(&job, cfg.os).and_then(|a| {
            if self.is_paused() && !a.allowed_while_paused() {
                Err(Rejection { reason: "paused", job_id: Some(job.job_id.clone()), detail: "management is paused on this device".into() })
            } else {
                Ok(a)
            }
        });
        let initial = match &verdict {
            Ok(_) => self.base_report(&job.job_id, JobState::Received),
            Err(r) => {
                let mut rep = self.base_report(&job.job_id, JobState::Rejected);
                rep.reason = Some(r.reason.to_owned());
                rep.output = Some(r.detail.clone());
                rep.finished_at = Some(now);
                rep
            }
        };
        {
            let mut st = self.inner.state.lock().unwrap();
            st.seen.insert(
                job.job_id.clone(),
                SeenJob { expires_at: job.expires_at, action: job.action.clone(), last: Some(initial.clone()), delivered: false },
            );
            if let Err(e) = self.inner.store.save(&st) {
                // Without a durable seen entry the job could run twice: do not run it.
                log::error!("gia_mgmt: {e}; not running {}", job.job_id);
                st.seen.remove(&job.job_id);
                return;
            }
        }
        let action = match verdict {
            Ok(a) => a,
            Err(r) => {
                self.inner.audit.record(&job.job_id, &job.action, &job.issuer, &format!("rejected:{}", r.reason), None);
                log::warn!("gia_mgmt: rejected job {}: {} ({})", job.job_id, r.reason, r.detail);
                self.report(initial);
                return;
            }
        };
        self.inner.audit.record(&job.job_id, &job.action, &job.issuer, "accepted", None);
        log::info!("gia_mgmt: accepted job {} {} from {}", job.job_id, job.action, job.issuer);
        self.report(initial);
        // Pause takes effect before the next job in the same reply is looked at.
        if matches!(action, Action::Pause { .. }) {
            return self.run_job(&job, &action);
        }
        self.inner.running.fetch_add(1, Ordering::SeqCst);
        let agent = self.clone();
        let spawned = std::thread::Builder::new()
            .name(format!("gia-mgmt-{}", job.job_id))
            .spawn(move || {
                agent.run_job(&job, &action);
                agent.inner.running.fetch_sub(1, Ordering::SeqCst);
            });
        if let Err(e) = spawned {
            self.inner.running.fetch_sub(1, Ordering::SeqCst);
            log::error!("gia_mgmt: cannot start a worker: {e}");
        }
    }

    fn run_job(&self, job: &Job, action: &Action) {
        let started = crate::now();
        let mut running = self.base_report(&job.job_id, JobState::Running);
        running.started_at = Some(started);
        self.report(running);
        let outcome = match action {
            Action::Ping => Outcome::ok(json!({
                "version": AGENT_VERSION, "elevated": telemetry::is_elevated(),
                "agent_user": telemetry::agent_user(), "paused": self.is_paused(),
            })),
            Action::StatusRefresh => {
                self.telemetry_tick();
                Outcome::ok(json!({ "telemetry": "sent" }))
            }
            Action::Pause { paused } => {
                let mut st = self.inner.state.lock().unwrap();
                st.paused_remote = *paused;
                match self.inner.store.save(&st) {
                    Ok(()) => Outcome::ok(json!({ "paused": *paused, "local_pause": self.inner.store.locally_paused() })),
                    Err(e) => Outcome::fail("io", e),
                }
            }
            other => {
                let token = self.inner.state.lock().unwrap().token.clone().unwrap_or_default();
                let work_dir = self.inner.cfg.state_dir.join("work");
                let progress = |state: JobState, progress: Option<Progress>| {
                    let mut r = self.base_report(&job.job_id, state);
                    r.progress = progress;
                    r.started_at = Some(started);
                    self.report(r);
                };
                let ctx = Ctx {
                    os: self.inner.cfg.os,
                    exec: self.inner.exec.as_ref(),
                    transport: self.inner.transport.as_ref(),
                    token: &token,
                    work_dir: &work_dir,
                    job_id: &job.job_id,
                    progress: &progress,
                    install_lock: &self.inner.install_lock,
                    elevated: telemetry::is_elevated(),
                };
                actions::run_action(&ctx, other)
            }
        };
        let mut fin = self.base_report(&job.job_id, outcome.state);
        fin.exit_code = outcome.exit_code;
        fin.reason = outcome.reason;
        fin.output = outcome.output.map(|o| crate::cap_tail(o.as_bytes(), crate::OUTPUT_CAP));
        fin.result = outcome.result;
        fin.started_at = Some(started);
        fin.finished_at = Some(crate::now());
        if fin.state == JobState::RebootRequired {
            self.inner.state.lock().unwrap().reboot_required_at = Some(crate::now());
        }
        let verdict = serde_json::to_value(fin.state).ok().and_then(|v| v.as_str().map(str::to_owned)).unwrap_or_default();
        self.inner.audit.record(&job.job_id, &job.action, &job.issuer, &verdict, fin.exit_code);
        log::info!("gia_mgmt: job {} {} finished: {verdict}", job.job_id, job.action);
        self.report(fin);
    }

    /// Post telemetry (spec §5) and retry undelivered reports. Call every 60 s.
    pub fn telemetry_tick(&self) {
        let (token, reboot_flag) = {
            let st = self.inner.state.lock().unwrap();
            let boot = self.inner.collector.boot_time();
            (st.token.clone(), st.reboot_required_at.map(|t| t > boot).unwrap_or(false))
        };
        let Some(token) = token else {
            return;
        };
        let cfg = &self.inner.cfg;
        let mut body = self.inner.collector.collect(self.inner.exec.as_ref(), reboot_flag);
        body["id"] = json!(cfg.id);
        body["uuid"] = json!(cfg.uuid);
        body["ts"] = json!(crate::now());
        body["agent_version"] = json!(AGENT_VERSION);
        body["mgmt_paused"] = json!(self.is_paused());
        if let Err(e) = self.inner.transport.post_json("/api/mgmt/telemetry", &body, Some(&token)) {
            if self.inner.failures.fetch_add(1, Ordering::Relaxed) % 10 == 0 {
                log::warn!("gia_mgmt: telemetry not delivered: {e}");
            }
        }
        self.retry_reports(&token);
    }

    fn retry_reports(&self, token: &str) {
        let pending: Vec<Report> = {
            let mut st = self.inner.state.lock().unwrap();
            st.prune(crate::now());
            st.seen.values().filter(|s| !s.delivered).filter_map(|s| s.last.clone()).take(MAX_JOBS_PER_REPLY).collect()
        };
        for r in pending {
            if self.post_report(&r, token) {
                let mut st = self.inner.state.lock().unwrap();
                if let Some(s) = st.seen.get_mut(&r.job_id) {
                    if s.last.as_ref() == Some(&r) {
                        s.delivered = true;
                    }
                }
            } else {
                break;
            }
        }
        let st = self.inner.state.lock().unwrap();
        if let Err(e) = self.inner.store.save(&st) {
            log::error!("gia_mgmt: {e}");
        }
    }
}

/// A job that was mid-flight when the agent stopped gets a terminal state: power actions
/// followed by a reboot succeeded, as did a logoff (ending the session restarts the
/// Windows `--server` the agent lives in); anything else was interrupted.
/// Returns (job id, action, verdict) for the audit log.
fn mark_interrupted(state: &mut State, boot_time: i64, now: i64) -> Vec<(String, String, String)> {
    let mut closed = Vec::new();
    for (job_id, seen) in state.seen.iter_mut() {
        let Some(last) = seen.last.as_mut() else { continue };
        if last.state.is_terminal() {
            continue;
        }
        let started = last.started_at.unwrap_or(0);
        if seen.action.starts_with("power.") && boot_time > started && started > 0 {
            last.state = JobState::Succeeded;
            last.reason = None;
            last.output = Some("the device restarted after the command".into());
        } else if seen.action == "session.logoff" && started > 0 {
            last.state = JobState::Succeeded;
            last.reason = None;
            last.output = Some("the agent restarted after the logoff".into());
        } else {
            last.state = JobState::Failed;
            last.reason = Some("interrupted".into());
            last.output = Some("the agent stopped before the job finished".into());
        }
        last.finished_at = Some(now);
        last.progress = None;
        seen.delivered = false;
        let state = serde_json::to_value(last.state).ok().and_then(|v| v.as_str().map(str::to_owned)).unwrap_or_default();
        let verdict = match &last.reason {
            Some(r) => format!("{state}:{r}"),
            None => state,
        };
        closed.push((job_id.clone(), seen.action.clone(), verdict));
    }
    closed
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        envelope::tests::{job_value, sign_raw, test_keys},
        exec::{Cmd, ExecOutput},
    };
    use std::io::Write;

    #[derive(Default)]
    struct MockTransport {
        posts: Mutex<Vec<(String, Value, Option<String>)>>,
        enroll_reply: Mutex<Option<Value>>,
        fail_reports: AtomicBool,
    }

    impl MockTransport {
        fn reports(&self) -> Vec<Value> {
            self.posts.lock().unwrap().iter().filter(|p| p.0 == "/api/mgmt/report").map(|p| p.1.clone()).collect()
        }
        fn states(&self, job: &str) -> Vec<String> {
            self.reports().iter().filter(|r| r["job_id"] == job).map(|r| r["state"].as_str().unwrap().to_owned()).collect()
        }
    }

    impl Transport for MockTransport {
        fn post_json(&self, path: &str, body: &Value, bearer: Option<&str>) -> Result<Value, TransportError> {
            self.posts.lock().unwrap().push((path.into(), body.clone(), bearer.map(str::to_owned)));
            match path {
                "/api/mgmt/enroll" => Ok(self.enroll_reply.lock().unwrap().clone().unwrap_or(json!({"token": "TOKEN"}))),
                "/api/mgmt/report" if self.fail_reports.load(Ordering::SeqCst) => Err(TransportError::Io("down".into())),
                _ => Ok(json!({"ok": true})),
            }
        }
        fn get_file(&self, _: &str, _: &str, _: &mut dyn Write, _: u64) -> Result<u64, TransportError> {
            Err(TransportError::Status(404, "".into()))
        }
        fn upload_file(&self, _: &str, _: &str, _: &std::path::Path) -> Result<Value, TransportError> {
            Ok(json!({"ok": true}))
        }
    }

    #[derive(Default)]
    struct MockExec {
        runs: Mutex<Vec<Vec<String>>>,
    }

    impl Executor for MockExec {
        fn run(&self, cmd: &Cmd, _: Duration, _: usize) -> ExecOutput {
            self.runs.lock().unwrap().push(cmd.argv());
            ExecOutput { exit_code: Some(0), ..Default::default() }
        }
        fn spawn_detached(&self, cmd: &Cmd) -> Result<(), String> {
            self.runs.lock().unwrap().push(cmd.argv());
            Ok(())
        }
    }

    const UUID: &str = "Z2lhLXZlY3Rvci1kZXZpY2U=";

    fn agent(dir: &std::path::Path) -> (Agent, Arc<MockTransport>, Arc<MockExec>) {
        let t = Arc::new(MockTransport::default());
        let e = Arc::new(MockExec::default());
        let cfg = AgentConfig {
            id: "10001".into(),
            uuid: UUID.into(),
            keys: test_keys(),
            state_dir: dir.to_path_buf(),
            audit_path: Some(dir.join("audit.log")),
            os: Os::Linux,
        };
        (Agent::new(cfg, t.clone(), e.clone()).unwrap(), t, e)
    }

    fn env(job_id: &str, action: &str, params: Value) -> Value {
        sign_raw(job_value(job_id, action, params, crate::now()).to_string().as_bytes())
    }

    fn reply(jobs: Vec<Value>) -> Value {
        json!({"v": 1, "jobs": jobs})
    }

    const J1: &str = "01JF8000000000000000000001";
    const J2: &str = "01JF8000000000000000000002";

    #[test]
    fn enrol_then_run_ping() {
        let dir = tempfile::tempdir().unwrap();
        let (a, t, _) = agent(dir.path());
        // Not enrolled: jobs wait (not even marked seen).
        a.on_heartbeat_reply(&reply(vec![env(J1, "agent.ping", json!({}))]));
        assert!(t.reports().is_empty());
        a.on_heartbeat_reply(&json!({"v": 1, "enroll": 1, "jobs": [env(J1, "agent.ping", json!({}))]}));
        assert!(a.wait_idle(Duration::from_secs(5)));
        let enroll = t.posts.lock().unwrap().iter().find(|p| p.0 == "/api/mgmt/enroll").unwrap().1.clone();
        assert_eq!(enroll["id"], "10001");
        assert_eq!(enroll["uuid"], UUID);
        assert!(enroll["nonce"].as_str().unwrap().len() >= 43);
        assert_eq!(t.states(J1), vec!["received", "running", "succeeded"]);
        let last = t.reports().pop().unwrap();
        assert_eq!(last["result"]["version"], AGENT_VERSION);
        assert!(t.posts.lock().unwrap().iter().filter(|p| p.0 == "/api/mgmt/report").all(|p| p.2.as_deref() == Some("TOKEN")));
        let audit = std::fs::read_to_string(dir.path().join("audit.log")).unwrap();
        assert!(audit.contains("\"verdict\":\"accepted\"") && audit.contains("\"verdict\":\"succeeded\""));
        assert!(a.is_enrolled());
    }

    fn enrolled(dir: &std::path::Path) -> (Agent, Arc<MockTransport>, Arc<MockExec>) {
        let store = StateStore::new(dir);
        store.save(&State { token: Some("TOKEN".into()), ..Default::default() }).unwrap();
        agent(dir)
    }

    #[test]
    fn redelivery_reposts_latest_state_and_never_reruns() {
        let dir = tempfile::tempdir().unwrap();
        let (a, t, e) = enrolled(dir.path());
        let job = env(J1, "session.lock", json!({}));
        a.on_heartbeat_reply(&reply(vec![job.clone()]));
        assert!(a.wait_idle(Duration::from_secs(5)));
        let runs = e.runs.lock().unwrap().len();
        a.on_heartbeat_reply(&reply(vec![job]));
        assert!(a.wait_idle(Duration::from_secs(5)));
        assert_eq!(e.runs.lock().unwrap().len(), runs, "re-delivery must not run again");
        assert_eq!(t.states(J1), vec!["received", "running", "succeeded", "succeeded"]);
    }

    #[test]
    fn replay_after_state_loss_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let mut st = State { token: Some("TOKEN".into()), ..Default::default() };
        st.seen.insert(J1.into(), SeenJob { expires_at: crate::now() + 600, ..Default::default() });
        StateStore::new(dir.path()).save(&st).unwrap();
        let (a, t, e) = agent(dir.path());
        a.on_heartbeat_reply(&reply(vec![env(J1, "session.lock", json!({}))]));
        assert_eq!(t.states(J1), vec!["rejected"]);
        assert_eq!(t.reports()[0]["reason"], "replay");
        assert!(e.runs.lock().unwrap().is_empty());
    }

    #[test]
    fn rejections_are_reported_and_never_run() {
        let dir = tempfile::tempdir().unwrap();
        let (a, t, e) = enrolled(dir.path());
        let mut forged = env(J2, "session.lock", json!({}));
        forged["kid"] = json!("deadbeef");
        let expired = sign_raw(job_value("01JF8000000000000000000003", "session.lock", json!({}), 1000).to_string().as_bytes());
        a.on_heartbeat_reply(&reply(vec![
            env(J1, "svc.control", json!({"name": "svc; rm -rf /", "op": "stop"})),
            forged,
            expired,
            env("01JF8000000000000000000004", "shell.exec", json!({})),
        ]));
        assert!(a.wait_idle(Duration::from_secs(5)));
        let reasons: Vec<(String, String)> = t
            .reports()
            .iter()
            .map(|r| (r["job_id"].as_str().unwrap().to_owned(), r["reason"].as_str().unwrap_or("").to_owned()))
            .collect();
        assert_eq!(
            reasons,
            vec![
                (J1.to_owned(), "bad_params".to_owned()),
                (J2.to_owned(), "bad_signature".to_owned()),
                ("01JF8000000000000000000003".to_owned(), "expired".to_owned()),
                ("01JF8000000000000000000004".to_owned(), "unsupported_action".to_owned()),
            ]
        );
        assert!(e.runs.lock().unwrap().is_empty());
    }

    #[test]
    fn pause_blocks_actions_but_not_ping_or_unpause() {
        let dir = tempfile::tempdir().unwrap();
        let (a, t, e) = enrolled(dir.path());
        a.on_heartbeat_reply(&reply(vec![env(J1, "agent.pause", json!({"paused": true}))]));
        assert!(a.wait_idle(Duration::from_secs(5)));
        assert!(a.is_paused());
        a.on_heartbeat_reply(&reply(vec![
            env(J2, "session.lock", json!({})),
            env("01JF8000000000000000000003", "agent.ping", json!({})),
        ]));
        assert!(a.wait_idle(Duration::from_secs(5)));
        assert_eq!(t.states(J2), vec!["rejected"]);
        assert_eq!(t.states("01JF8000000000000000000003").last().unwrap(), "succeeded");
        assert!(e.runs.lock().unwrap().is_empty());
        // Pause and a job in the same reply: the pause applies first, unpause too.
        a.on_heartbeat_reply(&reply(vec![
            env("01JF8000000000000000000005", "agent.pause", json!({"paused": false})),
            env("01JF8000000000000000000006", "session.lock", json!({})),
            env("01JF8000000000000000000007", "agent.pause", json!({"paused": true})),
            env("01JF8000000000000000000008", "session.lock", json!({})),
        ]));
        assert!(a.wait_idle(Duration::from_secs(5)));
        assert_eq!(t.states("01JF8000000000000000000006").last().unwrap(), "succeeded");
        assert_eq!(t.states("01JF8000000000000000000008"), vec!["rejected"]);
        // A remote unpause cannot override the local kill switch.
        StateStore::new(dir.path()).set_local_pause(true).unwrap();
        a.on_heartbeat_reply(&reply(vec![env("01JF8000000000000000000004", "agent.pause", json!({"paused": false}))]));
        assert!(a.wait_idle(Duration::from_secs(5)));
        assert!(a.is_paused());
        StateStore::new(dir.path()).set_local_pause(false).unwrap();
        assert!(!a.is_paused());
    }

    #[test]
    fn undelivered_reports_are_retried_by_the_tick() {
        let dir = tempfile::tempdir().unwrap();
        let (a, t, _) = enrolled(dir.path());
        t.fail_reports.store(true, Ordering::SeqCst);
        a.on_heartbeat_reply(&reply(vec![env(J1, "session.lock", json!({}))]));
        assert!(a.wait_idle(Duration::from_secs(5)));
        t.posts.lock().unwrap().clear();
        t.fail_reports.store(false, Ordering::SeqCst);
        a.telemetry_tick();
        assert_eq!(t.states(J1), vec!["succeeded"]);
        let tel = t.posts.lock().unwrap().iter().find(|p| p.0 == "/api/mgmt/telemetry").unwrap().1.clone();
        assert_eq!((tel["id"].as_str(), tel["mgmt_paused"].as_bool()), (Some("10001"), Some(false)));
        t.posts.lock().unwrap().clear();
        a.telemetry_tick();
        assert!(t.states(J1).is_empty());
    }

    #[test]
    fn interrupted_jobs_get_a_terminal_state() {
        let mut st = State::default();
        let mut running = Report {
            id: "1".into(), uuid: "u".into(), job_id: J1.into(), state: JobState::Running, exit_code: None,
            reason: None, output: None, result: None, progress: None, started_at: Some(100), finished_at: None,
        };
        st.seen.insert(J1.into(), SeenJob { expires_at: 0, action: "power.restart".into(), last: Some(running.clone()), delivered: true });
        running.job_id = J2.into();
        st.seen.insert(J2.into(), SeenJob { expires_at: 0, action: "script.run".into(), last: Some(running.clone()), delivered: true });
        running.job_id = "01JF8000000000000000000003".into();
        st.seen.insert(running.job_id.clone(), SeenJob { expires_at: 0, action: "session.logoff".into(), last: Some(running), delivered: true });
        let closed = mark_interrupted(&mut st, 200, 300);
        assert_eq!(closed.len(), 3);
        assert!(closed.contains(&(J2.to_owned(), "script.run".to_owned(), "failed:interrupted".to_owned())));
        assert_eq!(st.seen["01JF8000000000000000000003"].last.as_ref().unwrap().state, JobState::Succeeded);
        assert_eq!(st.seen[J1].last.as_ref().unwrap().state, JobState::Succeeded);
        let j2 = st.seen[J2].last.as_ref().unwrap();
        assert_eq!((j2.state, j2.reason.as_deref()), (JobState::Failed, Some("interrupted")));
        assert!(!st.seen[J2].delivered);
    }

    #[test]
    fn enrolment_refusal_keeps_existing_token() {
        let dir = tempfile::tempdir().unwrap();
        let (a, t, _) = enrolled(dir.path());
        *t.enroll_reply.lock().unwrap() = Some(json!({"error": "already_enrolled"}));
        a.on_heartbeat_reply(&json!({"v": 1, "enroll": 1}));
        assert!(a.is_enrolled());
        let nonce1 = StateStore::new(dir.path()).load().unwrap().nonce;
        assert!(nonce1.is_some());
    }

    #[test]
    fn poll_hint_is_clamped() {
        let dir = tempfile::tempdir().unwrap();
        let (a, _, _) = enrolled(dir.path());
        assert_eq!(a.poll_interval(), None);
        a.on_heartbeat_reply(&json!({"v": 1, "poll": 1}));
        assert_eq!(a.poll_interval(), Some(Duration::from_secs(POLL_MIN)));
        a.on_heartbeat_reply(&json!({"v": 1, "poll": 999}));
        assert_eq!(a.poll_interval(), Some(Duration::from_secs(POLL_MAX)));
    }

    #[test]
    fn second_agent_on_same_state_dir_refused() {
        let dir = tempfile::tempdir().unwrap();
        let (_a, _, _) = enrolled(dir.path());
        let cfg = AgentConfig {
            id: "10001".into(), uuid: UUID.into(), keys: test_keys(), state_dir: dir.path().to_path_buf(),
            audit_path: None, os: Os::Linux,
        };
        assert!(Agent::new(cfg, Arc::new(MockTransport::default()), Arc::new(MockExec::default())).is_err());
    }
}
