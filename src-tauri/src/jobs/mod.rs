//! Durable job engine (Architecture sections 8/10.2, brief item 3).
//!
//! Jobs persist in the store. A running job holds a lease token with an
//! expiry; only the current, unexpired token can complete or fail the
//! job, so a cancelled or superseded worker's late result is rejected.
//! After a crash, running jobs are marked for recovery on startup:
//! jobs whose submission status is unknown are never blindly resubmitted
//! (they wait in `needs_recovery` for an explicit decision), while jobs
//! that were never submitted are requeued.
//!
//! All timing goes through the [`Clock`] trait, so tests use a fake
//! clock for lease expiry and retry timing.

use std::fmt;
use std::sync::Arc;

pub use crate::clock::{Clock, FakeClock, SystemClock};

use crate::store::{JobRow, Store};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobStatus {
    Pending,
    Running,
    NeedsRecovery,
    Succeeded,
    Failed,
    Cancelled,
}

impl JobStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            JobStatus::Pending => "pending",
            JobStatus::Running => "running",
            JobStatus::NeedsRecovery => "needs_recovery",
            JobStatus::Succeeded => "succeeded",
            JobStatus::Failed => "failed",
            JobStatus::Cancelled => "cancelled",
        }
    }

    pub fn from_db(text: &str) -> JobStatus {
        match text {
            "running" => JobStatus::Running,
            "needs_recovery" => JobStatus::NeedsRecovery,
            "succeeded" => JobStatus::Succeeded,
            "failed" => JobStatus::Failed,
            "cancelled" => JobStatus::Cancelled,
            _ => JobStatus::Pending,
        }
    }

    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            JobStatus::Succeeded | JobStatus::Failed | JobStatus::Cancelled
        )
    }
}

#[derive(Debug, Clone)]
pub struct Job {
    pub id: String,
    pub workspace_id: String,
    pub tool_id: String,
    pub status: JobStatus,
    pub lease_token: Option<String>,
    pub lease_expires_at: Option<i64>,
    pub input_version_id: Option<String>,
    pub result_version_id: Option<String>,
    pub submission_unknown: bool,
    pub external_job_id: Option<String>,
    pub attempt: i64,
    pub max_attempts: i64,
    pub next_retry_at: Option<i64>,
    pub last_error: Option<String>,
    pub params_json: String,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

impl From<&JobRow> for Job {
    fn from(row: &JobRow) -> Self {
        Job {
            id: row.id.clone(),
            workspace_id: row.workspace_id.clone(),
            tool_id: row.tool_id.clone(),
            status: JobStatus::from_db(&row.status),
            lease_token: row.lease_token.clone(),
            lease_expires_at: row.lease_expires_at,
            input_version_id: row.input_version_id.clone(),
            result_version_id: row.result_version_id.clone(),
            submission_unknown: row.submission_unknown,
            external_job_id: row.external_job_id.clone(),
            attempt: row.attempt,
            max_attempts: row.max_attempts,
            next_retry_at: row.next_retry_at,
            last_error: row.last_error.clone(),
            params_json: row.params_json.clone(),
            created_at_ms: row.created_at_ms,
            updated_at_ms: row.updated_at_ms,
        }
    }
}

impl From<&Job> for JobRow {
    fn from(job: &Job) -> Self {
        JobRow {
            id: job.id.clone(),
            workspace_id: job.workspace_id.clone(),
            tool_id: job.tool_id.clone(),
            status: job.status.as_str().to_string(),
            lease_token: job.lease_token.clone(),
            lease_expires_at: job.lease_expires_at,
            input_version_id: job.input_version_id.clone(),
            result_version_id: job.result_version_id.clone(),
            submission_unknown: job.submission_unknown,
            external_job_id: job.external_job_id.clone(),
            attempt: job.attempt,
            max_attempts: job.max_attempts,
            next_retry_at: job.next_retry_at,
            last_error: job.last_error.clone(),
            params_json: job.params_json.clone(),
            created_at_ms: job.created_at_ms,
            updated_at_ms: job.updated_at_ms,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JobError {
    NotFound(String),
    NotRunning(String),
    /// The presented token is not the job's current token (cancelled,
    /// superseded, or already finished). The result is not accepted.
    StaleToken(String),
    LeaseExpired(String),
    AlreadyFinished(String),
    Store(String),
}

impl fmt::Display for JobError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            JobError::NotFound(id) => write!(f, "job {id} not found"),
            JobError::NotRunning(id) => write!(f, "job {id} is not running"),
            JobError::StaleToken(id) => {
                write!(f, "job {id} rejected a result with a stale lease token")
            }
            JobError::LeaseExpired(id) => write!(f, "job {id} lease has expired"),
            JobError::AlreadyFinished(id) => write!(f, "job {id} is already finished"),
            JobError::Store(detail) => write!(f, "job store error: {detail}"),
        }
    }
}

impl std::error::Error for JobError {}

pub type Result<T> = std::result::Result<T, JobError>;

/// Exponential retry backoff: 1s, 2s, 4s, … capped at 30s.
pub fn retry_delay_ms(attempt: i64) -> i64 {
    let shift = (attempt - 1).clamp(0, 5);
    (1_000i64 << shift).min(30_000)
}

/// A claimed job: the row plus the token the worker must present.
#[derive(Debug, Clone)]
pub struct Claim {
    pub job: Job,
    pub lease_token: String,
}

#[derive(Clone)]
pub struct JobEngine {
    store: Store,
    clock: Arc<dyn Clock>,
}

impl fmt::Debug for JobEngine {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("JobEngine").finish_non_exhaustive()
    }
}

