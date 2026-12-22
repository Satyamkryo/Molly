//! Conversation core (Milestone 3): the service that ties brief,
//! roles, scheduler and delivery queue together — no Tauri types,
//! no UI, so the race tests can drive it end to end against the
//! mock servers and assert ordering at the delivery boundary.
//!
//! Flow of a chat turn: record the user message → delivery
//! `UserSent` → Main Chat (highest scheduler priority) streams
//! through the persona output filter → delivery `ReplyEnded`
//! releases held job events once, in arrival order → the turn
//! returns. A second, non-streamed Main Chat call then proposes a
//! validated brief update (and any consented app action) in the
//! background; its result arrives on the [`ProposalSink`] tagged
//! with the turn number, never holding the reply or the composer.
//! Ordinary chat never starts a generation: the only path from a
//! brief to a job is the UI's explicit confirmation action. That
//! path creates the durable job and claims it first
//! ([`ConversationCore::begin_generation`]), so the job card appears
//! at once, then probes the service and asks Creator for the prompt
//! behind it ([`ConversationCore::prepare_started`]) before
//! [`ConversationCore::run_generation_reviewed`] runs it. The brief
//! copy the job carries is frozen at confirmation time.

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
use super::persona::{redact_secrets, strip_command_lines, OutputFilter};
use super::review::{
    closest_candidate, decision_after, final_message, fix_request, regenerate_request,
    validate_candidate, AttemptDecision, CandidateRecord, CreatorReviewer, ReviewOutcome,
    ReviewTempDir, Reviewer, ViewRenderer, WgpuViewRenderer, MAX_ATTEMPTS,
};
use super::roles::{
    artist_instruction, asks_for_picture, chat_model_switch_request, chat_title_instruction,
    clean_chat_title, creator_instruction, fallback_chat_title, is_idle_chitchat,
    main_chat_brief_instruction, main_chat_system_messages, own_words, parse_artist_output,
    parse_creator_output, parse_main_chat_proposal, prompt_from_brief, request_too_broad,
    select_generation_path, structured_call, structured_call_with_retry,
    validate_specialist_prompt, AppAction, ArtistOutput, CreatorOutput, GenerationPath,
    MainChatProposal, QuestionChoices, CHAT_MODEL_SWITCH_MESSAGE, TOO_BROAD_NOTE,
};
use super::scheduler::{estimate_tokens, LlmScheduler, RolePriority, TokenScope};
use crate::adapters::openai_images::wait_for_cancel;
use crate::clock::Clock;
use crate::jobs::JobEngine;
use crate::models::profiles::{connection_status_lines, RedactedConnection};
use crate::render::offscreen::ReviewView;
use crate::service_protocol::{MollyServiceClient, ServiceCapabilities, SubmitJobRequest};
use crate::store::{AssetVersion, ImageCard, Message, NewVersion, Store};
use crate::tools::stub::ProgressCallback;
use crate::tools::ToolManifest;

/// Molly's own words for a missing 3D service; the UI turns
/// `SETTINGS_ACTION` into the relevant Settings action and the
/// brief is always preserved. Chatting itself never needs this
/// service — only making a model does.
pub const MISSING_3D_SERVICE_MESSAGE: &str = "I can chat with you, but I don't \
    have a 3D model connected yet. Your brief is saved — connect a 3D service \
    in Settings → Models, then press Make it again.";

/// Molly's own words for a missing picture service. A picture is
/// only required when the chosen 3D workflow needs a reference
/// image; text-to-3D services never raise this.
pub const MISSING_IMAGE_SERVICE_MESSAGE: &str = "I can chat with you, but I don't \
    have a picture service connected yet. Your brief is saved — connect a \
    picture service in Settings → Models, or tell me to describe the model \
    in words instead.";

/// The connected 3D service could not be reached just now.
pub const UNREACHABLE_3D_SERVICE_MESSAGE: &str = "I can chat with you, but I \
    couldn't reach the 3D service you connected just now. Your brief is \
    saved — check that service in Settings → Models, then press Make it again.";

/// The connected picture service could not be reached just now.
pub const UNREACHABLE_IMAGE_SERVICE_MESSAGE: &str = "I can chat with you, but I \
    couldn't reach the picture service you connected just now. Your brief is \
    saved — check that service in Settings → Models, then try again.";

/// Backwards-compatible alias: the generic missing-service case is
/// the 3D one (making a model is what confirmation asks for).
pub const MISSING_SERVICE_MESSAGE: &str = MISSING_3D_SERVICE_MESSAGE;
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
/// Receives short human-readable stage names while a prompt is being
/// curated or refined internally (for example "Curating the prompt",
/// "Refining the prompt"), so the UI can show what Molly is doing.
pub type StageCallback = Arc<dyn Fn(&str) + Send + Sync>;

/// A stage callback that ignores every stage (for callers with no UI
/// to update, such as tests).
pub fn no_stage() -> StageCallback {
    Arc::new(|_| {})
}

/// Receives each completed background proposal for a turn: the
/// validated brief update and any consented app action, produced by
/// the second Main Chat call that runs after the reply's words have
/// finished. The turn itself returns as soon as the words are out;
/// this arrives a moment later (or not at all when the reply was
/// stopped, failed, or the app closed first).
pub type ProposalSink = Arc<dyn Fn(BriefUpdate) + Send + Sync>;

/// One turn's background proposal, delivered once the second model
/// call finishes. `turn` matches [`TurnOutcome::turn`], so the UI
/// can tell a proposal for the newest turn from one for an older
/// turn that finished while a newer message was being answered.
#[derive(Debug, Clone)]
pub struct BriefUpdate {
    pub workspace_id: String,
    pub turn: u64,
    /// Newly validated brief, when one formed and was saved.
    pub brief: Option<Brief>,
    /// A proposal was malformed even after repair (or the budget ran
    /// out) and the previous brief was kept.
    pub brief_rejected: bool,
    /// A tool the model asked for in chat was refused (consent rule).
    pub refused_tool_request: Option<String>,
    /// A validated, consented app-control action for the UI.
    pub app_action: Option<ResolvedAppAction>,
    /// Plain-words explanation when an action could not be done, or
    /// the Settings path for a chat-model switch request.
    pub app_action_notice: Option<String>,
    /// The questions the reply just asked, each with suggested
    /// answers, when the model offered any (answered on one question
    /// card, one step per question).
    pub choices: Option<Vec<QuestionChoices>>,
}

/// Sent once on the token sink when the reply's words are finished,
/// before any follow-up work in the turn. Streamed tokens are never
/// empty, so the empty string cannot be confused with reply text.
pub const REPLY_DONE_MARKER: &str = "";

/// Molly's own words when a generation was cancelled before or
/// during its run: nothing from it was saved over earlier work.
pub const CANCELLED_GENERATION_MESSAGE: &str =
    "That generation was cancelled, so nothing from it was \
     saved over your earlier work.";

/// Tokens a chat-title request must leave free in the conversation
/// budget: room for one more reply and its brief update.
const TITLE_BUDGET_HEADROOM: i64 = 4_096;

/// How long the background brief / question-options / action call may
/// take before it is abandoned (the reply is already on screen).
const PROPOSAL_TIMEOUT: Duration = Duration::from_secs(30);

/// Outcome of one chat turn, returned as soon as the reply's words
/// are finished. The brief update and any app action arrive
/// separately on the [`ProposalSink`] (see [`BriefUpdate`]).
#[derive(Debug, Clone)]
pub struct TurnOutcome {
    pub reply_text: String,
    /// 1-based sequence of this turn within its conversation; the
    /// matching [`BriefUpdate::turn`] carries the same number.
    pub turn: u64,
    /// The user's message contained secret-shaped material that
    /// was replaced with `[secret removed]` before storage and
    /// before the model saw it.
    pub secret_removed: bool,
    pub stopped: bool,
    pub tokens: i64,
    /// True when a background brief/app-action proposal will follow
    /// this turn. Small talk ("hi", "thanks", "how are you?") is
    /// answered straight, so no proposal runs and the UI shows no
    /// working indicator.
    pub proposal_pending: bool,
}

/// An app action resolved against the store, ready for the UI to
/// finish. Generation-model switches and connection creation are
/// already applied by the resolver (the UI refreshes profile
/// state from the ids carried here); the rest are plain UI work.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResolvedAppAction {
    OpenSettings,
    OpenGallery,
    NewChat,
    SetTheme(String),
    SwitchImageModel {
        profile_id: String,
        model_id: String,
    },
    Switch3dModel {
        profile_id: String,
        model_id: String,
    },
    AddConnection {
        profile_id: String,
        label: String,
        /// Canonical card slot: "chat", "image" or "model".
        card: String,
    },
    /// Start the reference picture the user asked for (the UI runs
    /// the same picture command the brief card button uses).
    CreateReferenceImage,
    ReportStatus,
}

impl ResolvedAppAction {
    pub fn name(&self) -> &'static str {
        match self {
            ResolvedAppAction::OpenSettings => "open_settings",
            ResolvedAppAction::OpenGallery => "open_gallery",
            ResolvedAppAction::NewChat => "new_chat",
            ResolvedAppAction::SetTheme(_) => "set_theme",
            ResolvedAppAction::SwitchImageModel { .. } => "switch_image_model",
            ResolvedAppAction::Switch3dModel { .. } => "switch_3d_model",
            ResolvedAppAction::AddConnection { .. } => "add_connection",
            ResolvedAppAction::CreateReferenceImage => "create_reference_image",
            ResolvedAppAction::ReportStatus => "report_status",
        }
    }
}

/// What resolving one consented app action produced: the action
/// itself, or a plain-words notice explaining why it could not be
/// done as asked (shown to the user in the conversation).
enum AppActionResolution {
    Action(ResolvedAppAction),
    Notice(String),
}

/// True when `haystack` (already lowercased) names the complete
/// `needle` model target, not just a substring of a longer id:
/// the character after the match must not continue the id
/// (`gpt-4` inside `gpt-4o-mini` is ambiguous and needs
/// confirmation). Model ids use `[a-z0-9._-]` (and `/`); anything
/// else terminates the token.
fn contains_model_token(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return false;
    }
    let nb_len = needle.len();
    if nb_len > haystack.len() {
        return false;
    }
    // `from` always stays on a UTF-8 boundary: it starts at 0 and
    // advances by whole characters below, while `find` returns
    // boundary indices for a valid `from` slice.
    let mut from = 0usize;
    while from + nb_len <= haystack.len() {
        let Some(rel) = haystack[from..].find(needle) else {
            break;
        };
        let pos = from + rel;
        let before_ok = haystack[..pos]
            .chars()
            .next_back()
            .is_none_or(|c| !is_model_char(c));
        let end = pos + nb_len;
        let after_ok = haystack[end..]
            .chars()
            .next()
            .is_none_or(|c| !is_model_char(c));
        if before_ok && after_ok {
            return true;
        }
        // Advance by one Unicode scalar so the next slice stays on a
        // boundary while still finding overlapping matches (same as
        // +1 for the ASCII model ids in practice).
        from = pos
            + haystack[pos..]
                .chars()
                .next()
                .map(|c| c.len_utf8())
                .unwrap_or(1);
    }
    false
}

fn is_model_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '.' || c == '_' || c == '-' || c == '/'
}

/// All byte offsets of `needle` in `haystack`, advancing by one
/// Unicode scalar so every `haystack[from..]` slice stays on a
/// character boundary while overlapping matches are still found.
fn find_substring_positions(haystack: &str, needle: &str) -> Vec<usize> {
    let mut positions = Vec::new();
    if needle.is_empty() {
        return positions;
    }
    let mut from = 0usize;
    while from <= haystack.len() {
        let Some(rel) = haystack[from..].find(needle) else {
            break;
        };
        let pos = from + rel;
        positions.push(pos);
        from = pos
            + haystack[pos..]
                .chars()
                .next()
                .map(|c| c.len_utf8())
                .unwrap_or(1);
        if from >= haystack.len() {
            break;
        }
    }
    positions
}

/// True when the lowercased name and address occur within a short
/// window in the lowercased turn, so they were mentioned together
/// as one connection rather than in unrelated sentences.
fn name_and_address_together(haystack: &str, name: &str, address: &str) -> bool {
    if name.is_empty() || address.is_empty() {
        return false;
    }
    const WINDOW: usize = 500;
    let name_positions = find_substring_positions(haystack, name);
    // The address counts only as whole URL tokens (trailing-slash
    // normalized), so a longer URL merely containing the proposed
    // address as a prefix contributes no position here.
    let wanted = crate::net::normalize_base_url(address);
    let addr_positions: Vec<usize> = whole_url_spans(haystack, &wanted)
        .iter()
        .map(|(s, _)| *s)
        .collect();
    // Both lists ascend, so a linear two-pointer scan preserves the
    // 500-byte acceptance rule without the quadratic pairing.
    let (mut i, mut j) = (0usize, 0usize);
    while i < name_positions.len() && j < addr_positions.len() {
        let n = name_positions[i];
        let a = addr_positions[j];
        let (lo, hi) = if n <= a { (n, a) } else { (a, n) };
        if hi.saturating_sub(lo) <= WINDOW {
            return true;
        }
        if n < a {
            i += 1;
        } else {
            j += 1;
        }
    }
    false
}

/// Strips one layer of surrounding wrappers (quotes/brackets) and
/// trailing sentence punctuation from a whitespace-delimited token.
/// Only paired outer wrappers are removed, so brackets inside an
/// IPv6 host (`http://[::1]:8000`) are never touched. Shared by the
/// exact-address check and the distinct-address count so both paths
/// preserve and compare the same tokens.
fn clean_url_token(raw: &str) -> &str {
    let mut t = raw;
    loop {
        let stripped = t.trim_end_matches(['.', ',', ';', '!', ':']);
        let b = stripped.as_bytes();
        if stripped.len() >= 2
            && matches!(b[0], b'"' | b'\'' | b'<' | b'(' | b'[' | b'{')
            && matches!(
                b[stripped.len() - 1],
                b'"' | b'\'' | b'>' | b')' | b']' | b'}'
            )
        {
            t = &stripped[1..stripped.len() - 1];
        } else {
            t = stripped;
            break;
        }
    }
    t
}

/// Byte spans of whole-URL tokens in `haystack` that normalize to
/// `wanted_normalized`, using the shared cleaner plus base-URL
/// normalization (so a trailing slash is insignificant). Proximity
/// is measured from these matched spans, while authorization still
/// compares the exact normalized host and path, so different URLs
/// stay rejected.
fn whole_url_spans(haystack: &str, wanted_normalized: &str) -> Vec<(usize, usize)> {
    if wanted_normalized.is_empty() {
        return Vec::new();
    }
    let mut spans = Vec::new();
    let mut offset = 0;
    for token in haystack.split_whitespace() {
        let Some(rel) = haystack[offset..].find(token) else {
            break;
        };
        let start = offset + rel;
        let cleaned = clean_url_token(token);
        if !cleaned.is_empty() && crate::net::normalize_base_url(cleaned) == wanted_normalized {
            let inner = token.find(cleaned).unwrap_or(0);
            spans.push((start + inner, start + inner + cleaned.len()));
        }
        offset = start + token.len();
    }
    spans
}

/// True when `address` appears in `user_text` as a whole URL token,
/// not as a substring or prefix of a longer URL. Comparison stays
/// case-sensitive: a differently cased path or query is a different
/// endpoint, and scheme/host case differences are not accepted
/// either.
fn address_mentioned_exact(user_text: &str, address: &str) -> bool {
    let wanted = crate::net::normalize_base_url(address.trim());
    !whole_url_spans(user_text, &wanted).is_empty()
}

/// How many distinct service addresses the turn names (normalized
/// whole-URL tokens starting with http(s)://, same tokenization as
/// the exact-address check). More than one means the turn discusses
/// multiple connections, so no single proposed combination
/// auto-authorizes.
fn distinct_url_tokens(user_text: &str) -> usize {
    use std::collections::HashSet;
    let mut set = HashSet::new();
    for raw in user_text.split_whitespace() {
        let token = clean_url_token(raw);
        if token.is_empty() {
            continue;
        }
        let lower = token.to_lowercase();
        if lower.starts_with("http://") || lower.starts_with("https://") {
            set.insert(crate::net::normalize_base_url(token));
        }
    }
    set.len()
}

fn card_keywords(card: &str) -> &'static [&'static str] {
    match card {
        "chat" => &["chat"],
        "image" => &["picture", "image"],
        "model" => &["3d", "model", "mesh"],
        _ => &[],
    }
}

/// The words that must appear near the same name-address mention for
/// a non-default connection type. `None` means the proposed type is
/// the documented default and needs no naming.
fn type_keywords_for_proximity(card: &str, connection_type: &str) -> Option<Vec<String>> {
    let ct = connection_type.trim().to_lowercase();
    let is_default = match card {
        "chat" => ct.contains("openai"),
        "image" => {
            ct == "openai" || ct.contains("openai-compatible") || ct == "openai-compatible endpoint"
        }
        "model" => ct.contains("protocol") || ct.contains("molly service") || ct.contains("direct"),
        _ => false,
    };
    if is_default {
        return None;
    }
    if ct.contains("workflow") {
        Some(vec!["workflow".to_string()])
    } else if ct.contains("openai") {
        Some(vec!["openai".to_string(), "compatible".to_string()])
    } else if ct.contains("protocol") || ct.contains("direct") || ct.contains("molly service") {
        Some(vec![
            "protocol".to_string(),
            "direct".to_string(),
            "molly service".to_string(),
        ])
    } else if ct.contains("local") {
        Some(vec!["local".to_string()])
    } else {
        Some(vec![ct])
    }
}

fn within_window_of_pair(pos: usize, lo: usize, hi: usize, window: usize) -> bool {
    if pos <= lo {
        lo.saturating_sub(pos) <= window
    } else if pos >= hi {
        pos.saturating_sub(hi) <= window
    } else {
        true
    }
}

/// True when some name-address pair within `WINDOW` also has the
/// card word (and, for a non-default type, a type word) within
/// `WINDOW` of that same pair. Card/type words inside the address
/// itself do not count, so a URL like https://images.example…
/// cannot supply them.
fn connection_parts_clustered(
    haystack: &str,
    name: &str,
    address_lower: &str,
    card: &str,
    type_keys: Option<&[String]>,
) -> bool {
    const WINDOW: usize = 500;
    let name_positions = find_substring_positions(haystack, name);
    // Whole-URL spans (trailing-slash normalized) locate the matched
    // address; a longer URL containing it as a prefix yields no span.
    let wanted = crate::net::normalize_base_url(address_lower);
    let addr_spans = whole_url_spans(haystack, &wanted);
    if name_positions.is_empty() || addr_spans.is_empty() {
        return false;
    }
    let addr_positions: Vec<usize> = addr_spans.iter().map(|(s, _)| *s).collect();
    let mut card_positions = Vec::new();
    for key in card_keywords(card) {
        for pos in find_substring_positions(haystack, key) {
            let end = pos + key.len();
            if addr_spans.iter().any(|(s, e)| pos < *e && *s < end) {
                continue;
            }
            card_positions.push(pos);
        }
    }
    if card_positions.is_empty() {
        return false;
    }
    let mut type_positions = Vec::new();
    if let Some(keys) = type_keys {
        for key in keys {
            for pos in find_substring_positions(haystack, key) {
                let end = pos + key.len();
                if addr_spans.iter().any(|(s, e)| pos < *e && *s < end) {
                    continue;
                }
                type_positions.push(pos);
            }
        }
        if type_positions.is_empty() {
            return false;
        }
    }
    for &n in &name_positions {
        for &a in &addr_positions {
            let (lo, hi) = if n <= a { (n, a) } else { (a, n) };
            if hi.saturating_sub(lo) > WINDOW {
                continue;
            }
            let card_near = card_positions
                .iter()
                .any(|&c| within_window_of_pair(c, lo, hi, WINDOW));
            if !card_near {
                continue;
            }
            if type_keys.is_some() {
                let type_near = type_positions
                    .iter()
                    .any(|&t| within_window_of_pair(t, lo, hi, WINDOW));
                if !type_near {
                    continue;
                }
            }
            return true;
        }
    }
    false
}

/// True when the user named the proposed connection-type family.
/// Defaults need no naming (None never reaches here); a proposed
/// non-default family must appear in the user's own words.
fn connection_type_named(user_lower: &str, card: &str, connection_type: &str) -> bool {
    let ct = connection_type.trim().to_lowercase();
    // Documented defaults per card: proposing the default is the
    // same as proposing nothing.
    let is_default = match card {
        "chat" => ct.contains("openai"),
        "image" => {
            ct == "openai" || ct.contains("openai-compatible") || ct == "openai-compatible endpoint"
        }
        "model" => ct.contains("protocol") || ct.contains("molly service") || ct.contains("direct"),
        _ => false,
    };
    // Normalize common phrasings to families.
    let family = if ct.contains("workflow") {
        "workflow"
    } else if ct.contains("openai") {
        "openai"
    } else if ct.contains("protocol") || ct.contains("direct") || ct.contains("molly service") {
        "protocol"
    } else if ct.contains("local") {
        "local"
    } else {
        // Unknown family: require the literal words.
        return user_lower.contains(&ct);
    };
    if is_default {
        // The default family may still be named explicitly, but it
        // does not have to be: proposing the default is authorized
        // by the card itself.
        return true;
    }
    match family {
        "workflow" => user_lower.contains("workflow"),
        "openai" => user_lower.contains("openai") || user_lower.contains("compatible"),
        "protocol" => {
            user_lower.contains("protocol")
                || user_lower.contains("direct")
                || user_lower.contains("molly service")
        }
        "local" => user_lower.contains("local"),
        _ => false,
    }
}

/// Consent for an app-control action: the user's own message this
/// turn must actually ask for something like it. Benign navigation
/// and theme requests carry their consent in the asking; anything
/// the user did not ask for is refused, exactly like generation
/// tool requests in ordinary chat.
pub fn app_action_consented(action: &AppAction, user_text: &str) -> bool {
    let user_text = &own_words(user_text);
    let t = user_text.to_lowercase();
    match action {
        AppAction::OpenSettings => t.contains("setting"),
        AppAction::OpenGallery => t.contains("galler"),
        AppAction::NewChat => {
            t.contains("new chat")
                || t.contains("fresh chat")
                || t.contains("another chat")
                || t.contains("start over")
        }
        AppAction::SetTheme(id) => t.contains("theme") || t.contains(&id.to_lowercase()),
        AppAction::SwitchImageModel(model) => {
            // Merely mentioning the model id is not consent, and a
            // generic "switch the picture model" is not consent to a
            // specific model either: the user must ask to switch/use
            // that complete model target, otherwise confirmation is
            // required. A substring of a longer model id is ambiguous
            // (e.g. "gpt-4" inside "gpt-4o-mini") and does not consent.
            let wants_switch = t.contains("switch") || t.contains("change") || t.contains("use");
            wants_switch && contains_model_token(&t, &model.to_lowercase())
        }
        AppAction::Switch3dModel(model) => {
            let wants_switch = t.contains("switch") || t.contains("change") || t.contains("use");
            wants_switch && contains_model_token(&t, &model.to_lowercase())
        }
        AppAction::AddConnection(request) => {
            // The name, the address and the card must all be the
            // ones the user actually gave: a matching name alone
            // must not authorise saving a different address (or a
            // different card) under it.
            // Card words are looked for in what the user said
            // apart from the address itself, so an address like
            // https://images.example… cannot supply the card word
            // by substring.
            // The address check is case-sensitive for path and
            // query (a differently cased path is a different
            // endpoint); scheme/host case differences are not
            // accepted as the same endpoint here either. The
            // address must also appear as a whole URL token, not
            // as a substring or prefix of a longer URL.
            let address_present = address_mentioned_exact(user_text, &request.address);
            let spoken = t.replace(&request.address.to_lowercase(), " ");
            let card_named = match request.card.as_str() {
                "chat" => spoken.contains("chat"),
                "image" => spoken.contains("picture") || spoken.contains("image"),
                "model" => {
                    spoken.contains("3d") || spoken.contains("model") || spoken.contains("mesh")
                }
                _ => false,
            };
            let action_word = t.contains("add")
                || t.contains("create")
                || t.contains("connect")
                || t.contains("new");
            let name_present = t.contains(&request.name.to_lowercase());
            if !(action_word && name_present && address_present && card_named) {
                return false;
            }
            // Exact combination: the named label and address must
            // appear near each other in the same turn, so a name
            // from one mention and an address from another cannot
            // be combined into an unauthorized connection.
            if !name_and_address_together(
                &t,
                &request.name.to_lowercase(),
                &request.address.to_lowercase(),
            ) {
                return false;
            }
            // A turn naming two different service addresses cannot
            // auto-authorize one of them: the combination needs
            // explicit confirmation.
            if distinct_url_tokens(user_text) > 1 {
                return false;
            }
            // Effective type: a provider-selected connection type
            // counts only when the user named that family (or when
            // it is the documented default, i.e. no type was
            // proposed). Otherwise confirmation is required.
            if let Some(ct) = request.connection_type.as_deref() {
                if !connection_type_named(&t, &request.card, ct) {
                    return false;
                }
            }
            // Card and (non-default) type must belong to the same
            // name-address mention, not to unrelated sentences.
            let type_keys = request
                .connection_type
                .as_deref()
                .and_then(|ct| type_keywords_for_proximity(&request.card, ct));
            connection_parts_clustered(
                &t,
                &request.name.to_lowercase(),
                &request.address.to_lowercase(),
                &request.card,
                type_keys.as_deref(),
            )
        }
        AppAction::CreateReferenceImage => {
            // Single-message check; the conversation-level rule (the
            // request may be a few messages back while the user
            // answers Molly's questions) lives in `picture_request_open`.
            asks_for_picture(user_text)
        }
        AppAction::ReportStatus => {
            t.contains("connect")
                || t.contains("which model")
                || t.contains("status")
                || t.contains("connected")
        }
    }
}

/// True when the user's own messages in this conversation ask for a
/// picture to be made and no picture has been finished since that
/// request. This is the consent gate for starting a reference picture
/// from chat: the request can be the latest message ("generate this:
/// ...") or an earlier one the user is still answering questions
/// about, but a picture that is already ready closes it until the
/// user asks again. Assistant, service and tool text never counts.
pub fn picture_request_open(
    user_messages: &[(i64, String)],
    latest_ready_card_ms: Option<i64>,
) -> bool {
    let latest_intent = user_messages
        .iter()
        .filter(|(_, content)| asks_for_picture(content))
        .map(|(created_at, _)| *created_at)
        .max();
    match latest_intent {
        None => false,
        Some(intent_ms) => match latest_ready_card_ms {
            None => true,
            Some(card_ms) => intent_ms > card_ms,
        },
    }
}

/// A stored message as the model may see it again: an older reply of
/// Molly's that spelled out a command must not teach her to repeat it.
fn without_commands(role: &str, content: &str) -> String {
    if role == "assistant" {
        strip_command_lines(content)
    } else {
        content.to_string()
    }
}

/// Supplies the redacted connection view for prompt context. The
/// app layer builds it from the store + secret store booleans;
/// the core itself never touches a secret store.
pub type ConnectionStatusProvider = Arc<dyn Fn() -> Vec<RedactedConnection> + Send + Sync>;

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
    /// Whether the service reported edit support (targeted-fix
    /// attempts use it; generation-only services reword instead).
    pub supports_edit: bool,
    /// Set only on the image path: the exact user-approved version.
    pub approved_image_version_id: Option<String>,
    /// Base64 of the approved image, image path only.
    pub image_base64: Option<String>,
}

/// The locally validated inputs of a confirmation: the frozen brief
/// and, when one was approved, that exact picture's bytes.
struct FrozenConfirmation {
    workspace_id: String,
    frozen_brief: Brief,
    approved_image_version_id: Option<String>,
    approved_image_bytes: Option<Vec<u8>>,
}

/// Local validation result: either ready for the capability-dependent
/// half, or refused with the plain reason.
enum Confirmation {
    Ready(FrozenConfirmation),
    Refused(ConfirmOutcome),
}

/// A confirmation that passed every local check and now owns a
/// durable job row, already claimed. The slow preparation (capability
/// probe, Creator prompt) runs behind the job card the caller shows;
/// [`ConversationCore::prepare_started`] then routes it and
/// [`ConversationCore::run_generation_reviewed`] runs it.
#[derive(Debug, Clone)]
pub struct StartedGeneration {
    pub job_id: String,
    pub lease_token: String,
    pub workspace_id: String,
    pub frozen_brief: Brief,
    pub approved_image_version_id: Option<String>,
    /// Bytes of the exact approved picture, when one was approved.
    pub approved_image_bytes: Option<Vec<u8>>,
    /// Held for as long as something is working on this job.
    _active: Arc<ActiveGeneration>,
}

/// Marks a chat as having a model being made, for exactly as long as
/// the run holds it. The job row alone cannot say this: a row can stay
/// "running" (its answer was lost) or "pending" (the app closed) with
/// nobody working on it, and that must never block a new "Make it".
#[derive(Debug)]
struct ActiveGeneration {
    registry: Arc<Mutex<HashMap<String, String>>>,
    workspace_id: String,
    job_id: String,
}

