//! The LLM scheduler (Architecture section 8.2): one priority queue
//! over the one configured model. Main Chat runs before Artist,
//! Artist before Creator. Priority applies *between* requests — a
//! running stream is never cut in half to let a higher-priority
//! request in — and stopping a chat reply never cancels a generation
//! (the scheduler knows nothing about GPU jobs).
//!
//! Token use is counted per conversation and per job, separately
//! from GPU attempts, against a configurable budget. Admission is
//! refused *before* the budget would be exceeded, with a plain
//! explanation the app can show: requests stop and explain, they do
//! not silently overrun.

use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;

use tokio::sync::Notify;

/// Who is asking the shared model for work. Lower is more urgent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum RolePriority {
    MainChat = 0,
    Artist = 1,
    Creator = 2,
}

impl RolePriority {
    pub fn rank(self) -> u8 {
        self as u8
    }

    /// Plain label for logs/tests (never shown to the user as-is).
    pub fn name(self) -> &'static str {
        match self {
            RolePriority::MainChat => "main_chat",
            RolePriority::Artist => "artist",
            RolePriority::Creator => "creator",
        }
    }
}

/// Where token use is accounted. Both scopes are optional at call
/// sites; the conversation scope is always present for chat work.
#[derive(Debug, Clone, Default)]
pub struct TokenScope {
    pub conversation_id: Option<String>,
    pub job_id: Option<String>,
}

/// Configurable token ceilings. `None` means no ceiling for that
/// scope (counting still happens).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct TokenBudget {
    pub per_conversation: Option<i64>,
    pub per_job: Option<i64>,
}

/// A queued request. `seq` gives FIFO order within one priority.
#[derive(Debug, Clone)]
pub struct Ticket {
    pub seq: u64,
    pub priority: RolePriority,
    pub label: String,
    pub scope: TokenScope,
    pub estimated_tokens: i64,
}

#[derive(Debug)]
struct State {
    running: Option<u64>,
    queue: VecDeque<Ticket>,
    next_seq: u64,
    conversation_tokens: HashMap<String, i64>,
    job_tokens: HashMap<String, i64>,
    budget: TokenBudget,
}

/// Single-flight scheduler: at most one model request runs at a
/// time, always the highest-priority queued one.
#[derive(Debug)]
pub struct LlmScheduler {
    state: Mutex<State>,
    notify: Notify,
}

/// Rough token estimate for text when a provider reports no usage:
/// about four characters per token. Deterministic and documented —
/// it is an admission estimate, while recorded counts use the same
/// estimator on the actual reply text.
pub fn estimate_tokens(text: &str) -> i64 {
    if text.trim().is_empty() {
        return 0;
    }
    ((text.chars().count() as i64) + 3) / 4
}

impl LlmScheduler {
    pub fn new(budget: TokenBudget) -> Self {
        LlmScheduler {
            state: Mutex::new(State {
                running: None,
                queue: VecDeque::new(),
                next_seq: 1,
                conversation_tokens: HashMap::new(),
                job_tokens: HashMap::new(),
                budget,
            }),
            notify: Notify::new(),
        }
    }

    pub fn with_default_budget() -> Self {
        Self::new(TokenBudget::default())
    }

    pub fn set_budget(&self, budget: TokenBudget) {
        let mut state = self.state.lock().expect("scheduler poisoned");
        state.budget = budget;
    }

    pub fn budget(&self) -> TokenBudget {
        self.state.lock().expect("scheduler poisoned").budget
    }

    /// Plain explanation shown when a budget would be exceeded.
    pub fn budget_explanation(scope_name: &str, limit: i64) -> String {
        format!(
            "I've reached the token budget you set for {scope_name} ({limit} tokens), \
             so I'm pausing here rather than going over it. You can raise the \
             budget in Settings, or start a new conversation, and then ask me again."
        )
    }

    fn check_budget_locked(
        state: &State,
        scope: &TokenScope,
        estimated: i64,
    ) -> Result<(), String> {
        if let (Some(limit), Some(conversation_id)) =
            (state.budget.per_conversation, &scope.conversation_id)
        {
            let used = state
                .conversation_tokens
                .get(conversation_id)
                .copied()
                .unwrap_or(0);
            if used + estimated > limit {
                return Err(Self::budget_explanation("this conversation", limit));
            }
        }
        if let (Some(limit), Some(job_id)) = (state.budget.per_job, &scope.job_id) {
            let used = state.job_tokens.get(job_id).copied().unwrap_or(0);
            if used + estimated > limit {
                return Err(Self::budget_explanation("this job", limit));
            }
        }
        Ok(())
    }