impl JobEngine {
    pub fn new(store: Store, clock: Arc<dyn Clock>) -> Self {
        JobEngine { store, clock }
    }

    pub fn with_system_clock(store: Store) -> Self {
        JobEngine::new(store, Arc::new(SystemClock))
    }

    fn now(&self) -> i64 {
        self.clock.now_ms()
    }

    fn load(&self, job_id: &str) -> Result<Job> {
        let row = self
            .store
            .get_job(job_id)
            .map_err(|e| JobError::Store(e.to_string()))?;
        row.as_ref()
            .map(Job::from)
            .ok_or_else(|| JobError::NotFound(job_id.to_string()))
    }

    fn save(&self, job: &Job) -> Result<()> {
        self.store
            .update_job(&JobRow::from(job))
            .map_err(|e| JobError::Store(e.to_string()))
    }

    /// Creates a durable pending job.
    pub fn submit(
        &self,
        workspace_id: &str,
        tool_id: &str,
        params_json: &str,
        input_version_id: Option<&str>,
    ) -> Result<Job> {
        let now = self.now();
        let job = Job {
            id: uuid::Uuid::new_v4().to_string(),
            workspace_id: workspace_id.to_string(),
            tool_id: tool_id.to_string(),
            status: JobStatus::Pending,
            lease_token: None,
            lease_expires_at: None,
            input_version_id: input_version_id.map(str::to_string),
            result_version_id: None,
            submission_unknown: false,
            external_job_id: None,
            attempt: 0,
            max_attempts: 3,
            next_retry_at: None,
            last_error: None,
            params_json: params_json.to_string(),
            created_at_ms: now,
            updated_at_ms: now,
        };
        self.store
            .insert_job(JobRow::from(&job))
            .map_err(|e| JobError::Store(e.to_string()))?;
        Ok(job)
    }

    pub fn get(&self, job_id: &str) -> Result<Option<Job>> {
        let row = self
            .store
            .get_job(job_id)
            .map_err(|e| JobError::Store(e.to_string()))?;
        Ok(row.as_ref().map(Job::from))
    }

    /// Claims a pending job whose retry time (if any) has arrived.
    /// Returns `None` when the job is not claimable right now.
    pub fn claim(&self, job_id: &str, lease_duration_ms: i64) -> Result<Option<Claim>> {
        let mut job = self.load(job_id)?;
        let now = self.now();
        if job.status != JobStatus::Pending {
            return Ok(None);
        }
        if let Some(retry_at) = job.next_retry_at {
            if retry_at > now {
                return Ok(None);
            }
        }
        let token = uuid::Uuid::new_v4().to_string();
        job.status = JobStatus::Running;
        job.attempt += 1;
        job.lease_token = Some(token.clone());
        job.lease_expires_at = Some(now + lease_duration_ms);
        job.next_retry_at = None;
        job.updated_at_ms = now;
        self.save(&job)?;
        Ok(Some(Claim {
            job,
            lease_token: token,
        }))
    }

    /// Validates that `token` is the job's current lease and it has not
    /// expired. Shared by complete/fail/heartbeat.
    fn validate_lease(&self, job: &Job, token: &str) -> Result<()> {
        if job.status != JobStatus::Running {
            if job.status.is_terminal() || job.status == JobStatus::NeedsRecovery {
                return Err(JobError::StaleToken(job.id.clone()));
            }
            return Err(JobError::NotRunning(job.id.clone()));
        }
        match &job.lease_token {
            Some(current) if current == token => {}
            _ => return Err(JobError::StaleToken(job.id.clone())),
        }
        if let Some(expires) = job.lease_expires_at {
            if self.now() >= expires {
                return Err(JobError::LeaseExpired(job.id.clone()));
            }
        }
        Ok(())
    }

