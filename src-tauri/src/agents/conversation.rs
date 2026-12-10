//! Conversation core (Milestone 3): the service that ties brief,
//! roles, scheduler and delivery queue together — no Tauri types,
//! no UI, so the race tests can drive it end to end against the
//! mock servers and assert ordering at the delivery boundary.
//!
//! Flow of a chat turn: record the user message → delivery
//! `UserSent` → Main Chat (highest scheduler priority) streams
//! through the persona output filter → delivery `ReplyEnded`
//! releases held job events once, in arrival order → a second,
//! non-streamed Main Chat call proposes a validated brief update.
//! Ordinary chat never starts a generation: the only path from a
//! brief to a job is [`prepare_generation`] behind the UI's
//! explicit confirmation action, which freezes the brief copy the
//! job will carry.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;

use super::brief::{load_brief, save_brief, Brief};
use super::chat_stream::{ChatMessage, ChatStreamProvider};
use super::delivery::{
    DeliveryAction, DeliveryEvent, DeliveryInput, DeliveryKind, DeliveryPhase, DeliveryQueue,
    ReplyOutcome,
};
use super::persona::OutputFilter;
use super::roles::{
    artist_instruction, creator_instruction, main_chat_brief_instruction,
    main_chat_system_messages, parse_artist_output, parse_creator_output, parse_main_chat_proposal,
    prompt_from_brief, select_generation_path, structured_call, validate_specialist_prompt,
    ArtistOutput, CreatorOutput, GenerationPath, MainChatProposal,
};
use super::scheduler::{estimate_tokens, LlmScheduler, RolePriority, TokenScope};
use crate::clock::Clock;
use crate::inspector::inspect_glb_bytes;
use crate::jobs::JobEngine;
use crate::service_protocol::{MollyServiceClient, ServiceCapabilities, SubmitJobRequest};
use crate::store::{ImageCard, NewVersion, Store};
use crate::tools::stub::ProgressCallback;
use crate::tools::ToolManifest;

/// Mock-friendly phrase for a missing generation/image service; the
/// UI turns `SETTINGS_ACTION` into the relevant Settings action and
/// the brief is always preserved.
pub const MISSING_SERVICE_MESSAGE: &str = "Molly can't make that yet because no \
    generation service is connected. Your brief is saved — connect one in \
    Settings → Models and then press Make it again.";
pub const SETTINGS_ACTION: &str = "open_models_settings";

/// Builds the chat provider for one turn: the provider plus the
/// configured model name (used only by the output filter and the
/// composer's model label, never spoken by Molly).
pub type ProviderFactory =
    Arc<dyn Fn() -> Option<(Arc<dyn ChatStreamProvider>, String)> + Send + Sync>;
/// Receives delivery events the queue has released for the UI.
pub type DeliverySink = Arc<dyn Fn(DeliveryEvent) + Send + Sync>;
/// Receives streamed reply tokens (already output-filtered).
pub type TokenSink = Arc<dyn Fn(String) + Send + Sync>;

/// Outcome of one chat turn.
#[derive(Debug, Clone)]
pub struct TurnOutcome {
    pub reply_text: String,
    /// Newly validated brief proposed this turn, when one formed.
    pub brief: Option<Brief>,
    /// A brief proposal was malformed even after repair and the
    /// previous brief was kept.
    pub brief_rejected: bool,
    /// A tool the model asked for in chat was refused (consent rule).
    pub refused_tool_request: Option<String>,
    pub stopped: bool,
    pub tokens: i64,
}

/// A marked rectangle on a reference image, as fractions 0..1.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Region {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl Region {
    pub fn validated(&self) -> Result<Region, String> {
        let ok = self.x >= 0.0
            && self.y >= 0.0
            && self.width > 0.0
            && self.height > 0.0
            && self.x + self.width <= 1.0 + f64::EPSILON
            && self.y + self.height <= 1.0 + f64::EPSILON;
        if !ok {
            return Err("that marked area does not fit on the picture".to_string());
        }
        Ok(*self)
    }

    pub fn describe(&self) -> String {
        format!(
            "marked area: x {:.0}%-{:.0}%, y {:.0}%-{:.0}%",
            self.x * 100.0,
            (self.x + self.width) * 100.0,
            self.y * 100.0,
            (self.y + self.height) * 100.0
        )
    }
}

/// The frozen, ready-to-run generation a confirmation produced.
#[derive(Debug, Clone)]
pub struct PreparedGeneration {
    pub workspace_id: String,
    /// Frozen copy of the brief at confirmation time. Persisted on
    /// the job row; later chat edits never reach it.
    pub frozen_brief: Brief,
    pub prompt: String,
    pub path: GenerationPath,
    /// Set only on the image path: the exact user-approved version.
    pub approved_image_version_id: Option<String>,
    /// Base64 of the approved image, image path only.
    pub image_base64: Option<String>,
}

/// Why a confirmation did not start a job. The brief is preserved in
/// every case; nothing placeholder is ever presented as success.
#[derive(Debug, Clone)]
pub enum ConfirmOutcome {
    Prepared(Box<PreparedGeneration>),
    MissingService { message: String },
    MissingBrief { message: String },
    NeedsReferenceImage { message: String },
    NeedsApproval { message: String },
}

/// What a finished generation execution produced.
#[derive(Debug, Clone)]
pub struct ExecutedGeneration {
    pub job_id: String,
    pub version_id: String,
}

/// Backend that turns a prepared prompt/image into GLB bytes:
/// the protocol client in the app, the workflow adapter behind the
/// same seam. Progress is real-or-stage only, via the callback.
#[async_trait]
pub trait ModelBackend: Send + Sync {
    #[allow(clippy::too_many_arguments)]
    async fn generate_model(
        &self,
        prompt: Option<String>,
        image_base64: Option<String>,
        external_id: &str,
        params: serde_json::Value,
        cancelled: &AtomicBool,
        progress: &ProgressCallback,
        on_submission_unknown: &Arc<dyn Fn() + Send + Sync>,
    ) -> Result<Vec<u8>, String>;
}

/// Protocol-v1 backend over [`MollyServiceClient`].
pub struct ProtocolModelBackend {
    pub client: MollyServiceClient,
}

#[async_trait]
impl ModelBackend for ProtocolModelBackend {
    async fn generate_model(
        &self,
        prompt: Option<String>,
        image_base64: Option<String>,
        external_id: &str,
        params: serde_json::Value,
        cancelled: &AtomicBool,
        progress: &ProgressCallback,
        on_submission_unknown: &Arc<dyn Fn() + Send + Sync>,
    ) -> Result<Vec<u8>, String> {
        let request = SubmitJobRequest {
            id: external_id.to_string(),
            prompt,
            images: image_base64.map(|i| vec![i]).unwrap_or_default(),
            params,
        };
        self.client
            .submit_and_wait(
                &request,
                cancelled,
                progress,
                Some(on_submission_unknown.as_ref()),
            )
            .await
            .map_err(|e| e.to_string())
    }
}

/// The conversation core shared by commands and tests.
pub struct ConversationCore {
    store: Store,
    scheduler: Arc<LlmScheduler>,
    delivery: Arc<Mutex<DeliveryQueue>>,
    provider_factory: ProviderFactory,
    manifests: Vec<ToolManifest>,
    stop_flags: Arc<Mutex<HashMap<String, Arc<AtomicBool>>>>,
}