    /// Enqueues a request. Returns its ticket, or a plain budget
    /// explanation when admitting it would exceed the configured
    /// budget — refused before it is exceeded, never after.
    pub fn enqueue(
        &self,
        priority: RolePriority,
        label: &str,
        scope: TokenScope,
        estimated_tokens: i64,
    ) -> Result<Ticket, String> {
        let mut state = self.state.lock().expect("scheduler poisoned");
        Self::check_budget_locked(&state, &scope, estimated_tokens.max(0))?;
        let ticket = Ticket {
            seq: state.next_seq,
            priority,
            label: label.to_string(),
            scope,
            estimated_tokens: estimated_tokens.max(0),
        };
        state.next_seq += 1;
        state.queue.push_back(ticket.clone());
        // Wake any waiter so it can re-evaluate priority order.
        drop(state);
        self.notify.notify_waiters();
        Ok(ticket)
    }

    /// Picks the next ticket to run when the model is free: highest
    /// priority first, FIFO within a priority. Marks it running.
    /// Returns `None` while another request is running — priority
    /// never preempts a stream in progress.
    pub fn next_runnable(&self) -> Option<Ticket> {
        let mut state = self.state.lock().expect("scheduler poisoned");
        if state.running.is_some() {
            return None;
        }
        let best_index = state
            .queue
            .iter()
            .enumerate()
            .min_by(|(_, a), (_, b)| {
                a.priority
                    .rank()
                    .cmp(&b.priority.rank())
                    .then(a.seq.cmp(&b.seq))
            })
            .map(|(index, _)| index)?;
        let ticket = state.queue.remove(best_index).expect("index from iterator");
        state.running = Some(ticket.seq);
        Some(ticket)
    }

    /// Waits until this ticket is the one allowed to run. The ticket
    /// must currently be queued; if it was already picked (single
    /// caller fast path) this returns immediately.
    pub async fn wait_turn(&self, ticket: &Ticket) {
        loop {
            // Register for notification before checking, so a finish
            // racing the check can never be missed.
            let notified = self.notify.notified();
            tokio::pin!(notified);
            let _ = notified.as_mut().enable();
            {
                let state = self.state.lock().expect("scheduler poisoned");
                if state.running == Some(ticket.seq) {
                    return;
                }
                // Fast path when free and we are the best queued ticket
                // (checked without holding the async runtime hostage).
                let is_best = state.running.is_none()
                    && state
                        .queue
                        .iter()
                        .filter(|t| {
                            t.priority.rank() < ticket.priority.rank()
                                || (t.priority.rank() == ticket.priority.rank()
                                    && t.seq < ticket.seq)
                        })
                        .count()
                        == 0
                    && state.queue.iter().any(|t| t.seq == ticket.seq);
                drop(state);
                if is_best {
                    if let Some(picked) = self.next_runnable() {
                        if picked.seq == ticket.seq {
                            return;
                        }
                    }
                }
            }
            notified.await;
        }
    }

    /// Finishes a running ticket: records its actual token use in
    /// both scopes, frees the model, and wakes the queue.
    pub fn finish(&self, ticket: &Ticket, actual_tokens: i64) {
        let mut state = self.state.lock().expect("scheduler poisoned");
        if state.running == Some(ticket.seq) {
            state.running = None;
        }
        if let Some(conversation_id) = &ticket.scope.conversation_id {
            *state
                .conversation_tokens
                .entry(conversation_id.clone())
                .or_insert(0) += actual_tokens.max(0);
        }
        if let Some(job_id) = &ticket.scope.job_id {
            *state.job_tokens.entry(job_id.clone()).or_insert(0) += actual_tokens.max(0);
        }
        drop(state);
        self.notify.notify_waiters();
    }

    /// Tokens recorded for one conversation so far.
    pub fn conversation_tokens(&self, conversation_id: &str) -> i64 {
        self.state
            .lock()
            .expect("scheduler poisoned")
            .conversation_tokens
            .get(conversation_id)
            .copied()
            .unwrap_or(0)
    }