    /// Extends the lease. Returns `false` when the token is stale or the
    /// lease has already expired (the worker must stop).
    pub fn heartbeat(&self, job_id: &str, token: &str, lease_duration_ms: i64) -> bool {
        let mut job = match self.load(job_id) {
            Ok(job) => job,
            Err(_) => return false,
        };
        if self.validate_lease(&job, token).is_err() {
            return false;
        }
        job.lease_expires_at = Some(self.now() + lease_duration_ms);
        job.updated_at_ms = self.now();
        self.save(&job).is_ok()
    }

    /// Accepts a result only with the current, unexpired token.
    pub fn complete(
        &self,
        job_id: &str,
        token: &str,
        result_version_id: Option<&str>,
    ) -> Result<Job> {
        let mut job = self.load(job_id)?;
        self.validate_lease(&job, token)?;
        job.status = JobStatus::Succeeded;
        job.result_version_id = result_version_id.map(str::to_string);
        job.lease_token = None;
        job.lease_expires_at = None;
        job.next_retry_at = None;
        job.last_error = None;
        job.updated_at_ms = self.now();
        self.save(&job)?;
        Ok(job)
    }

    /// Fails a running job. Retryable failures with attempts remaining
    /// go back to pending with a backoff; everything else is terminal.
    pub fn fail(&self, job_id: &str, token: &str, error: &str, retryable: bool) -> Result<Job> {
        let mut job = self.load(job_id)?;
        self.validate_lease(&job, token)?;
        job.last_error = Some(error.to_string());
        job.lease_token = None;
        job.lease_expires_at = None;
        job.updated_at_ms = self.now();
        if retryable && job.attempt < job.max_attempts {
            job.status = JobStatus::Pending;
            job.next_retry_at = Some(self.now() + retry_delay_ms(job.attempt));
        } else {
            job.status = JobStatus::Failed;
            job.next_retry_at = None;
        }
        self.save(&job)?;
        Ok(job)
    }

    /// Cancels a non-terminal job and voids its lease, so a late result
    /// from the worker can never be accepted afterwards.
    pub fn cancel(&self, job_id: &str) -> Result<Job> {
        let mut job = self.load(job_id)?;
        if job.status.is_terminal() {
            return Err(JobError::AlreadyFinished(job.id.clone()));
        }
        job.status = JobStatus::Cancelled;
        job.lease_token = None;
        job.lease_expires_at = None;
        job.next_retry_at = None;
        job.updated_at_ms = self.now();
        self.save(&job)?;
        Ok(job)
    }

    /// Records that this job was submitted to an external service but
    /// the submission outcome is unknown. Crash recovery must not
    /// resubmit such a job blindly.
    pub fn mark_submission_unknown(
        &self,
        job_id: &str,
        token: &str,
        external_job_id: Option<&str>,
    ) -> Result<Job> {
        let mut job = self.load(job_id)?;
        self.validate_lease(&job, token)?;
        job.submission_unknown = true;
        job.external_job_id = external_job_id.map(str::to_string);
        job.updated_at_ms = self.now();
        self.save(&job)?;
        Ok(job)
    }

    /// Moves expired running leases back: unknown-submission jobs wait
    /// for recovery, the rest become claimable again immediately.
    pub fn reap_expired_leases(&self) -> Result<Vec<Job>> {
        let now = self.now();
        let mut changed = Vec::new();
        for row in self
            .store
            .list_jobs_by_status(JobStatus::Running.as_str())
            .map_err(|e| JobError::Store(e.to_string()))?
        {
            let mut job = Job::from(&row);
            let expired = job
                .lease_expires_at
                .map(|expires| expires <= now)
                .unwrap_or(false);
            if expired {
                job.lease_token = None;
                job.lease_expires_at = None;
                job.updated_at_ms = now;
                if job.submission_unknown {
                    job.status = JobStatus::NeedsRecovery;
                } else {
                    job.status = JobStatus::Pending;
                    job.next_retry_at = Some(now);
                }
                self.save(&job)?;
                changed.push(job);
            }
        }
        Ok(changed)
    }