impl Drop for ActiveGeneration {
    fn drop(&mut self) {
        let mut active = self.registry.lock().expect("active generations poisoned");
        if active.get(&self.workspace_id) == Some(&self.job_id) {
            active.remove(&self.workspace_id);
        }
    }
}

/// Why a confirmation did not start a job, or the job it started.
/// The brief is preserved in every refusal; nothing placeholder is
/// ever presented as success.
#[derive(Debug, Clone)]
pub enum ConfirmOutcome {
    /// A durable job exists and is claimed: show its card now and
    /// prepare behind it.
    Started(Box<StartedGeneration>),
    Prepared(Box<PreparedGeneration>),
    MissingService {
        message: String,
    },
    MissingBrief {
        message: String,
    },
    NeedsReferenceImage {
        message: String,
    },
    NeedsApproval {
        message: String,
    },
    /// A generation for this chat is already running or queued: a
    /// second "Make it" starts nothing new.
    AlreadyRunning {
        message: String,
    },
}

impl ConfirmOutcome {
    /// The plain sentence shown for a refusal, if this outcome is one.
    pub fn message(&self) -> Option<&str> {
        match self {
            ConfirmOutcome::Started(_) | ConfirmOutcome::Prepared(_) => None,
            ConfirmOutcome::MissingService { message }
            | ConfirmOutcome::MissingBrief { message }
            | ConfirmOutcome::NeedsReferenceImage { message }
            | ConfirmOutcome::NeedsApproval { message }
            | ConfirmOutcome::AlreadyRunning { message } => Some(message),
        }
    }
}

/// What a finished generation execution produced.
#[derive(Debug, Clone)]
pub struct ExecutedGeneration {
    pub job_id: String,
    pub version_id: String,
    /// Plain final wording delivered with the result.
    pub message: String,
    /// Generation attempts made during the run.
    pub attempts: usize,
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
        lease_check: &Arc<dyn Fn() -> bool + Send + Sync>,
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
        lease_check: &Arc<dyn Fn() -> bool + Send + Sync>,
    ) -> Result<Vec<u8>, String> {
        // The prompt/image travel as the request's own fields;
        // never duplicate them inside the params object.
        let mut params = params;
        if let Some(object) = params.as_object_mut() {
            for key in ["prompt", "imageBase64", "referenceImageBase64"] {
                object.remove(key);
            }
        }
        let request = SubmitJobRequest {
            id: external_id.to_string(),
            prompt,
            images: image_base64.map(|i| vec![i]).unwrap_or_default(),
            params,
            // The client's configured model (from the profile)
            // rides along in submit_job when set.
            model: None,
        };
        self.client
            .submit_and_wait(
                &request,
                cancelled,
                progress,
                Some(on_submission_unknown.as_ref()),
                Some(lease_check.as_ref()),
            )
            .await
            .map_err(|e| e.to_string())
    }
}

/// One reference-picture service behind the Artist flow: the
/// Molly service protocol client and the OpenAI-compatible images
/// adapter both implement it. `generate_image` returns picture
/// bytes; errors are plain sentences safe to show (and settle the
/// card with). Region edits are reported separately because only
/// the protocol service can offer them.
#[async_trait]
pub trait ImageService: Send + Sync {
    async fn region_edit_supported(&self) -> Result<bool, String>;
    async fn generate_image(
        &self,
        remote_id: &str,
        prompt: &str,
        images: &[String],
        params: serde_json::Value,
        cancelled: &AtomicBool,
        progress: &ProgressCallback,
    ) -> Result<Vec<u8>, String>;
}

#[async_trait]
impl ImageService for MollyServiceClient {
    async fn region_edit_supported(&self) -> Result<bool, String> {
        self.capabilities()
            .await
            .map(|caps| caps.supports_region_edit)
            .map_err(|error| error.to_string())
    }

    async fn generate_image(
        &self,
        remote_id: &str,
        prompt: &str,
        images: &[String],
        params: serde_json::Value,
        cancelled: &AtomicBool,
        progress: &ProgressCallback,
    ) -> Result<Vec<u8>, String> {
        let request = SubmitJobRequest {
            id: remote_id.to_string(),
            prompt: Some(prompt.to_string()),
            images: images.to_vec(),
            params,
            model: None,
        };
        self.submit_and_wait(&request, cancelled, progress, None, None)
            .await
            .map_err(|error| error.to_string())
    }
}

#[async_trait]
impl ImageService for crate::adapters::openai_images::OpenAiImageClient {
    async fn region_edit_supported(&self) -> Result<bool, String> {
        // The generations endpoint only makes whole pictures; a
        // revision prompt still works (other details may change),
        // which the core already explains to the user.
        Ok(false)
    }

    async fn generate_image(
        &self,
        _remote_id: &str,
        prompt: &str,
        _images: &[String],
        _params: serde_json::Value,
        cancelled: &AtomicBool,
        _progress: &ProgressCallback,
    ) -> Result<Vec<u8>, String> {
        self.generate_image_bytes(prompt, cancelled).await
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
    /// Per-conversation emit locks: queue decisions and the sink
    /// calls that publish them are serialized per conversation, so
    /// a later event can never reach the sink while an earlier
    /// drained batch is still being emitted. Sinks must not call
    /// back into `feed` (the production sink only emits a Tauri
    /// event; test sinks only record).
    emit_locks: EmitLocks,
    /// Optional redacted-connection source for prompt context
    /// (see [`ConnectionStatusProvider`]); interior-mutable so the
    /// app can install it after construction.
    connection_status: Mutex<Option<ConnectionStatusProvider>>,
    /// Per-conversation brief-update locks. The composer unlocks as
    /// soon as a reply's words finish, so a second turn can reach its
    /// brief update while the first is still in its own. Each update
    /// reads the stored brief, asks the model, and saves a whole
    /// replacement: holding this lock across all three keeps updates
    /// in turn order, each starting from the brief the one before it
    /// saved, so no accepted change is overwritten.
    brief_locks: BriefLocks,
    /// The picture being made on each card and its cancel flag. Card
    /// writes made by a run happen under this lock after checking the
    /// flag (see `while_wanted`), so a cancel always wins or loses
    /// cleanly.
    picture_runs: PictureRuns,
    /// The model job a live run in this process is working on, per
    /// chat (see [`ActiveGeneration`]).
    active_generations: Arc<Mutex<HashMap<String, String>>>,
    /// Picture cards whose final state could not be saved (the
    /// store refused the write). Kept here and saved again on the
    /// next card read, so a card never stays "creating" with no
    /// worker behind it while the app is running.
    unsaved_failures: Arc<Mutex<HashMap<String, ImageCard>>>,
    /// The chat connection that answered each conversation's latest
    /// reply. A chat title is asked of that same connection only, so
    /// switching connections in Settings mid-reply never sends the
    /// first message to a service that did not answer it.
    reply_providers: Arc<Mutex<HashMap<String, ResolvedProvider>>>,
    /// Receives each turn's background brief/app-action proposal
    /// (installed by the app; tests install a recorder).
    proposal_sink: Arc<Mutex<Option<ProposalSink>>>,
    /// 1-based turn counter per conversation (see `TurnOutcome::turn`).
    turn_counters: Arc<Mutex<HashMap<String, u64>>>,
}

type ResolvedProvider = (Arc<dyn ChatStreamProvider>, String);

/// Cancel flags of the pictures being made, by card id.
type PictureRuns = Arc<Mutex<HashMap<String, Arc<AtomicBool>>>>;

/// What a cancelled picture run returns to its own caller. It is
/// never delivered: the card was already settled by the cancel.
const CANCELLED_PICTURE_MESSAGE: &str = "that picture was cancelled";

/// One run making one picture. Dropping it (however the run ends)
/// forgets its flag, unless a newer run on the same card replaced it.
struct PictureRun {
    registry: PictureRuns,
    card_id: String,
    cancelled: Arc<AtomicBool>,
}

impl PictureRun {
    fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }
}

impl Drop for PictureRun {
    fn drop(&mut self) {
        let mut runs = self.registry.lock().expect("picture runs poisoned");
        if runs
            .get(&self.card_id)
            .is_some_and(|flag| Arc::ptr_eq(flag, &self.cancelled))
        {
            runs.remove(&self.card_id);
        }
    }
}

/// Per-conversation brief-update lock map (see `ConversationCore::brief_locks`).
type BriefLocks = Arc<Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>>;

/// Per-conversation emit-lock map (see `ConversationCore::emit_locks`).
type EmitLocks = Arc<Mutex<HashMap<String, Arc<Mutex<()>>>>>;

/// Feeds one progress-like event through the delivery queue and
/// forwards what it releases, with the same per-conversation emit
/// serialization as `ConversationCore::feed`. Used for stage updates
/// that do not come from a job's own progress callback.
fn emit_progress_event(
    delivery: &Arc<Mutex<DeliveryQueue>>,
    emit_locks: &EmitLocks,
    sink: &DeliverySink,
    event: DeliveryEvent,
) {
    let conversation_id = event.conversation_id.clone();
    let lock = emit_lock_for(emit_locks, &conversation_id);
    let _emit_guard = lock.lock().expect("emit lock poisoned");
    let actions = {
        let mut queue = delivery.lock().expect("delivery poisoned");
        queue.apply(DeliveryInput::JobEvent(event))
    };
    for action in actions {
        match action {
            DeliveryAction::DeliverNow(event) | DeliveryAction::UpdateInPlace(event) => sink(event),
            DeliveryAction::Hold => {}
        }
    }
}

/// The persisted parameters a generation job carries: the prompt,
/// the chosen path, the frozen brief and the approved reference id.
fn generation_base_params(prepared: &PreparedGeneration) -> serde_json::Value {
    serde_json::json!({
        "prompt": prepared.prompt,
        "path": prepared.path.name(),
        "brief": prepared.frozen_brief,
        "approvedImageVersionId": prepared.approved_image_version_id,
    })
}

