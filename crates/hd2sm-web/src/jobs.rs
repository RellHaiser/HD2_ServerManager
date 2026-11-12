//! Long tasks the admin site starts for a server (Phase 4d): rebuilding its instance (stop, build, start
//! again) and verifying it. One job per server at a time; the last one stays visible until the next
//! starts. Jobs live in memory: a restart of hd2sm forgets them (a build that was cut off leaves the old
//! folder in place).

use std::collections::HashMap;
use std::sync::Mutex;

use hd2sm_core::model::ServerId;
use jiff::Timestamp;
use serde::Serialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum JobKind {
    Rebuild,
    Verify,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum JobState {
    /// A rebuild waits for the server to empty (with the countdown for players still on).
    Waiting,
    Stopping,
    Building,
    Starting,
    Verifying,
    Done,
    Failed,
    /// Called off while waiting, before anything changed.
    Cancelled,
}

impl JobState {
    pub fn running(self) -> bool {
        !matches!(self, Self::Done | Self::Failed | Self::Cancelled)
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Waiting => "waiting for the server to empty",
            Self::Stopping => "stopping the server",
            Self::Building => "building the instance",
            Self::Starting => "starting the server",
            Self::Verifying => "reading every file",
            Self::Done => "done",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Job {
    pub kind: JobKind,
    pub state: JobState,
    /// The outcome, or what is happening.
    pub message: String,
    pub details: Vec<String>,
    /// Who started it.
    pub by: String,
    pub started_at: Timestamp,
    pub finished_at: Option<Timestamp>,
    /// Someone asked to call it off (only while waiting).
    #[serde(skip)]
    pub cancel_requested: bool,
}

impl Job {
    pub fn new(kind: JobKind, state: JobState, by: String, now: Timestamp) -> Self {
        Self {
            kind,
            state,
            message: state.label().to_owned(),
            details: Vec::new(),
            by,
            started_at: now,
            finished_at: None,
            cancel_requested: false,
        }
    }
}

#[derive(Debug, Default)]
pub struct Jobs {
    jobs: Mutex<HashMap<ServerId, Job>>,
}

impl Jobs {
    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<ServerId, Job>> {
        self.jobs
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Starts a job, unless one is running for the server (that one is returned).
    pub fn begin(&self, server: ServerId, job: Job) -> Result<(), Job> {
        let mut jobs = self.lock();
        if let Some(running) = jobs.get(&server).filter(|j| j.state.running()) {
            return Err(running.clone());
        }
        jobs.insert(server, job);
        Ok(())
    }

    /// Moves a running job to another step.
    pub fn step(&self, server: ServerId, state: JobState) {
        if let Some(job) = self.lock().get_mut(&server) {
            job.state = state;
            job.message = state.label().to_owned();
        }
    }

    /// Ends a job.
    pub fn finish(
        &self,
        server: ServerId,
        ok: bool,
        message: String,
        details: Vec<String>,
        now: Timestamp,
    ) {
        if let Some(job) = self.lock().get_mut(&server) {
            job.state = if ok { JobState::Done } else { JobState::Failed };
            job.message = message;
            job.details = details;
            job.finished_at = Some(now);
        }
    }

    /// Sets what a running job shows.
    pub fn say(&self, server: ServerId, message: String) {
        if let Some(job) = self.lock().get_mut(&server).filter(|j| j.state.running()) {
            job.message = message;
        }
    }

    /// Asks a waiting job to stop; `false` when no job of the server is waiting.
    pub fn request_cancel(&self, server: ServerId) -> bool {
        match self.lock().get_mut(&server) {
            Some(job) if job.state == JobState::Waiting => {
                job.cancel_requested = true;
                true
            }
            _ => false,
        }
    }

    pub fn cancel_requested(&self, server: ServerId) -> bool {
        self.get(server).is_some_and(|j| j.cancel_requested)
    }

    /// Ends a waiting job that was called off.
    pub fn cancelled(&self, server: ServerId, now: Timestamp) {
        if let Some(job) = self.lock().get_mut(&server) {
            job.state = JobState::Cancelled;
            job.message = "called off before anything changed".into();
            job.finished_at = Some(now);
        }
    }

    pub fn get(&self, server: ServerId) -> Option<Job> {
        self.lock().get(&server).cloned()
    }

    /// A job is running for the server.
    pub fn running(&self, server: ServerId) -> bool {
        self.get(server).is_some_and(|j| j.state.running())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_running_job_per_server() {
        let jobs = Jobs::default();
        let now = Timestamp::UNIX_EPOCH;
        let job = |kind| Job::new(kind, JobState::Building, "admin".into(), now);
        jobs.begin(ServerId(1), job(JobKind::Rebuild)).unwrap();
        assert!(jobs.running(ServerId(1)));
        assert!(jobs.begin(ServerId(1), job(JobKind::Verify)).is_err());
        jobs.begin(ServerId(2), job(JobKind::Verify)).unwrap();
        jobs.step(ServerId(1), JobState::Starting);
        assert_eq!(
            jobs.get(ServerId(1)).unwrap().message,
            "starting the server"
        );
        jobs.finish(
            ServerId(1),
            true,
            "built".into(),
            vec!["3 files".into()],
            now,
        );
        assert!(!jobs.running(ServerId(1)));
        assert_eq!(jobs.get(ServerId(1)).unwrap().state, JobState::Done);
        jobs.begin(ServerId(1), job(JobKind::Verify)).unwrap();
    }
}
