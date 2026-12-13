//! The delivery queue (Architecture section 8.3, Product Spec
//! section 6): a pure state machine in the core with no UI and no
//! network. Its only outside dependency is an injected [`Clock`]
//! used to stamp transitions, so tests can drive it with a fake
//! clock and assert exact ordering.
//!
//! Inputs: user sent, reply started, reply ended/failed/stopped, and
//! job events. Behaviour follows the spec table exactly:
//!
//! | State | Job event behaviour |
//! |---|---|
//! | Idle (incl. typing an unsent draft) | deliver now |
//! | Awaiting first token | hold in order |
//! | Streaming | progress updates in place; hold completions, errors, image-card moves, podium opening |
//! | Reply ended | release held events once, in arrival order |
//!
//! The image card is moved, not copied: a finished reference image
//! produces exactly one [`DeliveryKind::CardMoved`] event, and the
//! queue never duplicates it.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::clock::Clock;

/// A job-related event travelling through the queue.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", tag = "kind")]
pub enum DeliveryKind {
    /// Progress for an existing card: update it in place.
    #[serde(rename_all = "camelCase")]
    Progress {
        stage: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        percent: Option<u8>,
    },
    /// A 3D generation started: show/update the background job card.
    #[serde(rename_all = "camelCase")]
    JobStarted { stage: String },
    /// 3D generation finished; `opens_podium` is honoured by the UI
    /// only when this event is actually delivered. `message` is the
    /// plain final wording (what matched/mismatched) shown on the
    /// job card.
    #[serde(rename_all = "camelCase")]
    Completed {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        version_id: Option<String>,
        opens_podium: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message: Option<String>,
    },
    /// A generation or image job failed (plain-language message).
    #[serde(rename_all = "camelCase")]
    Error { message: String },
    /// A reference-image card appeared (Artist started).
    #[serde(rename_all = "camelCase")]
    CardStarted {
        stage: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        percent: Option<u8>,
    },
    /// The one move: the same card relocates to the latest completed
    /// point and reveals its image. Emitted exactly once per image.
    #[serde(rename_all = "camelCase")]
    CardMoved {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        version_id: Option<String>,
    },
    /// A plain notice (for example: other details may change).
    #[serde(rename_all = "camelCase")]
    Notice { message: String },
}

impl DeliveryKind {
    /// Card starts are progress-like (a new card appearing once a
    /// reply is already streaming is safe to show); everything that
    /// completes, fails or relocates is held while streaming.
    pub fn is_progress_like(&self) -> bool {
        matches!(
            self,
            DeliveryKind::Progress { .. }
                | DeliveryKind::JobStarted { .. }
                | DeliveryKind::CardStarted { .. }
        )
    }

    pub fn is_held_while_streaming(&self) -> bool {
        !self.is_progress_like()
    }

    /// Stable snake-case name for logs and tests.
    pub fn name(&self) -> &'static str {
        match self {
            DeliveryKind::Progress { .. } => "progress",
            DeliveryKind::JobStarted { .. } => "job_started",
            DeliveryKind::Completed { .. } => "completed",
            DeliveryKind::Error { .. } => "error",
            DeliveryKind::CardStarted { .. } => "card_started",
            DeliveryKind::CardMoved { .. } => "card_moved",
            DeliveryKind::Notice { .. } => "notice",
        }
    }
}

/// One event plus the conversation and job it belongs to, so held
/// events always release to the right place.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeliveryEvent {
    pub conversation_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub card_id: Option<String>,
    pub kind: DeliveryKind,
}

impl DeliveryEvent {
    pub fn new(conversation_id: &str, kind: DeliveryKind) -> Self {
        DeliveryEvent {
            conversation_id: conversation_id.to_string(),
            job_id: None,
            card_id: None,
            kind,
        }
    }

    pub fn for_job(conversation_id: &str, job_id: &str, kind: DeliveryKind) -> Self {
        DeliveryEvent {
            conversation_id: conversation_id.to_string(),
            job_id: Some(job_id.to_string()),
            card_id: None,
            kind,
        }
    }