    /// Startup recovery after a crash: every still-running job loses its
    /// lease. Jobs with unknown submission status are marked
    /// `needs_recovery` and are never resubmitted automatically; jobs
    /// that were never submitted are requeued.
    pub fn recover_on_startup(&self) -> Result<Vec<Job>> {
        let now = self.now();
        let mut changed = Vec::new();
        for row in self
            .store
            .list_jobs_by_status(JobStatus::Running.as_str())
            .map_err(|e| JobError::Store(e.to_string()))?
        {
            let mut job = Job::from(&row);
            job.lease_token = None;
            job.lease_expires_at = None;
            job.updated_at_ms = now;
            if job.submission_unknown {
                job.status = JobStatus::NeedsRecovery;
                job.next_retry_at = None;
            } else {
                job.status = JobStatus::Pending;
                job.next_retry_at = Some(now);
            }
            self.save(&job)?;
            changed.push(job);
        }
        Ok(changed)
    }

    /// Explicit decision point for a job in `needs_recovery`: either
    /// requeue it (the caller resolved the unknown submission, e.g. by
    /// asking the service about the job id) or fail it.
    pub fn resolve_recovery(&self, job_id: &str, requeue: bool) -> Result<Job> {
        let mut job = self.load(job_id)?;
        if job.status != JobStatus::NeedsRecovery {
            return Err(JobError::NotRunning(job.id.clone()));
        }
        job.updated_at_ms = self.now();
        if requeue {
            job.status = JobStatus::Pending;
            job.submission_unknown = false;
            job.next_retry_at = Some(self.now());
        } else {
            job.status = JobStatus::Failed;
            job.last_error = Some("submission status was unknown after a crash".to_string());
            job.next_retry_at = None;
        }
        self.save(&job)?;
        Ok(job)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Store;
    use std::path::PathBuf;

    fn setup(start_ms: i64) -> (JobEngine, Arc<FakeClock>, String, PathBuf) {
        let root = std::env::temp_dir().join(format!("molly-jobs-{}", uuid::Uuid::new_v4()));
        let store = Store::open(root.clone()).expect("open store");
        let workspace = store.create_workspace("Jobs").expect("workspace");
        let clock = Arc::new(FakeClock::new(start_ms));
        let engine = JobEngine::new(store, clock.clone() as Arc<dyn Clock>);
        (engine, clock, workspace.id, root)
    }

    #[test]
    fn lease_expiry_blocks_late_completion_and_heartbeat() {
        let (engine, clock, workspace_id, root) = setup(10_000);
        let job = engine
            .submit(&workspace_id, "generate", "{}", None)
            .expect("submit");
        let claim = engine
            .claim(&job.id, 5_000)
            .expect("claim")
            .expect("claimed");
        assert_eq!(claim.job.attempt, 1);

        clock.advance_ms(5_001);
        let completed = engine.complete(&job.id, &claim.lease_token, Some("v1"));
        assert!(
            matches!(completed, Err(JobError::LeaseExpired(_))),
            "expired lease must not accept a result"
        );
        assert!(!engine.heartbeat(&job.id, &claim.lease_token, 5_000));

        // Recovery requeues a never-submitted stuck job.
        let recovered = engine.recover_on_startup().expect("recover");
        assert_eq!(recovered.len(), 1);
        assert_eq!(recovered[0].status, JobStatus::Pending);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn stale_token_result_is_rejected_after_cancel_and_reclaim() {
        let (engine, _clock, workspace_id, root) = setup(20_000);
        let job = engine
            .submit(&workspace_id, "generate", "{}", None)
            .expect("submit");
        let first = engine
            .claim(&job.id, 60_000)
            .expect("claim")
            .expect("claimed");
        engine.cancel(&job.id).expect("cancel");

        let stale = engine.complete(&job.id, &first.lease_token, Some("v-late"));
        assert!(matches!(stale, Err(JobError::StaleToken(_))));
        let saved = engine.get(&job.id).expect("get").expect("exists");
        assert_eq!(saved.status, JobStatus::Cancelled);
        assert_eq!(saved.result_version_id, None);

        // A second job: old token loses once the job is reclaimed.
        let job2 = engine
            .submit(&workspace_id, "generate", "{}", None)
            .expect("submit 2");
        let claim_a = engine.claim(&job2.id, 60_000).expect("claim").expect("a");
        engine
            .fail(&job2.id, &claim_a.lease_token, "boom", false)
            .expect("fail");
        let superseded = engine.complete(&job2.id, &claim_a.lease_token, Some("v"));
        assert!(matches!(superseded, Err(JobError::StaleToken(_))));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn crash_recovery_never_resubmits_unknown_submission() {
        let (engine, _clock, workspace_id, root) = setup(30_000);
        // Job whose external submission outcome is unknown.
        let unknown = engine
            .submit(&workspace_id, "generate", "{}", None)
            .expect("submit unknown");
        let claim = engine
            .claim(&unknown.id, 60_000)
            .expect("claim")
            .expect("claimed");
        engine
            .mark_submission_unknown(&unknown.id, &claim.lease_token, Some("ext-1"))
            .expect("mark unknown");

        // Job that was never submitted anywhere.
        let local = engine
            .submit(&workspace_id, "generate", "{}", None)
            .expect("submit local");
        engine
            .claim(&local.id, 60_000)
            .expect("claim")
            .expect("claimed");

        let recovered = engine.recover_on_startup().expect("recover");
        assert_eq!(recovered.len(), 2);
        let unknown_after = engine.get(&unknown.id).expect("get").expect("exists");
        assert_eq!(unknown_after.status, JobStatus::NeedsRecovery);
        assert!(unknown_after.submission_unknown);
        assert!(
            engine.claim(&unknown.id, 60_000).expect("claim").is_none(),
            "unknown-submission job must not be claimable"
        );
        let local_after = engine.get(&local.id).expect("get").expect("exists");
        assert_eq!(local_after.status, JobStatus::Pending);

        // Explicit resolution requeues it.
        let resolved = engine.resolve_recovery(&unknown.id, true).expect("resolve");
        assert_eq!(resolved.status, JobStatus::Pending);
        assert!(engine.claim(&unknown.id, 60_000).expect("claim").is_some());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn retry_timing_uses_exponential_backoff() {
        assert_eq!(retry_delay_ms(1), 1_000);
        assert_eq!(retry_delay_ms(2), 2_000);
        assert_eq!(retry_delay_ms(3), 4_000);
        assert_eq!(retry_delay_ms(9), 30_000);

        let (engine, clock, workspace_id, root) = setup(100_000);
        let job = engine
            .submit(&workspace_id, "generate", "{}", None)
            .expect("submit");
        let claim = engine
            .claim(&job.id, 60_000)
            .expect("claim")
            .expect("claimed");
        let failed = engine
            .fail(&job.id, &claim.lease_token, "temporary", true)
            .expect("fail retryable");
        assert_eq!(failed.status, JobStatus::Pending);
        assert_eq!(failed.next_retry_at, Some(100_000 + 1_000));

        // Not claimable before the retry time, claimable after.
        assert!(engine.claim(&job.id, 60_000).expect("claim").is_none());
        clock.advance_ms(999);
        assert!(engine.claim(&job.id, 60_000).expect("claim").is_none());
        clock.advance_ms(1);
        let retry = engine
            .claim(&job.id, 60_000)
            .expect("claim")
            .expect("retry claimed");
        assert_eq!(retry.job.attempt, 2);

        // Exhausting attempts fails terminally.
        let failed2 = engine
            .fail(&job.id, &retry.lease_token, "again", true)
            .expect("fail 2");
        assert_eq!(failed2.status, JobStatus::Pending);
        clock.advance_ms(2_000);
        let third = engine
            .claim(&job.id, 60_000)
            .expect("claim")
            .expect("third");
        let failed3 = engine
            .fail(&job.id, &third.lease_token, "again", true)
            .expect("fail 3");
        assert_eq!(failed3.status, JobStatus::Failed);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn expired_lease_reaping_and_heartbeat_extension() {
        let (engine, clock, workspace_id, root) = setup(200_000);
        let job = engine
            .submit(&workspace_id, "generate", "{}", None)
            .expect("submit");
        let claim = engine
            .claim(&job.id, 1_000)
            .expect("claim")
            .expect("claimed");
        clock.advance_ms(500);
        assert!(engine.heartbeat(&job.id, &claim.lease_token, 1_000));
        clock.advance_ms(600); // inside the extended lease
        let done = engine.complete(&job.id, &claim.lease_token, Some("v1"));
        assert!(
            done.is_ok(),
            "heartbeat-extended lease must accept the result"
        );

        let job2 = engine
            .submit(&workspace_id, "generate", "{}", None)
            .expect("submit 2");
        engine
            .claim(&job2.id, 1_000)
            .expect("claim")
            .expect("claimed");
        clock.advance_ms(2_000);
        let reaped = engine.reap_expired_leases().expect("reap");
        assert_eq!(reaped.len(), 1);
        assert_eq!(reaped[0].status, JobStatus::Pending);
        let _ = std::fs::remove_dir_all(&root);
    }
}