impl ConversationCore {
    pub fn new(
        store: Store,
        scheduler: Arc<LlmScheduler>,
        provider_factory: ProviderFactory,
        manifests: Vec<ToolManifest>,
        clock: Arc<dyn Clock>,
    ) -> Self {
        ConversationCore {
            store,
            scheduler,
            delivery: Arc::new(Mutex::new(DeliveryQueue::new(clock))),
            provider_factory,
            manifests,
            stop_flags: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub fn store(&self) -> &Store {
        &self.store
    }

    pub fn scheduler(&self) -> &Arc<LlmScheduler> {
        &self.scheduler
    }

    pub fn registered_tool_ids(&self) -> Vec<String> {
        self.manifests.iter().map(|m| m.id.clone()).collect()
    }

    pub fn phase(&self, conversation_id: &str) -> DeliveryPhase {
        self.delivery
            .lock()
            .expect("delivery poisoned")
            .phase(conversation_id)
    }

    fn stop_flag(&self, conversation_id: &str) -> Arc<AtomicBool> {
        let mut flags = self.stop_flags.lock().expect("stop flags poisoned");
        flags
            .entry(conversation_id.to_string())
            .or_insert_with(|| Arc::new(AtomicBool::new(false)))
            .clone()
    }

    /// Stops the reply streaming for this conversation. Generation
    /// jobs are untouched: stopping a reply never cancels a job.
    pub fn stop_reply(&self, conversation_id: &str) {
        self.stop_flag(conversation_id)
            .store(true, Ordering::SeqCst);
    }

    /// Feeds one input to the delivery queue, forwards everything the
    /// queue releases to `sink`, and returns the released events.
    pub fn feed(&self, input: DeliveryInput, sink: &DeliverySink) -> Vec<DeliveryEvent> {
        let actions = {
            let mut queue = self.delivery.lock().expect("delivery poisoned");
            queue.apply(input)
        };
        let mut released = Vec::new();
        for action in actions {
            match action {
                DeliveryAction::DeliverNow(event) | DeliveryAction::UpdateInPlace(event) => {
                    sink(event.clone());
                    released.push(event);
                }
                DeliveryAction::Hold => {}
            }
        }
        released
    }

    /// Feeds one job event through the delivery queue.
    pub fn deliver_event(&self, event: DeliveryEvent, sink: &DeliverySink) -> Vec<DeliveryEvent> {
        self.feed(DeliveryInput::JobEvent(event), sink)
    }

    fn provider(&self) -> Option<(Arc<dyn ChatStreamProvider>, String)> {
        (self.provider_factory)()
    }

    fn record_llm_tokens(&self, workspace_id: &str, job_id: Option<&str>, tokens: i64) {
        if tokens > 0 {
            let _ = self.store.record_usage(
                Some(workspace_id),
                job_id,
                None,
                "llm_tokens",
                tokens,
                "tokens",
            );
        }
    }

    fn conversation_messages(&self, workspace_id: &str) -> Vec<ChatMessage> {
        let mut messages = main_chat_system_messages(&self.manifests);
        // Bounded context: the most recent exchanges only.
        let stored = self.store.list_messages(workspace_id).unwrap_or_default();
        for message in stored
            .iter()
            .rev()
            .take(20)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
        {
            let content: String = message.content.chars().take(2000).collect();
            messages.push(ChatMessage {
                role: message.role.clone(),
                content,
                ..Default::default()
            });
        }
        messages
    }

    /// One full chat turn. See the module docs for the sequence.
    pub async fn turn(
        &self,
        workspace_id: &str,
        user_text: &str,
        on_token: &TokenSink,
        sink: &DeliverySink,
    ) -> Result<TurnOutcome, String> {
        let conversation_id = workspace_id.to_string();
        let stop_flag = self.stop_flag(&conversation_id);
        stop_flag.store(false, Ordering::SeqCst);

        self.store
            .insert_message(workspace_id, "user", user_text)
            .map_err(|e| e.to_string())?;
        self.feed(
            DeliveryInput::UserSent {
                conversation_id: conversation_id.clone(),
            },
            sink,
        );

        let Some((provider, model_name)) = self.provider() else {
            self.feed(
                DeliveryInput::ReplyEnded {
                    conversation_id: conversation_id.clone(),
                    outcome: ReplyOutcome::Failed,
                },
                sink,
            );
            return Err(
                "Connect a model in Settings → Models, and then I can chat with you here."
                    .to_string(),
            );
        };

        // Main Chat holds the highest scheduler priority.
        let scope = TokenScope {
            conversation_id: Some(conversation_id.clone()),
            job_id: None,
        };
        let estimated = estimate_tokens(user_text) + 256;
        let ticket = match self.scheduler.enqueue(
            RolePriority::MainChat,
            "main-chat",
            scope.clone(),
            estimated,
        ) {
            Ok(ticket) => ticket,
            Err(explanation) => {
                self.feed(
                    DeliveryInput::ReplyEnded {
                        conversation_id: conversation_id.clone(),
                        outcome: ReplyOutcome::Failed,
                    },
                    sink,
                );
                return Err(explanation);
            }
        };
        self.scheduler.wait_turn(&ticket).await;

        let messages = self.conversation_messages(workspace_id);
        let (tx, mut rx) = mpsc::channel::<String>(32);
        let provider_task = {
            let provider = provider.clone();
            tokio::spawn(async move { provider.stream_reply(&messages, tx).await })
        };

        let blocked = if model_name.trim().is_empty() {
            Vec::new()
        } else {
            vec![model_name.clone()]
        };
        let mut filter = OutputFilter::new(&blocked);
        let mut reply_text = String::new();
        let mut started = false;
        let mut stopped = false;
        let mut stream_error: Option<String> = None;

        loop {
            tokio::select! {
                biased;
                _ = tokio::time::sleep(Duration::from_millis(20)) => {
                    if stop_flag.load(Ordering::SeqCst) {
                        stopped = true;
                        break;
                    }
                }
                token = rx.recv() => {
                    let Some(token) = token else { break; };
                    if stop_flag.load(Ordering::SeqCst) {
                        stopped = true;
                        break;
                    }
                    if !started {
                        started = true;
                        self.feed(DeliveryInput::ReplyStarted { conversation_id: conversation_id.clone() }, sink);
                    }
                    let safe = filter.push(&token);
                    if !safe.is_empty() {
                        reply_text.push_str(&safe);
                        on_token(safe);
                    }
                }
            }
        }
        drop(rx);
        let tail = filter.flush();
        if !tail.is_empty() {
            reply_text.push_str(&tail);
            on_token(tail);
        }
        if stopped {
            // Dropping the receiver ends the provider stream; its
            // "stopped" error is expected and not a failure.
            let _ = provider_task.await;
        } else {
            match provider_task.await {
                Ok(Ok(())) => {}
                Ok(Err(error)) => stream_error = Some(error),
                Err(_) => stream_error = Some("the chat reply stopped unexpectedly".to_string()),
            }
        }

        let tokens = estimate_tokens(&reply_text);
        self.scheduler.finish(&ticket, tokens);
        self.record_llm_tokens(workspace_id, None, tokens);

        if !reply_text.trim().is_empty() {
            let _ = self
                .store
                .insert_message(workspace_id, "assistant", &reply_text);
        }

        // The reply has ended (or failed/stopped): release held job
        // events once, in arrival order — before any further work.
        let outcome = if stopped {
            ReplyOutcome::Stopped
        } else if stream_error.is_some() {
            ReplyOutcome::Failed
        } else {
            ReplyOutcome::Ended
        };
        self.feed(
            DeliveryInput::ReplyEnded {
                conversation_id: conversation_id.clone(),
                outcome,
            },
            sink,
        );

        if let Some(error) = stream_error {
            return Err(error);
        }

        let mut result = TurnOutcome {
            reply_text,
            brief: None,
            brief_rejected: false,
            refused_tool_request: None,
            stopped,
            tokens,
        };
        if stopped {
            return Ok(result);
        }

        // Brief extraction: a second Main Chat call whose structured
        // output is validated before it can touch the stored brief.
        let ids = self.registered_tool_ids();
        let id_refs: Vec<&str> = ids.iter().map(String::as_str).collect();
        let current = load_brief(&self.store, workspace_id).unwrap_or(None);
        let current_json = current
            .as_ref()
            .map(|b| serde_json::to_string(b).unwrap_or_default())
            .unwrap_or_else(|| "none yet".to_string());
        let history: Vec<String> = self
            .store
            .list_messages(workspace_id)
            .unwrap_or_default()
            .iter()
            .rev()
            .take(8)
            .map(|m| format!("{}: {}", m.role, m.content))
            .collect();
        let data = format!(
            "Current brief (data): {current_json}\nConversation so far (data):\n{}",
            history.into_iter().rev().collect::<Vec<_>>().join("\n")
        );
        let extract_messages = vec![
            ChatMessage::system(&main_chat_brief_instruction()),
            ChatMessage::user(&data),
        ];
        let extract_scope = scope.clone();
        let est = estimate_tokens(&data) + 128;
        match self.scheduler.enqueue(
            RolePriority::MainChat,
            "main-chat-brief",
            extract_scope,
            est,
        ) {
            Ok(extract_ticket) => {
                self.scheduler.wait_turn(&extract_ticket).await;
                let parse = |text: &str| parse_main_chat_proposal(text, &id_refs, false);
                let parsed: Result<MainChatProposal, String> =
                    structured_call(&provider, &extract_messages, parse).await;
                let extract_tokens = est;
                self.scheduler.finish(&extract_ticket, extract_tokens);
                self.record_llm_tokens(workspace_id, None, extract_tokens);
                result.tokens += extract_tokens;
                match parsed {
                    Ok(proposal) => {
                        result.refused_tool_request = proposal.refused_tool_request;
                        if let Some(brief) = proposal.brief {
                            match save_brief(&self.store, workspace_id, &brief) {
                                Ok(saved) => result.brief = Some(saved),
                                Err(_) => result.brief_rejected = true,
                            }
                        }
                    }
                    Err(_) => {
                        // Malformed even after repair: keep the old brief.
                        result.brief_rejected = true;
                    }
                }
            }
            Err(_) => {
                // Budget spent during extraction: the reply already
                // went out; a later turn can try the brief again.
                result.brief_rejected = true;
            }
        }
        Ok(result)
    }

    /// Begins a reference-image card and persists it. The caller
    /// feeds the `CardStarted` delivery (the card appears when the
    /// Artist starts) and then runs [`Self::complete_reference_image`]
    /// — splitting the two lets the app show the card immediately
    /// while the slow work proceeds in the background.
    pub fn begin_image_card(&self, workspace_id: &str, stage: &str) -> Result<ImageCard, String> {
        let now = crate::clock::system_now_ms();
        let card = ImageCard {
            id: uuid::Uuid::new_v4().to_string(),
            workspace_id: workspace_id.to_string(),
            asset_id: None,
            version_id: None,
            state: "creating".to_string(),
            stage: stage.to_string(),
            progress_percent: None,
            prompt: String::new(),
            error: None,
            created_at_ms: now,
            updated_at_ms: now,
        };
        self.store
            .upsert_image_card(&card)
            .map_err(|e| e.to_string())?;
        Ok(card)
    }

    /// Runs the Artist + image-service leg for a begun card and
    /// delivers exactly one `card_moved` on success.
    pub async fn complete_reference_image(
        &self,
        card: &ImageCard,
        brief_prompt_text: &str,
        client: &MollyServiceClient,
        sink: &DeliverySink,
    ) -> Result<ImageCard, String> {
        self.run_image_generation(
            card,
            brief_prompt_text,
            &ImageEditContext::default(),
            client,
            sink,
        )
        .await
    }

    /// Runs a comment-driven revision of an exact image version.
    /// A localized edit is used only when the service supports
    /// region edits; otherwise the user is told other details may
    /// change and a new version is made. The previous version stays
    /// available, and the new version is not approved by this request.
    pub async fn complete_image_edit(
        &self,
        card: &ImageCard,
        parent_version_id: &str,
        region: Region,
        comment: &str,
        client: &MollyServiceClient,
        sink: &DeliverySink,
    ) -> Result<ImageCard, String> {
        let region = region.validated()?;
        let capabilities = client.capabilities().await.map_err(|e| e.to_string())?;
        let localized_supported = capabilities.supports_region_edit;
        let context = ImageEditContext {
            parent_version_id: Some(parent_version_id.to_string()),
            region: Some(region),
            comment: comment.to_string(),
            localized_supported,
        };
        self.run_image_generation(card, comment, &context, client, sink)
            .await
    }

    async fn run_image_generation(
        &self,
        card: &ImageCard,
        request_text: &str,
        edit: &ImageEditContext,
        client: &MollyServiceClient,
        sink: &DeliverySink,
    ) -> Result<ImageCard, String> {
        let workspace_id = card.workspace_id.clone();
        let conversation_id = workspace_id.clone();

        // Tell the user up front when a whole-picture revision is
        // the only option (held like any completion while streaming).
        if edit.is_revision() && !edit.localized_supported {
            self.deliver_event(
                DeliveryEvent::for_card(
                    &conversation_id,
                    &card.id,
                    DeliveryKind::Notice {
                        message: "That service can't edit just the marked area, so other \
                                  details may change while it makes the revised picture. \
                                  Your earlier picture stays available."
                            .to_string(),
                    },
                ),
                sink,
            );
        }

        // Artist builds the detailed prompt through the scheduler.
        let artist_prompt = match self.artist_prompt(card, request_text, edit).await {
            Ok(prompt) => prompt,
            Err(error) => {
                let _ = self.fail_image_card(card, &error);
                self.deliver_event(
                    DeliveryEvent::for_card(
                        &conversation_id,
                        &card.id,
                        DeliveryKind::Error {
                            message: error.clone(),
                        },
                    ),
                    sink,
                );
                return Err(error);
            }
        };

        let mut current = card.clone();
        current.prompt = artist_prompt.clone();
        current.state = "creating".to_string();
        current.stage = "Creating reference image".to_string();
        current.error = None;
        current.updated_at_ms = crate::clock::system_now_ms();
        let _ = self.store.upsert_image_card(&current);

        // Source image bytes for a revision (exact parent version).
        let source_image: Option<String> = match &edit.parent_version_id {
            Some(version_id) => {
                let version = self
                    .store
                    .get_version(version_id)
                    .map_err(|e| e.to_string())?
                    .ok_or_else(|| "that picture version no longer exists".to_string())?;
                let bytes = self
                    .store
                    .read_blob(&version.blob_hash)
                    .map_err(|e| e.to_string())?;
                Some(base64::engine::general_purpose::STANDARD.encode(bytes))
            }
            None => None,
        };

        let localized = edit.localized_supported && edit.region.is_some();
        let params = serde_json::json!({
            "kind": "referenceImage",
            "localizedEdit": localized,
            "region": edit.region.map(|r| serde_json::json!({
                "x": r.x, "y": r.y, "width": r.width, "height": r.height
            })),
            "parentVersionId": edit.parent_version_id,
        });
        let request = SubmitJobRequest {
            id: card.id.clone(),
            prompt: Some(artist_prompt.clone()),
            images: source_image.map(|i| vec![i]).unwrap_or_default(),
            params,
        };

        let seen_percent: Arc<Mutex<Option<i64>>> = Arc::new(Mutex::new(None));
        let progress_delivery = self.delivery.clone();
        let progress_card = card.clone();
        let progress_sink: DeliverySink = sink.clone();
        let seen_for_progress = seen_percent.clone();
        let progress: ProgressCallback =
            Arc::new(move |p: crate::tools::stub::GenerationProgress| {
                if let Some(percent) = p.percent {
                    *seen_for_progress.lock().expect("lock") = Some(i64::from(percent));
                }
                let event = DeliveryEvent::for_card(
                    &progress_card.workspace_id,
                    &progress_card.id,
                    DeliveryKind::Progress {
                        stage: p.stage.clone(),
                        percent: p.percent,
                    },
                );
                let actions = {
                    let mut queue = progress_delivery.lock().expect("delivery poisoned");
                    queue.apply(DeliveryInput::JobEvent(event))
                };
                for action in actions {
                    match action {
                        DeliveryAction::DeliverNow(event)
                        | DeliveryAction::UpdateInPlace(event) => progress_sink(event),
                        DeliveryAction::Hold => {}
                    }
                }
            });
        let cancelled = AtomicBool::new(false);
        let outcome = client
            .submit_and_wait(&request, &cancelled, &progress, None)
            .await;

        match outcome {
            Ok(bytes) => {
                let mime = sniff_image_mime(&bytes).to_string();
                let hash = self.store.store_blob(&bytes).map_err(|e| e.to_string())?;
                let asset_id = match &current.asset_id {
                    Some(existing) => existing.clone(),
                    None => {
                        self.store
                            .create_asset(&workspace_id, "Reference picture")
                            .map_err(|e| e.to_string())?
                            .id
                    }
                };
                let parent_version_id = edit.parent_version_id.clone();
                let version = self
                    .store
                    .create_version(NewVersion {
                        id: uuid::Uuid::new_v4().to_string(),
                        asset_id: asset_id.clone(),
                        workspace_id: workspace_id.clone(),
                        parent_version_id,
                        blob_hash: hash,
                        kind: "image".to_string(),
                        mime: mime.clone(),
                        tool_id: "reference_image".to_string(),
                        job_id: None,
                        params_json: serde_json::json!({
                            "prompt": artist_prompt,
                            "localizedEdit": localized,
                            "region": edit.region,
                            "approved": false,
                        })
                        .to_string(),
                        traits: Default::default(),
                        byte_len: bytes.len() as i64,
                        created_at_ms: crate::clock::system_now_ms(),
                    })
                    .map_err(|e| e.to_string())?;

                current.asset_id = Some(asset_id);
                current.version_id = Some(version.id.clone());
                current.state = "ready".to_string();
                current.stage = "Reference image ready".to_string();
                current.progress_percent = *seen_percent.lock().expect("lock");
                current.updated_at_ms = crate::clock::system_now_ms();
                self.store
                    .upsert_image_card(&current)
                    .map_err(|e| e.to_string())?;

                // Exactly one move: the same card relocates and reveals.
                self.deliver_event(
                    DeliveryEvent::for_card(
                        &conversation_id,
                        &card.id,
                        DeliveryKind::CardMoved {
                            version_id: Some(version.id.clone()),
                        },
                    ),
                    sink,
                );
                Ok(current)
            }
            Err(error) => {
                let message = error.to_string();
                let _ = self.fail_image_card(card, &message);
                self.deliver_event(
                    DeliveryEvent::for_card(
                        &conversation_id,
                        &card.id,
                        DeliveryKind::Error { message },
                    ),
                    sink,
                );
                Err("that picture could not be made just now".to_string())
            }
        }
    }

    async fn artist_prompt(
        &self,
        card: &ImageCard,
        request_text: &str,
        edit: &ImageEditContext,
    ) -> Result<String, String> {
        let Some((provider, _model)) = self.provider() else {
            // No chat model: build the prompt deterministically from
            // the request text itself (already validated brief data).
            let fallback = if edit.is_revision() {
                let region = edit
                    .region
                    .map(|r| r.describe())
                    .unwrap_or_else(|| "the marked area".to_string());
                format!("revise this picture: {}; {}", edit.comment, region)
            } else {
                request_text.to_string()
            };
            return validate_specialist_prompt(&fallback);
        };
        let mut data = format!("Reference request (data): {request_text}");
        if edit.is_revision() {
            data.push_str(&format!(
                "\nExact image version (data): {}\n{}\nUser comment (data): {}",
                edit.parent_version_id.as_deref().unwrap_or("unknown"),
                edit.region
                    .map(|r| r.describe())
                    .unwrap_or_else(|| "no marked area".to_string()),
                edit.comment
            ));
        }
        let messages = vec![
            ChatMessage::system(&artist_instruction()),
            ChatMessage::user(&data),
        ];
        let scope = TokenScope {
            conversation_id: Some(card.workspace_id.clone()),
            job_id: Some(card.id.clone()),
        };
        let estimated = estimate_tokens(&data) + 128;
        let ticket = self
            .scheduler
            .enqueue(RolePriority::Artist, "artist", scope, estimated)?;
        self.scheduler.wait_turn(&ticket).await;
        let parsed: Result<ArtistOutput, String> =
            structured_call(&provider, &messages, parse_artist_output).await;
        self.scheduler.finish(&ticket, estimated);
        self.record_llm_tokens(&card.workspace_id, Some(&card.id), estimated);
        let output = parsed?;
        Ok(output.image_prompt)
    }

    fn fail_image_card(&self, card: &ImageCard, message: &str) -> ImageCard {
        let mut failed = card.clone();
        failed.state = "failed".to_string();
        failed.stage = "That picture could not be made".to_string();
        failed.error = Some(message.to_string());
        failed.updated_at_ms = crate::clock::system_now_ms();
        let _ = self.store.upsert_image_card(&failed);
        failed
    }

    /// Marks one exact image version user-approved. Only approved
    /// versions may ever reach Creator on the image path.
    pub fn approve_image(&self, workspace_id: &str, version_id: &str) -> Result<(), String> {
        let version = self
            .store
            .get_version(version_id)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| "that picture version no longer exists".to_string())?;
        if version.workspace_id != workspace_id || version.kind != "image" {
            return Err("that is not a picture in this workspace".to_string());
        }
        self.store
            .approve_image_version(workspace_id, version_id)
            .map_err(|e| e.to_string())
    }

    /// The explicit-confirmation path: freezes the brief, asks
    /// Creator (through the scheduler) for the detailed prompt, and
    /// selects the path by capability. Starts no job itself — the
    /// caller runs [`Self::execute_generation`] in the background.
    pub async fn prepare_generation(
        &self,
        workspace_id: &str,
        approved_image_version_id: Option<&str>,
        capabilities: Option<&ServiceCapabilities>,
    ) -> Result<ConfirmOutcome, String> {
        let Some(brief) = load_brief(&self.store, workspace_id)? else {
            return Ok(ConfirmOutcome::MissingBrief {
                message: "Tell me a little more about what you'd like to make first, \
                          and I'll put together a short brief for you to check."
                    .to_string(),
            });
        };
        let frozen_brief = brief.frozen();
        let Some(capabilities) = capabilities else {
            return Ok(ConfirmOutcome::MissingService {
                message: MISSING_SERVICE_MESSAGE.to_string(),
            });
        };

        // An approved image may only be handed over when it really
        // is approved, in this workspace, and a picture.
        let mut approved_bytes: Option<Vec<u8>> = None;
        if let Some(version_id) = approved_image_version_id {
            let version = self
                .store
                .get_version(version_id)
                .map_err(|e| e.to_string())?;
            let Some(version) = version else {
                return Ok(ConfirmOutcome::NeedsApproval {
                    message: "That picture version no longer exists. \
                              Approve a picture first, then make the model."
                        .to_string(),
                });
            };
            let approved = self
                .store
                .is_image_approved(version_id)
                .map_err(|e| e.to_string())?;
            if version.workspace_id != workspace_id || version.kind != "image" || !approved {
                return Ok(ConfirmOutcome::NeedsApproval {
                    message: "Creator can only receive a picture version you have \
                              approved. Open the picture and press Approve first."
                        .to_string(),
                });
            }
            approved_bytes = Some(
                self.store
                    .read_blob(&version.blob_hash)
                    .map_err(|e| e.to_string())?,
            );
        }

        let path = match select_generation_path(capabilities, approved_bytes.is_some()) {
            Ok(path) => path,
            Err(message) => {
                if message.contains("reference picture") {
                    return Ok(ConfirmOutcome::NeedsReferenceImage { message });
                }
                return Ok(ConfirmOutcome::MissingService { message });
            }
        };

        // Creator builds the prompt (scheduler, Creator priority).
        let prompt = match self.creator_prompt(&frozen_brief, capabilities, path).await {
            Ok(prompt) => prompt,
            Err(_) => prompt_from_brief(&frozen_brief),
        };

        let (approved_id, image_base64) = match path {
            GenerationPath::TextTo3d => (None, None),
            GenerationPath::ImageRequired => {
                let bytes = approved_bytes.expect("checked by routing");
                (
                    approved_image_version_id.map(str::to_string),
                    Some(base64::engine::general_purpose::STANDARD.encode(bytes)),
                )
            }
        };

        Ok(ConfirmOutcome::Prepared(Box::new(PreparedGeneration {
            workspace_id: workspace_id.to_string(),
            frozen_brief,
            prompt,
            path,
            approved_image_version_id: approved_id,
            image_base64,
        })))
    }

    async fn creator_prompt(
        &self,
        brief: &Brief,
        capabilities: &ServiceCapabilities,
        path: GenerationPath,
    ) -> Result<String, String> {
        let Some((provider, _model)) = self.provider() else {
            return Ok(prompt_from_brief(brief));
        };
        let caps_line = format!(
            "takes: {}; produces: {}",
            capabilities.inputs.join(", "),
            capabilities.outputs.join(", ")
        );
        let data = format!(
            "Brief for this run (data): {}\nService capabilities (data): {}\nChosen path: {}",
            brief.prompt_text(),
            caps_line,
            path.name()
        );
        let messages = vec![
            ChatMessage::system(&creator_instruction()),
            ChatMessage::user(&data),
        ];
        let scope = TokenScope {
            conversation_id: None,
            job_id: None,
        };
        let estimated = estimate_tokens(&data) + 128;
        let ticket = self
            .scheduler
            .enqueue(RolePriority::Creator, "creator", scope, estimated)?;
        self.scheduler.wait_turn(&ticket).await;
        let parsed: Result<CreatorOutput, String> =
            structured_call(&provider, &messages, parse_creator_output).await;
        self.scheduler.finish(&ticket, estimated);
        let output = parsed?;
        Ok(output.prompt)
    }

    /// Executes a prepared generation as a durable job: the frozen
    /// brief travels in the job params, progress feeds the delivery
    /// queue as in-place updates, and completion/error release at
    /// the delivery boundary like every other job event.
    pub async fn execute_generation(
        &self,
        prepared: &PreparedGeneration,
        engine: &JobEngine,
        backend: &dyn ModelBackend,
        cancelled: &Arc<AtomicBool>,
        cancel_registry: Option<crate::tools::CancelRegistry>,
        sink: &DeliverySink,
    ) -> Result<ExecutedGeneration, String> {
        let workspace_id = prepared.workspace_id.clone();
        let params = serde_json::json!({
            "prompt": prepared.prompt,
            "path": prepared.path.name(),
            "brief": prepared.frozen_brief,
            "approvedImageVersionId": prepared.approved_image_version_id,
        });
        let job = engine
            .submit(
                &workspace_id,
                "generate",
                &params.to_string(),
                prepared.approved_image_version_id.as_deref(),
            )
            .map_err(|e| e.to_string())?;
        let claim = engine
            .claim(&job.id, 1_800_000)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| "the generation job could not start".to_string())?;

        // Publish the cancel flag under the durable job id so the
        // app's cancel command can find it while the job runs.
        struct CancelGuard {
            registry: Option<crate::tools::CancelRegistry>,
            job_id: String,
        }
        impl Drop for CancelGuard {
            fn drop(&mut self) {
                if let Some(registry) = &self.registry {
                    if let Ok(mut map) = registry.lock() {
                        map.remove(&self.job_id);
                    }
                }
            }
        }
        if let Some(registry) = &cancel_registry {
            if let Ok(mut map) = registry.lock() {
                map.insert(job.id.clone(), cancelled.clone());
            }
        }
        let _cancel_guard = CancelGuard {
            registry: cancel_registry.clone(),
            job_id: job.id.clone(),
        };

        self.deliver_event(
            DeliveryEvent::for_job(
                &workspace_id,
                &job.id,
                DeliveryKind::JobStarted {
                    stage: "3D generation running in background".to_string(),
                },
            ),
            sink,
        );

        let progress_sink: DeliverySink = sink.clone();
        let progress_delivery = self.delivery.clone();
        let progress_job = job.id.clone();
        let progress_workspace = workspace_id.clone();
        let progress: ProgressCallback =
            Arc::new(move |p: crate::tools::stub::GenerationProgress| {
                let event = DeliveryEvent::for_job(
                    &progress_workspace,
                    &progress_job,
                    DeliveryKind::Progress {
                        stage: p.stage.clone(),
                        percent: p.percent,
                    },
                );
                let actions = {
                    let mut queue = progress_delivery.lock().expect("delivery poisoned");
                    queue.apply(DeliveryInput::JobEvent(event))
                };
                for action in actions {
                    match action {
                        DeliveryAction::DeliverNow(event)
                        | DeliveryAction::UpdateInPlace(event) => progress_sink(event),
                        DeliveryAction::Hold => {}
                    }
                }
            });

        let engine_for_hook = engine.clone();
        let job_for_hook = job.id.clone();
        let token_for_hook = claim.lease_token.clone();
        let on_unknown: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            let _ = engine_for_hook.mark_submission_unknown(
                &job_for_hook,
                &token_for_hook,
                Some(&job_for_hook),
            );
        });

        let (prompt_arg, image_arg) = match prepared.path {
            GenerationPath::TextTo3d => (Some(prepared.prompt.clone()), None),
            GenerationPath::ImageRequired => (None, prepared.image_base64.clone()),
        };
        let params_json = params.to_string();
        let outcome = backend
            .generate_model(
                prompt_arg,
                image_arg,
                &job.id,
                params,
                cancelled,
                &progress,
                &on_unknown,
            )
            .await;

        match outcome {
            Ok(bytes) => {
                if !engine.heartbeat(&job.id, &claim.lease_token, 1_800_000) {
                    let message = "That generation was cancelled, so nothing from it \
                                   was saved over your earlier work."
                        .to_string();
                    self.deliver_event(
                        DeliveryEvent::for_job(
                            &workspace_id,
                            &job.id,
                            DeliveryKind::Error {
                                message: message.clone(),
                            },
                        ),
                        sink,
                    );
                    return Err(message);
                }
                let traits = match inspect_glb_bytes(&bytes) {
                    Ok(traits) => traits,
                    Err(error) => {
                        let message =
                            format!("that service sent back a model Molly could not read: {error}");
                        let _ = engine.fail(&job.id, &claim.lease_token, &message, false);
                        self.deliver_event(
                            DeliveryEvent::for_job(
                                &workspace_id,
                                &job.id,
                                DeliveryKind::Error {
                                    message: message.clone(),
                                },
                            ),
                            sink,
                        );
                        return Err(message);
                    }
                };
                let name = if prepared.frozen_brief.title.trim().is_empty() {
                    "Model".to_string()
                } else {
                    prepared.frozen_brief.title.trim().to_string()
                };
                let asset = self
                    .store
                    .create_asset(&workspace_id, &name)
                    .map_err(|e| e.to_string())?;
                let hash = self.store.store_blob(&bytes).map_err(|e| e.to_string())?;
                let version = self
                    .store
                    .create_version(NewVersion {
                        id: uuid::Uuid::new_v4().to_string(),
                        asset_id: asset.id.clone(),
                        workspace_id: workspace_id.clone(),
                        parent_version_id: None,
                        blob_hash: hash,
                        kind: "glb".to_string(),
                        mime: "model/gltf-binary".to_string(),
                        tool_id: "generate".to_string(),
                        job_id: Some(job.id.clone()),
                        params_json: params_json.clone(),
                        traits,
                        byte_len: bytes.len() as i64,
                        created_at_ms: crate::clock::system_now_ms(),
                    })
                    .map_err(|e| e.to_string())?;
                engine
                    .complete(&job.id, &claim.lease_token, Some(&version.id))
                    .map_err(|e| e.to_string())?;
                self.deliver_event(
                    DeliveryEvent::for_job(
                        &workspace_id,
                        &job.id,
                        DeliveryKind::Completed {
                            version_id: Some(version.id.clone()),
                            opens_podium: true,
                        },
                    ),
                    sink,
                );
                Ok(ExecutedGeneration {
                    job_id: job.id.clone(),
                    version_id: version.id,
                })
            }
            Err(message) => {
                if cancelled.load(Ordering::SeqCst) {
                    let _ = engine.cancel(&job.id);
                } else {
                    let _ = engine.fail(&job.id, &claim.lease_token, &message, false);
                }
                self.deliver_event(
                    DeliveryEvent::for_job(
                        &workspace_id,
                        &job.id,
                        DeliveryKind::Error {
                            message: message.clone(),
                        },
                    ),
                    sink,
                );
                Err(message)
            }
        }
    }
}

