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
    /// Optimistic-concurrency revision (see `store::JobRow`).
    pub revision: i64,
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
            revision: row.revision,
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
            revision: job.revision,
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

    /// Atomic transition: writes `mutated` only if the stored row
    /// still equals the validated snapshot (`expected_status`,
    /// `expected_token`, `expected_revision`), optionally also
    /// requiring the stored lease to be unexpired when the writer
    /// applies it (the writer reads this engine's clock inside
    /// its transaction). This is what makes lease validation +
    /// mutation atomic: a concurrent cancel or reclaim between
    /// load and save loses the race here instead of being
    /// overwritten by a stale snapshot. On success the in-memory
    /// job's revision moves to the stored successor revision.
    fn save_transition(
        &self,
        mutated: &mut Job,
        expected_status: JobStatus,
        expected_token: Option<&str>,
        expected_revision: i64,
        require_unexpired: bool,
    ) -> Result<bool> {
        mutated.revision = expected_revision + 1;
        self.store
            .update_job_transition(
                &JobRow::from(&*mutated),
                expected_status.as_str(),
                expected_token,
                expected_revision,
                require_unexpired,
                self.clock.clone(),
            )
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
            revision: 0,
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
        for _ in 0..3 {
            let mut job = self.load(job_id)?;
            let now = self.now();
            if job.status != JobStatus::Pending {
                return Ok(None);
            }
            if job.attempt >= job.max_attempts {
                // Attempts exhausted: never claim (or increment past
                // the cap) — the reaper settles such jobs instead.
                return Ok(None);
            }
            if let Some(retry_at) = job.next_retry_at {
                if retry_at > now {
                    return Ok(None);
                }
            }
            let snapshot_revision = job.revision;
            let token = uuid::Uuid::new_v4().to_string();
            job.status = JobStatus::Running;
            job.attempt += 1;
            job.lease_token = Some(token.clone());
            job.lease_expires_at = Some(now + lease_duration_ms);
            job.next_retry_at = None;
            job.updated_at_ms = now;
            if self.save_transition(&mut job, JobStatus::Pending, None, snapshot_revision, false)? {
                return Ok(Some(Claim {
                    job,
                    lease_token: token,
                }));
            }
            // Lost a concurrent transition: reload and re-evaluate
            // (usually now Running, so the next pass returns None).
        }
        Ok(None)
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
        let snapshot_revision = job.revision;
        job.lease_expires_at = Some(self.now() + lease_duration_ms);
        job.updated_at_ms = self.now();
        self.save_transition(
            &mut job,
            JobStatus::Running,
            Some(token),
            snapshot_revision,
            true,
        )
        .unwrap_or(false)
    }

    /// Shared lease-validated transition for complete/fail/mark:
    /// load, validate, mutate, atomically compare-and-swap. On a
    /// lost race the row is reloaded and revalidated, so the error
    /// names the real cause (stale token, expired lease, finished).
    fn lease_transition<F>(&self, job_id: &str, token: &str, mutate: F) -> Result<Job>
    where
        F: Fn(&mut Job),
    {
        for _ in 0..2 {
            let mut job = self.load(job_id)?;
            self.validate_lease(&job, token)?;
            let snapshot_revision = job.revision;
            mutate(&mut job);
            job.updated_at_ms = self.now();
            if self.save_transition(
                &mut job,
                JobStatus::Running,
                Some(token),
                snapshot_revision,
                true,
            )? {
                return Ok(job);
            }
        }
        let fresh = self.load(job_id)?;
        self.validate_lease(&fresh, token)?;
        Err(JobError::StaleToken(job_id.to_string()))
    }

    /// Accepts a result only with the current, unexpired token.
    pub fn complete(
        &self,
        job_id: &str,
        token: &str,
        result_version_id: Option<&str>,
    ) -> Result<Job> {
        let result_version_id = result_version_id.map(str::to_string);
        self.lease_transition(job_id, token, |job| {
            job.status = JobStatus::Succeeded;
            job.result_version_id = result_version_id.clone();
            job.lease_token = None;
            job.lease_expires_at = None;
            job.submission_unknown = false;
            job.next_retry_at = None;
            job.last_error = None;
        })
    }

    /// Publishes a new version and completes the job in one store
    /// transaction (lease check + version insert + succeeded row):
    /// either the version and the successful result both land, or
    /// neither does. On lease failure nothing is written and the
    /// error names the lease problem.
    pub fn publish_version(
        &self,
        new_version: &crate::store::NewVersion,
        token: &str,
    ) -> Result<(crate::store::AssetVersion, Job)> {
        let job_id = new_version
            .job_id
            .clone()
            .ok_or_else(|| JobError::Store("publish needs a job id".to_string()))?;
        let published = self
            .store
            .publish_version_and_complete(new_version.clone(), &job_id, token, self.clock.clone())
            .map_err(|e| JobError::Store(e.to_string()))?;
        match published {
            // The completed job row comes from the publication
            // transaction itself: no separate read can fail after
            // the publish has already committed.
            Some((version, job_row)) => Ok((version, Job::from(&job_row))),
            None => {
                let fresh = self.load(&job_id)?;
                self.validate_lease(&fresh, token)?;
                Err(JobError::StaleToken(job_id))
            }
        }
    }

    /// Fails a running job. Retryable failures with attempts remaining
    /// go back to pending with a backoff; everything else is terminal.
    pub fn fail(&self, job_id: &str, token: &str, error: &str, retryable: bool) -> Result<Job> {
        let error = error.to_string();
        self.lease_transition(job_id, token, |job| {
            job.last_error = Some(error.clone());
            job.lease_token = None;
            job.lease_expires_at = None;
            if retryable && job.attempt < job.max_attempts {
                job.status = JobStatus::Pending;
                job.next_retry_at = Some(self.now() + retry_delay_ms(job.attempt));
            } else {
                job.status = JobStatus::Failed;
                job.next_retry_at = None;
            }
        })
    }

    /// Cancels a non-terminal job and voids its lease, so a late result
    /// from the worker can never be accepted afterwards. The CAS
    /// retries on the freshest row, so a concurrent claim does not
    /// shield the job from cancellation.
    pub fn cancel(&self, job_id: &str) -> Result<Job> {
        for _ in 0..3 {
            let mut job = self.load(job_id)?;
            if job.status.is_terminal() {
                return Err(JobError::AlreadyFinished(job.id.clone()));
            }
            let expected_status = job.status;
            let expected_token = job.lease_token.clone();
            let snapshot_revision = job.revision;
            job.status = JobStatus::Cancelled;
            job.lease_token = None;
            job.lease_expires_at = None;
            job.next_retry_at = None;
            job.updated_at_ms = self.now();
            if self.save_transition(
                &mut job,
                expected_status,
                expected_token.as_deref(),
                snapshot_revision,
                false,
            )? {
                return Ok(job);
            }
        }
        Err(JobError::StaleToken(job_id.to_string()))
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
        let external_job_id = external_job_id.map(str::to_string);
        self.lease_transition(job_id, token, |job| {
            job.submission_unknown = true;
            job.external_job_id = external_job_id.clone();
        })
    }

    /// Clears the submission-unknown marker after a *known* outcome
    /// (the submission was definitely accepted or definitely
    /// rejected), so crash recovery may safely requeue the job.
    pub fn clear_submission_unknown(&self, job_id: &str, token: &str) -> Result<Job> {
        self.lease_transition(job_id, token, |job| {
            job.submission_unknown = false;
        })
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
                let snapshot_revision = job.revision;
                let snapshot_token = job.lease_token.clone();
                job.lease_token = None;
                job.lease_expires_at = None;
                job.updated_at_ms = now;
                if job.submission_unknown {
                    job.status = JobStatus::NeedsRecovery;
                } else if job.attempt >= job.max_attempts {
                    // Attempts exhausted: settle terminally rather
                    // than returning the job to Pending to be
                    // claimed past its cap.
                    job.status = JobStatus::Failed;
                    job.next_retry_at = None;
                } else {
                    job.status = JobStatus::Pending;
                    job.next_retry_at = Some(now);
                }
                // CAS on the snapshot: a heartbeat that renewed the
                // lease after listing wins, and this row is skipped.
                if self.save_transition(
                    &mut job,
                    JobStatus::Running,
                    snapshot_token.as_deref(),
                    snapshot_revision,
                    false,
                )? {
                    changed.push(job);
                }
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
            let snapshot_revision = job.revision;
            let snapshot_token = job.lease_token.clone();
            job.lease_token = None;
            job.lease_expires_at = None;
            job.updated_at_ms = now;
            if job.submission_unknown {
                job.status = JobStatus::NeedsRecovery;
                job.next_retry_at = None;
            } else if job.attempt >= job.max_attempts {
                job.status = JobStatus::Failed;
                job.next_retry_at = None;
            } else {
                job.status = JobStatus::Pending;
                job.next_retry_at = Some(now);
            }
            if self.save_transition(
                &mut job,
                JobStatus::Running,
                snapshot_token.as_deref(),
                snapshot_revision,
                false,
            )? {
                changed.push(job);
            }
        }
        Ok(changed)
    }

    /// Explicit decision point for a job in `needs_recovery`: either
    /// requeue it (the caller resolved the unknown submission, e.g. by
    /// asking the service about the job id) or fail it.
    pub fn resolve_recovery(&self, job_id: &str, requeue: bool) -> Result<Job> {
        for _ in 0..2 {
            let mut job = self.load(job_id)?;
            if job.status != JobStatus::NeedsRecovery {
                return Err(JobError::NotRunning(job.id.clone()));
            }
            let snapshot_revision = job.revision;
            job.updated_at_ms = self.now();
            if requeue && job.attempt < job.max_attempts {
                job.status = JobStatus::Pending;
                job.submission_unknown = false;
                job.next_retry_at = Some(self.now());
            } else {
                // No requeue requested, or attempts exhausted: settle
                // terminally rather than committing a Pending job that
                // could never be claimed past its cap.
                job.status = JobStatus::Failed;
                job.last_error = Some(if requeue {
                    "that model request used up all its tries".to_string()
                } else {
                    "submission status was unknown after a crash".to_string()
                });
                job.next_retry_at = None;
            }
            if self.save_transition(
                &mut job,
                JobStatus::NeedsRecovery,
                None,
                snapshot_revision,
                false,
            )? {
                return Ok(job);
            }
        }
        Err(JobError::StaleToken(job_id.to_string()))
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
    fn stale_snapshot_cannot_overwrite_concurrent_cancellation() {
        let (engine, clock, workspace_id, root) = setup(40_000);
        let job = engine
            .submit(&workspace_id, "generate", "{}", None)
            .expect("submit");
        let claim = engine
            .claim(&job.id, 60_000)
            .expect("claim")
            .expect("claimed");
        // Snapshot a would-be completion exactly as a worker that
        // loaded before the cancel would write it.
        let mut stale_row = crate::store::JobRow::from(&claim.job);
        stale_row.status = "succeeded".to_string();
        stale_row.result_version_id = Some("v-late".to_string());
        stale_row.lease_token = None;
        stale_row.updated_at_ms = 40_001;
        engine.cancel(&job.id).expect("cancel");
        // The CAS the engine's transitions use must refuse: the
        // expected running/token/revision no longer matches.
        let applied = engine
            .store
            .update_job_transition(
                &stale_row,
                "running",
                Some(&claim.lease_token),
                claim.job.revision,
                true,
                clock.clone() as Arc<dyn Clock>,
            )
            .expect("transition");
        assert!(!applied, "stale snapshot must not overwrite the cancel");
        let saved = engine.get(&job.id).expect("get").expect("exists");
        assert_eq!(saved.status, JobStatus::Cancelled);
        assert_eq!(saved.result_version_id, None);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn stale_revision_cannot_overwrite_mark_submission_unknown_in_the_same_millisecond() {
        let (engine, clock, workspace_id, root) = setup(50_000);
        let job = engine
            .submit(&workspace_id, "generate", "{}", None)
            .expect("submit");
        let claim = engine
            .claim(&job.id, 60_000)
            .expect("claim")
            .expect("claimed");
        // Snapshot the row exactly as a heartbeat worker loaded it
        // before the mark. The fake clock never advances, so every
        // write shares one updated_at millisecond — updated_at
        // alone could not distinguish these snapshots.
        let mut stale_row = crate::store::JobRow::from(&claim.job);
        stale_row.lease_expires_at = Some(400_000);
        engine
            .mark_submission_unknown(&job.id, &claim.lease_token, Some("ext-1"))
            .expect("mark unknown");
        let applied = engine
            .store
            .update_job_transition(
                &stale_row,
                "running",
                Some(&claim.lease_token),
                claim.job.revision,
                true,
                clock.clone() as Arc<dyn Clock>,
            )
            .expect("transition");
        assert!(!applied, "stale revision must not overwrite the mark");
        let saved = engine.get(&job.id).expect("get").expect("exists");
        assert!(
            saved.submission_unknown,
            "the mark survives the stale write"
        );
        assert_eq!(
            saved.updated_at_ms, claim.job.updated_at_ms,
            "both writes share the same millisecond (the revision is what differs)"
        );
        let _ = std::fs::remove_dir_all(&root);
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
    fn expired_exhausted_jobs_are_settled_not_requeued() {
        let (engine, clock, workspace_id, root) = setup(300_000);
        let job = engine
            .submit(&workspace_id, "generate", "{}", None)
            .expect("submit");
        // Burn all three attempts by expiring each lease; reaping
        // requeues while attempts remain.
        for expected_attempt in 1..=2 {
            let claim = engine
                .claim(&job.id, 1_000)
                .expect("claim")
                .expect("claimed");
            assert_eq!(claim.job.attempt, expected_attempt);
            clock.advance_ms(2_000);
            let reaped = engine.reap_expired_leases().expect("reap");
            assert_eq!(reaped[0].status, JobStatus::Pending);
        }
        let third = engine
            .claim(&job.id, 1_000)
            .expect("claim")
            .expect("third claim");
        assert_eq!(third.job.attempt, 3);
        clock.advance_ms(2_000);
        let reaped = engine.reap_expired_leases().expect("reap exhausted");
        assert_eq!(
            reaped[0].status,
            JobStatus::Failed,
            "an exhausted expired job settles instead of returning to Pending"
        );
        assert!(
            engine.claim(&job.id, 1_000).expect("claim").is_none(),
            "an exhausted job is never claimed past its cap"
        );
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