    /// Tokens recorded for one job so far (separate from GPU attempts).
    pub fn job_tokens(&self, job_id: &str) -> i64 {
        self.state
            .lock()
            .expect("scheduler poisoned")
            .job_tokens
            .get(job_id)
            .copied()
            .unwrap_or(0)
    }

    /// True while any request holds the model.
    pub fn is_running(&self) -> bool {
        self.state
            .lock()
            .expect("scheduler poisoned")
            .running
            .is_some()
    }

    /// Number of queued tickets waiting for the model.
    pub fn queued_count(&self) -> usize {
        self.state.lock().expect("scheduler poisoned").queue.len()
    }

    /// Runs `future` exclusively on the shared model:
    /// enqueue → wait for our turn by priority → run → record tokens.
    /// The future returns its token count alongside its result.
    pub async fn run<T, F>(
        &self,
        priority: RolePriority,
        label: &str,
        scope: TokenScope,
        estimated_tokens: i64,
        future: F,
    ) -> Result<T, String>
    where
        F: std::future::Future<Output = Result<(T, i64), String>>,
    {
        let ticket = self.enqueue(priority, label, scope, estimated_tokens)?;
        self.wait_turn(&ticket).await;
        let result = future.await;
        match &result {
            Ok((_, tokens)) => self.finish(&ticket, *tokens),
            Err(_) => self.finish(&ticket, 0),
        }
        result.map(|(value, _)| value)
    }
}

#[cfg(test)]
impl LlmScheduler {
    fn current_for_test(&self) -> Option<Ticket> {
        let state = self.state.lock().expect("scheduler poisoned");
        let seq = state.running?;
        state
            .queue
            .iter()
            .find(|t| t.seq == seq)
            .cloned()
            // The running ticket was removed from the queue when picked;
            // reconstruct a handle with the same seq/scope for finishing.
            .or_else(|| {
                Some(Ticket {
                    seq,
                    priority: RolePriority::MainChat,
                    label: "running".to_string(),
                    scope: TokenScope::default(),
                    estimated_tokens: 0,
                })
            })
    }
}