    pub fn for_card(conversation_id: &str, card_id: &str, kind: DeliveryKind) -> Self {
        DeliveryEvent {
            conversation_id: conversation_id.to_string(),
            job_id: None,
            card_id: Some(card_id.to_string()),
            kind,
        }
    }
}

/// How a reply ended; all three release held events the same way.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReplyOutcome {
    Ended,
    Failed,
    Stopped,
}

/// Everything the queue can be fed.
#[derive(Debug, Clone, PartialEq)]
pub enum DeliveryInput {
    UserSent {
        conversation_id: String,
    },
    ReplyStarted {
        conversation_id: String,
    },
    ReplyEnded {
        conversation_id: String,
        outcome: ReplyOutcome,
    },
    JobEvent(DeliveryEvent),
}

/// What the queue decided for one input.
#[derive(Debug, Clone, PartialEq)]
pub enum DeliveryAction {
    /// Deliver this event to the UI now.
    DeliverNow(DeliveryEvent),
    /// Update an existing progress indicator in place.
    UpdateInPlace(DeliveryEvent),
    /// Nothing to show yet (held, or a state-only transition).
    Hold,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeliveryPhase {
    Idle,
    AwaitingFirstToken,
    Streaming,
}

#[derive(Debug)]
struct ConversationState {
    phase: DeliveryPhase,
    held: VecDeque<DeliveryEvent>,
    last_transition_ms: i64,
}

impl ConversationState {
    /// True when a start event (JobStarted/CardStarted) for this
    /// event's job/card is still in the held queue, unpublished.
    fn has_held_start_for(&self, event: &DeliveryEvent) -> bool {
        self.held
            .iter()
            .any(|held| match (&held.kind, &event.kind) {
                (DeliveryKind::JobStarted { .. }, _) => {
                    held.job_id.is_some() && held.job_id == event.job_id
                }
                (DeliveryKind::CardStarted { .. }, _) => {
                    held.card_id.is_some() && held.card_id == event.card_id
                }
                _ => false,
            })
    }

    /// Queues an event, first discarding any queued `Progress`
    /// snapshot for the same card/job that this newer update
    /// supersedes — held starts and every non-progress event are
    /// preserved, so only the latest progress per target replays
    /// on release. A newer progress without a percentage carries
    /// forward the latest queued percentage for that target, so a
    /// stage-only update never steps the bar backwards.
    fn push_held(&mut self, mut event: DeliveryEvent) {
        if let DeliveryKind::Progress { percent: None, .. } = &event.kind {
            let latest = self
                .held
                .iter()
                .rev()
                .filter_map(|held| match &held.kind {
                    DeliveryKind::Progress {
                        percent: Some(p), ..
                    } if (held.card_id.is_some() && held.card_id == event.card_id)
                        || (held.job_id.is_some() && held.job_id == event.job_id) =>
                    {
                        Some(*p)
                    }
                    _ => None,
                })
                .next();
            if let (Some(carried), DeliveryKind::Progress { percent, .. }) =
                (latest, &mut event.kind)
            {
                *percent = Some(carried);
            }
        }
        if matches!(event.kind, DeliveryKind::Progress { .. }) {
            self.held.retain(|held| {
                !(matches!(held.kind, DeliveryKind::Progress { .. })
                    && ((held.card_id.is_some() && held.card_id == event.card_id)
                        || (held.job_id.is_some() && held.job_id == event.job_id)))
            });
        }
        self.held.push_back(event);
    }
}

/// The pure delivery state machine. `std::sync::Mutex` around it in
/// the app; tests drive it directly. No clock is read except the
/// injected one, and only to stamp transitions.
pub struct DeliveryQueue {
    clock: Arc<dyn Clock>,
    conversations: HashMap<String, ConversationState>,
}

impl DeliveryQueue {
    pub fn new(clock: Arc<dyn Clock>) -> Self {
        DeliveryQueue {
            clock,
            conversations: HashMap::new(),
        }
    }

