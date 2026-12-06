//! The agent's own control thread for embedding in the client: receives heartbeat values
//! (channel or spool), runs the 60 s telemetry tick, rebuilds the agent if the device id
//! changes. Never blocks the caller's heartbeat loop.

use serde_json::Value;
use std::{
    path::PathBuf,
    sync::mpsc::{Receiver, RecvTimeoutError},
    time::{Duration, Instant},
};

use crate::Agent;

const TICK: Duration = Duration::from_secs(2);
const TELEMETRY: Duration = Duration::from_secs(60);
const RETRY_BUILD: Duration = Duration::from_secs(30);

pub struct Hooks {
    /// Build an agent for the current id/config; `None` while not configured yet.
    pub build: Box<dyn Fn() -> Option<Agent> + Send>,
    /// Current device id, to notice an id change.
    pub current_id: Box<dyn Fn() -> String + Send>,
    /// Spool directory to drain (macOS/Linux root service).
    pub spool: Option<PathBuf>,
}

pub fn spawn(hooks: Hooks, rx: Receiver<Value>) -> std::io::Result<()> {
    std::thread::Builder::new()
        .name("gia-mgmt".into())
        .spawn(move || run(hooks, rx))
        .map(|_| ())
}

fn run(hooks: Hooks, rx: Receiver<Value>) {
    let mut agent: Option<(String, Agent)> = None;
    let mut last_build: Option<Instant> = None;
    let mut last_telemetry: Option<Instant> = None;
    loop {
        let incoming = match rx.recv_timeout(TICK) {
            Ok(v) => Some(v),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) if hooks.spool.is_some() => {
                std::thread::sleep(TICK);
                None
            }
            Err(RecvTimeoutError::Disconnected) => return,
        };
        let id = (hooks.current_id)();
        if agent.as_ref().map(|(aid, _)| *aid != id).unwrap_or(false) {
            log::info!("gia_mgmt: device id changed, restarting the agent");
            agent = None;
        }
        if agent.is_none() && last_build.map(|t| t.elapsed() >= RETRY_BUILD).unwrap_or(true) {
            last_build = Some(Instant::now());
            agent = (hooks.build)().map(|a| (id.clone(), a));
        }
        let Some((_, a)) = agent.as_ref() else {
            continue;
        };
        let mut values: Vec<Value> = incoming.into_iter().collect();
        values.extend(rx.try_iter());
        #[cfg(unix)]
        if let Some(dir) = &hooks.spool {
            values.extend(crate::spool::drain(dir));
        }
        for v in &values {
            a.on_heartbeat_reply(v);
        }
        let due = last_telemetry.map(|t| t.elapsed() >= TELEMETRY).unwrap_or(true);
        if a.take_telemetry_request() || due {
            a.telemetry_tick();
            last_telemetry = Some(Instant::now());
        }
    }
}