#[cfg(test)]
fn take(scheduler: &LlmScheduler) {
    // Helper kept tiny on purpose: picking marks the first ticket running.
    let _ = scheduler.next_runnable();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scope(conv: &str) -> TokenScope {
        TokenScope {
            conversation_id: Some(conv.to_string()),
            job_id: None,
        }
    }

    #[test]
    fn priority_order_is_main_then_artist_then_creator_fifo_within() {
        let scheduler = LlmScheduler::with_default_budget();
        // Occupy the model so the rest queue up.
        let running = scheduler
            .enqueue(RolePriority::Creator, "first", scope("ws"), 1)
            .expect("enqueue");
        self::take(&scheduler);
        let _ = running;
        // Queue in "wrong" arrival order.
        let creator = scheduler
            .enqueue(RolePriority::Creator, "creator", scope("ws"), 1)
            .expect("creator");
        let artist = scheduler
            .enqueue(RolePriority::Artist, "artist", scope("ws"), 1)
            .expect("artist");
        let main = scheduler
            .enqueue(RolePriority::MainChat, "main", scope("ws"), 1)
            .expect("main");
        let main2 = scheduler
            .enqueue(RolePriority::MainChat, "main2", scope("ws"), 1)
            .expect("main2");

        // Free the running ticket, then drain by priority.
        for expected in [main.clone(), main2.clone(), artist.clone(), creator.clone()] {
            // The currently-running ticket must finish first each round.
            if let Some(current) = scheduler.current_for_test() {
                scheduler.finish(&current, 1);
            }
            let picked = scheduler.next_runnable().expect("next");
            assert_eq!(picked.seq, expected.seq, "expected {} next", expected.label);
        }
    }

    #[test]
    fn running_request_is_never_preempted_by_higher_priority() {
        let scheduler = LlmScheduler::with_default_budget();
        let low = scheduler
            .enqueue(RolePriority::Creator, "low", scope("ws"), 1)
            .expect("low");
        let picked = scheduler.next_runnable().expect("picked");
        assert_eq!(picked.seq, low.seq);
        // A Main Chat request arriving now cannot take the model.
        scheduler
            .enqueue(RolePriority::MainChat, "urgent", scope("ws"), 1)
            .expect("urgent");
        assert!(
            scheduler.next_runnable().is_none(),
            "no mid-stream preemption"
        );
        assert!(scheduler.is_running());
        scheduler.finish(&low, 3);
        let next = scheduler.next_runnable().expect("after finish");
        assert_eq!(next.label, "urgent");
    }

    #[test]
    fn budget_refuses_before_it_is_exceeded_and_explains() {
        let scheduler = LlmScheduler::new(TokenBudget {
            per_conversation: Some(10),
            per_job: Some(5),
        });
        let ticket = scheduler
            .enqueue(RolePriority::MainChat, "a", scope("ws"), 8)
            .expect("first fits");
        let picked = scheduler.next_runnable().expect("picked");
        assert_eq!(picked.seq, ticket.seq);
        scheduler.finish(&ticket, 8);
        // 8 used + 5 estimated > 10: refused now, with an explanation.
        let err = scheduler
            .enqueue(RolePriority::MainChat, "b", scope("ws"), 5)
            .expect_err("over budget");
        assert!(err.contains("token budget"), "error: {err}");
        assert!(err.contains("10"), "error names the limit: {err}");
        assert_eq!(scheduler.queued_count(), 0, "refused requests never queue");
        // A small request still fits.
        assert!(scheduler
            .enqueue(RolePriority::MainChat, "c", scope("ws"), 2)
            .is_ok());
        // Per-job scope is counted separately.
        let job_scope = TokenScope {
            conversation_id: Some("other".to_string()),
            job_id: Some("job-1".to_string()),
        };
        let jt = scheduler
            .enqueue(RolePriority::Creator, "d", job_scope.clone(), 5)
            .expect("job fits exactly");
        let picked = scheduler.next_runnable();
        // Main-chat "c" is ahead in priority, so free it after running.
        if let Some(p) = picked {
            scheduler.finish(&p, 0);
        }
        let picked = scheduler.next_runnable().expect("job ticket");
        assert_eq!(picked.seq, jt.seq);
        scheduler.finish(&jt, 5);
        assert_eq!(scheduler.job_tokens("job-1"), 5);
        assert_eq!(scheduler.conversation_tokens("ws"), 8);
        let err = scheduler
            .enqueue(RolePriority::Creator, "e", job_scope, 1)
            .expect_err("job budget spent");
        assert!(err.contains("this job"), "error: {err}");
    }

    #[test]
    fn token_estimates_are_deterministic() {
        assert_eq!(estimate_tokens(""), 0);
        assert_eq!(estimate_tokens("abcd"), 1);
        assert_eq!(estimate_tokens("abcdefgh"), 2);
        assert!(estimate_tokens("a longer piece of reply text here") > 5);
    }

    #[tokio::test]
    async fn run_executes_in_priority_order_without_preemption() {
        use std::sync::Arc as StdArc;
        let scheduler = StdArc::new(LlmScheduler::with_default_budget());
        let order: StdArc<std::sync::Mutex<Vec<String>>> =
            StdArc::new(std::sync::Mutex::new(Vec::new()));

        // Long-running low-priority request holds the model.
        let running_ticket = scheduler
            .enqueue(RolePriority::Creator, "slow", scope("ws"), 1)
            .expect("slow");
        let picked = scheduler.next_runnable().expect("picked");
        assert_eq!(picked.seq, running_ticket.seq);

        let mut handles = Vec::new();
        for (priority, label) in [
            (RolePriority::Creator, "creator"),
            (RolePriority::MainChat, "main"),
            (RolePriority::Artist, "artist"),
        ] {
            let scheduler = scheduler.clone();
            let order = order.clone();
            let label = label.to_string();
            let label_for_run = label.clone();
            handles.push(tokio::spawn(async move {
                scheduler
                    .run(priority, &label, scope("ws"), 1, async move {
                        order.lock().expect("lock").push(label_for_run);
                        Ok(((), 1))
                    })
                    .await
                    .expect("runs")
            }));
        }
        // Let all three enqueue while "slow" still runs.
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        assert_eq!(scheduler.queued_count(), 3);
        scheduler.finish(&running_ticket, 1);
        for handle in handles {
            handle.await.expect("task");
        }
        assert_eq!(
            order.lock().expect("lock").as_slice(),
            ["main", "artist", "creator"],
            "priority applies between requests"
        );
    }
}