/// Context for a revision versus a first reference image.
#[derive(Debug, Default, Clone)]
pub struct ImageEditContext {
    pub parent_version_id: Option<String>,
    pub region: Option<Region>,
    pub comment: String,
    pub localized_supported: bool,
}

impl ImageEditContext {
    pub fn is_revision(&self) -> bool {
        self.parent_version_id.is_some()
    }
}

/// Sniffs an image MIME type from magic bytes.
pub fn sniff_image_mime(bytes: &[u8]) -> &'static str {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        "image/png"
    } else if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        "image/jpeg"
    } else if bytes.starts_with(b"GIF8") {
        "image/gif"
    } else if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
        "image/webp"
    } else if bytes.starts_with(b"glTF") {
        "application/octet-stream"
    } else {
        "image/png"
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::brief::{load_brief, save_brief};
    use crate::agents::openai::OpenAiCompatibleProvider;
    use crate::agents::scheduler::TokenBudget;
    use crate::clock::{Clock, SystemClock};
    use crate::testsupport::{MockMollyServer, MockOpenAiServer, MollyMode, OpenAiMode};
    use std::path::PathBuf;
    use std::time::Duration as StdDuration;

    fn test_brief() -> Brief {
        Brief {
            title: "Worn treasure chest".to_string(),
            intended_use: "mobile game".to_string(),
            must_haves: vec!["curved lid".to_string()],
            preferences: vec![],
            style: "stylised".to_string(),
            materials: vec!["wood".to_string()],
            polygon_target: Some(5000),
        }
    }

    struct Harness {
        core: Arc<ConversationCore>,
        workspace_id: String,
        store: Store,
        root: PathBuf,
        log: Arc<Mutex<Vec<String>>>,
    }

    impl Harness {
        fn log_snapshot(&self) -> Vec<String> {
            self.log.lock().expect("log").clone()
        }
        fn count(&self, needle: &str) -> usize {
            self.log_snapshot()
                .iter()
                .filter(|l| l.contains(needle))
                .count()
        }
        fn index_of(&self, needle: &str) -> Option<usize> {
            self.log_snapshot().iter().position(|l| l.contains(needle))
        }
        fn last_token_index(&self) -> usize {
            self.log_snapshot()
                .iter()
                .rposition(|l| l.starts_with("token:"))
                .expect("at least one token")
        }
    }

    fn make_harness(chat_base: String, budget: TokenBudget) -> (Harness, DeliverySink, TokenSink) {
        let root = std::env::temp_dir().join(format!("molly-conv-{}", uuid::Uuid::new_v4()));
        let store = Store::open(root.clone()).expect("store");
        let workspace = store.create_workspace("Conv").expect("workspace");
        let manifests = crate::tools::builtin_registry(store.clone())
            .expect("registry")
            .manifests();
        let scheduler = Arc::new(LlmScheduler::new(budget));
        let factory: ProviderFactory = {
            let base = chat_base.clone();
            Arc::new(move || {
                let provider: Arc<dyn ChatStreamProvider> =
                    Arc::new(OpenAiCompatibleProvider::new(&base, "vision-a", None));
                Some((provider, "vision-a".to_string()))
            })
        };
        let clock: Arc<dyn Clock> = Arc::new(SystemClock);
        let core = Arc::new(ConversationCore::new(
            store.clone(),
            scheduler,
            factory,
            manifests,
            clock,
        ));
        let log: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let sink: DeliverySink = {
            let log = log.clone();
            Arc::new(move |event: DeliveryEvent| {
                let who = event
                    .card_id
                    .clone()
                    .or_else(|| event.job_id.clone())
                    .unwrap_or_else(|| "-".to_string());
                let detail = match &event.kind {
                    DeliveryKind::Completed { version_id, .. } => {
                        format!(" version={}", version_id.as_deref().unwrap_or("-"))
                    }
                    DeliveryKind::CardMoved { version_id } => {
                        format!(" version={}", version_id.as_deref().unwrap_or("-"))
                    }
                    DeliveryKind::Error { message } => format!(" message={message}"),
                    _ => String::new(),
                };
                log.lock().expect("log").push(format!(
                    "delivery:{}:{}:{}{}",
                    event.kind.name(),
                    event.conversation_id,
                    who,
                    detail
                ));
            })
        };
        let on_token: TokenSink = {
            let log = log.clone();
            Arc::new(move |token: String| {
                log.lock().expect("log").push(format!("token:{token}"));
            })
        };
        let harness = Harness {
            core,
            workspace_id: workspace.id.clone(),
            store,
            root,
            log,
        };
        (harness, sink, on_token)
    }

    fn fast_client(base: &str, poll_ms: u64) -> MollyServiceClient {
        MollyServiceClient::new(base, None)
            .expect("client")
            .with_poll_interval(StdDuration::from_millis(poll_ms))
    }

    async fn wait_until<F: Fn() -> bool>(what: &str, cond: F) {
        for _ in 0..400 {
            if cond() {
                return;
            }
            tokio::time::sleep(StdDuration::from_millis(5)).await;
        }
        panic!("timed out waiting for {what}");
    }

    #[tokio::test]
    async fn turn_proposes_persisted_brief_and_budget_stops_cleanly() {
        let chat = MockOpenAiServer::start(OpenAiMode::Normal).await;
        let (harness, sink, on_token) = make_harness(chat.base_url(), TokenBudget::default());
        let chat_count_before = chat.chat_request_count().await;
        let outcome = harness
            .core
            .turn(
                &harness.workspace_id,
                "make a worn treasure chest for my mobile game",
                &on_token,
                &sink,
            )
            .await
            .expect("turn");
        assert!(
            outcome.reply_text.contains("Molly"),
            "reply: {}",
            outcome.reply_text
        );
        let brief = outcome.brief.expect("brief proposed");
        assert_eq!(brief.title, "Worn treasure chest");
        let persisted = load_brief(&harness.store, &harness.workspace_id)
            .expect("load")
            .expect("persisted");
        assert_eq!(persisted, brief);
        assert!(chat.chat_request_count().await > chat_count_before);
        let _ = std::fs::remove_dir_all(&harness.root);

        // A tight budget stops the turn before any model call, with a
        // plain explanation, and never touches the stored brief.
        let chat2 = MockOpenAiServer::start(OpenAiMode::Normal).await;
        let (h2, sink2, on_token2) = make_harness(
            chat2.base_url(),
            TokenBudget {
                per_conversation: Some(10),
                per_job: None,
            },
        );
        let err = h2
            .core
            .turn(
                &h2.workspace_id,
                "make a chest please, with a curved lid",
                &on_token2,
                &sink2,
            )
            .await
            .expect_err("budget");
        assert!(err.contains("token budget"), "err: {err}");
        assert_eq!(
            chat2.chat_request_count().await,
            0,
            "no call past the budget"
        );
        assert!(
            load_brief(&h2.store, &h2.workspace_id)
                .expect("load")
                .is_none(),
            "no brief from a refused turn"
        );
        let _ = std::fs::remove_dir_all(&h2.root);
    }

    #[tokio::test]
    async fn prepare_freezes_brief_and_execute_uses_it() {
        let chat = MockOpenAiServer::start(OpenAiMode::Normal).await;
        let (harness, sink, _on_token) = make_harness(chat.base_url(), TokenBudget::default());
        save_brief(&harness.store, &harness.workspace_id, &test_brief()).expect("brief");

        let gen_server = MockMollyServer::start(MollyMode::Normal).await;
        let client = fast_client(&gen_server.base_url(), 10);
        let caps = client.capabilities().await.expect("caps");

        // Missing service: preserved brief, explicit outcome.
        match harness
            .core
            .prepare_generation(&harness.workspace_id, None, None)
            .await
            .expect("prepare")
        {
            ConfirmOutcome::MissingService { .. } => {}
            other => panic!("expected missing service, got {other:?}"),
        }
        assert!(load_brief(&harness.store, &harness.workspace_id)
            .expect("load")
            .is_some());

        let prepared = match harness
            .core
            .prepare_generation(&harness.workspace_id, None, Some(&caps))
            .await
            .expect("prepare")
        {
            ConfirmOutcome::Prepared(p) => p,
            other => panic!("expected prepared, got {other:?}"),
        };
        assert_eq!(prepared.path, GenerationPath::TextTo3d);
        assert!(
            prepared.prompt.contains("chest"),
            "prompt: {}",
            prepared.prompt
        );

        // Later chat edits must not reach the frozen copy.
        let mut edited = test_brief();
        edited.title = "A completely different hat".to_string();
        save_brief(&harness.store, &harness.workspace_id, &edited).expect("edit brief");

        let engine = JobEngine::with_system_clock(harness.store.clone());
        let backend = ProtocolModelBackend { client };
        let cancelled = Arc::new(AtomicBool::new(false));
        let executed = harness
            .core
            .execute_generation(&prepared, &engine, &backend, &cancelled, None, &sink)
            .await
            .expect("execute");
        let job = engine.get(&executed.job_id).expect("job").expect("job row");
        assert!(
            job.params_json.contains("Worn treasure chest"),
            "job params carry the frozen brief: {}",
            job.params_json
        );
        assert!(
            !job.params_json.contains("completely different hat"),
            "later edits leaked into the running job"
        );
        let version = harness
            .store
            .get_version(&executed.version_id)
            .expect("version")
            .expect("version row");
        assert_eq!(version.kind, "glb");
        assert_eq!(harness.count("delivery:completed:"), 1);
        let _ = std::fs::remove_dir_all(&harness.root);
    }

    #[tokio::test]
    async fn image_only_service_needs_the_approved_version() {
        let chat = MockOpenAiServer::start(OpenAiMode::Normal).await;
        let (harness, sink, _on_token) = make_harness(chat.base_url(), TokenBudget::default());
        save_brief(&harness.store, &harness.workspace_id, &test_brief()).expect("brief");

        let image_server = MockMollyServer::start(MollyMode::ImageService).await;
        let image_client = fast_client(&image_server.base_url(), 10);
        let card = harness
            .core
            .begin_image_card(&harness.workspace_id, "Creating reference image")
            .expect("card");
        harness.core.deliver_event(
            DeliveryEvent::for_card(
                &harness.workspace_id,
                &card.id,
                DeliveryKind::CardStarted {
                    stage: "Creating reference image".to_string(),
                    percent: None,
                },
            ),
            &sink,
        );
        let done = harness
            .core
            .complete_reference_image(&card, "worn treasure chest", &image_client, &sink)
            .await
            .expect("image");
        let version_id = done.version_id.clone().expect("version");
        assert_eq!(
            harness.count("delivery:card_moved:"),
            1,
            "one move, never a copy"
        );

        // Image-only 3D service without approval: refused, no submit.
        let image_only = MockMollyServer::start(MollyMode::ImageOnly).await;
        let caps = fast_client(&image_only.base_url(), 10)
            .capabilities()
            .await
            .expect("caps");
        match harness
            .core
            .prepare_generation(&harness.workspace_id, Some(&version_id), Some(&caps))
            .await
            .expect("prepare")
        {
            ConfirmOutcome::NeedsApproval { .. } => {}
            other => panic!("expected needs approval, got {other:?}"),
        }
        match harness
            .core
            .prepare_generation(&harness.workspace_id, None, Some(&caps))
            .await
            .expect("prepare")
        {
            ConfirmOutcome::NeedsReferenceImage { .. } => {}
            other => panic!("expected needs reference, got {other:?}"),
        }
        assert_eq!(image_only.submission_count().await, 0);

        // Approve the exact version: now Creator may receive it.
        harness
            .core
            .approve_image(&harness.workspace_id, &version_id)
            .expect("approve");
        let prepared = match harness
            .core
            .prepare_generation(&harness.workspace_id, Some(&version_id), Some(&caps))
            .await
            .expect("prepare")
        {
            ConfirmOutcome::Prepared(p) => p,
            other => panic!("expected prepared, got {other:?}"),
        };
        assert_eq!(prepared.path, GenerationPath::ImageRequired);
        assert_eq!(
            prepared.approved_image_version_id.as_deref(),
            Some(version_id.as_str())
        );

        let engine = JobEngine::with_system_clock(harness.store.clone());
        let backend = ProtocolModelBackend {
            client: fast_client(&image_only.base_url(), 10),
        };
        let cancelled = Arc::new(AtomicBool::new(false));
        harness
            .core
            .execute_generation(&prepared, &engine, &backend, &cancelled, None, &sink)
            .await
            .expect("execute image route");
        let submitted = image_only.last_submission().await.expect("submission");
        assert_eq!(
            submitted["images"].as_array().expect("images").len(),
            1,
            "approved image sent: {submitted}"
        );
        assert!(
            submitted["prompt"].is_null(),
            "image route sends no text prompt"
        );
        let _ = std::fs::remove_dir_all(&harness.root);
    }

    #[tokio::test]
    async fn image_edit_without_region_support_explains_and_keeps_previous_version() {
        let chat = MockOpenAiServer::start(OpenAiMode::Normal).await;
        let (harness, sink, _on_token) = make_harness(chat.base_url(), TokenBudget::default());
        let image_server = MockMollyServer::start(MollyMode::ImageService).await;
        let client = fast_client(&image_server.base_url(), 10);
        let card = harness
            .core
            .begin_image_card(&harness.workspace_id, "Creating reference image")
            .expect("card");
        let first = harness
            .core
            .complete_reference_image(&card, "worn treasure chest", &client, &sink)
            .await
            .expect("first image");
        let v1 = first.version_id.clone().expect("v1");

        let region = Region {
            x: 0.2,
            y: 0.3,
            width: 0.3,
            height: 0.2,
        };
        let second = harness
            .core
            .complete_image_edit(
                &card,
                &v1,
                region,
                "make the buckle brass; leave the strap brown",
                &client,
                &sink,
            )
            .await
            .expect("edit");
        let v2 = second.version_id.clone().expect("v2");
        assert_ne!(v1, v2);
        // Previous version remains available and the edit request
        // did not approve the new one.
        assert!(harness.store.get_version(&v1).expect("v1").is_some());
        assert!(!harness.store.is_image_approved(&v2).expect("approved?"));
        let v2row = harness.store.get_version(&v2).expect("v2").expect("v2 row");
        assert_eq!(v2row.parent_version_id.as_deref(), Some(v1.as_str()));
        assert_eq!(
            harness.count("delivery:notice:"),
            1,
            "other-details-may-change notice"
        );
        assert_eq!(
            harness.count("delivery:card_moved:"),
            2,
            "one move per delivered image"
        );
        let _ = std::fs::remove_dir_all(&harness.root);
    }

    async fn wait_submission(server: &MockMollyServer, at_least: usize) {
        for _ in 0..600 {
            if server.submission_count().await >= at_least {
                return;
            }
            tokio::time::sleep(StdDuration::from_millis(5)).await;
        }
        panic!("timed out waiting for submission");
    }

    async fn prepared_for(harness: &Harness, caps_base: &str) -> PreparedGeneration {
        let caps = fast_client(caps_base, 10)
            .capabilities()
            .await
            .expect("caps");
        match harness
            .core
            .prepare_generation(&harness.workspace_id, None, Some(&caps))
            .await
            .expect("prepare")
        {
            ConfirmOutcome::Prepared(p) => *p,
            other => panic!("expected prepared, got {other:?}"),
        }
    }

    /// The spec's race test, end to end over the mock servers:
    /// image success and a 3D error arriving (a) while idle/typing,
    /// (b) while awaiting the first token, (c) mid-stream. Events
    /// appear exactly once at the specified boundary, in arrival
    /// order, to the right conversation and job; the card is moved.
    #[tokio::test]
    async fn race_image_success_and_3d_error_at_every_boundary() {
        // ---- (a) idle (the typing state): deliver immediately ----
        {
            let chat = MockOpenAiServer::start(OpenAiMode::Normal).await;
            let (harness, sink, _on_token) = make_harness(chat.base_url(), TokenBudget::default());
            save_brief(&harness.store, &harness.workspace_id, &test_brief()).expect("brief");
            let fail_server = MockMollyServer::start(MollyMode::JobFails).await;
            let prepared = prepared_for(&harness, &fail_server.base_url()).await;
            let engine = JobEngine::with_system_clock(harness.store.clone());

            let image_server = MockMollyServer::start(MollyMode::ImageService).await;
            let card = harness
                .core
                .begin_image_card(&harness.workspace_id, "Creating reference image")
                .expect("card");
            harness
                .core
                .complete_reference_image(
                    &card,
                    "worn treasure chest",
                    &fast_client(&image_server.base_url(), 10),
                    &sink,
                )
                .await
                .expect("image");
            assert_eq!(
                harness.count("delivery:card_moved:"),
                1,
                "idle delivers now"
            );

            let backend = ProtocolModelBackend {
                client: fast_client(&fail_server.base_url(), 10),
            };
            let cancelled = Arc::new(AtomicBool::new(false));
            let outcome = harness
                .core
                .execute_generation(&prepared, &engine, &backend, &cancelled, None, &sink)
                .await;
            assert!(outcome.is_err());
            assert_eq!(harness.count("delivery:error:"), 1, "idle delivers now");
            assert_eq!(harness.count("token:"), 0, "no reply was involved");
            let card_idx = harness.index_of("delivery:card_moved:").expect("card");
            let err_idx = harness.index_of("delivery:error:").expect("err");
            assert!(card_idx < err_idx, "arrival order preserved");
            assert_eq!(
                harness.core.phase(&harness.workspace_id),
                DeliveryPhase::Idle
            );
            let _ = std::fs::remove_dir_all(&harness.root);
        }

        // ---- (b) awaiting the first token: hold, then release ----
        {
            let chat = MockOpenAiServer::start(OpenAiMode::DripSlow).await;
            let (harness, sink, on_token) = make_harness(chat.base_url(), TokenBudget::default());
            save_brief(&harness.store, &harness.workspace_id, &test_brief()).expect("brief");
            let fail_server = MockMollyServer::start(MollyMode::JobFails).await;
            let prepared = prepared_for(&harness, &fail_server.base_url()).await;
            let engine = JobEngine::with_system_clock(harness.store.clone());

            // The image job was already running with the service when
            // the user sends: spawn it, wait until submitted.
            let image_server = MockMollyServer::start(MollyMode::ImageService).await;
            let card = harness
                .core
                .begin_image_card(&harness.workspace_id, "Creating reference image")
                .expect("card");
            let image_task = {
                let core = harness.core.clone();
                let sink = sink.clone();
                let card = card.clone();
                let base = image_server.base_url();
                tokio::spawn(async move {
                    core.complete_reference_image(
                        &card,
                        "worn treasure chest",
                        &fast_client(&base, 30),
                        &sink,
                    )
                    .await
                })
            };
            wait_submission(&image_server, 1).await;

            let turn_task = {
                let core = harness.core.clone();
                let ws = harness.workspace_id.clone();
                let on_token = on_token.clone();
                let sink = sink.clone();
                tokio::spawn(async move {
                    core.turn(
                        &ws,
                        "make a worn treasure chest for my game",
                        &on_token,
                        &sink,
                    )
                    .await
                })
            };
            wait_until("awaiting first token", || {
                harness.core.phase(&harness.workspace_id) == DeliveryPhase::AwaitingFirstToken
            })
            .await;

            // The 3D error lands now (awaiting first token) and the
            // image finishes right behind it: both must hold.
            let fail_base = fail_server.base_url();
            let exec_task = {
                let core = harness.core.clone();
                let sink = sink.clone();
                let engine = engine.clone();
                let prepared = prepared.clone();
                tokio::spawn(async move {
                    let backend = ProtocolModelBackend {
                        client: fast_client(&fail_base, 10),
                    };
                    let cancelled = Arc::new(AtomicBool::new(false));
                    core.execute_generation(&prepared, &engine, &backend, &cancelled, None, &sink)
                        .await
                })
            };
            let exec_outcome = exec_task.await.expect("exec task");
            assert!(exec_outcome.is_err(), "3D job failed at the service");
            let image_outcome = image_task.await.expect("image task");
            assert!(image_outcome.is_ok(), "image finished: {image_outcome:?}");
            assert_eq!(
                harness.count("delivery:card_moved:"),
                0,
                "held while awaiting"
            );
            assert_eq!(harness.count("delivery:error:"), 0, "held while awaiting");

            let turn_outcome = turn_task.await.expect("turn task").expect("turn ok");
            assert!(!turn_outcome.reply_text.is_empty());
            // Released once, after the reply, in arrival order — and
            // nothing appeared between the user message and the reply.
            assert_eq!(
                harness.count("delivery:card_moved:"),
                1,
                "card moved exactly once"
            );
            assert_eq!(harness.count("delivery:error:"), 1, "error exactly once");
            let last_token = harness.last_token_index();
            assert!(harness.index_of("delivery:card_moved:").unwrap() > last_token);
            assert!(harness.index_of("delivery:error:").unwrap() > last_token);
            let _ = std::fs::remove_dir_all(&harness.root);
        }

        // ---- (c) mid-stream: progress in place, completions held ----
        {
            let chat = MockOpenAiServer::start(OpenAiMode::DripSlowLong).await;
            let (harness, sink, on_token) = make_harness(chat.base_url(), TokenBudget::default());
            save_brief(&harness.store, &harness.workspace_id, &test_brief()).expect("brief");
            let fail_server = MockMollyServer::start(MollyMode::JobFails).await;
            let prepared = prepared_for(&harness, &fail_server.base_url()).await;
            let engine = JobEngine::with_system_clock(harness.store.clone());

            let image_server = MockMollyServer::start(MollyMode::ImageService).await;
            let card = harness
                .core
                .begin_image_card(&harness.workspace_id, "Creating reference image")
                .expect("card");
            let image_task = {
                let core = harness.core.clone();
                let sink = sink.clone();
                let card = card.clone();
                let base = image_server.base_url();
                tokio::spawn(async move {
                    core.complete_reference_image(
                        &card,
                        "worn treasure chest",
                        &fast_client(&base, 250),
                        &sink,
                    )
                    .await
                })
            };
            wait_submission(&image_server, 1).await;

            let turn_task = {
                let core = harness.core.clone();
                let ws = harness.workspace_id.clone();
                let on_token = on_token.clone();
                let sink = sink.clone();
                tokio::spawn(async move {
                    core.turn(
                        &ws,
                        "make a worn treasure chest for my game",
                        &on_token,
                        &sink,
                    )
                    .await
                })
            };
            // First delivered token ⇒ the core is streaming.
            wait_until("first streamed token", || harness.count("token:") >= 1).await;
            assert_eq!(
                harness.core.phase(&harness.workspace_id),
                DeliveryPhase::Streaming
            );

            // 3D error arrives mid-stream: held, not shown.
            let fail_base = fail_server.base_url();
            let exec_task = {
                let core = harness.core.clone();
                let sink = sink.clone();
                let engine = engine.clone();
                let prepared = prepared.clone();
                tokio::spawn(async move {
                    let backend = ProtocolModelBackend {
                        client: fast_client(&fail_base, 10),
                    };
                    let cancelled = Arc::new(AtomicBool::new(false));
                    core.execute_generation(&prepared, &engine, &backend, &cancelled, None, &sink)
                        .await
                })
            };
            assert!(exec_task.await.expect("exec task").is_err());
            assert_eq!(harness.count("delivery:error:"), 0, "held mid-stream");
            // The image completes mid-stream too: still held.
            let image_outcome = image_task.await.expect("image task");
            assert!(image_outcome.is_ok(), "image finished: {image_outcome:?}");
            assert_eq!(harness.count("delivery:card_moved:"), 0, "held mid-stream");

            let _turn = turn_task.await.expect("turn task").expect("turn ok");
            assert_eq!(
                harness.count("delivery:card_moved:"),
                1,
                "card moved, not copied"
            );
            assert_eq!(harness.count("delivery:error:"), 1);
            let last_token = harness.last_token_index();
            let card_idx = harness.index_of("delivery:card_moved:").expect("card");
            let err_idx = harness.index_of("delivery:error:").expect("err");
            assert!(
                card_idx > last_token && err_idx > last_token,
                "released at reply end"
            );
            assert!(
                card_idx < err_idx,
                "arrival order: image finished before the error"
            );
            let _ = std::fs::remove_dir_all(&harness.root);
        }
    }

    #[tokio::test]
    async fn stop_reply_releases_held_events_but_never_cancels_the_job() {
        let chat = MockOpenAiServer::start(OpenAiMode::DripSlowLong).await;
        let (harness, sink, on_token) = make_harness(chat.base_url(), TokenBudget::default());
        save_brief(&harness.store, &harness.workspace_id, &test_brief()).expect("brief");
        let slow_server = MockMollyServer::start(MollyMode::SlowRunning).await;
        let prepared = prepared_for(&harness, &slow_server.base_url()).await;
        let engine = JobEngine::with_system_clock(harness.store.clone());

        let turn_task = {
            let core = harness.core.clone();
            let ws = harness.workspace_id.clone();
            let on_token = on_token.clone();
            let sink = sink.clone();
            tokio::spawn(async move {
                core.turn(
                    &ws,
                    "make a worn treasure chest for my game",
                    &on_token,
                    &sink,
                )
                .await
            })
        };
        wait_until("streaming", || {
            harness.core.phase(&harness.workspace_id) == DeliveryPhase::Streaming
        })
        .await;

        let cancel_flag = Arc::new(AtomicBool::new(false));
        let mut exec_task = {
            let core = harness.core.clone();
            let sink = sink.clone();
            let engine = engine.clone();
            let prepared = prepared.clone();
            let base = slow_server.base_url();
            let flag = cancel_flag.clone();
            tokio::spawn(async move {
                let backend = ProtocolModelBackend {
                    client: fast_client(&base, 30),
                };
                core.execute_generation(&prepared, &engine, &backend, &flag, None, &sink)
                    .await
            })
        };
        wait_submission(&slow_server, 1).await;

        harness.core.stop_reply(&harness.workspace_id);
        let turn_outcome = turn_task.await.expect("turn task").expect("turn returns");
        assert!(
            turn_outcome.stopped,
            "stop stopped the reply: {turn_outcome:?}"
        );

        // The generation is still running: stop never cancels jobs.
        let still = tokio::time::timeout(StdDuration::from_millis(60), &mut exec_task).await;
        assert!(still.is_err(), "generation must survive stop-reply");

        cancel_flag.store(true, Ordering::SeqCst);
        let outcome = exec_task.await.expect("exec task");
        assert!(outcome.is_err(), "cancelled generation fails cleanly");
        let bundles = harness
            .store
            .list_assets_with_versions(&harness.workspace_id)
            .expect("bundles");
        assert!(
            bundles.iter().all(|b| b.versions.is_empty()),
            "a cancelled job leaves no version"
        );
        assert_eq!(harness.count("delivery:error:"), 1);
        let _ = std::fs::remove_dir_all(&harness.root);
    }
}