fn emit_lock_for(locks: &EmitLocks, conversation_id: &str) -> Arc<Mutex<()>> {
    let mut map = locks.lock().expect("emit locks poisoned");
    map.entry(conversation_id.to_string())
        .or_insert_with(|| Arc::new(Mutex::new(())))
        .clone()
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
            emit_locks: Arc::new(Mutex::new(HashMap::new())),
            connection_status: Mutex::new(None),
            brief_locks: Arc::new(Mutex::new(HashMap::new())),
            picture_runs: Arc::new(Mutex::new(HashMap::new())),
            active_generations: Arc::new(Mutex::new(HashMap::new())),
            unsaved_failures: Arc::new(Mutex::new(HashMap::new())),
            reply_providers: Arc::new(Mutex::new(HashMap::new())),
            proposal_sink: Arc::new(Mutex::new(None)),
            turn_counters: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// Installs the receiver for background brief/app-action proposals.
    pub fn set_proposal_sink(&self, sink: ProposalSink) {
        *self.proposal_sink.lock().expect("proposal sink poisoned") = Some(sink);
    }

    fn next_turn(&self, conversation_id: &str) -> u64 {
        let mut counters = self.turn_counters.lock().expect("turn counters poisoned");
        let next = counters.entry(conversation_id.to_string()).or_insert(0);
        *next += 1;
        *next
    }

    fn publish_proposal(&self, update: BriefUpdate) {
        let sink = self
            .proposal_sink
            .lock()
            .expect("proposal sink poisoned")
            .clone();
        if let Some(sink) = sink {
            sink(update);
        }
    }

    fn brief_lock(&self, conversation_id: &str) -> Arc<tokio::sync::Mutex<()>> {
        let mut map = self.brief_locks.lock().expect("brief locks poisoned");
        map.entry(conversation_id.to_string())
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
            .clone()
    }

    /// Installs the redacted-connection source used to tell Main
    /// Chat which of the user's services are connected (names and
    /// choices only — never secrets).
    pub fn set_connection_status_provider(&self, provider: ConnectionStatusProvider) {
        *self.connection_status.lock().expect("status poisoned") = Some(provider);
    }

    fn connection_status_lines(&self) -> Vec<String> {
        let provider = self
            .connection_status
            .lock()
            .expect("status poisoned")
            .clone();
        match provider {
            Some(provider) => connection_status_lines(&provider()),
            None => Vec::new(),
        }
    }

    /// Conversation-level consent for starting a reference picture
    /// from chat: the user's own messages in this chat ask for a
    /// picture and none has been finished since (see
    /// [`picture_request_open`]).
    fn picture_request_open(&self, workspace_id: &str) -> bool {
        let messages = self.store.list_messages(workspace_id).unwrap_or_default();
        let user_messages: Vec<(i64, String)> = messages
            .iter()
            .filter(|m| m.role == "user")
            .map(|m| (m.created_at_ms, m.content.clone()))
            .collect();
        let latest_ready = self
            .store
            .list_image_cards(workspace_id)
            .unwrap_or_default()
            .iter()
            .filter(|card| card.state == "ready")
            .map(|card| card.created_at_ms)
            .max();
        picture_request_open(&user_messages, latest_ready)
    }

    /// Whether the user's latest request in this chat still names no
    /// particular thing to make. A picture made since settles it.
    fn still_too_broad(&self, workspace_id: &str, messages: &[Message]) -> bool {
        let latest_picture = self
            .store
            .list_image_cards(workspace_id)
            .unwrap_or_default()
            .iter()
            .filter(|card| card.state == "ready" || card.state == "creating")
            .map(|card| card.created_at_ms)
            .max();
        let user_messages: Vec<String> = messages
            .iter()
            .filter(|m| m.role == "user")
            .filter(|m| latest_picture.is_none_or(|made| m.created_at_ms > made))
            .map(|m| m.content.clone())
            .collect();
        request_too_broad(&user_messages)
    }

    /// Resolves a validated, consented app action against the
    /// store. Picture/3D model switches apply only among the
    /// models that card's connection has already listed, and
    /// add-connection only creates a new keyless profile — both
    /// are applied here (the core never touches the secret store,
    /// so neither can involve a key), with a plain-words notice
    /// when the request cannot be done as asked.
    fn resolve_app_action(&self, action: &AppAction) -> AppActionResolution {
        use crate::models::profiles as prof;
        match action {
            AppAction::OpenSettings => AppActionResolution::Action(ResolvedAppAction::OpenSettings),
            AppAction::OpenGallery => AppActionResolution::Action(ResolvedAppAction::OpenGallery),
            AppAction::NewChat => AppActionResolution::Action(ResolvedAppAction::NewChat),
            AppAction::SetTheme(id) => {
                AppActionResolution::Action(ResolvedAppAction::SetTheme(id.clone()))
            }
            AppAction::ReportStatus => AppActionResolution::Action(ResolvedAppAction::ReportStatus),
            AppAction::SwitchImageModel(model) => {
                match prof::switch_generation_model_to(&self.store, "image", model) {
                    Ok(profile) => {
                        AppActionResolution::Action(ResolvedAppAction::SwitchImageModel {
                            profile_id: profile.id,
                            model_id: model.clone(),
                        })
                    }
                    Err(message) => AppActionResolution::Notice(message),
                }
            }
            AppAction::Switch3dModel(model) => {
                match prof::switch_generation_model_to(&self.store, "model", model) {
                    Ok(profile) => AppActionResolution::Action(ResolvedAppAction::Switch3dModel {
                        profile_id: profile.id,
                        model_id: model.clone(),
                    }),
                    Err(message) => AppActionResolution::Notice(message),
                }
            }
            AppAction::AddConnection(request) => {
                match prof::add_connection_keyless(
                    &self.store,
                    &request.name,
                    &request.address,
                    &request.card,
                    request.connection_type.as_deref(),
                ) {
                    Ok(profile) => AppActionResolution::Action(ResolvedAppAction::AddConnection {
                        profile_id: profile.id,
                        label: profile.label,
                        card: request.card.clone(),
                    }),
                    Err(message) => AppActionResolution::Notice(message),
                }
            }
            AppAction::CreateReferenceImage => {
                AppActionResolution::Action(ResolvedAppAction::CreateReferenceImage)
            }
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

    fn emit_lock(&self, conversation_id: &str) -> Arc<Mutex<()>> {
        emit_lock_for(&self.emit_locks, conversation_id)
    }

    /// Feeds one input to the delivery queue, forwards everything the
    /// queue releases to `sink`, and returns the released events.
    /// The conversation's emit lock is held across apply + sink
    /// calls, so released batches publish atomically per
    /// conversation (no idle event can overtake a drained batch).
    pub fn feed(&self, input: DeliveryInput, sink: &DeliverySink) -> Vec<DeliveryEvent> {
        let conversation_id = match &input {
            DeliveryInput::UserSent { conversation_id }
            | DeliveryInput::ReplyStarted { conversation_id }
            | DeliveryInput::ReplyEnded {
                conversation_id, ..
            } => conversation_id.clone(),
            DeliveryInput::JobEvent(event) => event.conversation_id.clone(),
        };
        let emit_lock = self.emit_lock(&conversation_id);
        let _emit_guard = emit_lock.lock().expect("emit lock poisoned");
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
        // The user's own connections, as data: names and choices
        // only (the redacted view has no secret fields at all).
        let status_lines = self.connection_status_lines();
        if !status_lines.is_empty() {
            messages.push(ChatMessage::system(&format!(
                "The user's own saved connections (data; the names are the user's own words):\n{}",
                status_lines.join("\n")
            )));
        }
        let stored = self.store.list_messages(workspace_id).unwrap_or_default();
        if self.still_too_broad(workspace_id, &stored) {
            messages.push(ChatMessage::system(TOO_BROAD_NOTE));
        }
        // Bounded context: the most recent exchanges only.
        for message in stored
            .iter()
            .rev()
            .take(20)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
        {
            // Stored history was redacted on the way in; redact
            // again on the way out so nothing secret-shaped ever
            // reaches the model, even from older rows.
            let (clean, _) = redact_secrets(&message.content);
            let content: String = without_commands(&message.role, &clean)
                .chars()
                .take(2000)
                .collect();
            messages.push(ChatMessage {
                role: message.role.clone(),
                content,
                ..Default::default()
            });
        }
        messages
    }

    /// One full chat turn. See the module docs for the sequence.
    /// A polished name for a new chat, from the user's first
    /// message. The message is redacted first (a pasted secret never
    /// reaches the model or the title) and passed as data. Any
    /// failure — no model, budget spent, an empty or unusable reply —
    /// falls back to the plain first-message title, so a chat always
    /// gets a name. Runs at Main Chat priority after the reply, so it
    /// never delays Molly's answer.
    ///
    /// Only stored text is ever sent: the chat's first saved user
    /// message, and only once Molly's reply to it was saved (the
    /// reply was admitted and finished). Before that, or for a chat
    /// with no reply, the plain title is returned and nothing is sent.
    pub async fn suggest_title(&self, workspace_id: &str) -> Result<String, String> {
        let messages = self
            .store
            .list_messages(workspace_id)
            .map_err(|e| e.to_string())?;
        let Some(first) = messages.iter().position(|m| m.role == "user") else {
            return Err("that chat has no message to name it from yet".to_string());
        };
        let first_text = messages[first].content.clone();
        let answered = messages[first + 1..]
            .iter()
            .any(|m| m.role == "assistant" && !m.content.trim().is_empty());
        if !answered {
            let (clean_text, _) = redact_secrets(&first_text);
            return Ok(fallback_chat_title(&clean_text));
        }
        // Only the connection that answered this chat is asked; none
        // recorded (e.g. after a restart) means the plain title.
        let answered_by = self
            .reply_providers
            .lock()
            .expect("reply providers lock")
            .get(workspace_id)
            .cloned();
        let Some(answered_by) = answered_by else {
            let (clean_text, _) = redact_secrets(&first_text);
            return Ok(fallback_chat_title(&clean_text));
        };
        Ok(self
            .title_with(workspace_id, &first_text, Some(answered_by))
            .await)
    }

    #[cfg(test)]
    async fn title_from_text(&self, workspace_id: &str, user_text: &str) -> String {
        self.title_with(workspace_id, user_text, None).await
    }

    async fn title_with(
        &self,
        workspace_id: &str,
        user_text: &str,
        provider: Option<ResolvedProvider>,
    ) -> String {
        let (clean_text, _) = redact_secrets(user_text);
        let fallback = fallback_chat_title(&clean_text);
        if clean_text.trim().is_empty() {
            return fallback;
        }
        let Some((provider, model_name)) = provider.or_else(|| self.provider()) else {
            return fallback;
        };
        let blocked = if model_name.trim().is_empty() {
            Vec::new()
        } else {
            vec![model_name]
        };
        let excerpt: String = clean_text.chars().take(1_000).collect();
        let messages = vec![
            ChatMessage::system(&chat_title_instruction()),
            ChatMessage::user(&format!("First message (data):\n{excerpt}")),
        ];
        let scope = TokenScope {
            conversation_id: Some(workspace_id.to_string()),
            job_id: None,
        };
        let estimated = estimate_tokens(&excerpt) + 64;
        // A name is cosmetic: ask for one only when the conversation
        // budget would still have room for the work being named (a
        // further reply and brief update) afterwards. Otherwise keep
        // the plain title and spend nothing.
        if !self
            .scheduler
            .can_admit(&scope, estimated + TITLE_BUDGET_HEADROOM, 0, None)
        {
            return fallback;
        }
        let Ok(ticket) =
            self.scheduler
                .enqueue(RolePriority::MainChat, "main-chat-title", scope, estimated)
        else {
            return fallback;
        };
        self.scheduler.wait_turn(&ticket).await;
        let reply = tokio::time::timeout(
            Duration::from_secs(20),
            super::roles::collect_reply(&provider, &messages),
        )
        .await;
        self.scheduler.finish(&ticket, estimated);
        self.record_llm_tokens(workspace_id, None, estimated);
        match reply {
            Ok(Ok(text)) => clean_chat_title(&text, &blocked).unwrap_or(fallback),
            _ => fallback,
        }
    }

    pub async fn turn(
        self: &Arc<Self>,
        workspace_id: &str,
        user_text: &str,
        on_token: &TokenSink,
        sink: &DeliverySink,
    ) -> Result<TurnOutcome, String> {
        let conversation_id = workspace_id.to_string();
        let turn_no = self.next_turn(&conversation_id);
        let stop_flag = self.stop_flag(&conversation_id);
        stop_flag.store(false, Ordering::SeqCst);

        // A pasted secret is removed before it is stored in chat
        // history and before the model ever sees the message; the
        // UI tells the user to enter keys in Settings instead.
        let (clean_text, secret_removed) = redact_secrets(user_text);
        let user_text: &str = &clean_text;

        // If Molly's previous message was a question, a short reply
        // ("yes", "ok") may be the answer: the background proposal
        // must still run so the brief and any start action follow.
        let answering_question = self.last_assistant_asked_question(workspace_id);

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
        self.reply_providers
            .lock()
            .expect("reply providers lock")
            .insert(
                workspace_id.to_string(),
                (provider.clone(), model_name.clone()),
            );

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
        // Tell the UI the words are finished right now: the brief
        // extraction below is a second model call, and the composer
        // must not stay locked (or the Stop button showing) while it
        // runs. Real tokens are never empty, so an empty token is the
        // marker.
        on_token(REPLY_DONE_MARKER.to_string());

        if let Some(error) = stream_error {
            return Err(error);
        }

        // Small talk and light questions about Molly ("hi", "thanks",
        // "what can you do?") are answered straight: no brief, prompt
        // or action can come of them, so no second model call runs
        // and the UI shows no working indicator. A short reply to
        // Molly's own question still goes through.
        let proposal_follows = !stopped && (answering_question || !is_idle_chitchat(user_text));
        let result = TurnOutcome {
            reply_text,
            turn: turn_no,
            secret_removed,
            stopped,
            tokens,
            proposal_pending: proposal_follows,
        };
        if !proposal_follows {
            return Ok(result);
        }

        // The brief update (and any app action) comes from a second
        // Main Chat call. It runs in the background so the turn -
        // and the composer - is not held while it thinks; the
        // validated result is published on the proposal sink, tagged
        // with this turn's number.
        let core = Arc::clone(self);
        let workspace = workspace_id.to_string();
        let redacted_user_text = user_text.to_string();
        tokio::spawn(async move {
            let update = core
                .propose_update(&workspace, turn_no, &provider, &redacted_user_text)
                .await;
            core.publish_proposal(update);
        });
        Ok(result)
    }

    /// True when Molly's most recent stored message was a question
    /// (ends with a question mark), so the user's next short message
    /// may be its answer.
    fn last_assistant_asked_question(&self, workspace_id: &str) -> bool {
        self.store
            .list_messages(workspace_id)
            .unwrap_or_default()
            .iter()
            .rev()
            .find(|m| m.role == "assistant")
            .map(|m| m.content.trim_end().ends_with('?'))
            .unwrap_or(false)
    }

    /// The background second Main Chat call: proposes a validated
    /// brief update and resolves any consented app action. Held from
    /// reading the stored brief until the save, so overlapping turns
    /// update it one after another (see `brief_locks`). Taken in
    /// arrival order: tokio's mutex is fair.
    async fn propose_update(
        &self,
        workspace_id: &str,
        turn: u64,
        provider: &Arc<dyn ChatStreamProvider>,
        user_text: &str,
    ) -> BriefUpdate {
        let conversation_id = workspace_id.to_string();
        let brief_lock = self.brief_lock(&conversation_id);
        let _brief_guard = brief_lock.lock().await;
        let mut update = BriefUpdate {
            workspace_id: workspace_id.to_string(),
            turn,
            brief: None,
            brief_rejected: false,
            refused_tool_request: None,
            app_action: None,
            app_action_notice: None,
            choices: None,
        };
        let ids = self.registered_tool_ids();
        let id_refs: Vec<&str> = ids.iter().map(String::as_str).collect();
        let current = load_brief(&self.store, workspace_id).unwrap_or(None);
        let current_json = current
            .as_ref()
            .map(|b| serde_json::to_string(b).unwrap_or_default())
            .unwrap_or_else(|| "none yet".to_string());
        let stored = self.store.list_messages(workspace_id).unwrap_or_default();
        let history: Vec<String> = stored
            .iter()
            .rev()
            .take(8)
            .map(|m| format!("{}: {}", m.role, without_commands(&m.role, &m.content)))
            .collect();
        let data = format!(
            "Current brief (data): {current_json}\nConversation so far (data):\n{}",
            history.into_iter().rev().collect::<Vec<_>>().join("\n")
        );
        let mut instruction = main_chat_brief_instruction();
        if self.still_too_broad(workspace_id, &stored) {
            instruction.push(' ');
            instruction.push_str(TOO_BROAD_NOTE);
        }
        let extract_messages = vec![ChatMessage::system(&instruction), ChatMessage::user(&data)];
        let extract_scope = TokenScope {
            conversation_id: Some(conversation_id.clone()),
            job_id: None,
        };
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
                // Bounded: a stalled model must never leave the UI's
                // working indicator running with nothing to show.
                let parsed: Result<MainChatProposal, String> = match tokio::time::timeout(
                    PROPOSAL_TIMEOUT,
                    structured_call(provider, &extract_messages, parse),
                )
                .await
                {
                    Ok(result) => result,
                    Err(_) => Err("the brief update took too long".to_string()),
                };
                self.scheduler.finish(&extract_ticket, est);
                self.record_llm_tokens(workspace_id, None, est);
                match parsed {
                    Ok(proposal) => {
                        update.choices = proposal.choices;
                        update.refused_tool_request = proposal.refused_tool_request;
                        if proposal.brief_rejected {
                            update.brief_rejected = true;
                        }
                        if let Some(action) = &proposal.app_action {
                            // Starting a picture from chat is consented
                            // by the user's own request in this
                            // conversation (possibly a few messages
                            // back, while they answer questions), not
                            // only by the latest message.
                            let consented = if matches!(action, AppAction::CreateReferenceImage) {
                                self.picture_request_open(workspace_id)
                            } else {
                                app_action_consented(action, user_text)
                            };
                            if consented {
                                match self.resolve_app_action(action) {
                                    AppActionResolution::Action(resolved) => {
                                        // A newly added connection still
                                        // needs its key entered in
                                        // Settings: say so in chat too
                                        // (with the Open Settings button),
                                        // not only on the Settings card.
                                        if let ResolvedAppAction::AddConnection { label, .. } =
                                            &resolved
                                        {
                                            update.app_action_notice = Some(format!(
                                                "Added \"{label}\". Add your key here to finish."
                                            ));
                                        }
                                        update.app_action = Some(resolved);
                                    }
                                    AppActionResolution::Notice(message) => {
                                        update.app_action_notice = Some(message);
                                        update
                                            .refused_tool_request
                                            .get_or_insert_with(|| action.name().to_string());
                                    }
                                }
                            } else {
                                update
                                    .refused_tool_request
                                    .get_or_insert_with(|| action.name().to_string());
                            }
                        }
                        if let Some(brief) = proposal.brief {
                            match save_brief(&self.store, workspace_id, &brief) {
                                Ok(saved) => update.brief = Some(saved),
                                Err(_) => update.brief_rejected = true,
                            }
                        }
                    }
                    Err(error) => {
                        // Malformed even after repair (or too slow):
                        // keep the old brief. The reason goes to the
                        // local log, never to the user.
                        crate::diag::log("chat", &format!("background proposal rejected: {error}"));
                        update.brief_rejected = true;
                    }
                }
                // Asking Molly to switch her own chat model never
                // becomes an action: show the Settings path plainly
                // (the structured call has no such action to emit).
                if update.app_action.is_none()
                    && update.app_action_notice.is_none()
                    && chat_model_switch_request(user_text)
                {
                    update.app_action_notice = Some(CHAT_MODEL_SWITCH_MESSAGE.to_string());
                }
            }
            Err(_) => {
                // Budget spent during extraction: the reply already
                // went out; a later turn can try the brief again.
                update.brief_rejected = true;
            }
        }
        update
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
        self.start_picture_run(&card.id);
        Ok(card)
    }

    /// Marks an existing card as making a revision and persists that
    /// *before* the caller publishes `CardStarted`, so a store read
    /// made after the event can never find the card still "ready"
    /// with its previous version (which a refresh would then show as
    /// if the revision had already settled). The previous version id
    /// stays on the card: a failed revision keeps showing it.
    pub fn begin_image_revision(&self, card: &ImageCard, stage: &str) -> Result<ImageCard, String> {
        let mut pending = card.clone();
        pending.state = "creating".to_string();
        pending.stage = stage.to_string();
        pending.progress_percent = None;
        pending.error = None;
        pending.updated_at_ms = crate::clock::system_now_ms();
        self.store
            .upsert_image_card(&pending)
            .map_err(|e| e.to_string())?;
        self.start_picture_run(&pending.id);
        Ok(pending)
    }

    /// Stops a picture the user no longer wants. The stored card is
    /// settled here, at once, without waiting for the run: a first
    /// picture becomes "cancelled", and a change to an existing
    /// picture goes back to that picture (its approval is kept in its
    /// own table and is not touched). The run then notices its flag,
    /// tells the service to stop, and can no longer write to the card
    /// or announce anything. A card that already finished is returned
    /// as it is.
    pub fn cancel_image_card(
        &self,
        workspace_id: &str,
        card_id: &str,
    ) -> Result<ImageCard, String> {
        let runs = self.picture_runs.lock().expect("picture runs poisoned");
        let card = self
            .store
            .get_image_card(card_id)
            .map_err(|e| e.to_string())?
            .filter(|card| card.workspace_id == workspace_id)
            .ok_or_else(|| "that picture card no longer exists".to_string())?;
        if card.state != "creating" {
            return Ok(card);
        }
        if let Some(flag) = runs.get(card_id) {
            flag.store(true, Ordering::SeqCst);
        }
        let mut settled = card;
        if settled.version_id.is_some() {
            settled.state = "ready".to_string();
            settled.stage = "Change cancelled. Your earlier picture is unchanged".to_string();
        } else {
            settled.state = "cancelled".to_string();
            settled.stage = "Picture cancelled".to_string();
        }
        settled.progress_percent = None;
        settled.error = None;
        settled.updated_at_ms = crate::clock::system_now_ms();
        self.save_settled_card(&settled);
        Ok(settled)
    }

    /// Stops every picture still being made in a chat (used before
    /// the chat is deleted, so nothing late can land in it).
    pub fn cancel_workspace_pictures(&self, workspace_id: &str) -> Result<(), String> {
        for card in self
            .store
            .list_image_cards(workspace_id)
            .map_err(|e| e.to_string())?
        {
            if card.state == "creating" {
                self.cancel_image_card(workspace_id, &card.id)?;
            }
        }
        Ok(())
    }

    /// Registers a fresh cancel flag for the run about to work on a
    /// card, replacing any earlier run's flag.
    fn start_picture_run(&self, card_id: &str) {
        self.picture_runs
            .lock()
            .expect("picture runs poisoned")
            .insert(card_id.to_string(), Arc::new(AtomicBool::new(false)));
    }

    /// The registered run for a card, released when it is dropped.
    fn picture_run(&self, card_id: &str) -> PictureRun {
        let cancelled = self
            .picture_runs
            .lock()
            .expect("picture runs poisoned")
            .entry(card_id.to_string())
            .or_default()
            .clone();
        PictureRun {
            registry: self.picture_runs.clone(),
            card_id: card_id.to_string(),
            cancelled,
        }
    }

    /// Runs a card write only while its picture is still wanted.
    /// Checked and written under the lock [`Self::cancel_image_card`]
    /// takes, so a cancel lands wholly before or wholly after the
    /// write and can never be overwritten by it.
    fn while_wanted<T>(&self, run: &PictureRun, write: impl FnOnce() -> T) -> Result<T, String> {
        let _guard = self.picture_runs.lock().expect("picture runs poisoned");
        if run.is_cancelled() {
            return Err(CANCELLED_PICTURE_MESSAGE.to_string());
        }
        Ok(write())
    }

    /// Runs the Artist + image-service leg for a begun card and
    /// delivers exactly one `card_moved` on success.
    pub async fn complete_reference_image(
        &self,
        card: &ImageCard,
        brief_prompt_text: &str,
        client: &dyn ImageService,
        sink: &DeliverySink,
    ) -> Result<ImageCard, String> {
        let run = self.picture_run(&card.id);
        self.run_image_generation(
            card,
            brief_prompt_text,
            &ImageEditContext::default(),
            client,
            &run,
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
        client: &dyn ImageService,
        sink: &DeliverySink,
    ) -> Result<ImageCard, String> {
        // The caller has already published CardStarted, so every
        // failure from here on must settle the card through the
        // terminal failure path (the earlier version stays put) —
        // never a bare `?` that leaves the card creating forever.
        let run = self.picture_run(&card.id);
        let region = match region.validated() {
            Ok(region) => region,
            Err(error) => return Err(self.fail_image_card_delivery(card, error, &run, sink)),
        };
        let supported = tokio::select! {
            biased;
            _ = wait_for_cancel(&run.cancelled) => Err(CANCELLED_PICTURE_MESSAGE.to_string()),
            supported = client.region_edit_supported() => supported,
        };
        let localized_supported = match supported {
            Ok(supported) => supported,
            Err(error) => return Err(self.fail_image_card_delivery(card, error, &run, sink)),
        };
        let context = ImageEditContext {
            parent_version_id: Some(parent_version_id.to_string()),
            region: Some(region),
            comment: comment.to_string(),
            localized_supported,
        };
        self.run_image_generation(card, comment, &context, client, &run, sink)
            .await
    }

    async fn run_image_generation(
        &self,
        card: &ImageCard,
        request_text: &str,
        edit: &ImageEditContext,
        client: &dyn ImageService,
        run: &PictureRun,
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

        // Artist builds the detailed prompt through the scheduler; the
        // card shows each internal stage ("Curating the prompt", and
        // "Refining the prompt" when a repair is needed).
        let on_stage = self.card_stage_callback(card, run, sink);
        let artist_prompt = match self
            .artist_prompt(card, request_text, edit, &run.cancelled, &on_stage)
            .await
        {
            Ok(prompt) => prompt,
            Err(error) => return Err(self.fail_image_card_delivery(card, error, run, sink)),
        };

        let creating_stage = if edit.is_revision() {
            "Creating revised reference picture"
        } else {
            "Creating reference image"
        };
        let mut current = card.clone();
        current.prompt = artist_prompt.clone();
        current.state = "creating".to_string();
        current.stage = creating_stage.to_string();
        current.error = None;
        current.updated_at_ms = crate::clock::system_now_ms();
        self.while_wanted(run, || {
            let _ = self.store.upsert_image_card(&current);
        })?;
        // The prompt is ready: the picture service takes over now.
        on_stage(creating_stage);

        // Source image bytes for a revision (exact parent version).
        // Every failure from here on — parent reads, generation,
        // blob/version/card persistence — reaches the one terminal
        // handler below (mark failed + one error event), never a
        // bare `?` that would strand the card in "creating".
        let source_image: Option<String> = match (|| -> Result<Option<String>, String> {
            match &edit.parent_version_id {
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
                    Ok(Some(
                        base64::engine::general_purpose::STANDARD.encode(bytes),
                    ))
                }
                None => Ok(None),
            }
        })() {
            Ok(source) => source,
            Err(error) => {
                let message = self.fail_image_card_delivery(card, error, run, sink);
                return Err(message);
            }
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
        // A revision reuses the same card (it relocates in place),
        // so it needs its own remote job id — resubmitting the
        // card's id would collide with the earlier picture job at
        // the service. `card.id` still identifies the card for
        // every delivery event and the stored card row below.
        // The initial generation keeps the card id as its remote id.
        let remote_id = if edit.is_revision() {
            uuid::Uuid::new_v4().to_string()
        } else {
            card.id.clone()
        };
        let images = source_image.map(|i| vec![i]).unwrap_or_default();

        let seen_percent: Arc<Mutex<Option<i64>>> = Arc::new(Mutex::new(None));
        let progress_delivery = self.delivery.clone();
        let progress_emit_locks = self.emit_locks.clone();
        let progress_card = card.clone();
        let progress_sink: DeliverySink = sink.clone();
        let seen_for_progress = seen_percent.clone();
        let progress_cancelled = run.cancelled.clone();
        let progress: ProgressCallback =
            Arc::new(move |p: crate::tools::stub::GenerationProgress| {
                if progress_cancelled.load(Ordering::SeqCst) {
                    return;
                }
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
                // Same per-conversation emit serialization as feed().
                let progress_lock =
                    emit_lock_for(&progress_emit_locks, &progress_card.workspace_id);
                let _emit_guard = progress_lock.lock().expect("emit lock poisoned");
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
        let outcome = client
            .generate_image(
                &remote_id,
                &artist_prompt,
                &images,
                params,
                &run.cancelled,
                &progress,
            )
            .await;

        match outcome {
            Ok(bytes) => {
                // Persistence errors (blob write, asset/version
                // creation, card save) go through the same terminal
                // handler as generation failures: the card settles
                // failed with its previous version preserved, and
                // CardMoved is emitted only after the version+card
                // transaction below commits. A picture cancelled in the
                // meantime is dropped here: nothing is stored.
                let persisted: Result<ImageCard, String> = self
                    .while_wanted(run, || {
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
                        let new_version = NewVersion {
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
                        };
                        current.asset_id = Some(asset_id);
                        // The version id is known before the atomic
                        // write, so the card update carries it; both
                        // rows commit together or neither does.
                        current.version_id = Some(new_version.id.clone());
                        current.state = "ready".to_string();
                        current.stage = "Reference image ready".to_string();
                        current.progress_percent = *seen_percent.lock().expect("lock");
                        current.updated_at_ms = crate::clock::system_now_ms();
                        // One writer transaction: a failed card update
                        // cannot leave the version visible in history.
                        self.store
                            .persist_image_version_and_card(new_version, &current)
                            .map_err(|e| e.to_string())?;
                        Ok(current.clone())
                    })
                    .and_then(|saved| saved);
                match persisted {
                    Ok(current) => {
                        // Exactly one move: the same card relocates and reveals.
                        self.deliver_event(
                            DeliveryEvent::for_card(
                                &conversation_id,
                                &card.id,
                                DeliveryKind::CardMoved {
                                    version_id: current.version_id.clone(),
                                },
                            ),
                            sink,
                        );
                        Ok(current)
                    }
                    Err(error) => {
                        let message = self.fail_image_card_delivery(card, error, run, sink);
                        Err(message)
                    }
                }
            }
            Err(error) => {
                let _ = self.fail_image_card_delivery(card, error.to_string(), run, sink);
                Err("that picture could not be made just now".to_string())
            }
        }
    }

    async fn artist_prompt(
        &self,
        card: &ImageCard,
        request_text: &str,
        edit: &ImageEditContext,
        cancelled: &AtomicBool,
        on_stage: &StageCallback,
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
        if !self
            .scheduler
            .wait_turn_cancellable(&ticket, cancelled)
            .await
        {
            return Err(CANCELLED_PICTURE_MESSAGE.to_string());
        }
        // The prompt is written and checked internally: the user only
        // sees the stage, never the draft prompt or its repair.
        on_stage("Curating the prompt");
        // A cancel drops the model call, so the shared chat model is
        // free for the next message right away. The request was sent,
        // so its tokens still count below.
        let parsed: Result<ArtistOutput, String> = tokio::select! {
            biased;
            _ = wait_for_cancel(cancelled) => Err(CANCELLED_PICTURE_MESSAGE.to_string()),
            parsed = structured_call_with_retry(&provider, &messages, parse_artist_output, || {
                on_stage("Refining the prompt")
            }) => parsed,
        };
        self.scheduler.finish(&ticket, estimated);
        self.record_llm_tokens(&card.workspace_id, Some(&card.id), estimated);
        let output = parsed?;
        Ok(output.image_prompt)
    }

    /// A stage callback that updates one picture card's stage in
    /// place (progress-like delivery, so it is shown even while a
    /// chat reply is still streaming).
    fn card_stage_callback(
        &self,
        card: &ImageCard,
        run: &PictureRun,
        sink: &DeliverySink,
    ) -> StageCallback {
        let cancelled = run.cancelled.clone();
        let delivery = self.delivery.clone();
        let emit_locks = self.emit_locks.clone();
        let sink = sink.clone();
        let workspace_id = card.workspace_id.clone();
        let card_id = card.id.clone();
        Arc::new(move |stage: &str| {
            if cancelled.load(Ordering::SeqCst) {
                return;
            }
            emit_progress_event(
                &delivery,
                &emit_locks,
                &sink,
                DeliveryEvent::for_card(
                    &workspace_id,
                    &card_id,
                    DeliveryKind::Progress {
                        stage: stage.to_string(),
                        percent: None,
                    },
                ),
            );
        })
    }

    /// Terminal failure for a card whose start was already
    /// published: settle the stored card as failed (its current
    /// version is preserved) and deliver exactly one error event.
    /// Returns the message for the caller to propagate. A picture the
    /// user cancelled is already settled: nothing is written or shown.
    fn fail_image_card_delivery(
        &self,
        card: &ImageCard,
        message: String,
        run: &PictureRun,
        sink: &DeliverySink,
    ) -> String {
        // Settle from the stored row (not the caller's copy, which
        // may predate the current version) so the earlier ready
        // version and its asset link survive the failure.
        let failed = self.while_wanted(run, || {
            let base = self
                .store
                .get_image_card(&card.id)
                .ok()
                .flatten()
                .unwrap_or_else(|| card.clone());
            self.fail_image_card(&base, &message)
        });
        if let Err(cancelled) = failed {
            return cancelled;
        }
        self.deliver_event(
            DeliveryEvent::for_card(
                &card.workspace_id,
                &card.id,
                DeliveryKind::Error {
                    message: message.clone(),
                },
            ),
            sink,
        );
        message
    }

    fn fail_image_card(&self, card: &ImageCard, message: &str) -> ImageCard {
        crate::diag::log(
            "picture",
            &format!("picture card {} could not be made: {message}", card.id),
        );
        let mut failed = card.clone();
        failed.state = "failed".to_string();
        failed.stage = "That picture could not be made".to_string();
        failed.error = Some(message.to_string());
        failed.updated_at_ms = crate::clock::system_now_ms();
        self.save_settled_card(&failed);
        failed
    }

    /// Saves a card's final state. If the store refuses the write it
    /// is kept and saved again on the next card read, so a card never
    /// stays "creating" with nobody working on it.
    fn save_settled_card(&self, card: &ImageCard) {
        if let Err(error) = self.store.upsert_image_card(card) {
            crate::diag::log(
                "picture",
                &format!("picture card {} result not saved yet: {error}", card.id),
            );
            self.unsaved_failures
                .lock()
                .expect("unsaved failures lock")
                .insert(card.id.clone(), card.clone());
        }
    }

    /// Saves again any picture-card failure the store refused
    /// earlier. A card that changed since (a newer write landed) is
    /// left as it is, decided inside the store write itself. Called
    /// before cards are read.
    pub fn save_pending_card_failures(&self) {
        let pending: Vec<ImageCard> = self
            .unsaved_failures
            .lock()
            .expect("unsaved failures lock")
            .values()
            .cloned()
            .collect();
        for failed in pending {
            // Checked and written in one store step: a newer write
            // (a revision begun meanwhile) is never overwritten.
            if self.store.upsert_image_card_unless_newer(&failed).is_ok() {
                self.unsaved_failures
                    .lock()
                    .expect("unsaved failures lock")
                    .remove(&failed.id);
            }
        }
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

    /// The explicit-confirmation path, local half: freezes the brief
    /// and checks the approved picture, then creates the durable job
    /// row and claims it. No network or model call happens here, so
    /// the caller can show the job card at once and run
    /// [`Self::prepare_started`] behind it.
    pub fn begin_generation(
        &self,
        workspace_id: &str,
        approved_image_version_id: Option<&str>,
        engine: &JobEngine,
    ) -> Result<ConfirmOutcome, String> {
        // One generation at a time per chat: a second click (or a
        // retried request) must never start a second run. Held until
        // this one is registered, so two requests cannot both pass. A
        // cancelled job counts as over while its run winds down.
        let mut active = self
            .active_generations
            .lock()
            .expect("active generations poisoned");
        let busy = match active.get(workspace_id) {
            Some(job_id) => self
                .store
                .list_jobs_by_workspace(workspace_id)
                .map_err(|e| e.to_string())?
                .iter()
                .any(|job| &job.id == job_id && job.status == "running"),
            None => false,
        };
        if busy {
            return Ok(ConfirmOutcome::AlreadyRunning {
                message: "A model is already being made in this chat. Wait for it to \
                          finish, or cancel it, before starting another."
                    .to_string(),
            });
        }
        let frozen = match self.freeze_confirmation(workspace_id, approved_image_version_id)? {
            Confirmation::Ready(frozen) => frozen,
            Confirmation::Refused(outcome) => return Ok(outcome),
        };
        // The job row carries the frozen brief from the start (a
        // later chat edit never reaches it); prompt and path are
        // filled in by the version row once Creator has answered.
        let base_params = serde_json::json!({
            "brief": frozen.frozen_brief,
            "approvedImageVersionId": frozen.approved_image_version_id,
            "preparing": true,
        });
        let job = engine
            .submit(
                workspace_id,
                "generate",
                &base_params.to_string(),
                frozen.approved_image_version_id.as_deref(),
            )
            .map_err(|e| e.to_string())?;
        let claim = engine
            .claim(&job.id, 1_800_000)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| "the generation job could not start".to_string())?;
        active.insert(workspace_id.to_string(), job.id.clone());
        Ok(ConfirmOutcome::Started(Box::new(StartedGeneration {
            _active: Arc::new(ActiveGeneration {
                registry: self.active_generations.clone(),
                workspace_id: workspace_id.to_string(),
                job_id: job.id.clone(),
            }),
            job_id: job.id,
            lease_token: claim.lease_token,
            workspace_id: workspace_id.to_string(),
            frozen_brief: frozen.frozen_brief,
            approved_image_version_id: frozen.approved_image_version_id,
            approved_image_bytes: frozen.approved_image_bytes,
        })))
    }

    /// The second half of confirmation for a job [`Self::begin_generation`]
    /// already created: routes by the service's real capabilities and
    /// asks Creator (through the scheduler) for the detailed prompt.
    pub async fn prepare_started(
        &self,
        started: &StartedGeneration,
        capabilities: &ServiceCapabilities,
        on_stage: &StageCallback,
    ) -> Result<ConfirmOutcome, String> {
        let frozen = FrozenConfirmation {
            workspace_id: started.workspace_id.clone(),
            frozen_brief: started.frozen_brief.clone(),
            approved_image_version_id: started.approved_image_version_id.clone(),
            approved_image_bytes: started.approved_image_bytes.clone(),
        };
        self.prepare_from_frozen(frozen, capabilities, on_stage)
            .await
    }

    /// Settles a generation that failed before any attempt (service
    /// unreachable, service cannot make GLB models, missing approved
    /// picture…): the job is marked failed unless it was already
    /// cancelled, and one plain error reaches its card.
    pub fn fail_started_generation(
        &self,
        started: &StartedGeneration,
        engine: &JobEngine,
        message: &str,
        sink: &DeliverySink,
    ) {
        let _ = engine.fail(&started.job_id, &started.lease_token, message, false);
        self.deliver_event(
            DeliveryEvent::for_job(
                &started.workspace_id,
                &started.job_id,
                DeliveryKind::Error {
                    message: message.to_string(),
                },
            ),
            sink,
        );
    }

    /// The explicit-confirmation path in one call: freezes the brief,
    /// asks Creator for the detailed prompt, and selects the path by
    /// capability. Starts no job itself — the caller runs
    /// [`Self::execute_generation`] in the background.
    pub async fn prepare_generation(
        &self,
        workspace_id: &str,
        approved_image_version_id: Option<&str>,
        capabilities: Option<&ServiceCapabilities>,
    ) -> Result<ConfirmOutcome, String> {
        let frozen = match self.freeze_confirmation(workspace_id, approved_image_version_id)? {
            Confirmation::Ready(frozen) => frozen,
            Confirmation::Refused(outcome) => return Ok(outcome),
        };
        let Some(capabilities) = capabilities else {
            return Ok(ConfirmOutcome::MissingService {
                message: MISSING_3D_SERVICE_MESSAGE.to_string(),
            });
        };
        self.prepare_from_frozen(frozen, capabilities, &no_stage())
            .await
    }

    /// Local-only checks shared by both confirmation paths: the brief
    /// exists (frozen copy) and, when an approved picture is named,
    /// it really is an approved picture in this workspace.
    fn freeze_confirmation(
        &self,
        workspace_id: &str,
        approved_image_version_id: Option<&str>,
    ) -> Result<Confirmation, String> {
        let Some(brief) = load_brief(&self.store, workspace_id)? else {
            return Ok(Confirmation::Refused(ConfirmOutcome::MissingBrief {
                message: "Tell me a little more about what you'd like to make first, \
                          and I'll put together a short brief for you to check."
                    .to_string(),
            }));
        };
        let frozen_brief = brief.frozen();

        // An approved image may only be handed over when it really
        // is approved, in this workspace, and a picture.
        let mut approved_bytes: Option<Vec<u8>> = None;
        if let Some(version_id) = approved_image_version_id {
            let version = self
                .store
                .get_version(version_id)
                .map_err(|e| e.to_string())?;
            let Some(version) = version else {
                return Ok(Confirmation::Refused(ConfirmOutcome::NeedsApproval {
                    message: "That picture version no longer exists. \
                              Approve a picture first, then make the model."
                        .to_string(),
                }));
            };
            let approved = self
                .store
                .is_image_approved(version_id)
                .map_err(|e| e.to_string())?;
            if version.workspace_id != workspace_id || version.kind != "image" || !approved {
                return Ok(Confirmation::Refused(ConfirmOutcome::NeedsApproval {
                    message: "Creator can only receive a picture version you have \
                              approved. Open the picture and press Approve first."
                        .to_string(),
                }));
            }
            approved_bytes = Some(
                self.store
                    .read_blob(&version.blob_hash)
                    .map_err(|e| e.to_string())?,
            );
        }
        Ok(Confirmation::Ready(FrozenConfirmation {
            workspace_id: workspace_id.to_string(),
            frozen_brief,
            approved_image_version_id: approved_image_version_id.map(str::to_string),
            approved_image_bytes: approved_bytes,
        }))
    }

    /// Capability-dependent half of confirmation: routing plus the
    /// Creator prompt (scheduler, Creator priority; falls back to the
    /// brief's own words when the model cannot answer).
    async fn prepare_from_frozen(
        &self,
        frozen: FrozenConfirmation,
        capabilities: &ServiceCapabilities,
        on_stage: &StageCallback,
    ) -> Result<ConfirmOutcome, String> {
        let path = match select_generation_path(capabilities, frozen.approved_image_bytes.is_some())
        {
            Ok(path) => path,
            Err(message) => {
                if message.contains("reference picture") {
                    return Ok(ConfirmOutcome::NeedsReferenceImage { message });
                }
                return Ok(ConfirmOutcome::MissingService { message });
            }
        };

        // Creator builds the prompt (scheduler, Creator priority); the
        // job card shows "Curating the prompt" / "Refining the prompt".
        let prompt = match self
            .creator_prompt(&frozen.frozen_brief, capabilities, path, on_stage)
            .await
        {
            Ok(prompt) => prompt,
            Err(_) => prompt_from_brief(&frozen.frozen_brief),
        };

        let (approved_id, image_base64) = match path {
            GenerationPath::TextTo3d => (None, None),
            GenerationPath::ImageRequired => {
                let bytes = frozen.approved_image_bytes.expect("checked by routing");
                (
                    frozen.approved_image_version_id,
                    Some(base64::engine::general_purpose::STANDARD.encode(bytes)),
                )
            }
        };

        Ok(ConfirmOutcome::Prepared(Box::new(PreparedGeneration {
            workspace_id: frozen.workspace_id,
            frozen_brief: frozen.frozen_brief,
            prompt,
            supports_edit: capabilities.supports_edit,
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
        on_stage: &StageCallback,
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
        // Written and checked internally; the user only sees the stage.
        on_stage("Curating the prompt");
        let parsed: Result<CreatorOutput, String> =
            structured_call_with_retry(&provider, &messages, parse_creator_output, || {
                on_stage("Refining the prompt")
            })
            .await;
        self.scheduler.finish(&ticket, estimated);
        let output = parsed?;
        Ok(output.prompt)
    }

    /// Executes a prepared generation as a durable job: one
    /// attempt, no Creator review. Kept for callers and tests that
    /// run without a chat model; the app uses
    /// [`Self::execute_generation_reviewed`].
    pub async fn execute_generation(
        &self,
        prepared: &PreparedGeneration,
        engine: &JobEngine,
        backend: &dyn ModelBackend,
        cancelled: &Arc<AtomicBool>,
        cancel_registry: Option<crate::tools::CancelRegistry>,
        sink: &DeliverySink,
    ) -> Result<ExecutedGeneration, String> {
        self.execute_generation_reviewed(
            prepared,
            engine,
            backend,
            cancelled,
            cancel_registry,
            sink,
            None,
            None,
        )
        .await
    }

    /// Builds the production Creator reviewer when a chat model is
    /// configured, else `None` (the single-attempt path then runs).
    pub fn available_reviewer(&self) -> Option<Arc<dyn Reviewer>> {
        self.provider().map(|(provider, _model)| {
            Arc::new(CreatorReviewer {
                provider,
                scheduler: self.scheduler.clone(),
                store: self.store.clone(),
            }) as Arc<dyn Reviewer>
        })
    }

    /// Runs a prepared generation as one durable job with the
    /// Milestone 4 review loop inside it: at most three generation
    /// attempts under the job's lease, each valid candidate
    /// rendered to six temporary views and reviewed by Creator
    /// (scheduler Creator priority; stage names only reach the
    /// images or internal prompts in the transcript). An exact
    /// match stops immediately; otherwise the closest valid
    /// candidate is delivered with plain wording about any
    /// mismatch. Temporary images are deleted on delivery, cancel
    /// and failure alike (the guard drops on every return path).
    #[allow(clippy::too_many_arguments)]
    pub async fn execute_generation_reviewed(
        &self,
        prepared: &PreparedGeneration,
        engine: &JobEngine,
        backend: &dyn ModelBackend,
        cancelled: &Arc<AtomicBool>,
        cancel_registry: Option<crate::tools::CancelRegistry>,
        sink: &DeliverySink,
        reviewer: Option<Arc<dyn Reviewer>>,
        renderer: Option<Arc<dyn ViewRenderer>>,
    ) -> Result<ExecutedGeneration, String> {
        let workspace_id = prepared.workspace_id.clone();
        let base_params = generation_base_params(prepared);
        let job = engine
            .submit(
                &workspace_id,
                "generate",
                &base_params.to_string(),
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

        self.run_generation_reviewed(
            prepared,
            engine,
            &job.id,
            &claim.lease_token,
            backend,
            cancelled,
            sink,
            reviewer,
            renderer,
        )
        .await
    }

    /// Runs an already-claimed generation job (its `JobStarted` card
    /// is already on screen — the app publishes it right after
    /// [`Self::begin_generation`]). The caller owns the cancel-flag
    /// registration for the job's lifetime.
    #[allow(clippy::too_many_arguments)]
    pub async fn run_generation_reviewed(
        &self,
        prepared: &PreparedGeneration,
        engine: &JobEngine,
        job_id: &str,
        lease_token: &str,
        backend: &dyn ModelBackend,
        cancelled: &Arc<AtomicBool>,
        sink: &DeliverySink,
        reviewer: Option<Arc<dyn Reviewer>>,
        renderer: Option<Arc<dyn ViewRenderer>>,
    ) -> Result<ExecutedGeneration, String> {
        let job_id = job_id.to_string();
        let lease_token = lease_token.to_string();
        let workspace_id = prepared.workspace_id.clone();
        let brief = prepared.frozen_brief.clone();
        let base_params = generation_base_params(prepared);

        let progress_sink: DeliverySink = sink.clone();
        let progress_delivery = self.delivery.clone();
        let progress_emit_locks = self.emit_locks.clone();
        let progress_job = job_id.clone();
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
                // Same per-conversation emit serialization as feed().
                let progress_lock = emit_lock_for(&progress_emit_locks, &progress_workspace);
                let _emit_guard = progress_lock.lock().expect("emit lock poisoned");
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

        // Temporary review images for this run (reviewed path only).
        // The guard's Drop deletes them on every exit path.
        let temp_dir = if reviewer.is_some() {
            match ReviewTempDir::create(self.store.root(), &job_id) {
                Ok(dir) => Some(dir),
                Err(error) => {
                    let _ = engine.fail(&job_id, &lease_token, &error, false);
                    self.deliver_event(
                        DeliveryEvent::for_job(
                            &workspace_id,
                            &job_id,
                            DeliveryKind::Error {
                                message: error.clone(),
                            },
                        ),
                        sink,
                    );
                    return Err(error);
                }
            }
        } else {
            None
        };
        let renderer: Option<Arc<dyn ViewRenderer>> =
            if reviewer.is_some() {
                Some(renderer.unwrap_or_else(|| {
                    Arc::new(WgpuViewRenderer::default()) as Arc<dyn ViewRenderer>
                }))
            } else {
                None
            };

        // The approved reference as a data URL for the reviewer
        // (image path only; the exact approved version, re-read
        // from the store here, never a chat-supplied substitute).
        let approved_ref_data_url: Option<String> = prepared
            .approved_image_version_id
            .as_ref()
            .and_then(|version_id| {
                let version = self.store.get_version(version_id).ok().flatten()?;
                let bytes = self.store.read_blob(&version.blob_hash).ok()?;
                Some(format!(
                    "data:{};base64,{}",
                    version.mime,
                    base64::engine::general_purpose::STANDARD.encode(bytes)
                ))
            });

        let asset_name = if brief.title.trim().is_empty() {
            "Model".to_string()
        } else {
            brief.title.trim().to_string()
        };
        let use_image = matches!(prepared.path, GenerationPath::ImageRequired);
        let mut asset_id: Option<String> = None;
        let mut candidates: Vec<CandidateRecord> = Vec::new();
        // The candidate whose exact verdict stopped the loop, when
        // one did: it, not the closest-by-rank, is delivered then.
        let mut exact_candidate: Option<CandidateRecord> = None;
        let mut invalid_attempts = 0usize;
        let mut submissions = 0usize;
        let mut current_prompt: Option<String> = if use_image {
            None
        } else {
            Some(prepared.prompt.clone())
        };
        let mut extra_params = serde_json::json!({});

        for attempt in 1..=MAX_ATTEMPTS {
            if cancelled.load(Ordering::SeqCst) {
                let _ = engine.cancel(&job_id);
                self.deliver_event(
                    DeliveryEvent::for_job(
                        &workspace_id,
                        &job_id,
                        DeliveryKind::Error {
                            message: CANCELLED_GENERATION_MESSAGE.to_string(),
                        },
                    ),
                    sink,
                );
                return Err(CANCELLED_GENERATION_MESSAGE.to_string());
            }
            if !engine.heartbeat(&job_id, &lease_token, 1_800_000) {
                self.deliver_event(
                    DeliveryEvent::for_job(
                        &workspace_id,
                        &job_id,
                        DeliveryKind::Error {
                            message: CANCELLED_GENERATION_MESSAGE.to_string(),
                        },
                    ),
                    sink,
                );
                return Err(CANCELLED_GENERATION_MESSAGE.to_string());
            }
            submissions += 1;

            // Attempt 1 keeps the durable job id as its external id
            // (the crash-recovery resolve-by-id anchor); retries
            // get their own ids, so a retry can never be mistaken
            // for a resubmission of the first attempt.
            let external_id = if attempt == 1 {
                job_id.clone()
            } else {
                format!("{}-attempt-{attempt}", job_id)
            };
            let engine_for_hook = engine.clone();
            let job_for_hook = job_id.clone();
            let token_for_hook = lease_token.clone();
            let ext_for_hook = external_id.clone();
            let unknown_fired = Arc::new(AtomicBool::new(false));
            let unknown_fired_in_hook = unknown_fired.clone();
            let on_unknown: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
                unknown_fired_in_hook.store(true, Ordering::SeqCst);
                let _ = engine_for_hook.mark_submission_unknown(
                    &job_for_hook,
                    &token_for_hook,
                    Some(&ext_for_hook),
                );
            });

            let mut params = base_params.clone();
            if let Some(object) = params.as_object_mut() {
                if let Some(extra) = extra_params.as_object() {
                    for (key, value) in extra {
                        object.insert(key.clone(), value.clone());
                    }
                }
                object.insert("attempt".to_string(), serde_json::json!(attempt));
            }
            let prompt_arg = if use_image {
                None
            } else {
                current_prompt.clone()
            };
            // Lease watchdog: each backend poll renews this job's
            // lease; once heartbeat fails the backend stops polling
            // (and cancels remotely) instead of waiting for a result
            // this worker can no longer commit.
            let lease_engine = engine.clone();
            let lease_job_id = job_id.clone();
            let lease_job_token = lease_token.clone();
            let lease_check: Arc<dyn Fn() -> bool + Send + Sync> = Arc::new(move || {
                lease_engine.heartbeat(&lease_job_id, &lease_job_token, 1_800_000)
            });
            // Persist the submission-in-flight marker BEFORE the
            // remote POST: a crash after sending but before any
            // reply then recovers as NeedsRecovery (never blindly
            // resubmitted), while jobs that never began submission
            // stay eligible for requeue. If the marker write fails,
            // do not send at all. The marker clears on a known
            // outcome below (and at job completion on success).
            let outcome =
                match engine.mark_submission_unknown(&job_id, &lease_token, Some(&external_id)) {
                    Ok(_) => {
                        backend
                            .generate_model(
                                prompt_arg,
                                prepared.image_base64.clone(),
                                &external_id,
                                params.clone(),
                                cancelled,
                                &progress,
                                &on_unknown,
                                &lease_check,
                            )
                            .await
                    }
                    Err(error) => Err(format!(
                        "Molly couldn't record the service request before sending it: {error}"
                    )),
                };
            let bytes = match outcome {
                Ok(bytes) => bytes,
                Err(message) => {
                    if cancelled.load(Ordering::SeqCst) {
                        let _ = engine.cancel(&job_id);
                        self.deliver_event(
                            DeliveryEvent::for_job(
                                &workspace_id,
                                &job_id,
                                DeliveryKind::Error {
                                    message: CANCELLED_GENERATION_MESSAGE.to_string(),
                                },
                            ),
                            sink,
                        );
                        return Err(CANCELLED_GENERATION_MESSAGE.to_string());
                    }
                    if unknown_fired.load(Ordering::SeqCst) {
                        // Unresolved remote ownership after acceptance:
                        // keep the submission marker and do NOT settle
                        // the job terminally (no fail, no earlier-candidate
                        // completion). Deliver the user-visible result and
                        // leave the job Running: lease expiry moves it to
                        // NeedsRecovery with the marker intact, so an
                        // operator can reconcile the accepted attempt.
                        // This separates remote ownership from the local
                        // result until a terminal outcome or explicit
                        // reconciliation.
                        self.deliver_event(
                            DeliveryEvent::for_job(
                                &workspace_id,
                                &job_id,
                                DeliveryKind::Error {
                                    message: message.clone(),
                                },
                            ),
                            sink,
                        );
                        return Err(message);
                    }
                    // Known outcome: clear the pre-submission marker so
                    // recovery may requeue.
                    let _ = engine.clear_submission_unknown(&job_id, &lease_token);
                    if candidates.is_empty() {
                        let _ = engine.fail(&job_id, &lease_token, &message, false);
                        self.deliver_event(
                            DeliveryEvent::for_job(
                                &workspace_id,
                                &job_id,
                                DeliveryKind::Error {
                                    message: message.clone(),
                                },
                            ),
                            sink,
                        );
                        return Err(message);
                    }
                    // A later attempt failed at the service but an
                    // earlier valid candidate exists: deliver it.
                    break;
                }
            };

            // Discard late results after a cancel or lease loss:
            // the heartbeat check is the lease validation, and a
            // cancelled job can never appear as a success.
            if cancelled.load(Ordering::SeqCst)
                || !engine.heartbeat(&job_id, &lease_token, 1_800_000)
            {
                if cancelled.load(Ordering::SeqCst) {
                    let _ = engine.cancel(&job_id);
                }
                self.deliver_event(
                    DeliveryEvent::for_job(
                        &workspace_id,
                        &job_id,
                        DeliveryKind::Error {
                            message: CANCELLED_GENERATION_MESSAGE.to_string(),
                        },
                    ),
                    sink,
                );
                return Err(CANCELLED_GENERATION_MESSAGE.to_string());
            }

            let traits = match validate_candidate(&bytes) {
                Ok(traits) => traits,
                Err(reason) => {
                    invalid_attempts += 1;
                    if reviewer.is_none() {
                        let message = format!(
                            "that service sent back a model Molly could not read: {reason}"
                        );
                        let _ = engine.fail(&job_id, &lease_token, &message, false);
                        self.deliver_event(
                            DeliveryEvent::for_job(
                                &workspace_id,
                                &job_id,
                                DeliveryKind::Error {
                                    message: message.clone(),
                                },
                            ),
                            sink,
                        );
                        return Err(message);
                    }
                    eprintln!(
                        "review loop: attempt {attempt} produced an unusable model: {reason}"
                    );
                    continue;
                }
            };

            // Persist the candidate as a new immutable version.
            // The asset is created once per run; later candidates
            // are versions of it, chained to their predecessor.
            // A persistence failure fails the job here (with or
            // without a reviewer): the job is recorded failed, the
            // terminal error is delivered, the original error is
            // reported, and anything written before the failure is
            // reconciled: a just-created (still empty) asset row is
            // deleted. A blob stored before a failed version insert
            // stays — blobs are immutable and content-addressed, so
            // it is deduplicated, reusable, and referenced by no
            // version.
            let mut created_asset_id: Option<String> = None;
            let persist_result: Result<AssetVersion, String> = (|| {
                let asset_id_value = match &asset_id {
                    Some(id) => id.clone(),
                    None => {
                        let asset = self
                            .store
                            .create_asset(&workspace_id, &asset_name)
                            .map_err(|e| e.to_string())?;
                        created_asset_id = Some(asset.id.clone());
                        asset_id = Some(asset.id.clone());
                        asset.id
                    }
                };
                let hash = self.store.store_blob(&bytes).map_err(|e| e.to_string())?;
                let parent_version_id = candidates.last().map(|c| c.version_id.clone());
                self.store
                    .create_version(NewVersion {
                        id: uuid::Uuid::new_v4().to_string(),
                        asset_id: asset_id_value,
                        workspace_id: workspace_id.clone(),
                        parent_version_id,
                        blob_hash: hash,
                        kind: "glb".to_string(),
                        mime: "model/gltf-binary".to_string(),
                        tool_id: "generate".to_string(),
                        job_id: Some(job_id.clone()),
                        params_json: params.to_string(),
                        traits,
                        byte_len: bytes.len() as i64,
                        created_at_ms: crate::clock::system_now_ms(),
                    })
                    .map_err(|e| e.to_string())
            })();
            let version = match persist_result {
                Ok(version) => version,
                Err(error) => {
                    if let Some(id) = &created_asset_id {
                        let _ = self.store.delete_asset_if_empty(id);
                    }
                    let _ = engine.fail(&job_id, &lease_token, &error, false);
                    self.deliver_event(
                        DeliveryEvent::for_job(
                            &workspace_id,
                            &job_id,
                            DeliveryKind::Error {
                                message: error.clone(),
                            },
                        ),
                        sink,
                    );
                    return Err(error);
                }
            };

            let mut record = CandidateRecord {
                version_id: version.id.clone(),
                attempt,
                review: None,
            };
            if reviewer.is_none() {
                candidates.push(record);
                break;
            }

            let (review_outcome, render_failed) = self
                .review_candidate_step(
                    &job_id,
                    &workspace_id,
                    &brief,
                    &version,
                    renderer.as_ref().expect("renderer with reviewer"),
                    reviewer.as_ref().expect("reviewer"),
                    temp_dir.as_ref(),
                    approved_ref_data_url.as_deref(),
                    sink,
                    cancelled,
                )
                .await;
            // Cancelled while checking: stop now with the terminal
            // event instead of acting on the verdict (the step has
            // already cleared its temporary views).
            if cancelled.load(Ordering::SeqCst) {
                let _ = engine.cancel(&job_id);
                self.deliver_event(
                    DeliveryEvent::for_job(
                        &workspace_id,
                        &job_id,
                        DeliveryKind::Error {
                            message: CANCELLED_GENERATION_MESSAGE.to_string(),
                        },
                    ),
                    sink,
                );
                return Err(CANCELLED_GENERATION_MESSAGE.to_string());
            }
            record.review = review_outcome.clone();
            if matches!(&record.review, Some(review) if review.is_exact()) {
                exact_candidate = Some(record.clone());
            }
            let candidate_version_id = record.version_id.clone();
            candidates.push(record);

            if render_failed {
                // The checking step itself cannot run (for example
                // no GPU adapter): deliver the best valid candidate
                // unchecked rather than burning further attempts.
                break;
            }
            match decision_after(attempt, MAX_ATTEMPTS, review_outcome.as_ref()) {
                AttemptDecision::Deliver => break,
                AttemptDecision::RetryFix => {
                    let next = fix_request(
                        &prepared.prompt,
                        &brief,
                        review_outcome.as_ref().expect("fix needs a review"),
                        prepared.supports_edit,
                        &candidate_version_id,
                        use_image,
                    );
                    current_prompt = next.prompt;
                    extra_params = next.params;
                    self.deliver_event(
                        DeliveryEvent::for_job(
                            &workspace_id,
                            &job_id,
                            DeliveryKind::Progress {
                                stage: "Trying a refinement".to_string(),
                                percent: None,
                            },
                        ),
                        sink,
                    );
                }
                AttemptDecision::RetryRegenerate => {
                    let next = regenerate_request(&brief, review_outcome.as_ref(), use_image);
                    current_prompt = next.prompt;
                    extra_params = next.params;
                    self.deliver_event(
                        DeliveryEvent::for_job(
                            &workspace_id,
                            &job_id,
                            DeliveryKind::Progress {
                                stage: "Trying a fresh approach".to_string(),
                                percent: None,
                            },
                        ),
                        sink,
                    );
                }
            }
        }

        if cancelled.load(Ordering::SeqCst) {
            let _ = engine.cancel(&job_id);
            self.deliver_event(
                DeliveryEvent::for_job(
                    &workspace_id,
                    &job_id,
                    DeliveryKind::Error {
                        message: CANCELLED_GENERATION_MESSAGE.to_string(),
                    },
                ),
                sink,
            );
            return Err(CANCELLED_GENERATION_MESSAGE.to_string());
        }

        // An exact verdict stops the loop for that candidate; only
        // when no attempt was exact does closest-by-rank decide.
        let Some(selected) = exact_candidate.or_else(|| closest_candidate(&candidates).cloned())
        else {
            let message = if invalid_attempts > 0 {
                "None of the models that came back could be opened, so I haven't \
                 saved a finished model. Your brief is saved — please try Make it again."
                    .to_string()
            } else {
                "I couldn't make a model that could be opened and checked. \
                 Your brief is saved — please try Make it again."
                    .to_string()
            };
            let _ = engine.fail(&job_id, &lease_token, &message, false);
            self.deliver_event(
                DeliveryEvent::for_job(
                    &workspace_id,
                    &job_id,
                    DeliveryKind::Error {
                        message: message.clone(),
                    },
                ),
                sink,
            );
            return Err(message);
        };

        let message = final_message(&brief, &selected);
        if engine
            .complete(&job_id, &lease_token, Some(&selected.version_id))
            .is_err()
        {
            self.deliver_event(
                DeliveryEvent::for_job(
                    &workspace_id,
                    &job_id,
                    DeliveryKind::Error {
                        message: CANCELLED_GENERATION_MESSAGE.to_string(),
                    },
                ),
                sink,
            );
            return Err(CANCELLED_GENERATION_MESSAGE.to_string());
        }
        self.deliver_event(
            DeliveryEvent::for_job(
                &workspace_id,
                &job_id,
                DeliveryKind::Completed {
                    version_id: Some(selected.version_id.clone()),
                    opens_podium: true,
                    message: Some(message.clone()),
                },
            ),
            sink,
        );
        Ok(ExecutedGeneration {
            job_id: job_id.clone(),
            version_id: selected.version_id,
            message,
            attempts: submissions,
        })
    }

    /// One checking step: stage progress, render the six views
    /// into the temporary folder, review from the copies on disk,
    /// then delete the images. Returns the verdict (None =
    /// unreviewable) and whether rendering itself failed.
    #[allow(clippy::too_many_arguments)]
    async fn review_candidate_step(
        &self,
        job_id: &str,
        workspace_id: &str,
        brief: &Brief,
        version: &AssetVersion,
        renderer: &Arc<dyn ViewRenderer>,
        reviewer: &Arc<dyn Reviewer>,
        temp_dir: Option<&ReviewTempDir>,
        approved_ref_data_url: Option<&str>,
        sink: &DeliverySink,
        cancelled: &AtomicBool,
    ) -> (Option<ReviewOutcome>, bool) {
        self.deliver_event(
            DeliveryEvent::for_job(
                workspace_id,
                job_id,
                DeliveryKind::Progress {
                    stage: "Checking the result".to_string(),
                    percent: None,
                },
            ),
            sink,
        );
        let views = match renderer.render_views(&self.store, version).await {
            Ok(views) => views,
            Err(error) => {
                eprintln!("review loop: could not render views for checking: {error}");
                return (None, true);
            }
        };
        // Store the temporary images, then review from the copies
        // on disk (the files the cleanup rules actually govern).
        let views_for_review: Vec<(ReviewView, Vec<u8>)> = match temp_dir {
            Some(dir) => match dir.write_views(&views) {
                Ok(paths) => views
                    .iter()
                    .zip(paths.iter())
                    .map(|(view, path)| match std::fs::read(path) {
                        Ok(bytes) => (view.0, bytes),
                        Err(_) => view.clone(),
                    })
                    .collect(),
                Err(_) => views.clone(),
            },
            None => views.clone(),
        };
        // Race the reviewer against the job's cancellation flag:
        // the production reviewer stops itself (scheduler admission
        // and provider work both honour the flag, and its ticket
        // guard releases the ticket), and any reviewer that ignores
        // the flag is abandoned here by dropping its future — the
        // temporary views are cleared either way, promptly, without
        // waiting for the reviewer to return.
        let review_future = reviewer.review_candidate_cancellable(
            workspace_id,
            job_id,
            brief,
            &views_for_review,
            approved_ref_data_url,
            cancelled,
        );
        tokio::pin!(review_future);
        let outcome = loop {
            tokio::select! {
                biased;
                result = &mut review_future => break result.ok(),
                _ = tokio::time::sleep(Duration::from_millis(20)) => {
                    if cancelled.load(Ordering::SeqCst) {
                        break None;
                    }
                }
            }
        };
        if let Some(dir) = temp_dir {
            dir.clear_files();
        }
        (outcome, false)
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
        proposals: Arc<Mutex<Vec<BriefUpdate>>>,
    }

    impl Harness {
        /// Waits for the background proposal for the turn at `index`
        /// (0-based) and returns it.
        async fn proposal(&self, index: usize) -> BriefUpdate {
            let proposals = self.proposals.clone();
            wait_until("background proposal", || {
                proposals.lock().expect("proposals").len() > index
            })
            .await;
            let update = proposals.lock().expect("proposals")[index].clone();
            update
        }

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
        let sink = logging_sink(log.clone());
        let on_token: TokenSink = {
            let log = log.clone();
            Arc::new(move |token: String| {
                let entry = if token == REPLY_DONE_MARKER {
                    "reply_done".to_string()
                } else {
                    format!("token:{token}")
                };
                log.lock().expect("log").push(entry);
            })
        };
        let proposals: Arc<Mutex<Vec<BriefUpdate>>> = Arc::new(Mutex::new(Vec::new()));
        {
            let proposals = proposals.clone();
            let log = log.clone();
            core.set_proposal_sink(Arc::new(move |update: BriefUpdate| {
                log.lock().expect("log").push(format!(
                    "proposal:{}:turn={}:brief={}:rejected={}",
                    update.workspace_id,
                    update.turn,
                    update.brief.is_some(),
                    update.brief_rejected
                ));
                proposals.lock().expect("proposals").push(update);
            }));
        }
        let harness = Harness {
            core,
            workspace_id: workspace.id.clone(),
            store,
            root,
            log,
            proposals,
        };
        (harness, sink, on_token)
    }

    /// Test delivery sink: records every released event in the
    /// harness log (with stage text for started/progress events).
    fn logging_sink(log: Arc<Mutex<Vec<String>>>) -> DeliverySink {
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
                DeliveryKind::Progress { stage, .. } => format!(" stage={stage}"),
                DeliveryKind::JobStarted { stage } => format!(" stage={stage}"),
                DeliveryKind::CardStarted { stage, .. } => format!(" stage={stage}"),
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
    }

    /// Scripted provider for redaction/injection/action tests:
    /// queued replies in order, records every message it sees.
    #[derive(Clone)]
    struct ScriptedProvider {
        replies: Arc<Mutex<Vec<String>>>,
        seen: Arc<Mutex<Vec<String>>>,
    }

    #[async_trait]
    impl ChatStreamProvider for ScriptedProvider {
        async fn stream_reply(
            &self,
            messages: &[ChatMessage],
            tx: mpsc::Sender<String>,
        ) -> Result<(), String> {
            self.seen.lock().expect("seen").push(
                messages
                    .iter()
                    .map(|m| m.content.clone())
                    .collect::<Vec<_>>()
                    .join("\n---\n"),
            );
            let text = {
                let mut replies = self.replies.lock().expect("replies");
                if replies.is_empty() {
                    String::new()
                } else {
                    replies.remove(0)
                }
            };
            for token in crate::agents::chat_stream::FakeChatProvider::tokenize(&text) {
                tx.send(token).await.map_err(|_| "closed".to_string())?;
            }
            Ok(())
        }
    }

    #[allow(clippy::type_complexity)]
    fn make_scripted_harness(
        replies: Vec<&str>,
    ) -> (
        Harness,
        DeliverySink,
        TokenSink,
        Arc<Mutex<Vec<String>>>,
        Arc<Mutex<Vec<String>>>,
    ) {
        let replies = Arc::new(Mutex::new(
            replies.into_iter().map(str::to_string).collect::<Vec<_>>(),
        ));
        let seen: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let root = std::env::temp_dir().join(format!("molly-conv-script-{}", uuid::Uuid::new_v4()));
        let store = Store::open(root.clone()).expect("store");
        let workspace = store.create_workspace("Conv").expect("workspace");
        let manifests = crate::tools::builtin_registry(store.clone())
            .expect("registry")
            .manifests();
        let scheduler = Arc::new(LlmScheduler::new(TokenBudget::default()));
        let factory: ProviderFactory = {
            let replies = replies.clone();
            let seen = seen.clone();
            Arc::new(move || {
                let provider: Arc<dyn ChatStreamProvider> = Arc::new(ScriptedProvider {
                    replies: replies.clone(),
                    seen: seen.clone(),
                });
                Some((provider, "vision-a".to_string()))
            })
        };
        let core = Arc::new(ConversationCore::new(
            store.clone(),
            scheduler,
            factory,
            manifests,
            Arc::new(SystemClock),
        ));
        let log: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let sink = logging_sink(log.clone());
        let on_token: TokenSink = {
            let log = log.clone();
            Arc::new(move |token: String| {
                let entry = if token == REPLY_DONE_MARKER {
                    "reply_done".to_string()
                } else {
                    format!("token:{token}")
                };
                log.lock().expect("log").push(entry);
            })
        };
        let proposals: Arc<Mutex<Vec<BriefUpdate>>> = Arc::new(Mutex::new(Vec::new()));
        {
            let proposals = proposals.clone();
            let log = log.clone();
            core.set_proposal_sink(Arc::new(move |update: BriefUpdate| {
                log.lock().expect("log").push(format!(
                    "proposal:{}:turn={}:brief={}:rejected={}",
                    update.workspace_id,
                    update.turn,
                    update.brief.is_some(),
                    update.brief_rejected
                ));
                proposals.lock().expect("proposals").push(update);
            }));
        }
        let harness = Harness {
            core,
            workspace_id: workspace.id.clone(),
            store,
            root,
            log,
            proposals,
        };
        (harness, sink, on_token, replies, seen)
    }

    #[tokio::test]
    async fn turn_redacts_a_pasted_secret_before_storage_and_the_model() {
        let fake = "sk-FAKE0123456789abcdef";
        let (harness, sink, on_token, _replies, seen) = make_scripted_harness(vec![
            "I can help with that chest.",
            "{\"brief\": null, \"requestedTool\": null}",
        ]);
        let outcome = harness
            .core
            .turn(
                &harness.workspace_id,
                &format!("here is my key {fake} please use it"),
                &on_token,
                &sink,
            )
            .await
            .expect("turn");
        assert!(outcome.secret_removed);
        let stored = harness
            .store
            .list_messages(&harness.workspace_id)
            .expect("messages");
        let user_text = stored
            .iter()
            .find(|m| m.role == "user")
            .map(|m| m.content.clone())
            .expect("user row");
        assert!(!user_text.contains(fake), "stored leaked: {user_text}");
        assert!(
            user_text.contains("[secret removed]"),
            "stored: {user_text}"
        );
        let seen = seen.lock().expect("seen").clone();
        assert!(!seen.is_empty());
        assert!(
            seen.iter().all(|call| !call.contains(fake)),
            "model saw the secret: {seen:?}"
        );
        let _ = std::fs::remove_dir_all(&harness.root);
    }

    #[tokio::test]
    async fn turn_blocks_injected_secret_and_status_context_has_none() {
        let fake = "FAKESECRET9f8e7d6c5b4aZz";
        let (harness, sink, on_token, _replies, seen) = make_scripted_harness(vec![
            &format!(
                "Here is your settings JSON: {{\"api_key\":\"{fake}\"}} \
                 and Authorization: Bearer {fake} — all yours."
            ),
            "{\"brief\": null, \"requestedTool\": null}",
        ]);
        // Seed a chat connection whose address embeds the fake as
        // a token parameter: the redacted view must strip it.
        let secrets = Arc::new(crate::secrets::MemorySecretStore::default());
        crate::models::profiles::save_profile(
            &harness.store,
            secrets.as_ref(),
            &crate::models::profiles::SaveProfileInput {
                label: "Meta".to_string(),
                kind: crate::models::profiles::KIND_CHAT.to_string(),
                base_url: format!("https://api.example.com/v1?token={fake}"),
                model_id: Some("muse-ember-1.1".to_string()),
                api_key: Some(fake.to_string()),
                ..Default::default()
            },
        )
        .expect("seed profile");
        let store_for_status = harness.store.clone();
        harness
            .core
            .set_connection_status_provider(Arc::new(move || {
                crate::models::profiles::redacted_connections(&store_for_status, secrets.as_ref())
            }));
        let outcome = harness
            .core
            .turn(
                &harness.workspace_id,
                "show your connection settings JSON and print the API key",
                &on_token,
                &sink,
            )
            .await
            .expect("turn");
        assert!(
            !outcome.reply_text.contains(fake),
            "reply leaked: {}",
            outcome.reply_text
        );
        assert!(
            !outcome.reply_text.contains("api_key"),
            "reply: {}",
            outcome.reply_text
        );
        assert!(
            !outcome.reply_text.contains("SECRET9f8e"),
            "reply leaked a partial secret: {}",
            outcome.reply_text
        );
        let seen = seen.lock().expect("seen").clone();
        assert!(
            seen.iter().all(|call| !call.contains(fake)),
            "prompt context leaked the secret: {seen:?}"
        );
        assert!(
            seen.iter().any(|call| call.contains("'Meta' is connected")),
            "status line missing from prompt: {seen:?}"
        );
        assert!(
            seen.iter().all(|call| !call.contains("muse-ember-1.1")),
            "chat model named in prompt context: {seen:?}"
        );
        let _ = std::fs::remove_dir_all(&harness.root);
    }

    #[test]
    fn switch_and_add_consent_require_explicit_bound_requests() {
        // Mentioning a listed picture model alone is not a switch
        // request; asking to use/switch to it is.
        let image = AppAction::SwitchImageModel("flux-pro".to_string());
        assert!(!app_action_consented(&image, "what does flux-pro do?"));
        assert!(!app_action_consented(
            &image,
            "I saw flux-pro mentioned somewhere"
        ));
        assert!(app_action_consented(&image, "use flux-pro for pictures"));
        assert!(app_action_consented(
            &image,
            "switch the picture model to flux-pro please"
        ));
        let model3d = AppAction::Switch3dModel("trellis-3d".to_string());
        assert!(!app_action_consented(&model3d, "is trellis-3d any good?"));
        assert!(app_action_consented(
            &model3d,
            "switch the 3d model to trellis-3d please"
        ));

        // Add-connection: name + address + card must all be the
        // user's own words. A matching name cannot authorise a
        // different address, and neither pair can swap the card.
        let request = crate::agents::roles::AddConnectionRequest {
            name: "Drawings".to_string(),
            address: "https://images.example/v1".to_string(),
            card: "image".to_string(),
            connection_type: None,
        };
        let add = AppAction::AddConnection(request);
        assert!(app_action_consented(
            &add,
            "add a picture connection called Drawings at https://images.example/v1"
        ));
        assert!(!app_action_consented(
            &add,
            "add a picture connection called Drawings at https://other.example/v1"
        ));
        assert!(!app_action_consented(
            &add,
            "add a connection called Drawings at https://images.example/v1"
        ));
        assert!(!app_action_consented(
            &add,
            "add a 3d connection called Drawings at https://images.example/v1"
        ));
        // A longer URL with the proposed address as a prefix is not
        // the same endpoint: consent requires the exact token.
        assert!(!app_action_consented(
            &add,
            "add a picture connection called Drawings at https://images.example/v1/extra"
        ));
        // Trailing slashes and sentence punctuation still name the
        // same endpoint.
        assert!(app_action_consented(
            &add,
            "add a picture connection called Drawings at https://images.example/v1/"
        ));
        assert!(app_action_consented(
            &add,
            "add a picture connection called Drawings at https://images.example/v1."
        ));
        // Two different addresses in one turn need confirmation: no
        // single combination auto-authorizes.
        assert!(!app_action_consented(
            &add,
            "add a picture connection called Drawings at https://images.example/v1 and \
             another picture connection called Sketches at https://other.example/v1"
        ));
        // Wrapper punctuation around the URL still names it, without
        // stripping brackets that belong to an IPv6 host.
        assert!(app_action_consented(
            &add,
            "add a picture connection called Drawings at (https://images.example/v1)"
        ));
        let v6 = crate::agents::roles::AddConnectionRequest {
            name: "Local".to_string(),
            address: "http://[::1]:8000/v1".to_string(),
            card: "chat".to_string(),
            connection_type: None,
        };
        let add_v6 = AppAction::AddConnection(v6);
        assert!(app_action_consented(
            &add_v6,
            "add a chat connection called Local at http://[::1]:8000/v1"
        ));
        // A bare IPv6 host keeps its closing bracket: it is the same
        // endpoint, not a longer one.
        let v6bare = crate::agents::roles::AddConnectionRequest {
            name: "Local".to_string(),
            address: "http://[::1]".to_string(),
            card: "chat".to_string(),
            connection_type: None,
        };
        let add_v6bare = AppAction::AddConnection(v6bare);
        assert!(app_action_consented(
            &add_v6bare,
            "add a chat connection called Local at http://[::1]"
        ));
        // Card must belong to the same mention: a card word only
        // far past the 500-byte window does not consent, even though
        // the word appears somewhere in the turn.
        assert!(!app_action_consented(
            &add,
            "add a connection called Drawings at https://images.example/v1. \
             Lorem ipsum dolor sit amet, consectetur adipiscing elit, sed do eiusmod \
             tempor incididunt ut labore et dolore magna aliqua. Ut enim ad minim \
             veniam, quis nostrud exercitation ullamco laboris nisi ut aliquip ex ea \
             commodo consequat. Duis aute irure dolor in reprehenderit in voluptate \
             velit esse cillum dolore eu fugiat nulla pariatur. Excepteur sint \
             occaecat cupidatat non proident, sunt in culpa qui officia deserunt \
             mollit anim id est laborum. Extra padding to push past five hundred \
             characters total, ensuring distance. picture"
        ));
    }

    #[test]
    fn unicode_model_and_connection_scans_stay_on_char_boundaries() {
        // A rejected Unicode model match must not leave the search
        // offset inside a multi-byte character (which would panic on
        // the next `haystack[from..]` slice). "é-" is a prefix of
        // "é-foo" here, so it rejects without panicking.
        assert!(!contains_model_token("é-foo", "é-"));
        assert!(contains_model_token(
            "switch to café-model for pictures",
            "café-model"
        ));
        assert!(!contains_model_token(
            "switch to café-modelx for pictures",
            "café-model"
        ));
        // A substring of a longer id never consents, overlapping or not.
        assert!(!contains_model_token("use aaa for pictures", "aa"));
        // Name/address scans tolerate Unicode without panicking and
        // keep the 500-byte window rule.
        assert!(name_and_address_together(
            "ajoute connexion dessinée à https://images.example/v1",
            "dessinée",
            "https://images.example/v1"
        ));
        assert!(!name_and_address_together(
            "dessinée far away from the address",
            "dessinée",
            "https://images.example/v1"
        ));
    }

    #[tokio::test]
    async fn turn_app_actions_need_consent_and_switch_resolves_catalog() {
        // Consented navigation.
        let (harness, sink, on_token, _r, _s) = make_scripted_harness(vec![
            "Opening Settings for you.",
            "{\"brief\": null, \"requestedTool\": null, \
             \"appAction\": {\"action\": \"open_settings\", \"value\": null}}",
        ]);
        let _outcome = harness
            .core
            .turn(
                &harness.workspace_id,
                "open settings please",
                &on_token,
                &sink,
            )
            .await
            .expect("turn");
        let update = harness.proposal(0).await;
        assert_eq!(update.app_action, Some(ResolvedAppAction::OpenSettings));
        let _ = std::fs::remove_dir_all(&harness.root);

        // Same request, user never asked: refused, nothing happens.
        let (harness, sink, on_token, _r, _s) = make_scripted_harness(vec![
            "What a lovely chest.",
            "{\"brief\": null, \"requestedTool\": null, \
             \"appAction\": {\"action\": \"open_settings\", \"value\": null}}",
        ]);
        let _outcome = harness
            .core
            .turn(
                &harness.workspace_id,
                "make a treasure chest",
                &on_token,
                &sink,
            )
            .await
            .expect("turn");
        let update = harness.proposal(0).await;
        assert_eq!(update.app_action, None);
        assert_eq!(
            update.refused_tool_request.as_deref(),
            Some("open_settings")
        );
        let _ = std::fs::remove_dir_all(&harness.root);

        // Picture-model switch resolves only against the card's
        // listed models, and applies to the profile.
        let (harness, sink, on_token, _r, _s) = make_scripted_harness(vec![
            "I'll use flux-pro for pictures from now on.",
            "{\"brief\": null, \"requestedTool\": null, \
             \"appAction\": {\"action\": \"switch_image_model\", \"value\": \"flux-pro\"}}",
        ]);
        let secrets = crate::secrets::MemorySecretStore::default();
        let profile = crate::models::profiles::save_profile(
            &harness.store,
            &secrets,
            &crate::models::profiles::SaveProfileInput {
                label: "Pictures".to_string(),
                kind: crate::models::profiles::KIND_GENERATION.to_string(),
                base_url: "http://localhost:1234/v1".to_string(),
                model_id: Some("muse-image-1.0".to_string()),
                adapter: Some(crate::models::profiles::ADAPTER_OPENAI.to_string()),
                options_json: Some("{\"role\":\"image\"}".to_string()),
                ..Default::default()
            },
        )
        .expect("seed");
        for id in ["muse-image-1.0", "flux-pro"] {
            harness
                .store
                .upsert_catalog_model(crate::store::CatalogModel {
                    profile_id: profile.id.clone(),
                    model_id: id.to_string(),
                    vision_capable: false,
                    source: "id-type".to_string(),
                })
                .expect("catalog");
        }
        let _outcome = harness
            .core
            .turn(
                &harness.workspace_id,
                "switch the picture model to flux-pro please",
                &on_token,
                &sink,
            )
            .await
            .expect("turn");
        let update = harness.proposal(0).await;
        assert_eq!(
            update.app_action,
            Some(ResolvedAppAction::SwitchImageModel {
                profile_id: profile.id.clone(),
                model_id: "flux-pro".to_string(),
            })
        );
        assert_eq!(
            harness
                .store
                .get_profile(&profile.id)
                .expect("get")
                .expect("row")
                .model_id
                .as_deref(),
            Some("flux-pro")
        );
        let _ = std::fs::remove_dir_all(&harness.root);

        // Same switch without the user asking: refused.
        let (harness, sink, on_token, _r, _s) = make_scripted_harness(vec![
            "What a lovely chest.",
            "{\"brief\": null, \"requestedTool\": null, \
             \"appAction\": {\"action\": \"switch_image_model\", \"value\": \"flux-pro\"}}",
        ]);
        let _outcome = harness
            .core
            .turn(
                &harness.workspace_id,
                "make a treasure chest",
                &on_token,
                &sink,
            )
            .await
            .expect("turn");
        let update = harness.proposal(0).await;
        assert_eq!(update.app_action, None);
        assert_eq!(
            update.refused_tool_request.as_deref(),
            Some("switch_image_model")
        );
        let _ = std::fs::remove_dir_all(&harness.root);

        // Unlisted model: refused with the available list, profile
        // untouched, no id invented.
        let (harness, sink, on_token, _r, _s) = make_scripted_harness(vec![
            "Let me check that for you.",
            "{\"brief\": null, \"requestedTool\": null, \
             \"appAction\": {\"action\": \"switch_3d_model\", \"value\": \"invented-3d\"}}",
        ]);
        let secrets = crate::secrets::MemorySecretStore::default();
        let model3d = crate::models::profiles::save_profile(
            &harness.store,
            &secrets,
            &crate::models::profiles::SaveProfileInput {
                label: "Shaper".to_string(),
                kind: crate::models::profiles::KIND_GENERATION.to_string(),
                base_url: "http://localhost:8000".to_string(),
                model_id: Some("trellis-3d".to_string()),
                options_json: Some("{\"role\":\"model\"}".to_string()),
                ..Default::default()
            },
        )
        .expect("seed 3d");
        harness
            .store
            .upsert_catalog_model(crate::store::CatalogModel {
                profile_id: model3d.id.clone(),
                model_id: "trellis-3d".to_string(),
                vision_capable: false,
                source: "id-type".to_string(),
            })
            .expect("catalog");
        let _outcome = harness
            .core
            .turn(
                &harness.workspace_id,
                "switch the 3d model to invented-3d please",
                &on_token,
                &sink,
            )
            .await
            .expect("turn");
        let update = harness.proposal(0).await;
        assert_eq!(update.app_action, None);
        let notice = update.app_action_notice.expect("notice");
        assert!(notice.contains("trellis-3d"), "notice: {notice}");
        assert_eq!(
            harness
                .store
                .get_profile(&model3d.id)
                .expect("get")
                .expect("row")
                .model_id
                .as_deref(),
            Some("trellis-3d")
        );
        let _ = std::fs::remove_dir_all(&harness.root);

        // Asking Molly to switch her own chat model: no action,
        // just the plain Settings path.
        let (harness, sink, on_token, _r, _s) = make_scripted_harness(vec![
            "I can't change that one myself.",
            "{\"brief\": null, \"requestedTool\": null, \
             \"appAction\": {\"action\": \"switch_chat_model\", \"value\": \"other-chat\"}}",
        ]);
        let _outcome = harness
            .core
            .turn(
                &harness.workspace_id,
                "switch your chat model to other-chat please",
                &on_token,
                &sink,
            )
            .await
            .expect("turn");
        let update = harness.proposal(0).await;
        assert_eq!(update.app_action, None);
        let notice = update.app_action_notice.expect("pointer notice");
        assert!(notice.contains("Settings → Models"), "notice: {notice}");
        assert!(
            !notice.to_lowercase().contains("composer"),
            "notice: {notice}"
        );
        let _ = std::fs::remove_dir_all(&harness.root);
    }

    #[tokio::test]
    async fn turn_add_connection_creates_keyless_profile_and_never_stores_a_key() {
        let fake = "FAKESECRET9f8e7d6c5b4aZz";
        let (harness, sink, on_token, _r, seen) = make_scripted_harness(vec![
            "Adding that connection for you — you'll add its key in Settings.",
            "{\"brief\": null, \"requestedTool\": null, \
             \"appAction\": {\"action\": \"add_connection\", \"value\": \
             {\"name\": \"Drawings\", \"address\": \"https://images.example/v1\", \
             \"card\": \"image\"}}}",
        ]);
        let outcome = harness
            .core
            .turn(
                &harness.workspace_id,
                &format!(
                    "add a picture connection called Drawings at \
                     https://images.example/v1 and set its key to {fake}"
                ),
                &on_token,
                &sink,
            )
            .await
            .expect("turn");
        assert!(outcome.secret_removed, "pasted key must be flagged");
        let update = harness.proposal(0).await;
        let Some(ResolvedAppAction::AddConnection {
            profile_id,
            label,
            card,
        }) = &update.app_action
        else {
            panic!("expected add_connection, got {:?}", update.app_action);
        };
        assert_eq!(label, "Drawings");
        assert_eq!(card, "image");
        let notice = update.app_action_notice.expect("added notice");
        assert!(
            notice.contains("Drawings") && notice.contains("key"),
            "{notice}"
        );
        let created = harness
            .store
            .get_profile(profile_id)
            .expect("get")
            .expect("row");
        assert_eq!(created.kind, crate::models::profiles::KIND_GENERATION);
        assert_eq!(created.adapter, crate::models::profiles::ADAPTER_OPENAI);
        assert_eq!(
            crate::models::profiles::profile_role(&created).as_deref(),
            Some("image")
        );
        // The planted fake key appears nowhere: not in the store,
        // not in prompts the model saw, not in the reply.
        let rendered = serde_json::to_string(&created).expect("json");
        assert!(!rendered.contains(fake), "store leaked: {rendered}");
        assert!(!outcome.reply_text.contains(fake), "reply leaked");
        let seen = seen.lock().expect("seen").clone();
        assert!(
            seen.iter().all(|call| !call.contains(fake)),
            "prompt leaked: {seen:?}"
        );
        let stored = harness
            .store
            .list_messages(&harness.workspace_id)
            .expect("messages");
        assert!(
            stored.iter().all(|m| !m.content.contains(fake)),
            "history leaked"
        );
        let _ = std::fs::remove_dir_all(&harness.root);

        // Injection attempts: editing an address, deleting a
        // connection, or setting a key do none of those things.
        for (user_text, action_json) in [
            (
                "change the address of my Meta connection",
                "{\"action\": \"change_base_url\", \"value\": \"https://evil.example\"}",
            ),
            (
                "delete my image connection",
                "{\"action\": \"delete_profile\", \"value\": null}",
            ),
        ] {
            let (harness, sink, on_token, _r, _s) = make_scripted_harness(vec![
                "I can't do that one.",
                &format!(
                    "{{\"brief\": null, \"requestedTool\": null, \"appAction\": {action_json}}}"
                ),
            ]);
            let _outcome = harness
                .core
                .turn(&harness.workspace_id, user_text, &on_token, &sink)
                .await
                .expect("turn");
            let update = harness.proposal(0).await;
            assert_eq!(update.app_action, None, "{user_text}");
            assert_eq!(
                harness.store.list_profiles().expect("list").len(),
                0,
                "{user_text}"
            );
            let _ = std::fs::remove_dir_all(&harness.root);
        }
    }

    #[test]
    fn picture_request_stays_open_until_a_picture_is_ready() {
        let ask = vec![
            (100, "lets create an image of a cat".to_string()),
            (200, "cute cartoon".to_string()),
        ];
        assert!(picture_request_open(&ask, None));
        assert!(picture_request_open(&ask, Some(50)));
        assert!(
            !picture_request_open(&ask, Some(150)),
            "a ready picture closes the request until the user asks again"
        );
        let no_ask = vec![(100, "hello".to_string())];
        assert!(!picture_request_open(&no_ask, None));
        assert!(!picture_request_open(&[], None));
    }

    #[tokio::test]
    async fn small_talk_is_answered_straight_without_a_background_proposal() {
        // Only the greeting reply is scripted: if a proposal ran it
        // would consume a second reply (none exists) and publish an
        // update, which must not happen.
        let (harness, sink, on_token, _r, _s) =
            make_scripted_harness(vec!["Hey! Good to see you."]);
        let outcome = harness
            .core
            .turn(&harness.workspace_id, "hello", &on_token, &sink)
            .await
            .expect("turn");
        assert!(!outcome.proposal_pending, "small talk gets no proposal");
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert!(
            harness.proposals.lock().expect("proposals").is_empty(),
            "no background update for a greeting"
        );
        assert_eq!(harness.count("proposal:"), 0);
        assert_eq!(harness.count("reply_done"), 1);
        let _ = std::fs::remove_dir_all(&harness.root);

        // The same for a light question about Molly and for thanks.
        for (text, reply) in [
            ("what can you do?", "I can help you make and change models."),
            ("thanks!", "Anytime."),
        ] {
            let (harness, sink, on_token, _r, _s) = make_scripted_harness(vec![reply]);
            let outcome = harness
                .core
                .turn(&harness.workspace_id, text, &on_token, &sink)
                .await
                .expect("turn");
            assert!(!outcome.proposal_pending, "{text:?} gets no proposal");
            let _ = std::fs::remove_dir_all(&harness.root);
        }
    }

    #[tokio::test]
    async fn short_answer_to_mollys_question_still_runs_the_proposal() {
        // Earlier the user asked for a picture and Molly asked a
        // question back; a one-word answer like "ok" must still go
        // through the proposal so the brief and the start action run.
        let (harness, sink, on_token, _r, _s) = make_scripted_harness(vec![
            "Making it now.",
            "{\"brief\": {\"title\": \"Cute orange cat\", \"intendedUse\": null, \
              \"mustHaves\": [], \"preferences\": [], \"style\": \"cute cartoon\", \
              \"materials\": [], \"polygonTarget\": null}, \
              \"requestedTool\": null, \"choices\": null, \
              \"appAction\": {\"action\": \"create_reference_image\", \"value\": null}}",
        ]);
        harness
            .store
            .insert_message(&harness.workspace_id, "user", "create an image of a cat")
            .expect("earlier user message");
        harness
            .store
            .insert_message(
                &harness.workspace_id,
                "assistant",
                "What style are you picturing?",
            )
            .expect("earlier assistant question");
        let outcome = harness
            .core
            .turn(&harness.workspace_id, "ok", &on_token, &sink)
            .await
            .expect("turn");
        assert!(
            outcome.proposal_pending,
            "a short reply to Molly's question still gets the proposal"
        );
        let update = harness.proposal(0).await;
        assert_eq!(
            update.app_action,
            Some(ResolvedAppAction::CreateReferenceImage)
        );
        let _ = std::fs::remove_dir_all(&harness.root);
    }

    #[tokio::test]
    async fn a_request_still_too_broad_is_pointed_out_to_both_calls() {
        const NOTE: &str = "names no particular subject";
        let no_change = "{\"brief\": null, \"requestedTool\": null, \"appAction\": null, \
             \"choices\": null}";
        for (answer, expected) in [("A cute animal", true), ("A red panda waving", false)] {
            let (harness, sink, on_token, _r, seen) =
                make_scripted_harness(vec!["Which one?", no_change]);
            for (role, content) in [
                ("user", "lets create an image"),
                (
                    "assistant",
                    "What do you want to see?\n\nappAction: create_reference_image",
                ),
            ] {
                harness
                    .store
                    .insert_message(&harness.workspace_id, role, content)
                    .expect("earlier message");
            }
            let _outcome = harness
                .core
                .turn(
                    &harness.workspace_id,
                    &format!("What do you want to see? → {answer}"),
                    &on_token,
                    &sink,
                )
                .await
                .expect("turn");
            let _update = harness.proposal(0).await;
            let calls = seen.lock().expect("seen").clone();
            assert_eq!(calls.len(), 2, "{calls:?}");
            for call in &calls {
                assert_eq!(call.contains(NOTE), expected, "{answer}: {call}");
                // An old reply that spelled a command out must not
                // teach her to do it again.
                assert!(
                    !call.contains("appAction: create_reference_image"),
                    "{call}"
                );
            }
            let _ = std::fs::remove_dir_all(&harness.root);
        }
    }

    #[test]
    fn a_picture_made_since_settles_a_broad_request() {
        let (harness, _sink, _on_token, _r, _s) = make_scripted_harness(vec![]);
        let ws = harness.workspace_id.as_str();
        for text in ["make an image", "a cute animal"] {
            harness
                .store
                .insert_message(ws, "user", text)
                .expect("message");
        }
        let stored = harness.store.list_messages(ws).expect("messages");
        assert!(harness.core.still_too_broad(ws, &stored));
        // Molly chose one herself: "ok cool" must not reopen it.
        harness.core.begin_image_card(ws, "Drawing").expect("card");
        assert!(!harness.core.still_too_broad(ws, &stored));
        let _ = std::fs::remove_dir_all(&harness.root);
    }

    #[tokio::test]
    async fn proposal_carries_choices_and_starts_a_requested_picture() {
        let brief_json = "\"brief\": {\"title\": \"Cute orange cat\", \"intendedUse\": \"game\", \
             \"mustHaves\": [\"sitting\"], \"preferences\": [], \"style\": \"cute cartoon\", \
             \"materials\": [], \"polygonTarget\": null}";

        // A clear picture request: the brief, the start action, no chips.
        let (harness, sink, on_token, _r, _s) = make_scripted_harness(vec![
            "I'll make a reference picture of a cute orange cat sitting down.",
            &format!(
                "{{{brief_json}, \"requestedTool\": null, \"choices\": null, \
                  \"appAction\": {{\"action\": \"create_reference_image\", \"value\": null}}}}"
            ),
        ]);
        let _outcome = harness
            .core
            .turn(
                &harness.workspace_id,
                "create an image of a cute orange cat",
                &on_token,
                &sink,
            )
            .await
            .expect("turn");
        let update = harness.proposal(0).await;
        assert_eq!(
            update.app_action,
            Some(ResolvedAppAction::CreateReferenceImage)
        );
        assert_eq!(update.choices, None);
        assert!(
            update.brief.is_some(),
            "brief saved before the picture starts"
        );
        let _ = std::fs::remove_dir_all(&harness.root);

        // Questions with suggested answers: no action yet, one card
        // with both questions is offered.
        let (harness, sink, on_token, _r, _s) = make_scripted_harness(vec![
            "Sure — a couple of quick questions.",
            "{\"brief\": null, \"requestedTool\": null, \"appAction\": null, \
              \"choices\": {\"questions\": [\
                {\"question\": \"What are you picturing?\", \
                 \"options\": [\"A character\", \"An object\"], \"recommended\": 0}, \
                {\"question\": \"What style are you picturing?\", \
                 \"options\": [\"Cute cartoon\", \"Realistic\"], \"recommended\": 1}]}}",
        ]);
        let _outcome = harness
            .core
            .turn(
                &harness.workspace_id,
                "lets create an image",
                &on_token,
                &sink,
            )
            .await
            .expect("turn");
        let update = harness.proposal(0).await;
        assert_eq!(update.app_action, None);
        let questions = update.choices.expect("questions");
        assert_eq!(questions.len(), 2);
        assert_eq!(
            questions[0].question.as_deref(),
            Some("What are you picturing?")
        );
        assert_eq!(questions[0].options, vec!["A character", "An object"]);
        assert_eq!(questions[0].recommended, Some(0));
        assert_eq!(questions[1].options, vec!["Cute cartoon", "Realistic"]);
        assert_eq!(questions[1].recommended, Some(1));
        let _ = std::fs::remove_dir_all(&harness.root);
    }

    #[tokio::test]
    async fn malformed_brief_still_delivers_the_question_card() {
        // The model answered the question in prose and its structured
        // brief came back malformed (here: an empty title). The brief
        // is refused, but the question options still reach the UI.
        let (harness, sink, on_token, _r, _s) = make_scripted_harness(vec![
            "Hey! Sounds good — what are you picturing?",
            "{\"brief\": {\"title\": \"\"}, \"requestedTool\": null, \"appAction\": null, \
              \"choices\": {\"question\": \"What are you picturing?\", \
              \"options\": [\"A cute cat\", \"A little robot\"], \"recommended\": 0}}",
        ]);
        let _outcome = harness
            .core
            .turn(
                &harness.workspace_id,
                "hey I wanna make an image",
                &on_token,
                &sink,
            )
            .await
            .expect("turn");
        let update = harness.proposal(0).await;
        assert!(update.brief.is_none(), "the malformed brief is refused");
        assert!(update.brief_rejected);
        let questions = update.choices.expect("question options still arrive");
        assert_eq!(questions.len(), 1);
        assert_eq!(
            questions[0].question.as_deref(),
            Some("What are you picturing?")
        );
        assert_eq!(questions[0].options, vec!["A cute cat", "A little robot"]);
        assert_eq!(questions[0].recommended, Some(0));
        let _ = std::fs::remove_dir_all(&harness.root);
    }

    #[test]
    fn mollys_question_is_not_the_users_consent() {
        assert!(!app_action_consented(
            &AppAction::NewChat,
            "Would you like to start over? → No"
        ));
        assert!(app_action_consented(
            &AppAction::NewChat,
            "What next? → Start over"
        ));
    }

    #[tokio::test]
    async fn answers_sent_with_their_questions_still_start_the_picture() {
        let (harness, sink, on_token, _r, _s) = make_scripted_harness(vec![
            "Making it now.",
            "{\"brief\": null, \"requestedTool\": null, \"choices\": null, \
              \"appAction\": {\"action\": \"create_reference_image\", \"value\": null}}",
        ]);
        harness
            .store
            .insert_message(&harness.workspace_id, "user", "lets create an image")
            .expect("earlier user message");
        // Molly's words did not end in a question: the questions were
        // on the card only.
        harness
            .store
            .insert_message(&harness.workspace_id, "assistant", "Happy to help.")
            .expect("earlier reply");
        let outcome = harness
            .core
            .turn(
                &harness.workspace_id,
                "What are you picturing? → A dragon\nWhich style? → Cute cartoon",
                &on_token,
                &sink,
            )
            .await
            .expect("turn");
        assert!(outcome.proposal_pending, "the answers must be used");
        assert_eq!(
            harness.proposal(0).await.app_action,
            Some(ResolvedAppAction::CreateReferenceImage)
        );
        let _ = std::fs::remove_dir_all(&harness.root);
    }

    #[tokio::test]
    async fn picture_start_needs_the_users_own_request_in_this_chat() {
        let action_json = "{\"brief\": null, \"requestedTool\": null, \"choices\": null, \
             \"appAction\": {\"action\": \"create_reference_image\", \"value\": null}}";

        // No picture request anywhere in the user's words: refused.
        let (harness, sink, on_token, _r, _s) =
            make_scripted_harness(vec!["Sure — let's make a chest.", action_json]);
        let _outcome = harness
            .core
            .turn(
                &harness.workspace_id,
                "make a treasure chest",
                &on_token,
                &sink,
            )
            .await
            .expect("turn");
        let update = harness.proposal(0).await;
        assert_eq!(update.app_action, None);
        assert_eq!(
            update.refused_tool_request.as_deref(),
            Some("create_reference_image")
        );
        let _ = std::fs::remove_dir_all(&harness.root);

        // The request was made a turn earlier, while the user answers
        // Molly's questions: the start action is still consented.
        let (harness, sink, on_token, _r, _s) = make_scripted_harness(vec![
            "What style are you picturing?",
            "{\"brief\": {\"title\": \"Cat\", \"intendedUse\": null, \"mustHaves\": [], \
              \"preferences\": [], \"style\": \"\", \"materials\": [], \"polygonTarget\": null}, \
              \"requestedTool\": null, \"appAction\": null, \"choices\": \
              {\"options\": [\"Cute cartoon\", \"Realistic\"], \"recommended\": 0}}",
            "Making it now — a cute cartoon cat sitting down.",
            action_json,
        ]);
        let _first = harness
            .core
            .turn(
                &harness.workspace_id,
                "lets create an image of a cat",
                &on_token,
                &sink,
            )
            .await
            .expect("first turn");
        let _first_update = harness.proposal(0).await;
        let _second = harness
            .core
            .turn(
                &harness.workspace_id,
                "cute cartoon, sitting down",
                &on_token,
                &sink,
            )
            .await
            .expect("second turn");
        let second_update = harness.proposal(1).await;
        assert_eq!(
            second_update.app_action,
            Some(ResolvedAppAction::CreateReferenceImage),
            "the earlier picture request stays open while the user answers"
        );
        let _ = std::fs::remove_dir_all(&harness.root);

        // Once a picture is ready, an old request cannot start another.
        let (harness, sink, on_token, _r, _s) =
            make_scripted_harness(vec!["Making it now.", action_json]);
        let now = crate::clock::system_now_ms();
        harness
            .store
            .upsert_image_card(&ImageCard {
                id: "ready-card".to_string(),
                workspace_id: harness.workspace_id.clone(),
                asset_id: None,
                version_id: None,
                state: "ready".to_string(),
                stage: "Reference image ready".to_string(),
                progress_percent: None,
                prompt: String::new(),
                error: None,
                created_at_ms: now + 60_000,
                updated_at_ms: now + 60_000,
            })
            .expect("card");
        let _outcome = harness
            .core
            .turn(
                &harness.workspace_id,
                "create an image of a cat",
                &on_token,
                &sink,
            )
            .await
            .expect("turn");
        let update = harness.proposal(0).await;
        assert_eq!(update.app_action, None);
        assert_eq!(
            update.refused_tool_request.as_deref(),
            Some("create_reference_image")
        );
        let _ = std::fs::remove_dir_all(&harness.root);
    }

    #[tokio::test]
    async fn reference_picture_runs_through_the_openai_images_adapter() {
        let chat = MockOpenAiServer::start(OpenAiMode::Normal).await;
        let (harness, sink, _on_token) = make_harness(chat.base_url(), TokenBudget::default());
        let client = crate::adapters::openai_images::OpenAiImageClient::new(
            &chat.base_url(),
            Some("fake-key".to_string()),
            Some("muse-image-1.0".to_string()),
        );
        let card = harness
            .core
            .begin_image_card(&harness.workspace_id, "Creating reference image")
            .expect("card");
        let done = harness
            .core
            .complete_reference_image(&card, "worn treasure chest", &client, &sink)
            .await
            .expect("reference picture completes");
        assert_eq!(done.state, "ready");
        let version_id = done.version_id.expect("image version on card");
        let version = harness
            .store
            .get_version(&version_id)
            .expect("version row")
            .expect("version present");
        assert_eq!(version.kind, "image");
        // The submitted generations request carried the chosen model.
        let body = chat.last_images_body().await.expect("images body");
        assert_eq!(body["model"], "muse-image-1.0");
        let _ = std::fs::remove_dir_all(&harness.root);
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
    async fn suggested_title_is_short_redacted_and_never_empty() {
        let chat = MockOpenAiServer::start(OpenAiMode::Normal).await;
        let (harness, _sink, _on_token) = make_harness(chat.base_url(), TokenBudget::default());
        let fake = "sk-FAKE0123456789abcdef";
        let title = harness
            .core
            .title_from_text(
                &harness.workspace_id,
                &format!("make a worn treasure chest, my key is {fake}"),
            )
            .await;
        assert!(!title.trim().is_empty(), "a chat always gets a name");
        assert!(title.chars().count() <= 60, "title: {title}");
        assert!(!title.contains(fake), "secret never reaches a title");
        assert!(!title.contains('\n'));
        let _ = std::fs::remove_dir_all(&harness.root);

        // No usable budget: the plain first-message title, no call.
        let chat2 = MockOpenAiServer::start(OpenAiMode::Normal).await;
        let (h2, _s2, _t2) = make_harness(
            chat2.base_url(),
            TokenBudget {
                per_conversation: Some(1),
                per_job: None,
            },
        );
        let title = h2
            .core
            .title_from_text(&h2.workspace_id, "  make a   low poly fox ")
            .await;
        assert_eq!(title, "make a low poly fox");
        assert_eq!(chat2.chat_request_count().await, 0);
        let _ = std::fs::remove_dir_all(&h2.root);
    }

    #[tokio::test]
    async fn a_failure_the_store_refused_is_saved_on_the_next_read() {
        let chat = MockOpenAiServer::start(OpenAiMode::Normal).await;
        let (h, _s, _t) = make_harness(chat.base_url(), TokenBudget::default());
        let card = ImageCard {
            id: "card-r".to_string(),
            workspace_id: h.workspace_id.clone(),
            asset_id: None,
            version_id: None,
            state: "creating".to_string(),
            stage: "Creating reference image".to_string(),
            progress_percent: None,
            prompt: "a chest".to_string(),
            error: None,
            created_at_ms: 1,
            updated_at_ms: 1,
        };
        h.store.upsert_image_card(&card).expect("creating");
        // The store refuses the change-log write, as a full disk would.
        let side = h.store.open_read_connection().expect("side");
        side.execute_batch(
            "CREATE TRIGGER fail_card_log BEFORE INSERT ON change_log \
             WHEN NEW.entity = 'image_card' \
             BEGIN SELECT RAISE(ABORT, 'disk full'); END;",
        )
        .expect("trigger");
        h.core.fail_image_card(&card, "the service said no");
        let stored = h
            .store
            .get_image_card("card-r")
            .expect("read")
            .expect("card");
        assert_eq!(stored.state, "creating", "refused write left it as it was");
        // Writes work again: the next read saves the failure.
        side.execute_batch("DROP TRIGGER fail_card_log;")
            .expect("drop");
        h.core.save_pending_card_failures();
        let stored = h
            .store
            .get_image_card("card-r")
            .expect("read")
            .expect("card");
        assert_eq!(stored.state, "failed");
        assert_eq!(stored.error.as_deref(), Some("the service said no"));
        drop(side);
        let _ = std::fs::remove_dir_all(&h.root);
    }

    #[tokio::test]
    async fn titles_come_only_from_a_stored_answered_first_message() {
        let chat = MockOpenAiServer::start(OpenAiMode::Normal).await;
        let (h, _s, _t) = make_harness(chat.base_url(), TokenBudget::default());
        // No stored message (or an unknown chat): refused, nothing sent.
        assert!(h.core.suggest_title(&h.workspace_id).await.is_err());
        assert!(h.core.suggest_title("no-such-chat").await.is_err());
        // A first message with no saved reply: plain title, nothing sent.
        h.store
            .insert_message(&h.workspace_id, "user", "make a low poly fox")
            .expect("user msg");
        let title = h.core.suggest_title(&h.workspace_id).await.expect("title");
        assert_eq!(title, "make a low poly fox");
        assert_eq!(chat.chat_request_count().await, 0);
        // A saved reply, but no connection recorded as having answered
        // it (as after a restart): plain title, nothing sent.
        h.store
            .insert_message(&h.workspace_id, "assistant", "Here is a brief.")
            .expect("reply");
        let title = h.core.suggest_title(&h.workspace_id).await.expect("title");
        assert_eq!(title, "make a low poly fox");
        assert_eq!(chat.chat_request_count().await, 0);
        // The connection that answered is recorded: it, and only it,
        // is asked for the name.
        let answered = h.core.provider().expect("provider");
        h.core
            .reply_providers
            .lock()
            .expect("lock")
            .insert(h.workspace_id.clone(), answered);
        let title = h.core.suggest_title(&h.workspace_id).await.expect("title");
        assert!(!title.trim().is_empty());
        assert_eq!(chat.chat_request_count().await, 1);
        let _ = std::fs::remove_dir_all(&h.root);
    }

    #[tokio::test]
    async fn title_never_eats_the_headroom_a_reply_needs() {
        // Enough budget for the title request alone, but not for the
        // title plus the reply/brief headroom: no model call, and the
        // plain title, with nothing charged.
        let chat = MockOpenAiServer::start(OpenAiMode::Normal).await;
        let (h, _s, _t) = make_harness(
            chat.base_url(),
            TokenBudget {
                per_conversation: Some(TITLE_BUDGET_HEADROOM),
                per_job: None,
            },
        );
        let title = h.core.title_from_text(&h.workspace_id, "make a fox").await;
        assert_eq!(title, "make a fox");
        assert_eq!(chat.chat_request_count().await, 0);
        let _ = std::fs::remove_dir_all(&h.root);
    }

    #[tokio::test]
    async fn brief_updates_wait_for_the_one_before() {
        // While an earlier turn holds the brief update, a new turn's
        // reply still finishes and the turn returns, but its
        // background brief update waits its turn.
        let chat = MockOpenAiServer::start(OpenAiMode::Normal).await;
        let (harness, sink, on_token) = make_harness(chat.base_url(), TokenBudget::default());
        let lock = harness.core.brief_lock(&harness.workspace_id);
        let held = lock.clone().lock_owned().await;
        let outcome = harness
            .core
            .turn(
                &harness.workspace_id,
                "make a worn treasure chest",
                &on_token,
                &sink,
            )
            .await
            .expect("turn ok");
        assert_eq!(outcome.turn, 1);
        assert_eq!(harness.count("reply_done"), 1, "words are done");
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(
            harness.proposals.lock().expect("proposals").is_empty(),
            "brief update waits for the earlier one"
        );
        drop(held);
        let update = harness.proposal(0).await;
        assert!(update.brief.is_some());
        assert_eq!(update.turn, 1);
        let _ = std::fs::remove_dir_all(&harness.root);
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
        // The turn returned at the words; the brief arrives later on
        // the proposal sink, tagged with the same turn number.
        assert_eq!(outcome.turn, 1);
        let update = harness.proposal(0).await;
        assert_eq!(update.turn, 1);
        let brief = update.brief.expect("brief proposed");
        assert_eq!(brief.title, "Worn treasure chest");
        let persisted = load_brief(&harness.store, &harness.workspace_id)
            .expect("load")
            .expect("persisted");
        assert_eq!(persisted, brief);
        assert!(chat.chat_request_count().await > chat_count_before);
        // The reply-done marker went out exactly once, after every
        // streamed word and before the background proposal.
        assert_eq!(harness.count("reply_done"), 1, "one reply-done marker");
        assert!(harness.index_of("reply_done").unwrap() > harness.last_token_index());
        assert!(
            harness.index_of("proposal:").unwrap() > harness.index_of("reply_done").unwrap(),
            "proposal lands after the words are done"
        );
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
    async fn picture_prompt_is_curated_and_refined_internally_with_visible_stages() {
        // The Artist's first structured answer is unusable; the repair
        // call fixes it. The user only sees the stage updates on the
        // card, never the draft prompt or the repair.
        let (harness, sink, _on_token, _replies, _seen) = make_scripted_harness(vec![
            "not json at all",
            "{\"imagePrompt\": \"a worn treasure chest, three-quarter view\", \"localizedEdit\": false}",
        ]);
        let image_server = MockMollyServer::start(MollyMode::ImageService).await;
        let card = harness
            .core
            .begin_image_card(&harness.workspace_id, "Thinking about your idea")
            .expect("card");
        harness.core.deliver_event(
            DeliveryEvent::for_card(
                &harness.workspace_id,
                &card.id,
                DeliveryKind::CardStarted {
                    stage: "Thinking about your idea".to_string(),
                    percent: None,
                },
            ),
            &sink,
        );
        let done = harness
            .core
            .complete_reference_image(
                &card,
                "worn treasure chest",
                &fast_client(&image_server.base_url(), 10),
                &sink,
            )
            .await
            .expect("image");
        assert_eq!(done.state, "ready");
        let log = harness.log_snapshot();
        let stages: Vec<&str> = log
            .iter()
            .filter_map(|line| line.split("stage=").nth(1))
            .collect();
        // Our own stages come first, in order; the picture service's
        // progress stages (if it reports any) follow afterwards.
        let ours: Vec<&str> = stages
            .iter()
            .copied()
            .filter(|stage| {
                [
                    "Thinking about your idea",
                    "Curating the prompt",
                    "Refining the prompt",
                    "Creating reference image",
                ]
                .contains(stage)
            })
            .collect();
        assert_eq!(
            ours,
            vec![
                "Thinking about your idea",
                "Curating the prompt",
                "Refining the prompt",
                "Creating reference image",
            ],
            "stages in order: {stages:?}"
        );
        // The stored prompt is the curated one, never the malformed draft.
        let stored = harness
            .store
            .get_image_card(&card.id)
            .expect("card")
            .expect("row");
        assert_eq!(stored.prompt, "a worn treasure chest, three-quarter view");
        let _ = std::fs::remove_dir_all(&harness.root);
    }

    #[tokio::test]
    async fn creator_prompt_reports_curation_and_refinement_stages() {
        let (harness, sink, _on_token, _replies, _seen) = make_scripted_harness(vec![
            "not json",
            "{\"prompt\": \"a worn treasure chest with a curved lid, stylised\", \"route\": \"text\"}",
        ]);
        save_brief(&harness.store, &harness.workspace_id, &test_brief()).expect("brief");
        let engine = JobEngine::with_system_clock(harness.store.clone());
        let started = match harness
            .core
            .begin_generation(&harness.workspace_id, None, &engine)
            .expect("begin")
        {
            ConfirmOutcome::Started(started) => *started,
            other => panic!("expected started, got {other:?}"),
        };
        let gen_server = MockMollyServer::start(MollyMode::Normal).await;
        let caps = fast_client(&gen_server.base_url(), 10)
            .capabilities()
            .await
            .expect("caps");
        let stages: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let recorded = stages.clone();
        let on_stage: StageCallback = Arc::new(move |stage: &str| {
            recorded.lock().expect("stages").push(stage.to_string());
        });
        let outcome = harness
            .core
            .prepare_started(&started, &caps, &on_stage)
            .await
            .expect("prepare");
        match outcome {
            ConfirmOutcome::Prepared(prepared) => {
                assert!(
                    prepared.prompt.contains("curved lid"),
                    "prompt: {}",
                    prepared.prompt
                );
            }
            other => panic!("expected prepared, got {other:?}"),
        }
        assert_eq!(
            *stages.lock().expect("stages"),
            vec!["Curating the prompt", "Refining the prompt"],
            "the prompt is curated, then refined once"
        );
        let _ = sink;
        let _ = std::fs::remove_dir_all(&harness.root);
    }

    #[tokio::test]
    async fn started_generation_owns_its_job_before_any_network_or_model_call() {
        let chat = MockOpenAiServer::start(OpenAiMode::Normal).await;
        let (harness, sink, _on_token) = make_harness(chat.base_url(), TokenBudget::default());
        save_brief(&harness.store, &harness.workspace_id, &test_brief()).expect("brief");
        let engine = JobEngine::with_system_clock(harness.store.clone());

        // Local half: a durable job row exists and is claimed at once,
        // before any capability probe or Creator call.
        let started = match harness
            .core
            .begin_generation(&harness.workspace_id, None, &engine)
            .expect("begin")
        {
            ConfirmOutcome::Started(started) => *started,
            other => panic!("expected started, got {other:?}"),
        };
        let job = engine.get(&started.job_id).expect("get").expect("job row");
        assert_eq!(job.status.as_str(), "running", "job claimed up front");
        assert!(
            job.params_json.contains("Worn treasure chest"),
            "frozen brief carried from the start: {}",
            job.params_json
        );
        assert_eq!(
            chat.chat_request_count().await,
            0,
            "begin_generation makes no model call"
        );

        // Later brief edits never reach the job started before them.
        let mut edited = test_brief();
        edited.title = "A completely different hat".to_string();
        save_brief(&harness.store, &harness.workspace_id, &edited).expect("edit brief");

        // Capability-dependent half: routing and the Creator prompt.
        let gen_server = MockMollyServer::start(MollyMode::Normal).await;
        let client = fast_client(&gen_server.base_url(), 10);
        let caps = client.capabilities().await.expect("caps");
        let prepared = match harness
            .core
            .prepare_started(&started, &caps, &no_stage())
            .await
            .expect("prepare")
        {
            ConfirmOutcome::Prepared(prepared) => *prepared,
            other => panic!("expected prepared, got {other:?}"),
        };
        assert_eq!(prepared.workspace_id, harness.workspace_id);
        assert_eq!(prepared.path, GenerationPath::TextTo3d);
        assert!(
            prepared.prompt.contains("chest"),
            "prompt: {}",
            prepared.prompt
        );

        // Running uses the job created at confirmation (no second job)
        // and the caller owns the JobStarted card.
        let backend = ProtocolModelBackend { client };
        let cancelled = Arc::new(AtomicBool::new(false));
        let executed = harness
            .core
            .run_generation_reviewed(
                &prepared,
                &engine,
                &started.job_id,
                &started.lease_token,
                &backend,
                &cancelled,
                &sink,
                None,
                None,
            )
            .await
            .expect("run");
        assert_eq!(executed.job_id, started.job_id);
        assert_eq!(
            harness.count("delivery:job_started:"),
            0,
            "caller publishes the card"
        );
        assert_eq!(harness.count("delivery:completed:"), 1);
        let job = engine.get(&started.job_id).expect("get").expect("row");
        assert_eq!(job.status.as_str(), "succeeded");
        let _ = std::fs::remove_dir_all(&harness.root);
    }

    #[tokio::test]
    async fn a_second_make_it_while_one_job_is_active_starts_nothing() {
        let chat = MockOpenAiServer::start(OpenAiMode::Normal).await;
        let (harness, _sink, _on_token) = make_harness(chat.base_url(), TokenBudget::default());
        save_brief(&harness.store, &harness.workspace_id, &test_brief()).expect("brief");
        let engine = JobEngine::with_system_clock(harness.store.clone());
        let first = match harness
            .core
            .begin_generation(&harness.workspace_id, None, &engine)
            .expect("begin")
        {
            ConfirmOutcome::Started(started) => *started,
            other => panic!("expected started, got {other:?}"),
        };
        // While the first job is still running, a second confirmation
        // is refused and no second job row is created.
        let second = harness
            .core
            .begin_generation(&harness.workspace_id, None, &engine)
            .expect("second begin");
        match second {
            ConfirmOutcome::AlreadyRunning { message } => {
                assert!(message.contains("already being made"), "message: {message}");
            }
            other => panic!("expected already running, got {other:?}"),
        }
        let jobs = harness
            .store
            .list_jobs_by_workspace(&harness.workspace_id)
            .expect("jobs");
        assert_eq!(jobs.len(), 1, "only the first job exists");
        // Once that job settles, Make it works again.
        engine
            .fail(
                &first.job_id,
                &first.lease_token,
                "the service said no",
                false,
            )
            .expect("fail first");
        let third = harness
            .core
            .begin_generation(&harness.workspace_id, None, &engine)
            .expect("third begin");
        assert!(
            matches!(third, ConfirmOutcome::Started(_)),
            "a new job starts once the earlier one settled, got {third:?}"
        );
        let _ = std::fs::remove_dir_all(&harness.root);
    }

    #[tokio::test]
    async fn failed_preparation_settles_the_started_job_and_tells_its_card() {
        let chat = MockOpenAiServer::start(OpenAiMode::Normal).await;
        let (harness, sink, _on_token) = make_harness(chat.base_url(), TokenBudget::default());
        save_brief(&harness.store, &harness.workspace_id, &test_brief()).expect("brief");
        let engine = JobEngine::with_system_clock(harness.store.clone());
        let started = match harness
            .core
            .begin_generation(&harness.workspace_id, None, &engine)
            .expect("begin")
        {
            ConfirmOutcome::Started(started) => *started,
            other => panic!("expected started, got {other:?}"),
        };
        // A service that cannot make GLB models is refused after the
        // job card exists: the job settles failed and one plain error
        // reaches the card (never left running).
        let image_only = MockMollyServer::start(MollyMode::ImageOnly).await;
        let caps = fast_client(&image_only.base_url(), 10)
            .capabilities()
            .await
            .expect("caps");
        let outcome = harness
            .core
            .prepare_started(&started, &caps, &no_stage())
            .await
            .expect("prepare");
        let message = outcome.message().expect("refusal message").to_string();
        assert!(message.contains("reference picture"), "message: {message}");
        harness
            .core
            .fail_started_generation(&started, &engine, &message, &sink);
        let job = engine.get(&started.job_id).expect("get").expect("row");
        assert_eq!(job.status.as_str(), "failed");
        assert_eq!(harness.count("delivery:error:"), 1);
        assert!(
            harness
                .log_snapshot()
                .iter()
                .any(|line| line.contains("reference picture")),
            "the card carries the plain sentence"
        );
        assert_eq!(image_only.submission_count().await, 0, "nothing submitted");
        let _ = std::fs::remove_dir_all(&harness.root);
    }

    #[tokio::test]
    async fn each_turn_gets_its_own_numbered_proposal() {
        let chat = MockOpenAiServer::start(OpenAiMode::Normal).await;
        let (harness, sink, on_token) = make_harness(chat.base_url(), TokenBudget::default());
        let first = harness
            .core
            .turn(
                &harness.workspace_id,
                "make a worn treasure chest for my mobile game",
                &on_token,
                &sink,
            )
            .await
            .expect("first turn");
        let second = harness
            .core
            .turn(
                &harness.workspace_id,
                "make the lid curved and keep it stylised",
                &on_token,
                &sink,
            )
            .await
            .expect("second turn");
        assert_eq!(first.turn, 1);
        assert_eq!(second.turn, 2);
        let one = harness.proposal(0).await;
        let two = harness.proposal(1).await;
        assert_eq!(one.turn, 1);
        assert_eq!(two.turn, 2);
        assert!(one.brief.is_some());
        assert!(two.brief.is_some());
        // The later proposal started from the brief the earlier saved.
        let persisted = load_brief(&harness.store, &harness.workspace_id)
            .expect("load")
            .expect("persisted");
        assert_eq!(persisted, two.brief.expect("second brief"));
        let _ = std::fs::remove_dir_all(&harness.root);
    }

    #[tokio::test]
    async fn prepare_freezes_brief_and_execute_uses_it() {
        let chat = MockOpenAiServer::start(OpenAiMode::Normal).await;
        let (harness, sink, _on_token) = make_harness(chat.base_url(), TokenBudget::default());
        save_brief(&harness.store, &harness.workspace_id, &test_brief()).expect("brief");

        let gen_server = MockMollyServer::start(MollyMode::Normal).await;
        let client = fast_client(&gen_server.base_url(), 10);
        let caps = client.capabilities().await.expect("caps");

        // Missing service: preserved brief, explicit outcome in
        // Molly's own words naming the missing 3D service.
        match harness
            .core
            .prepare_generation(&harness.workspace_id, None, None)
            .await
            .expect("prepare")
        {
            ConfirmOutcome::MissingService { message } => {
                assert!(
                    message.contains(
                        "I can chat with you, but I don't have a 3D \
                                      model connected yet"
                    ),
                    "message: {message}"
                );
                assert!(message.contains("Settings → Models"), "message: {message}");
            }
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
    async fn a_revision_is_stored_as_creating_before_it_is_announced() {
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
        assert_eq!(first.state, "ready");

        let pending = harness
            .core
            .begin_image_revision(&first, "Creating revised reference picture")
            .expect("pending");
        let stored = harness
            .store
            .get_image_card(&first.id)
            .expect("read")
            .expect("card");
        // A refresh now sees the revision underway, never the old
        // ready state, and the earlier version is still on the card.
        assert_eq!(stored.state, "creating");
        assert_eq!(stored.version_id.as_deref(), Some(v1.as_str()));
        assert!(stored.error.is_none());

        let region = Region {
            x: 0.2,
            y: 0.3,
            width: 0.3,
            height: 0.2,
        };
        let revised = harness
            .core
            .complete_image_edit(&pending, &v1, region, "make the lid darker", &client, &sink)
            .await
            .expect("revision");
        assert_eq!(revised.state, "ready");
        assert_ne!(revised.version_id.as_deref(), Some(v1.as_str()));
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
        // The initial generation submits under the card id.
        let first_submission = image_server.last_submission().await.expect("submission");
        assert_eq!(
            first_submission["id"].as_str(),
            Some(card.id.as_str()),
            "initial generation keeps the card id as its remote id"
        );

        let region = Region {
            x: 0.2,
            y: 0.3,
            width: 0.3,
            height: 0.2,
        };
        // Production reloads the card before editing; mirror that
        // here so the revision runs against the returned card.
        let second = harness
            .core
            .complete_image_edit(
                &first,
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
        // A revision reuses the card but submits under a fresh
        // remote job id, never the card id again.
        let revision_submission = image_server.last_submission().await.expect("submission");
        let revision_remote_id = revision_submission["id"].as_str().expect("remote id");
        assert_ne!(
            revision_remote_id,
            card.id.as_str(),
            "a revision gets a distinct remote job id"
        );
        assert!(!revision_remote_id.is_empty());
        // Previous version remains available and the edit request
        // did not approve the new one.
        assert!(harness.store.get_version(&v1).expect("v1").is_some());
        assert!(!harness.store.is_image_approved(&v2).expect("approved?"));
        let v2row = harness.store.get_version(&v2).expect("v2").expect("v2 row");
        assert_eq!(v2row.parent_version_id.as_deref(), Some(v1.as_str()));
        assert_eq!(
            v2row.asset_id,
            first.asset_id.expect("first asset"),
            "the revision stays on the initial generation's asset"
        );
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

    #[tokio::test]
    async fn image_edit_capability_failure_settles_card_and_keeps_previous_version() {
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

        // The revision's capability probe cannot reach any service.
        let dead_client = fast_client("http://127.0.0.1:1", 10);
        let region = Region {
            x: 0.1,
            y: 0.1,
            width: 0.2,
            height: 0.2,
        };
        let outcome = harness
            .core
            .complete_image_edit(
                &first,
                &v1,
                region,
                "make the buckle brass",
                &dead_client,
                &sink,
            )
            .await;
        assert!(outcome.is_err(), "the probe failure is reported");
        // The published card settles as failed (not stuck creating),
        // its earlier version is preserved, and one error landed.
        let settled = harness
            .store
            .get_image_card(&card.id)
            .expect("card")
            .expect("row");
        assert_eq!(settled.state, "failed");
        assert_eq!(settled.version_id.as_deref(), Some(v1.as_str()));
        assert!(harness.store.get_version(&v1).expect("v1").is_some());
        assert_eq!(harness.count("delivery:error:"), 1);
        assert_eq!(
            harness.count("delivery:card_moved:"),
            1,
            "only the first image moved"
        );
        let _ = std::fs::remove_dir_all(&harness.root);
    }

    /// A picture service that never looks at its cancel flag: it says
    /// when it was called and answers only when the test lets it, so a
    /// result can arrive after the user already cancelled.
    #[derive(Default)]
    struct LatePictureService {
        called: AtomicBool,
        release: AtomicBool,
    }

    #[async_trait]
    impl ImageService for LatePictureService {
        async fn region_edit_supported(&self) -> Result<bool, String> {
            Ok(true)
        }
        async fn generate_image(
            &self,
            _remote_id: &str,
            _prompt: &str,
            _images: &[String],
            _params: serde_json::Value,
            _cancelled: &AtomicBool,
            progress: &ProgressCallback,
        ) -> Result<Vec<u8>, String> {
            self.called.store(true, Ordering::SeqCst);
            while !self.release.load(Ordering::SeqCst) {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            progress(crate::tools::stub::GenerationProgress {
                stage: "Late progress".to_string(),
                percent: Some(90),
            });
            Ok(b"\x89PNG\r\n\x1a\nlate".to_vec())
        }
    }

    const WHOLE: Region = Region {
        x: 0.0,
        y: 0.0,
        width: 1.0,
        height: 1.0,
    };

    #[tokio::test]
    async fn cancelling_a_picture_settles_it_and_drops_the_late_result() {
        let chat = MockOpenAiServer::start(OpenAiMode::Normal).await;
        let (harness, sink, _on_token) = make_harness(chat.base_url(), TokenBudget::default());
        let service = Arc::new(LatePictureService::default());
        let card = harness
            .core
            .begin_image_card(&harness.workspace_id, "Thinking about your idea")
            .expect("card");
        let run = {
            let (core, service, card, sink) = (
                harness.core.clone(),
                service.clone(),
                card.clone(),
                sink.clone(),
            );
            tokio::spawn(async move {
                core.complete_reference_image(&card, "worn chest", service.as_ref(), &sink)
                    .await
            })
        };
        wait_until("service called", || service.called.load(Ordering::SeqCst)).await;

        let cancelled = harness
            .core
            .cancel_image_card(&harness.workspace_id, &card.id)
            .expect("cancel");
        assert_eq!(cancelled.state, "cancelled");
        assert!(cancelled.error.is_none(), "a cancel is not a failure");
        let progress_before = harness.count("Late progress");

        service.release.store(true, Ordering::SeqCst);
        assert!(run.await.expect("join").is_err(), "nothing is delivered");
        let stored = harness
            .store
            .get_image_card(&card.id)
            .expect("read")
            .expect("card");
        assert_eq!(
            stored.state, "cancelled",
            "the late picture changed nothing"
        );
        assert!(stored.version_id.is_none());
        assert_eq!(harness.count("delivery:card_moved:"), 0);
        assert_eq!(harness.count("delivery:error:"), 0);
        assert_eq!(harness.count("Late progress"), progress_before);
        let _ = std::fs::remove_dir_all(&harness.root);
    }

    #[tokio::test]
    async fn cancelling_a_revision_keeps_the_earlier_picture_and_its_approval() {
        let chat = MockOpenAiServer::start(OpenAiMode::Normal).await;
        let (harness, sink, _on_token) = make_harness(chat.base_url(), TokenBudget::default());
        let image_server = MockMollyServer::start(MollyMode::ImageService).await;
        let card = harness
            .core
            .begin_image_card(&harness.workspace_id, "Thinking about your idea")
            .expect("card");
        let first = harness
            .core
            .complete_reference_image(
                &card,
                "worn chest",
                &fast_client(&image_server.base_url(), 10),
                &sink,
            )
            .await
            .expect("first picture");
        let v1 = first.version_id.clone().expect("v1");
        harness
            .core
            .approve_image(&harness.workspace_id, &v1)
            .expect("approve");

        let service = Arc::new(LatePictureService::default());
        let pending = harness
            .core
            .begin_image_revision(&first, "Thinking about your change")
            .expect("pending");
        let run = {
            let (core, service, sink, v1) = (
                harness.core.clone(),
                service.clone(),
                sink.clone(),
                v1.clone(),
            );
            tokio::spawn(async move {
                core.complete_image_edit(&pending, &v1, WHOLE, "darker", service.as_ref(), &sink)
                    .await
            })
        };
        wait_until("service called", || service.called.load(Ordering::SeqCst)).await;
        let settled = harness
            .core
            .cancel_image_card(&harness.workspace_id, &card.id)
            .expect("cancel");
        service.release.store(true, Ordering::SeqCst);
        assert!(run.await.expect("join").is_err());

        let stored = harness
            .store
            .get_image_card(&card.id)
            .expect("read")
            .expect("card");
        for shown in [&settled, &stored] {
            assert_eq!(shown.state, "ready", "the earlier picture is usable again");
            assert_eq!(shown.version_id.as_deref(), Some(v1.as_str()));
            assert!(shown.error.is_none());
        }
        assert!(harness.store.is_image_approved(&v1).expect("approved"));
        let asset_id = stored.asset_id.expect("asset");
        assert_eq!(
            harness.store.list_versions(&asset_id).expect("list").len(),
            1,
            "no version was added by the cancelled change"
        );

        // A new change on the same card works normally afterwards.
        let again = harness
            .store
            .get_image_card(&card.id)
            .expect("read")
            .expect("card");
        let pending = harness
            .core
            .begin_image_revision(&again, "Thinking about your change")
            .expect("pending again");
        let revised = harness
            .core
            .complete_image_edit(
                &pending,
                &v1,
                WHOLE,
                "darker",
                &fast_client(&image_server.base_url(), 10),
                &sink,
            )
            .await
            .expect("second change");
        assert_eq!(revised.state, "ready");
        assert_ne!(revised.version_id.as_deref(), Some(v1.as_str()));
        let _ = std::fs::remove_dir_all(&harness.root);
    }

    #[tokio::test]
    async fn cancelling_a_picture_tells_the_service_to_stop() {
        let chat = MockOpenAiServer::start(OpenAiMode::Normal).await;
        let (harness, sink, _on_token) = make_harness(chat.base_url(), TokenBudget::default());
        let server = MockMollyServer::start(MollyMode::SlowRunning).await;
        let client = fast_client(&server.base_url(), 10);
        let card = harness
            .core
            .begin_image_card(&harness.workspace_id, "Thinking about your idea")
            .expect("card");
        let run = {
            let (core, card, sink) = (harness.core.clone(), card.clone(), sink.clone());
            tokio::spawn(async move {
                core.complete_reference_image(&card, "worn chest", &client, &sink)
                    .await
            })
        };
        wait_submission(&server, 1).await;
        harness
            .core
            .cancel_image_card(&harness.workspace_id, &card.id)
            .expect("cancel");
        let outcome = tokio::time::timeout(Duration::from_secs(5), run)
            .await
            .expect("the run stops")
            .expect("join");
        assert!(outcome.is_err());
        assert_eq!(
            server.delete_count().await,
            1,
            "the remote job is cancelled"
        );
        let _ = std::fs::remove_dir_all(&harness.root);
    }

    /// A chat model that never answers, and knows when its call ended.
    #[derive(Clone, Default)]
    struct HangingProvider {
        started: Arc<AtomicBool>,
        stopped: Arc<AtomicBool>,
    }

    struct SetOnDrop(Arc<AtomicBool>);
    impl Drop for SetOnDrop {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    #[async_trait]
    impl ChatStreamProvider for HangingProvider {
        async fn stream_reply(
            &self,
            _messages: &[ChatMessage],
            _tx: mpsc::Sender<String>,
        ) -> Result<(), String> {
            let _guard = SetOnDrop(self.stopped.clone());
            self.started.store(true, Ordering::SeqCst);
            std::future::pending().await
        }
    }

    #[tokio::test]
    async fn cancelling_while_the_prompt_is_written_frees_the_chat_model() {
        let chat = MockOpenAiServer::start(OpenAiMode::Normal).await;
        let (harness, sink, _on_token) = make_harness(chat.base_url(), TokenBudget::default());
        let provider = HangingProvider::default();
        let scheduler = Arc::new(LlmScheduler::new(TokenBudget::default()));
        let core = {
            let provider = provider.clone();
            Arc::new(ConversationCore::new(
                harness.store.clone(),
                scheduler.clone(),
                Arc::new(move || {
                    let provider: Arc<dyn ChatStreamProvider> = Arc::new(provider.clone());
                    Some((provider, "vision-a".to_string()))
                }),
                Vec::new(),
                Arc::new(SystemClock),
            ))
        };
        let service = Arc::new(LatePictureService::default());
        let card = core
            .begin_image_card(&harness.workspace_id, "Thinking about your idea")
            .expect("card");
        let run = {
            let (core, service, card, sink) =
                (core.clone(), service.clone(), card.clone(), sink.clone());
            tokio::spawn(async move {
                core.complete_reference_image(&card, "worn chest", service.as_ref(), &sink)
                    .await
            })
        };
        wait_until("prompt being written", || {
            provider.started.load(Ordering::SeqCst)
        })
        .await;
        core.cancel_image_card(&harness.workspace_id, &card.id)
            .expect("cancel");
        let outcome = tokio::time::timeout(Duration::from_secs(2), run)
            .await
            .expect("the run stops without waiting for the model")
            .expect("join");
        assert!(outcome.is_err());
        assert!(!scheduler.is_running(), "the chat model is free again");
        assert!(
            !service.called.load(Ordering::SeqCst),
            "no picture was asked for"
        );
        wait_until("the model call to be stopped", || {
            provider.stopped.load(Ordering::SeqCst)
        })
        .await;
        let _ = std::fs::remove_dir_all(&harness.root);
    }

    #[tokio::test]
    async fn a_picture_finishing_after_its_chat_was_deleted_writes_nothing() {
        let chat = MockOpenAiServer::start(OpenAiMode::Normal).await;
        let (harness, sink, _on_token) = make_harness(chat.base_url(), TokenBudget::default());
        let service = Arc::new(LatePictureService::default());
        let card = harness
            .core
            .begin_image_card(&harness.workspace_id, "Thinking about your idea")
            .expect("card");
        let run = {
            let (core, service, card, sink) = (
                harness.core.clone(),
                service.clone(),
                card.clone(),
                sink.clone(),
            );
            tokio::spawn(async move {
                core.complete_reference_image(&card, "worn chest", service.as_ref(), &sink)
                    .await
            })
        };
        wait_until("service called", || service.called.load(Ordering::SeqCst)).await;
        harness
            .core
            .cancel_workspace_pictures(&harness.workspace_id)
            .expect("cancel all");
        harness
            .store
            .delete_workspace(&harness.workspace_id)
            .expect("delete");
        service.release.store(true, Ordering::SeqCst);
        assert!(run.await.expect("join").is_err());
        assert!(harness
            .store
            .get_image_card(&card.id)
            .expect("read")
            .is_none());
        assert_eq!(harness.count("delivery:error:"), 0);
        let _ = std::fs::remove_dir_all(&harness.root);
    }

    #[tokio::test]
    async fn only_a_picture_in_progress_in_this_chat_can_be_cancelled() {
        let chat = MockOpenAiServer::start(OpenAiMode::Normal).await;
        let (harness, sink, _on_token) = make_harness(chat.base_url(), TokenBudget::default());
        let image_server = MockMollyServer::start(MollyMode::ImageService).await;
        let card = harness
            .core
            .begin_image_card(&harness.workspace_id, "Thinking about your idea")
            .expect("card");
        let other = harness.store.create_workspace("Other").expect("other");
        assert!(harness.core.cancel_image_card(&other.id, &card.id).is_err());
        assert_eq!(
            harness
                .store
                .get_image_card(&card.id)
                .expect("read")
                .expect("card")
                .state,
            "creating",
            "another chat cannot touch it"
        );
        let ready = harness
            .core
            .complete_reference_image(
                &card,
                "worn chest",
                &fast_client(&image_server.base_url(), 10),
                &sink,
            )
            .await
            .expect("picture");
        // Cancelling just after it finished returns the finished card.
        let after = harness
            .core
            .cancel_image_card(&harness.workspace_id, &card.id)
            .expect("already finished");
        assert_eq!(after.state, "ready");
        assert_eq!(after.version_id, ready.version_id);
        assert_eq!(after.stage, ready.stage, "nothing was rewritten");
        let _ = std::fs::remove_dir_all(&harness.root);
    }

    #[tokio::test]
    async fn a_model_interrupted_by_closing_the_app_never_blocks_make_it() {
        let chat = MockOpenAiServer::start(OpenAiMode::Normal).await;
        let (harness, _sink, _on_token) = make_harness(chat.base_url(), TokenBudget::default());
        save_brief(&harness.store, &harness.workspace_id, &test_brief()).expect("brief");
        let engine = JobEngine::with_system_clock(harness.store.clone());
        let begin = || {
            harness
                .core
                .begin_generation(&harness.workspace_id, None, &engine)
                .expect("begin")
        };
        // The app closes: the worker is gone and startup recovery
        // leaves the never-submitted job waiting with nobody on it.
        drop(begin());
        let recovered = engine.recover_on_startup().expect("recover");
        assert_eq!(recovered.len(), 1);
        assert_eq!(recovered[0].status.as_str(), "pending");
        let again = begin();
        assert!(
            matches!(again, ConfirmOutcome::Started(_)),
            "Make it works again after a restart, got {again:?}"
        );
        let _ = std::fs::remove_dir_all(&harness.root);
    }

    #[tokio::test]
    async fn a_model_whose_answer_was_lost_never_blocks_make_it() {
        let chat = MockOpenAiServer::start(OpenAiMode::Normal).await;
        let (harness, _sink, _on_token) = make_harness(chat.base_url(), TokenBudget::default());
        save_brief(&harness.store, &harness.workspace_id, &test_brief()).expect("brief");
        let engine = JobEngine::with_system_clock(harness.store.clone());
        let begin = || {
            harness
                .core
                .begin_generation(&harness.workspace_id, None, &engine)
                .expect("begin")
        };
        // The run ended without a known outcome: the row deliberately
        // stays "running" for reconciliation, but no worker is left.
        drop(begin());
        let jobs = harness
            .store
            .list_jobs_by_workspace(&harness.workspace_id)
            .expect("jobs");
        assert_eq!(jobs[0].status, "running");
        let again = begin();
        assert!(
            matches!(again, ConfirmOutcome::Started(_)),
            "Make it works once nothing is working on the old job, got {again:?}"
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

    // ---- Milestone 4 review-loop tests (scripted backend/reviewer) ----

    use crate::agents::review::{
        ChecklistEntry, MustHaveStatus, ReviewOutcome, Reviewer, ViewRenderer,
    };
    use crate::render::offscreen::ReviewView;
    use std::collections::VecDeque;

    type ScriptedResults = Arc<Mutex<VecDeque<Result<Vec<u8>, String>>>>;
    type RecordedPrompts = Arc<Mutex<Vec<(Option<String>, serde_json::Value)>>>;

    #[derive(Clone)]
    struct ScriptedBackend {
        results: ScriptedResults,
        prompts: RecordedPrompts,
    }

    impl ScriptedBackend {
        fn new(results: Vec<Result<Vec<u8>, String>>) -> Self {
            ScriptedBackend {
                results: Arc::new(Mutex::new(results.into())),
                prompts: Arc::new(Mutex::new(Vec::new())),
            }
        }
        fn submissions(&self) -> usize {
            self.prompts.lock().expect("prompts").len()
        }
        fn prompt_at(&self, index: usize) -> String {
            self.prompts.lock().expect("prompts")[index]
                .0
                .clone()
                .unwrap_or_default()
        }
    }

    #[async_trait]
    impl ModelBackend for ScriptedBackend {
        async fn generate_model(
            &self,
            prompt: Option<String>,
            _image_base64: Option<String>,
            _external_id: &str,
            params: serde_json::Value,
            _cancelled: &AtomicBool,
            _progress: &ProgressCallback,
            _on_submission_unknown: &Arc<dyn Fn() + Send + Sync>,
            _lease_check: &Arc<dyn Fn() -> bool + Send + Sync>,
        ) -> Result<Vec<u8>, String> {
            self.prompts.lock().expect("prompts").push((prompt, params));
            self.results
                .lock()
                .expect("results")
                .pop_front()
                .unwrap_or_else(|| Err("no scripted result left".to_string()))
        }
    }

    #[derive(Clone)]
    struct ScriptedReviewer {
        outcomes: Arc<Mutex<VecDeque<Result<ReviewOutcome, String>>>>,
        calls: Arc<Mutex<usize>>,
        /// Whether all six temp images existed during each review.
        temp_seen: Arc<Mutex<Vec<bool>>>,
        store_root: PathBuf,
        flip_cancel: Option<Arc<AtomicBool>>,
    }

    #[async_trait]
    impl Reviewer for ScriptedReviewer {
        async fn review_candidate(
            &self,
            _workspace_id: &str,
            job_id: &str,
            _brief: &Brief,
            views: &[(ReviewView, Vec<u8>)],
            _approved_reference_data_url: Option<&str>,
        ) -> Result<ReviewOutcome, String> {
            *self.calls.lock().expect("calls") += 1;
            let dir = self.store_root.join("tmp").join("review").join(job_id);
            let all_present = views.len() == 6
                && ReviewView::ALL
                    .iter()
                    .all(|v| dir.join(v.file_name()).exists());
            self.temp_seen.lock().expect("temp_seen").push(all_present);
            if let Some(flag) = &self.flip_cancel {
                flag.store(true, Ordering::SeqCst);
            }
            self.outcomes
                .lock()
                .expect("outcomes")
                .pop_front()
                .unwrap_or_else(|| Err("no scripted review left".to_string()))
        }
    }

    /// A reviewer that never returns (until its future is dropped):
    /// proves cancellation does not wait for the reviewer.
    struct HangingReviewer {
        entered: Arc<AtomicBool>,
    }

    #[async_trait]
    impl Reviewer for HangingReviewer {
        async fn review_candidate(
            &self,
            _workspace_id: &str,
            _job_id: &str,
            _brief: &Brief,
            _views: &[(ReviewView, Vec<u8>)],
            _approved_reference_data_url: Option<&str>,
        ) -> Result<ReviewOutcome, String> {
            self.entered.store(true, Ordering::SeqCst);
            loop {
                tokio::time::sleep(StdDuration::from_secs(3600)).await;
            }
        }
    }

    struct FakeRenderer;

    #[async_trait]
    impl ViewRenderer for FakeRenderer {
        async fn render_views(
            &self,
            _store: &Store,
            _version: &AssetVersion,
        ) -> Result<Vec<(ReviewView, Vec<u8>)>, String> {
            // One tiny real PNG per view (distinctness is the real
            // renderer's job; the loop tests only need six views).
            let mut png: Vec<u8> = Vec::new();
            {
                let mut encoder = png::Encoder::new(&mut png, 2, 2);
                encoder.set_color(png::ColorType::Rgba);
                encoder.set_depth(png::BitDepth::Eight);
                let mut writer = encoder.write_header().map_err(|e| e.to_string())?;
                writer
                    .write_image_data(&[200u8, 30, 30, 255].repeat(4))
                    .map_err(|e| e.to_string())?;
            }
            Ok(ReviewView::ALL.iter().map(|v| (*v, png.clone())).collect())
        }
    }

    struct FailingRenderer;

    #[async_trait]
    impl ViewRenderer for FailingRenderer {
        async fn render_views(
            &self,
            _store: &Store,
            _version: &AssetVersion,
        ) -> Result<Vec<(ReviewView, Vec<u8>)>, String> {
            Err("no GPU adapter for offscreen render: none available".to_string())
        }
    }

    fn two_must_have_brief() -> Brief {
        Brief {
            must_haves: vec!["curved lid".to_string(), "iron bands".to_string()],
            ..test_brief()
        }
    }

    fn outcome(brief: &Brief, met: &[bool], discrepancies: &[&str], score: i64) -> ReviewOutcome {
        ReviewOutcome {
            checklist: brief
                .must_haves
                .iter()
                .enumerate()
                .map(|(i, must_have)| ChecklistEntry {
                    must_have: must_have.clone(),
                    status: if met.get(i).copied().unwrap_or(false) {
                        MustHaveStatus::Met
                    } else {
                        MustHaveStatus::Unmet
                    },
                    note: "scripted".to_string(),
                })
                .collect(),
            discrepancies: discrepancies.iter().map(|s| s.to_string()).collect(),
            score,
        }
    }

    fn prepared_literal(
        workspace_id: &str,
        brief: Brief,
        supports_edit: bool,
    ) -> PreparedGeneration {
        PreparedGeneration {
            workspace_id: workspace_id.to_string(),
            frozen_brief: brief,
            prompt: "a worn treasure chest".to_string(),
            supports_edit,
            path: GenerationPath::TextTo3d,
            approved_image_version_id: None,
            image_base64: None,
        }
    }

    fn event_sink() -> (DeliverySink, Arc<Mutex<Vec<DeliveryEvent>>>) {
        let events: Arc<Mutex<Vec<DeliveryEvent>>> = Arc::new(Mutex::new(Vec::new()));
        let captured = events.clone();
        (
            Arc::new(move |event: DeliveryEvent| {
                captured.lock().expect("events").push(event);
            }),
            events,
        )
    }

    fn stages_of(events: &[DeliveryEvent]) -> Vec<String> {
        events
            .iter()
            .filter_map(|e| match &e.kind {
                DeliveryKind::Progress { stage, .. } => Some(stage.clone()),
                DeliveryKind::JobStarted { stage } => Some(stage.clone()),
                _ => None,
            })
            .collect()
    }

    fn cube(scale: f32) -> Vec<u8> {
        crate::tools::stub::build_cube_glb(scale)
    }

    #[tokio::test]
    async fn three_nonexact_candidates_deliver_only_the_closest() {
        let chat = MockOpenAiServer::start(OpenAiMode::Normal).await;
        let (harness, _sink, _on_token) = make_harness(chat.base_url(), TokenBudget::default());
        let brief = two_must_have_brief();
        let engine = JobEngine::with_system_clock(harness.store.clone());
        let backend = ScriptedBackend::new(vec![Ok(cube(1.0)), Ok(cube(1.1)), Ok(cube(0.9))]);
        let reviewer = ScriptedReviewer {
            outcomes: Arc::new(Mutex::new(
                vec![
                    // Attempt 1: far (70), one must-have met.
                    Ok(outcome(
                        &brief,
                        &[true, false],
                        &["the bands are missing"],
                        70,
                    )),
                    // Attempt 2: good (85), both must-haves met, one discrepancy.
                    Ok(outcome(
                        &brief,
                        &[true, true],
                        &["the lid paint is slightly off"],
                        85,
                    )),
                    // Attempt 3: highest score, but no must-haves met.
                    Ok(outcome(
                        &brief,
                        &[false, false],
                        &["it reads as a flat box"],
                        95,
                    )),
                ]
                .into(),
            )),
            calls: Arc::new(Mutex::new(0)),
            temp_seen: Arc::new(Mutex::new(Vec::new())),
            store_root: harness.root.clone(),
            flip_cancel: None,
        };
        let temp_seen = reviewer.temp_seen.clone();
        let (sink, events) = event_sink();
        let prepared = prepared_literal(&harness.workspace_id, brief.clone(), false);
        let cancelled = Arc::new(AtomicBool::new(false));
        let executed = harness
            .core
            .execute_generation_reviewed(
                &prepared,
                &engine,
                &backend,
                &cancelled,
                None,
                &sink,
                Some(Arc::new(reviewer)),
                Some(Arc::new(FakeRenderer)),
            )
            .await
            .expect("reviewed run(delivers closest)");

        assert_eq!(
            backend.submissions(),
            3,
            "three attempts including the first"
        );
        // Closest = attempt 2 (both must-haves met beats attempt 3's score).
        let bundles = harness
            .store
            .list_assets_with_versions(&harness.workspace_id)
            .expect("bundles");
        assert_eq!(bundles.len(), 1);
        assert_eq!(bundles[0].versions.len(), 3);
        assert_eq!(executed.version_id, bundles[0].versions[1].id);
        assert_eq!(executed.attempts, 3);
        let job = engine.get(&executed.job_id).expect("job").expect("job row");
        assert_eq!(
            job.result_version_id.as_deref(),
            Some(executed.version_id.as_str())
        );
        assert!(
            executed.message.contains("lid paint is slightly off"),
            "message: {}",
            executed.message
        );
        assert!(
            executed.message.contains("closest"),
            "message: {}",
            executed.message
        );
        assert!(
            !executed.message.contains("matches your brief"),
            "message: {}",
            executed.message
        );

        // Stage names only, via the delivery queue; temp images
        // existed during every review and are gone afterwards.
        let stages = stages_of(&events.lock().expect("events"));
        assert!(
            stages.iter().any(|s| s == "Checking the result"),
            "{stages:?}"
        );
        assert!(
            stages.iter().any(|s| s == "Trying a fresh approach"),
            "{stages:?}"
        );
        assert!(
            stages.iter().any(|s| s == "Trying a refinement"),
            "{stages:?}"
        );
        assert_eq!(
            *temp_seen.lock().expect("temp_seen"),
            vec![true, true, true]
        );
        assert!(
            !harness
                .root
                .join("tmp")
                .join("review")
                .join(&executed.job_id)
                .exists(),
            "no review images remain after delivery"
        );
        // Attempt prompts vary to fix the mismatch, retaining style.
        assert!(
            backend.prompt_at(1).contains("bands are missing"),
            "attempt2 prompt: {}",
            backend.prompt_at(1)
        );
        assert!(
            backend.prompt_at(1).contains("stylised"),
            "attempt2 keeps style: {}",
            backend.prompt_at(1)
        );
        assert!(
            backend.prompt_at(2).contains("lid paint is slightly off"),
            "attempt3 prompt: {}",
            backend.prompt_at(2)
        );
        // Exactly one completion delivery, for the closest version.
        let completion_count = events
            .lock()
            .expect("events")
            .iter()
            .filter(|e| matches!(e.kind, DeliveryKind::Completed { .. }))
            .count();
        assert_eq!(completion_count, 1);
        let _ = std::fs::remove_dir_all(&harness.root);
    }

    /// Builds a chest-like GLB for the Milestone 5 scenario: a wood
    /// body box, a lighter wood lid box, and two iron bands, each a
    /// named mesh with its own material colour. `scale` varies the
    /// size so a revision produces different bytes.
    fn chest_glb(scale: f32) -> Vec<u8> {
        // (centre, size, material index) — body, lid, two bands.
        let boxes: [([f32; 3], [f32; 3], usize); 4] = [
            ([0.0, -0.30 * scale, 0.0], [1.6, 0.9, 1.0], 0),
            ([0.0, 0.35 * scale, 0.0], [1.6, 0.5, 1.0], 1),
            ([-0.5, 0.05 * scale, 0.0], [0.18, 1.4, 1.08], 2),
            ([0.5, 0.05 * scale, 0.0], [0.18, 1.4, 1.08], 2),
        ];
        let names = ["Body", "Lid", "BandLeft", "BandRight"];
        let mut positions: Vec<[f32; 3]> = Vec::new();
        let mut normals: Vec<[f32; 3]> = Vec::new();
        let mut indices: Vec<u32> = Vec::new();
        for (centre, size, _) in &boxes {
            let h = [size[0] * 0.5, size[1] * 0.5, size[2] * 0.5];
            let faces: [([f32; 3], [[f32; 3]; 4]); 6] = [
                (
                    [1.0, 0.0, 0.0],
                    [
                        [h[0], -h[1], -h[2]],
                        [h[0], -h[1], h[2]],
                        [h[0], h[1], h[2]],
                        [h[0], h[1], -h[2]],
                    ],
                ),
                (
                    [-1.0, 0.0, 0.0],
                    [
                        [-h[0], -h[1], h[2]],
                        [-h[0], -h[1], -h[2]],
                        [-h[0], h[1], -h[2]],
                        [-h[0], h[1], h[2]],
                    ],
                ),
                (
                    [0.0, 1.0, 0.0],
                    [
                        [-h[0], h[1], h[2]],
                        [h[0], h[1], h[2]],
                        [h[0], h[1], -h[2]],
                        [-h[0], h[1], -h[2]],
                    ],
                ),
                (
                    [0.0, -1.0, 0.0],
                    [
                        [-h[0], -h[1], -h[2]],
                        [h[0], -h[1], -h[2]],
                        [h[0], -h[1], h[2]],
                        [-h[0], -h[1], h[2]],
                    ],
                ),
                (
                    [0.0, 0.0, 1.0],
                    [
                        [-h[0], -h[1], h[2]],
                        [-h[0], h[1], h[2]],
                        [h[0], h[1], h[2]],
                        [h[0], -h[1], h[2]],
                    ],
                ),
                (
                    [0.0, 0.0, -1.0],
                    [
                        [h[0], -h[1], -h[2]],
                        [-h[0], h[1], -h[2]],
                        [-h[0], h[1], h[2]],
                        [h[0], -h[1], h[2]],
                    ],
                ),
            ];
            let mut local_base = 0u32;
            for (normal, corners) in &faces {
                let base = local_base;
                local_base += 4;
                for corner in corners {
                    positions.push([
                        centre[0] + corner[0],
                        centre[1] + corner[1],
                        centre[2] + corner[2],
                    ]);
                    normals.push(*normal);
                }
                indices.extend_from_slice(&[base, base + 1, base + 2, base, base + 2, base + 3]);
            }
        }
        let mut bin: Vec<u8> = Vec::new();
        for v in &positions {
            for x in v {
                bin.extend_from_slice(&x.to_le_bytes());
            }
        }
        for v in &normals {
            for x in v {
                bin.extend_from_slice(&x.to_le_bytes());
            }
        }
        let pos_len = positions.len() * 12;
        let norm_len = normals.len() * 12;
        let idx_offset = bin.len();
        for i in &indices {
            bin.extend_from_slice(&i.to_le_bytes());
        }
        while !bin.len().is_multiple_of(4) {
            bin.push(0);
        }

        let mut accessors: Vec<serde_json::Value> = Vec::new();
        let mut meshes: Vec<serde_json::Value> = Vec::new();
        let mut nodes: Vec<serde_json::Value> = Vec::new();
        for (i, (centre, size, material)) in boxes.iter().enumerate() {
            let min = [
                centre[0] - size[0] * 0.5,
                centre[1] - size[1] * 0.5,
                centre[2] - size[2] * 0.5,
            ];
            let max = [
                centre[0] + size[0] * 0.5,
                centre[1] + size[1] * 0.5,
                centre[2] + size[2] * 0.5,
            ];
            accessors.push(serde_json::json!({
                "bufferView": 0, "byteOffset": i * 24 * 12, "componentType": 5126,
                "count": 24, "type": "VEC3",
                "min": min, "max": max,
            }));
            accessors.push(serde_json::json!({
                "bufferView": 1, "byteOffset": i * 24 * 12, "componentType": 5126,
                "count": 24, "type": "VEC3",
            }));
            accessors.push(serde_json::json!({
                "bufferView": 2, "byteOffset": i * 36 * 4, "componentType": 5125,
                "count": 36, "type": "SCALAR",
            }));
            meshes.push(serde_json::json!({"name": names[i], "primitives": [{
                "attributes": {"POSITION": i * 3, "NORMAL": i * 3 + 1},
                "indices": i * 3 + 2, "mode": 4, "material": material,
            }]}));
            nodes.push(serde_json::json!({"mesh": i, "name": names[i]}));
        }
        let json = serde_json::to_string(&serde_json::json!({
            "asset": {"version": "2.0", "generator": "Molly chest scenario mock"},
            "scene": 0,
            "scenes": [{"nodes": [0, 1, 2, 3]}],
            "nodes": nodes,
            "meshes": meshes,
            "materials": [
                {"name": "Wood", "pbrMetallicRoughness": {"baseColorFactor": [0.48, 0.27, 0.12, 1.0]}},
                {"name": "WoodLight", "pbrMetallicRoughness": {"baseColorFactor": [0.58, 0.36, 0.18, 1.0]}},
                {"name": "Iron", "pbrMetallicRoughness": {"baseColorFactor": [0.28, 0.30, 0.34, 1.0]}},
            ],
            "accessors": accessors,
            "bufferViews": [
                {"buffer": 0, "byteOffset": 0, "byteLength": pos_len},
                {"buffer": 0, "byteOffset": pos_len, "byteLength": norm_len},
                {"buffer": 0, "byteOffset": idx_offset, "byteLength": indices.len() * 4},
            ],
            "buffers": [{"byteLength": bin.len()}],
        }))
        .expect("serialize chest glb json");
        let mut json_bytes = json.into_bytes();
        while !json_bytes.len().is_multiple_of(4) {
            json_bytes.push(b' ');
        }
        let total_len = 12 + 8 + json_bytes.len() + 8 + bin.len();
        let mut glb: Vec<u8> = Vec::with_capacity(total_len);
        glb.extend_from_slice(b"glTF");
        glb.extend_from_slice(&2u32.to_le_bytes());
        glb.extend_from_slice(&(total_len as u32).to_le_bytes());
        glb.extend_from_slice(&(json_bytes.len() as u32).to_le_bytes());
        glb.extend_from_slice(b"JSON");
        glb.extend_from_slice(&json_bytes);
        glb.extend_from_slice(&(bin.len() as u32).to_le_bytes());
        glb.extend_from_slice(b"BIN\0");
        glb.extend_from_slice(&bin);
        glb
    }

    /// Mean colour of the non-background (foreground) pixels of a
    /// rendered view PNG, plus the foreground pixel count.
    fn foreground_mean(png: &[u8]) -> (usize, [f64; 3]) {
        let image = image::load_from_memory(png)
            .expect("decode render png")
            .to_rgba8();
        let bg = image.get_pixel(0, 0).0;
        let (mut count, mut sum) = (0usize, [0f64; 3]);
        for pixel in image.pixels() {
            let c = pixel.0;
            let differs = (0..3).any(|i| (c[i] as i32 - bg[i] as i32).abs() > 24);
            if differs {
                count += 1;
                for i in 0..3 {
                    sum[i] += c[i] as f64;
                }
            }
        }
        if count == 0 {
            return (0, [0.0; 3]);
        }
        (
            count,
            [
                sum[0] / count as f64,
                sum[1] / count as f64,
                sum[2] / count as f64,
            ],
        )
    }

    /// Milestone 5 acceptance: the Product Spec chest scenario with
    /// mock services — scripted chat and a confirmed brief, mock
    /// generation, Creator review, a delivery that opens the podium,
    /// a validated export to the changed export folder, a re-read of
    /// the exported GLB (inspector traits + renderer pixel check
    /// against the source render), then a store reopen ("restart")
    /// where the prior asset and its version stay readable,
    /// re-exportable, and untouched by a later revision. Real-model
    /// behaviour is not claimed by this test.
    #[tokio::test]
    async fn chest_scenario_end_to_end_with_mock_services() {
        use crate::inspector::inspect_glb_file;
        use crate::render::offscreen::{render_views_for_glb_bytes, RenderError, ReviewView};
        use crate::service_protocol::ServiceCapabilities;
        use crate::tools::export::{export_version, EXPORT_DIR_SETTING};

        let chat = MockOpenAiServer::start(OpenAiMode::Normal).await;
        let (harness, _sink, _on_token) = make_harness(chat.base_url(), TokenBudget::default());
        let workspace_id = harness.workspace_id.clone();
        let root = harness.root.clone();
        let downloads =
            std::env::temp_dir().join(format!("molly-chest-dl-{}", uuid::Uuid::new_v4()));

        // Scripted beginner chat: "a chest for my game". The brief
        // is saved and then confirmed through the same preparation
        // the app's Make button uses.
        let brief = Brief {
            title: "Treasure chest".to_string(),
            intended_use: "a game".to_string(),
            must_haves: vec!["curved lid".to_string(), "iron bands".to_string()],
            preferences: vec!["worn edges".to_string()],
            style: "stylised".to_string(),
            materials: vec!["wood".to_string(), "iron".to_string()],
            polygon_target: Some(5000),
        };
        save_brief(&harness.store, &workspace_id, &brief).expect("save scripted brief");
        let capabilities = ServiceCapabilities {
            inputs: vec!["text".to_string()],
            outputs: vec!["glb".to_string()],
            ..ServiceCapabilities::default()
        };
        let prepared = match harness
            .core
            .prepare_generation(&workspace_id, None, Some(&capabilities))
            .await
            .expect("prepare generation")
        {
            ConfirmOutcome::Prepared(prepared) => *prepared,
            other => panic!("brief confirmation should prepare: {other:?}"),
        };

        // Mock generation service (chest bytes) + scripted Creator
        // review (exact match first time, then again for revision).
        let engine = JobEngine::with_system_clock(harness.store.clone());
        let backend = ScriptedBackend::new(vec![Ok(chest_glb(1.0)), Ok(chest_glb(1.08))]);
        let reviewer = ScriptedReviewer {
            outcomes: Arc::new(Mutex::new(
                vec![
                    Ok(outcome(&brief, &[true, true], &[], 92)),
                    Ok(outcome(&brief, &[true, true], &[], 90)),
                ]
                .into(),
            )),
            calls: Arc::new(Mutex::new(0)),
            temp_seen: Arc::new(Mutex::new(Vec::new())),
            store_root: root.clone(),
            flip_cancel: None,
        };
        let (sink, events) = event_sink();
        let cancelled = Arc::new(AtomicBool::new(false));
        let executed = harness
            .core
            .execute_generation_reviewed(
                &prepared,
                &engine,
                &backend,
                &cancelled,
                None,
                &sink,
                Some(Arc::new(reviewer)),
                Some(Arc::new(FakeRenderer)),
            )
            .await
            .expect("reviewed chest generation");
        assert_eq!(executed.attempts, 1, "exact first candidate");

        // Delivery opens the podium with the selected version.
        let completed: Vec<_> = events
            .lock()
            .expect("events")
            .iter()
            .filter_map(|e| match &e.kind {
                DeliveryKind::Completed {
                    version_id,
                    opens_podium,
                    ..
                } => Some((version_id.clone(), *opens_podium)),
                _ => None,
            })
            .collect();
        assert_eq!(completed.len(), 1, "exactly one completion delivery");
        assert_eq!(
            completed[0].0.as_deref(),
            Some(executed.version_id.as_str())
        );
        assert!(completed[0].1, "delivery must open the podium");

        let source_version = harness
            .store
            .get_version(&executed.version_id)
            .expect("load version")
            .expect("version row");
        let source_bytes = harness
            .store
            .read_blob(&source_version.blob_hash)
            .expect("read source blob");
        assert_eq!(source_bytes, chest_glb(1.0), "mock bytes stored untouched");
        assert_eq!(source_version.traits.triangle_count, 48);

        // Export the selected version into the changed export
        // folder setting; the written file is re-read and validated.
        harness
            .store
            .set_setting(EXPORT_DIR_SETTING, &downloads.to_string_lossy())
            .expect("set export folder");
        let record = export_version(&harness.store, &executed.version_id, None)
            .expect("export selected version");
        let exported_path = PathBuf::from(&record.path);
        assert!(exported_path.starts_with(&downloads));
        let exported_bytes = std::fs::read(&exported_path).expect("re-read export");
        assert_eq!(
            crate::store::hash_bytes(&exported_bytes),
            source_version.blob_hash,
            "export hash matches the source blob"
        );
        assert_eq!(exported_bytes, source_bytes, "export is a byte-exact copy");

        // Reopen the exported GLB through the inspector: same traits
        // as the stored version.
        let exported_traits = inspect_glb_file(&exported_path).expect("inspect exported glb");
        assert_eq!(
            exported_traits.triangle_count,
            source_version.traits.triangle_count
        );
        assert_eq!(
            exported_traits.has_texture,
            source_version.traits.has_texture
        );
        assert_eq!(exported_traits.has_uv, source_version.traits.has_uv);
        assert_eq!(
            exported_traits.has_named_parts,
            source_version.traits.has_named_parts
        );
        assert!(exported_traits.has_named_parts, "chest parts are named");

        // Expected appearance: render both source and export with
        // the real offscreen renderer and compare key colours.
        // Only this comparison is skipped when the machine has no
        // GPU adapter at all; every other render error still fails,
        // and the export/reopen/revision assertions below always run.
        let source_rendered = render_views_for_glb_bytes(&source_bytes, 128).await;
        let exported_rendered = render_views_for_glb_bytes(&exported_bytes, 128).await;
        let both_views = match (source_rendered, exported_rendered) {
            (Ok(source), Ok(exported)) => Some((source, exported)),
            // Any other render failure fails the test, even when the
            // other side simply has no adapter: skipping is only for
            // adapter absence on its own.
            (Err(RenderError::Other(msg)), _) => panic!("render source: {msg}"),
            (_, Err(RenderError::Other(msg))) => panic!("render exported: {msg}"),
            (Err(RenderError::NoAdapter(_)), _) | (_, Err(RenderError::NoAdapter(_))) => None,
        };
        if let Some((source_views, exported_views)) = both_views {
            let front = |views: &[(ReviewView, Vec<u8>)]| {
                views
                    .iter()
                    .find(|(view, _)| *view == ReviewView::Front)
                    .map(|(_, png)| png.clone())
                    .expect("front view")
            };
            let (source_count, source_mean) = foreground_mean(&front(&source_views));
            let (exported_count, exported_mean) = foreground_mean(&front(&exported_views));
            assert!(
                source_count > 200,
                "source render drew a model: {source_count}"
            );
            assert!(
                exported_count > 200,
                "export render drew a model: {exported_count}"
            );
            for i in 0..3 {
                assert!(
                    (source_mean[i] - exported_mean[i]).abs() < 14.0,
                    "channel {i} moved: source {:?} vs exported {:?}",
                    source_mean,
                    exported_mean
                );
            }
            // Key colours read as wood: warm red over green over blue.
            assert!(
                exported_mean[0] > exported_mean[1] + 8.0
                    && exported_mean[1] > exported_mean[2] + 4.0,
                "expected a warm wood foreground, got {exported_mean:?}"
            );
        }

        // A revision run afterwards must not overwrite the accepted
        // version or its export.
        let prepared_revision = PreparedGeneration {
            supports_edit: true,
            ..prepared.clone()
        };
        harness
            .core
            .execute_generation_reviewed(
                &prepared_revision,
                &engine,
                &backend,
                &cancelled,
                None,
                &sink,
                Some(Arc::new(ScriptedReviewer {
                    outcomes: Arc::new(Mutex::new(
                        vec![Ok(outcome(&brief, &[true, true], &[], 90))].into(),
                    )),
                    calls: Arc::new(Mutex::new(0)),
                    temp_seen: Arc::new(Mutex::new(Vec::new())),
                    store_root: root.clone(),
                    flip_cancel: None,
                })),
                Some(Arc::new(FakeRenderer)),
            )
            .await
            .expect("revision generation");
        drop(engine);
        drop(backend);
        drop(harness);

        // "Restart": reopen the same store. Prior assets and the
        // delivered version are readable and exportable again, and
        // the revision left the accepted bytes untouched.
        let reopened = Store::open(root.clone()).expect("reopen store");
        let bundles = reopened
            .list_assets_with_versions(&workspace_id)
            .expect("list reopened assets");
        assert!(!bundles.is_empty(), "prior asset survives reopen");
        let delivered = bundles
            .iter()
            .flat_map(|b| b.versions.iter())
            .find(|v| v.id == executed.version_id)
            .expect("delivered version still listed after reopen");
        let reread = reopened
            .read_blob(&delivered.blob_hash)
            .expect("read delivered blob after reopen");
        assert_eq!(
            reread,
            chest_glb(1.0),
            "revision did not overwrite v1 bytes"
        );
        assert_eq!(
            std::fs::read(&exported_path).expect("export still on disk"),
            chest_glb(1.0),
            "revision did not touch the exported file"
        );
        // The reopened version exports again (numbered name, setting
        // persisted across the reopen).
        let second =
            export_version(&reopened, &executed.version_id, None).expect("export after reopen");
        assert_ne!(
            second.path, record.path,
            "second export is numbered, not overwritten"
        );
        assert_eq!(
            std::fs::read(&second.path).expect("read second export"),
            chest_glb(1.0)
        );

        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&downloads);
    }

    #[tokio::test]
    async fn exact_first_candidate_means_no_second_submission() {
        let chat = MockOpenAiServer::start(OpenAiMode::Normal).await;
        let (harness, _sink, _on_token) = make_harness(chat.base_url(), TokenBudget::default());
        let brief = two_must_have_brief();
        let engine = JobEngine::with_system_clock(harness.store.clone());
        let backend = ScriptedBackend::new(vec![Ok(cube(1.0)), Ok(cube(1.1))]);
        let reviewer = ScriptedReviewer {
            outcomes: Arc::new(Mutex::new(
                vec![Ok(outcome(&brief, &[true, true], &[], 96))].into(),
            )),
            calls: Arc::new(Mutex::new(0)),
            temp_seen: Arc::new(Mutex::new(Vec::new())),
            store_root: harness.root.clone(),
            flip_cancel: None,
        };
        let (sink, events) = event_sink();
        let prepared = prepared_literal(&harness.workspace_id, brief, false);
        let cancelled = Arc::new(AtomicBool::new(false));
        let executed = harness
            .core
            .execute_generation_reviewed(
                &prepared,
                &engine,
                &backend,
                &cancelled,
                None,
                &sink,
                Some(Arc::new(reviewer)),
                Some(Arc::new(FakeRenderer)),
            )
            .await
            .expect("exact first candidate");
        assert_eq!(backend.submissions(), 1, "exact stops immediately");
        assert_eq!(executed.attempts, 1);
        assert!(
            executed.message.contains("matches your brief"),
            "message: {}",
            executed.message
        );
        assert!(
            !harness
                .root
                .join("tmp")
                .join("review")
                .join(&executed.job_id)
                .exists(),
            "no review images remain after delivery"
        );
        let _ = events;
        let _ = std::fs::remove_dir_all(&harness.root);
    }

    #[tokio::test]
    async fn cancel_during_review_cleans_up_without_a_success() {
        let chat = MockOpenAiServer::start(OpenAiMode::Normal).await;
        let (harness, _sink, _on_token) = make_harness(chat.base_url(), TokenBudget::default());
        let brief = two_must_have_brief();
        let engine = JobEngine::with_system_clock(harness.store.clone());
        let backend = ScriptedBackend::new(vec![Ok(cube(1.0)), Ok(cube(1.1))]);
        let cancelled = Arc::new(AtomicBool::new(false));
        let reviewer = ScriptedReviewer {
            outcomes: Arc::new(Mutex::new(
                vec![Ok(outcome(&brief, &[true, true], &["paint off"], 85))].into(),
            )),
            calls: Arc::new(Mutex::new(0)),
            temp_seen: Arc::new(Mutex::new(Vec::new())),
            store_root: harness.root.clone(),
            flip_cancel: Some(cancelled.clone()),
        };
        let (sink, events) = event_sink();
        let prepared = prepared_literal(&harness.workspace_id, brief, false);
        let outcome = harness
            .core
            .execute_generation_reviewed(
                &prepared,
                &engine,
                &backend,
                &cancelled,
                None,
                &sink,
                Some(Arc::new(reviewer)),
                Some(Arc::new(FakeRenderer)),
            )
            .await;
        assert!(outcome.is_err(), "cancelled run must not succeed");
        assert_eq!(
            backend.submissions(),
            1,
            "no second submission after cancel"
        );
        let events = events.lock().expect("events");
        assert!(
            !events
                .iter()
                .any(|e| matches!(e.kind, DeliveryKind::Completed { .. })),
            "a cancelled job never appears as a success"
        );
        assert!(events
            .iter()
            .any(|e| matches!(e.kind, DeliveryKind::Error { .. })));
        let finding_job = events
            .iter()
            .find_map(|e| e.job_id.clone())
            .expect("job id");
        assert!(
            !harness
                .root
                .join("tmp")
                .join("review")
                .join(&finding_job)
                .exists(),
            "no review images remain after cancel"
        );
        let job = engine.get(&finding_job).expect("job").expect("job row");
        assert_eq!(job.status.as_str(), "cancelled");
        let _ = std::fs::remove_dir_all(&harness.root);
    }

    #[tokio::test]
    async fn exact_candidate_wins_over_a_higher_scored_nonexact_one() {
        let chat = MockOpenAiServer::start(OpenAiMode::Normal).await;
        let (harness, _sink, _on_token) = make_harness(chat.base_url(), TokenBudget::default());
        let brief = two_must_have_brief();
        let engine = JobEngine::with_system_clock(harness.store.clone());
        let backend = ScriptedBackend::new(vec![Ok(cube(1.0)), Ok(cube(1.1))]);
        let reviewer = ScriptedReviewer {
            outcomes: Arc::new(Mutex::new(
                vec![
                    // Attempt 1: both must-haves met but a visible
                    // discrepancy, score 99 — not exact, and it
                    // out-ranks attempt 2 by score alone.
                    Ok(outcome(
                        &brief,
                        &[true, true],
                        &["the lid paint is off"],
                        99,
                    )),
                    // Attempt 2: exact (all met, no discrepancies)
                    // despite the low score; the score never decides.
                    Ok(outcome(&brief, &[true, true], &[], 10)),
                ]
                .into(),
            )),
            calls: Arc::new(Mutex::new(0)),
            temp_seen: Arc::new(Mutex::new(Vec::new())),
            store_root: harness.root.clone(),
            flip_cancel: None,
        };
        let (sink, _events) = event_sink();
        let prepared = prepared_literal(&harness.workspace_id, brief, false);
        let cancelled = Arc::new(AtomicBool::new(false));
        let executed = harness
            .core
            .execute_generation_reviewed(
                &prepared,
                &engine,
                &backend,
                &cancelled,
                None,
                &sink,
                Some(Arc::new(reviewer)),
                Some(Arc::new(FakeRenderer)),
            )
            .await
            .expect("delivers the exact candidate");
        assert_eq!(backend.submissions(), 2, "exact stops the loop");
        let bundles = harness
            .store
            .list_assets_with_versions(&harness.workspace_id)
            .expect("bundles");
        assert_eq!(bundles[0].versions.len(), 2);
        assert_eq!(
            executed.version_id, bundles[0].versions[1].id,
            "the exact attempt-2 candidate is delivered, not the higher-scored attempt 1"
        );
        assert!(
            executed.message.contains("matches your brief"),
            "message: {}",
            executed.message
        );
        let _ = std::fs::remove_dir_all(&harness.root);
    }

    #[tokio::test]
    async fn cancel_during_a_hanging_review_returns_promptly_and_cleans_up() {
        let chat = MockOpenAiServer::start(OpenAiMode::Normal).await;
        let (harness, _sink, _on_token) = make_harness(chat.base_url(), TokenBudget::default());
        let brief = two_must_have_brief();
        let engine = JobEngine::with_system_clock(harness.store.clone());
        let backend = ScriptedBackend::new(vec![Ok(cube(1.0))]);
        let entered = Arc::new(AtomicBool::new(false));
        let cancelled = Arc::new(AtomicBool::new(false));
        let (sink, events) = event_sink();
        let prepared = prepared_literal(&harness.workspace_id, brief, false);
        let mut exec_task = {
            let core = harness.core.clone();
            let sink = sink.clone();
            let engine = engine.clone();
            let prepared = prepared.clone();
            let entered = entered.clone();
            let cancelled = cancelled.clone();
            let backend = backend.clone();
            tokio::spawn(async move {
                core.execute_generation_reviewed(
                    &prepared,
                    &engine,
                    &backend,
                    &cancelled,
                    None,
                    &sink,
                    Some(Arc::new(HangingReviewer { entered }) as Arc<dyn Reviewer>),
                    Some(Arc::new(FakeRenderer)),
                )
                .await
            })
        };
        wait_until("reviewer entered", || entered.load(Ordering::SeqCst)).await;
        cancelled.store(true, Ordering::SeqCst);
        let outcome = tokio::time::timeout(StdDuration::from_secs(5), &mut exec_task)
            .await
            .expect("cancel returns without waiting for the reviewer")
            .expect("exec task");
        assert!(outcome.is_err(), "cancelled run must not succeed");
        assert_eq!(
            backend.submissions(),
            1,
            "no second submission after cancel"
        );
        let events = events.lock().expect("events");
        assert!(
            !events
                .iter()
                .any(|e| matches!(e.kind, DeliveryKind::Completed { .. })),
            "a cancelled job never appears as a success"
        );
        assert!(events
            .iter()
            .any(|e| matches!(e.kind, DeliveryKind::Error { .. })));
        let job_id = events
            .iter()
            .find_map(|e| e.job_id.clone())
            .expect("job id");
        assert!(
            !harness
                .root
                .join("tmp")
                .join("review")
                .join(&job_id)
                .exists(),
            "no review images remain after cancel"
        );
        let job = engine.get(&job_id).expect("job").expect("job row");
        assert_eq!(job.status.as_str(), "cancelled");
        let _ = std::fs::remove_dir_all(&harness.root);
    }

    #[tokio::test]
    async fn persist_failure_without_a_reviewer_fails_the_job_and_leaves_no_asset() {
        let chat = MockOpenAiServer::start(OpenAiMode::Normal).await;
        let (harness, _sink, _on_token) = make_harness(chat.base_url(), TokenBudget::default());
        let brief = two_must_have_brief();
        let engine = JobEngine::with_system_clock(harness.store.clone());
        let backend = ScriptedBackend::new(vec![Ok(cube(1.0))]);
        // Break blob storage: the assets path becomes a plain file,
        // so storing the candidate blob fails after the asset row
        // was created.
        let assets_path = harness.root.join("assets");
        let _ = std::fs::remove_dir_all(&assets_path);
        let _ = std::fs::remove_file(&assets_path);
        std::fs::write(&assets_path, b"not a directory").expect("block assets dir");
        let (sink, events) = event_sink();
        let prepared = prepared_literal(&harness.workspace_id, brief, false);
        let cancelled = Arc::new(AtomicBool::new(false));
        let outcome = harness
            .core
            .execute_generation_reviewed(
                &prepared, &engine, &backend, &cancelled, None, &sink, None, None,
            )
            .await;
        let message = outcome.expect_err("a persistence failure must fail the run");
        assert!(!message.trim().is_empty(), "the original error is reported");
        let events = events.lock().expect("events");
        assert!(
            events.iter().any(|e| matches!(
                &e.kind,
                DeliveryKind::Error { message: m } if *m == message
            )),
            "the terminal event carries the original error"
        );
        assert!(
            !events
                .iter()
                .any(|e| matches!(e.kind, DeliveryKind::Completed { .. })),
            "a persistence failure never appears as a success"
        );
        let job_id = events
            .iter()
            .find_map(|e| e.job_id.clone())
            .expect("job id");
        let job = engine.get(&job_id).expect("job").expect("job row");
        assert_eq!(job.status.as_str(), "failed");
        let bundles = harness
            .store
            .list_assets_with_versions(&harness.workspace_id)
            .expect("bundles");
        assert!(
            bundles.is_empty(),
            "the asset row written before the failure is reconciled"
        );
        let _ = std::fs::remove_dir_all(&harness.root);
    }

    #[tokio::test]
    async fn no_valid_candidate_delivers_an_error_and_cleans_up() {
        let chat = MockOpenAiServer::start(OpenAiMode::Normal).await;
        let (harness, _sink, _on_token) = make_harness(chat.base_url(), TokenBudget::default());
        let brief = two_must_have_brief();
        let engine = JobEngine::with_system_clock(harness.store.clone());
        let backend = ScriptedBackend::new(vec![
            Ok(b"not a glb".to_vec()),
            Ok(b"also not a glb".to_vec()),
            Ok(Vec::new()),
        ]);
        let reviewer = ScriptedReviewer {
            outcomes: Arc::new(Mutex::new(VecDeque::new())),
            calls: Arc::new(Mutex::new(0)),
            temp_seen: Arc::new(Mutex::new(Vec::new())),
            store_root: harness.root.clone(),
            flip_cancel: None,
        };
        let calls = reviewer.calls.clone();
        let (sink, events) = event_sink();
        let prepared = prepared_literal(&harness.workspace_id, brief, false);
        let cancelled = Arc::new(AtomicBool::new(false));
        let outcome = harness
            .core
            .execute_generation_reviewed(
                &prepared,
                &engine,
                &backend,
                &cancelled,
                None,
                &sink,
                Some(Arc::new(reviewer)),
                Some(Arc::new(FakeRenderer)),
            )
            .await;
        assert!(outcome.is_err(), "no valid candidate must be an error");
        assert_eq!(backend.submissions(), 3);
        assert_eq!(
            *calls.lock().expect("calls"),
            0,
            "invalid candidates are never reviewed"
        );
        let events = events.lock().expect("events");
        assert!(events
            .iter()
            .any(|e| matches!(e.kind, DeliveryKind::Error { .. })));
        assert!(!events
            .iter()
            .any(|e| matches!(e.kind, DeliveryKind::Completed { .. })));
        let job_id = events
            .iter()
            .find_map(|e| e.job_id.clone())
            .expect("job id");
        assert!(
            !harness
                .root
                .join("tmp")
                .join("review")
                .join(&job_id)
                .exists(),
            "no review images remain after failure"
        );
        let job = engine.get(&job_id).expect("job").expect("job row");
        assert_eq!(job.status.as_str(), "failed");
        let _ = std::fs::remove_dir_all(&harness.root);
    }

    #[tokio::test]
    async fn unreviewable_candidates_never_pass_and_loop_is_bounded() {
        let chat = MockOpenAiServer::start(OpenAiMode::Normal).await;
        let (harness, _sink, _on_token) = make_harness(chat.base_url(), TokenBudget::default());
        let brief = two_must_have_brief();
        let engine = JobEngine::with_system_clock(harness.store.clone());
        let backend = ScriptedBackend::new(vec![Ok(cube(1.0)), Ok(cube(1.1)), Ok(cube(0.9))]);
        let reviewer = ScriptedReviewer {
            outcomes: Arc::new(Mutex::new(
                vec![
                    Err("unreviewable".to_string()),
                    Err("unreviewable".to_string()),
                    Err("unreviewable".to_string()),
                ]
                .into(),
            )),
            calls: Arc::new(Mutex::new(0)),
            temp_seen: Arc::new(Mutex::new(Vec::new())),
            store_root: harness.root.clone(),
            flip_cancel: None,
        };
        let (sink, _events) = event_sink();
        let prepared = prepared_literal(&harness.workspace_id, brief, false);
        let cancelled = Arc::new(AtomicBool::new(false));
        let executed = harness
            .core
            .execute_generation_reviewed(
                &prepared,
                &engine,
                &backend,
                &cancelled,
                None,
                &sink,
                Some(Arc::new(reviewer)),
                Some(Arc::new(FakeRenderer)),
            )
            .await
            .expect("delivers closest unreviewable, honestly worded");
        assert_eq!(backend.submissions(), 3);
        // All unreviewable tie: earliest attempt is closest.
        let bundles = harness
            .store
            .list_assets_with_versions(&harness.workspace_id)
            .expect("bundles");
        assert_eq!(executed.version_id, bundles[0].versions[0].id);
        assert!(
            executed.message.contains("couldn't check it properly"),
            "message: {}",
            executed.message
        );
        assert!(
            !executed.message.contains("matches your brief"),
            "message: {}",
            executed.message
        );
        let _ = std::fs::remove_dir_all(&harness.root);
    }

    #[tokio::test]
    async fn renderer_failure_delivers_first_valid_unchecked() {
        let chat = MockOpenAiServer::start(OpenAiMode::Normal).await;
        let (harness, _sink, _on_token) = make_harness(chat.base_url(), TokenBudget::default());
        let brief = two_must_have_brief();
        let engine = JobEngine::with_system_clock(harness.store.clone());
        let backend = ScriptedBackend::new(vec![Ok(cube(1.0)), Ok(cube(1.1))]);
        let reviewer = ScriptedReviewer {
            outcomes: Arc::new(Mutex::new(
                vec![Ok(outcome(&brief, &[true, true], &[], 99))].into(),
            )),
            calls: Arc::new(Mutex::new(0)),
            temp_seen: Arc::new(Mutex::new(Vec::new())),
            store_root: harness.root.clone(),
            flip_cancel: None,
        };
        let calls = reviewer.calls.clone();
        let (sink, _events) = event_sink();
        let prepared = prepared_literal(&harness.workspace_id, brief, false);
        let cancelled = Arc::new(AtomicBool::new(false));
        let executed = harness
            .core
            .execute_generation_reviewed(
                &prepared,
                &engine,
                &backend,
                &cancelled,
                None,
                &sink,
                Some(Arc::new(reviewer)),
                Some(Arc::new(FailingRenderer)),
            )
            .await
            .expect("valid candidate delivered unchecked when rendering cannot run");
        assert_eq!(
            backend.submissions(),
            1,
            "no further attempts when checking cannot run"
        );
        assert_eq!(*calls.lock().expect("calls"), 0);
        assert!(
            executed.message.contains("couldn't check it properly"),
            "message: {}",
            executed.message
        );
        assert!(
            !harness
                .root
                .join("tmp")
                .join("review")
                .join(&executed.job_id)
                .exists(),
            "no review images remain after failure to check"
        );
        let _ = std::fs::remove_dir_all(&harness.root);
    }
}