    fn state_mut(&mut self, conversation_id: &str) -> &mut ConversationState {
        let now = self.clock.now_ms();
        self.conversations
            .entry(conversation_id.to_string())
            .or_insert(ConversationState {
                phase: DeliveryPhase::Idle,
                held: VecDeque::new(),
                last_transition_ms: now,
            })
    }

    /// Current phase for one conversation (Idle when unknown).
    pub fn phase(&self, conversation_id: &str) -> DeliveryPhase {
        self.conversations
            .get(conversation_id)
            .map(|s| s.phase)
            .unwrap_or(DeliveryPhase::Idle)
    }

    /// Number of held events for one conversation.
    pub fn held_count(&self, conversation_id: &str) -> usize {
        self.conversations
            .get(conversation_id)
            .map(|s| s.held.len())
            .unwrap_or(0)
    }

    /// When the conversation last changed state, per the injected clock.
    pub fn last_transition_ms(&self, conversation_id: &str) -> i64 {
        self.conversations
            .get(conversation_id)
            .map(|s| s.last_transition_ms)
            .unwrap_or(0)
    }

    /// Applies one input and returns the actions to perform, in order.
    /// Held events are released exactly once: draining the queue on
    /// reply end means a second reply end releases nothing.
    pub fn apply(&mut self, input: DeliveryInput) -> Vec<DeliveryAction> {
        match input {
            DeliveryInput::UserSent { conversation_id } => {
                let now = self.clock.now_ms();
                let state = self.state_mut(&conversation_id);
                if state.phase == DeliveryPhase::Idle {
                    state.phase = DeliveryPhase::AwaitingFirstToken;
                    state.last_transition_ms = now;
                }
                Vec::new()
            }
            DeliveryInput::ReplyStarted { conversation_id } => {
                let now = self.clock.now_ms();
                let state = self.state_mut(&conversation_id);
                match state.phase {
                    DeliveryPhase::AwaitingFirstToken | DeliveryPhase::Idle => {
                        state.phase = DeliveryPhase::Streaming;
                        state.last_transition_ms = now;
                    }
                    DeliveryPhase::Streaming => {}
                }
                Vec::new()
            }
            DeliveryInput::ReplyEnded {
                conversation_id,
                outcome: _,
            } => {
                let now = self.clock.now_ms();
                let state = self.state_mut(&conversation_id);
                state.phase = DeliveryPhase::Idle;
                state.last_transition_ms = now;
                state
                    .held
                    .drain(..)
                    .map(DeliveryAction::DeliverNow)
                    .collect()
            }
            DeliveryInput::JobEvent(event) => {
                let conversation_id = event.conversation_id.clone();
                let now = self.clock.now_ms();
                let state = self.state_mut(&conversation_id);
                state.last_transition_ms = now;
                match state.phase {
                    DeliveryPhase::Idle => vec![DeliveryAction::DeliverNow(event)],
                    DeliveryPhase::AwaitingFirstToken => {
                        state.push_held(event);
                        vec![DeliveryAction::Hold]
                    }
                    DeliveryPhase::Streaming => {
                        if event.kind.is_progress_like() && !state.has_held_start_for(&event) {
                            vec![DeliveryAction::UpdateInPlace(event)]
                        } else {
                            // A progress event whose start is still
                            // held (it arrived while awaiting the
                            // first token and ReplyStarted does not
                            // release the queue) queues behind that
                            // start, preserving arrival order.
                            state.push_held(event);
                            vec![DeliveryAction::Hold]
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clock::FakeClock;

    fn queue() -> DeliveryQueue {
        DeliveryQueue::new(Arc::new(FakeClock::new(1_000)))
    }

    fn card_moved(conv: &str, card: &str) -> DeliveryEvent {
        DeliveryEvent::for_card(
            conv,
            card,
            DeliveryKind::CardMoved {
                version_id: Some("v1".to_string()),
            },
        )
    }

    fn three_d_error(conv: &str) -> DeliveryEvent {
        DeliveryEvent::for_job(
            conv,
            "job-3d",
            DeliveryKind::Error {
                message: "that service could not finish".to_string(),
            },
        )
    }

    #[test]
    fn idle_delivers_now_including_while_typing_a_draft() {
        let mut q = queue();
        // No user message sent yet: the user may be typing a draft.
        // The queue has no draft state at all, so nothing here can
        // clear it; events simply deliver immediately.
        let actions = q.apply(DeliveryInput::JobEvent(card_moved("ws", "card-1")));
        assert_eq!(actions.len(), 1);
        assert!(matches!(actions[0], DeliveryAction::DeliverNow(_)));
        let actions = q.apply(DeliveryInput::JobEvent(three_d_error("ws")));
        assert!(matches!(actions[0], DeliveryAction::DeliverNow(_)));
        assert_eq!(q.phase("ws"), DeliveryPhase::Idle);
        assert_eq!(q.held_count("ws"), 0);
    }

    #[test]
    fn awaiting_first_token_holds_everything_in_order_then_releases_once() {
        let mut q = queue();
        q.apply(DeliveryInput::UserSent {
            conversation_id: "ws".to_string(),
        });
        assert_eq!(q.phase("ws"), DeliveryPhase::AwaitingFirstToken);
        // Nothing may appear between the user message and the reply.
        assert_eq!(
            q.apply(DeliveryInput::JobEvent(card_moved("ws", "card-1"))),
            vec![DeliveryAction::Hold]
        );
        assert_eq!(
            q.apply(DeliveryInput::JobEvent(three_d_error("ws"))),
            vec![DeliveryAction::Hold]
        );
        let released = q.apply(DeliveryInput::ReplyEnded {
            conversation_id: "ws".to_string(),
            outcome: ReplyOutcome::Ended,
        });
        assert_eq!(released.len(), 2, "released once, in arrival order");
        assert_eq!(
            released[0],
            DeliveryAction::DeliverNow(card_moved("ws", "card-1"))
        );
        assert_eq!(released[1], DeliveryAction::DeliverNow(three_d_error("ws")));
        // A second reply-end releases nothing: exactly once.
        let again = q.apply(DeliveryInput::ReplyEnded {
            conversation_id: "ws".to_string(),
            outcome: ReplyOutcome::Ended,
        });
        assert!(again.is_empty());
    }

    #[test]
    fn streaming_updates_progress_in_place_and_holds_the_rest() {
        let mut q = queue();
        q.apply(DeliveryInput::UserSent {
            conversation_id: "ws".to_string(),
        });
        q.apply(DeliveryInput::ReplyStarted {
            conversation_id: "ws".to_string(),
        });
        assert_eq!(q.phase("ws"), DeliveryPhase::Streaming);

        let progress = DeliveryEvent::for_job(
            "ws",
            "job-3d",
            DeliveryKind::Progress {
                stage: "Creating your model".to_string(),
                percent: Some(40),
            },
        );
        assert_eq!(
            q.apply(DeliveryInput::JobEvent(progress.clone())),
            vec![DeliveryAction::UpdateInPlace(progress)]
        );

        // Completions, errors, card moves and podium opening hold.
        for event in [
            card_moved("ws", "card-1"),
            DeliveryEvent::for_job(
                "ws",
                "job-3d",
                DeliveryKind::Completed {
                    version_id: Some("v9".to_string()),
                    opens_podium: true,
                    message: None,
                },
            ),
            three_d_error("ws"),
        ] {
            assert_eq!(
                q.apply(DeliveryInput::JobEvent(event)),
                vec![DeliveryAction::Hold],
                "held while streaming"
            );
        }
        assert_eq!(q.held_count("ws"), 3);

        // Reply stopped: everything kept is released, in order.
        let released = q.apply(DeliveryInput::ReplyEnded {
            conversation_id: "ws".to_string(),
            outcome: ReplyOutcome::Stopped,
        });
        assert_eq!(released.len(), 3);
        assert_eq!(q.phase("ws"), DeliveryPhase::Idle);
    }

    #[test]
    fn progress_behind_a_held_start_queues_until_the_start_publishes() {
        let mut q = queue();
        q.apply(DeliveryInput::UserSent {
            conversation_id: "ws".to_string(),
        });
        let started = DeliveryEvent::for_job(
            "ws",
            "job-3d",
            DeliveryKind::JobStarted {
                stage: "3D generation running in background".to_string(),
            },
        );
        // Arrives while awaiting the first token: held.
        assert_eq!(
            q.apply(DeliveryInput::JobEvent(started.clone())),
            vec![DeliveryAction::Hold]
        );
        // The reply starts streaming, but the held start has not
        // published yet.
        q.apply(DeliveryInput::ReplyStarted {
            conversation_id: "ws".to_string(),
        });
        let progress = DeliveryEvent::for_job(
            "ws",
            "job-3d",
            DeliveryKind::Progress {
                stage: "Creating your model".to_string(),
                percent: Some(40),
            },
        );
        assert_eq!(
            q.apply(DeliveryInput::JobEvent(progress.clone())),
            vec![DeliveryAction::Hold],
            "progress must queue behind its unpublished start"
        );
        // A newer snapshot for the same job supersedes the queued
        // one: only the latest progress replays on release.
        let newer = DeliveryEvent::for_job(
            "ws",
            "job-3d",
            DeliveryKind::Progress {
                stage: "Creating your model".to_string(),
                percent: Some(80),
            },
        );
        assert_eq!(
            q.apply(DeliveryInput::JobEvent(newer.clone())),
            vec![DeliveryAction::Hold]
        );
        // Progress for a different, already-visible job still
        // updates in place.
        let visible = DeliveryEvent::for_job(
            "ws",
            "job-other",
            DeliveryKind::Progress {
                stage: "Creating".to_string(),
                percent: Some(10),
            },
        );
        assert_eq!(
            q.apply(DeliveryInput::JobEvent(visible.clone())),
            vec![DeliveryAction::UpdateInPlace(visible)]
        );
        // Release preserves arrival order: start, then only the
        // newest queued progress snapshot for that job.
        let released = q.apply(DeliveryInput::ReplyEnded {
            conversation_id: "ws".to_string(),
            outcome: ReplyOutcome::Ended,
        });
        assert_eq!(
            released,
            vec![
                DeliveryAction::DeliverNow(started),
                DeliveryAction::DeliverNow(newer)
            ]
        );
    }

    #[test]
    fn events_release_to_the_conversation_they_belong_to() {
        let mut q = queue();
        q.apply(DeliveryInput::UserSent {
            conversation_id: "ws-a".to_string(),
        });
        // An event for another conversation is not held by this reply.
        let other = card_moved("ws-b", "card-9");
        assert_eq!(
            q.apply(DeliveryInput::JobEvent(other.clone())),
            vec![DeliveryAction::DeliverNow(other)]
        );
        // This conversation's own event holds.
        assert_eq!(
            q.apply(DeliveryInput::JobEvent(card_moved("ws-a", "card-1"))),
            vec![DeliveryAction::Hold]
        );
        let released = q.apply(DeliveryInput::ReplyEnded {
            conversation_id: "ws-a".to_string(),
            outcome: ReplyOutcome::Failed,
        });
        assert_eq!(released.len(), 1);
        match &released[0] {
            DeliveryAction::DeliverNow(event) => {
                assert_eq!(event.conversation_id, "ws-a");
                assert_eq!(event.card_id.as_deref(), Some("card-1"));
            }
            other => panic!("expected deliver, got {other:?}"),
        }
    }

    #[test]
    fn fake_clock_stamps_transitions() {
        let clock = Arc::new(FakeClock::new(5_000));
        let mut q = DeliveryQueue::new(clock.clone());
        q.apply(DeliveryInput::UserSent {
            conversation_id: "ws".to_string(),
        });
        assert_eq!(q.last_transition_ms("ws"), 5_000);
        clock.advance_ms(250);
        q.apply(DeliveryInput::ReplyStarted {
            conversation_id: "ws".to_string(),
        });
        assert_eq!(q.last_transition_ms("ws"), 5_250);
    }
}
