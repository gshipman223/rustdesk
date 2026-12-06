//! Job reports posted to `/api/mgmt/report` (spec §3).

use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobState {
    Received,
    Running,
    Downloading,
    Verifying,
    Installing,
    Succeeded,
    Failed,
    TimedOut,
    Rejected,
    RebootRequired,
}

impl JobState {
    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            JobState::Succeeded
                | JobState::Failed
                | JobState::TimedOut
                | JobState::Rejected
                | JobState::RebootRequired
        )
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Progress {
    pub done: u64,
    pub total: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Report {
    pub id: String,
    pub uuid: String,
    pub job_id: String,
    pub state: JobState,
    pub exit_code: Option<i32>,
    pub reason: Option<String>,
    pub output: Option<String>,
    pub result: Option<Value>,
    pub progress: Option<Progress>,
    pub started_at: Option<i64>,
    pub finished_at: Option<i64>,
}

/// Installer exit codes: 3010 (ERROR_SUCCESS_REBOOT_REQUIRED) and 1641 (reboot initiated)
/// are successes that need a reboot.
pub fn state_for_exit(code: Option<i32>, timed_out: bool) -> JobState {
    match (timed_out, code) {
        (true, _) => JobState::TimedOut,
        (_, Some(0)) => JobState::Succeeded,
        (_, Some(3010 | 1641)) => JobState::RebootRequired,
        _ => JobState::Failed,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reboot_required_mapping() {
        assert_eq!(state_for_exit(Some(0), false), JobState::Succeeded);
        assert_eq!(state_for_exit(Some(3010), false), JobState::RebootRequired);
        assert_eq!(state_for_exit(Some(1641), false), JobState::RebootRequired);
        assert_eq!(state_for_exit(Some(1603), false), JobState::Failed);
        assert_eq!(state_for_exit(None, false), JobState::Failed);
        assert_eq!(state_for_exit(Some(0), true), JobState::TimedOut);
        assert!(JobState::RebootRequired.is_terminal() && !JobState::Running.is_terminal());
    }

    #[test]
    fn wire_names() {
        assert_eq!(serde_json::to_value(JobState::TimedOut).unwrap(), "timed_out");
        assert_eq!(serde_json::to_value(JobState::RebootRequired).unwrap(), "reboot_required");
    }
}
