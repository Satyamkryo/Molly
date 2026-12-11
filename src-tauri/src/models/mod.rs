//! Models and connections (Architecture section 7): the model
//! catalog rules, connection-profile saving, and the empty
//! residency seam of section 7.3.
//!
//! Catalog rule: a model is offered for chat only when the provider
//! reported that it accepts image input, or when its exact id is in
//! the built-in known-vision list ([`KNOWN_VISION_MODELS`]), or when
//! the user added it by hand. Capabilities are never guessed from a
//! brand name beyond that list. One exception: when a provider
//! reports no input-type info for *any* model, the picker shows its
//! chat-like models flagged `"unreported"` (never claimed
//! vision-capable) with a plain note, and the user picks by hand.

pub mod profiles;

use std::sync::OnceLock;

use serde_json::Value;

use crate::store::CatalogModel;

/// Built-in known-vision list, one exact model id per line.
pub const KNOWN_VISION_MODELS: &str = include_str!("known_vision_models.txt");

fn known_vision_ids() -> &'static Vec<String> {
    static IDS: OnceLock<Vec<String>> = OnceLock::new();
    IDS.get_or_init(|| {
        KNOWN_VISION_MODELS
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty() && !line.starts_with('#'))
            .map(|line| line.to_lowercase())
            .collect()
    })
}

/// True when `model_id` is in the built-in list. Matching is on the
/// exact id, case-insensitively, ignoring an optional provider
/// prefix before the last slash (so `someone/gpt-4o` matches the
/// listed `gpt-4o`). No brand-name guessing beyond the list.
pub fn is_known_vision_model(model_id: &str) -> bool {
    let normalized = model_id.trim().to_lowercase();
    let ids = known_vision_ids();
    if ids.iter().any(|id| id == &normalized) {
        return true;
    }
    if let Some((_, suffix)) = normalized.rsplit_once('/') {
        return ids.iter().any(|id| id == suffix);
    }
    false
}

/// One modality item as providers spell it: a plain string
/// (`"image"`, `"image_url"`) or an object naming its type
/// (`{"type": "image"}`, `{"modality": "image"}`, ...).
fn modality_text(value: &Value) -> Option<String> {
    if let Some(text) = value.as_str() {
        return Some(text.to_string());
    }
    let obj = value.as_object()?;
    for key in ["type", "modality", "name", "kind"] {
        if let Some(text) = obj.get(key).and_then(Value::as_str) {
            return Some(text.to_string());
        }
    }
    None
}

fn text_reports_image(text: &str) -> bool {
    let lower = text.trim().to_lowercase();
    lower == "vision" || lower.contains("image") || lower.contains("vision")
}

fn array_has_image(value: &Value) -> Option<bool> {
    let items = value.as_array()?;
    let mut saw_any = false;
    for item in items {
        let Some(text) = modality_text(item) else {
            continue;
        };
        saw_any = true;
        if text_reports_image(&text) {
            return Some(true);
        }
    }
    if saw_any {
        Some(false)
    } else {
        None
    }
}

/// A single modality spelled as one string (`"image"`, `"text+image"`).
fn string_has_image(value: &Value) -> Option<bool> {
    let text = value.as_str()?.trim();
    if text.is_empty() {
        return None;
    }
    Some(text_reports_image(text))
}

/// A modality map such as `{"text": true, "image": false}`.
fn map_has_image(value: &Value) -> Option<bool> {
    let obj = value.as_object()?;
    let mut saw_image_key = false;
    for (key, val) in obj {
        let lower = key.trim().to_lowercase();
        if lower == "image" || lower == "vision" || lower.contains("image") {
            saw_image_key = true;
            if val.as_bool() == Some(true) {
                return Some(true);
            }
        }
    }
    if saw_image_key {
        Some(false)
    } else {
        None
    }
}

fn any_value_has_image(value: &Value) -> Option<bool> {
    if let Some(result) = array_has_image(value) {
        return Some(result);
    }
    if let Some(result) = string_has_image(value) {
        return Some(result);
    }
    map_has_image(value)
}

fn bool_field(obj: &Value, keys: &[&str]) -> Option<bool> {
    for key in keys {
        if let Some(found) = obj.get(*key).and_then(Value::as_bool) {
            return Some(found);
        }
    }
    None
}

const VISION_BOOL_KEYS: &[&str] = &[
    "supports_vision",
    "supportsVision",
    "vision",
    "image_input",
    "imageInput",
    "supports_image_input",
    "supportsImageInput",
    "accepts_image",
    "accepts_images",
    "acceptsImageInput",
];

const MODALITY_KEYS: &[&str] = &[
    "input_modalities",
    "supported_input_types",
    "input_types",
    "supported_modalities",
    "modalities",
    "input_modalities_list",
    "inputs",
    "input",
    "inputTypes",
];

/// Reads provider-reported input types from one model-list entry.
/// Providers spell this differently (`input_modalities`,
/// `modalities`, `supported_input_types`, a `capabilities` object,
/// an `architecture` object, boolean switches such as
/// `supports_vision` / `image_input`, modality arrays of strings or
/// of `{"type": ...}` objects); all are checked. Returns
/// `Some(true)` when image input is reported, `Some(false)` when
/// input types are reported but image is not among them, and `None`
/// when the provider reported nothing usable. Output modalities are
/// never consulted: a model that only *produces* images is not a
/// vision chat model.
pub fn reported_vision(entry: &Value) -> Option<bool> {
    if let Some(found) = bool_field(entry, VISION_BOOL_KEYS) {
        return Some(found);
    }
    for key in MODALITY_KEYS {
        if let Some(value) = entry.get(*key) {
            if let Some(result) = any_value_has_image(value) {
                return Some(result);
            }
        }
    }
    for key in ["modality", "input_modality"] {
        if let Some(value) = entry.get(key) {
            if let Some(result) = any_value_has_image(value) {
                return Some(result);
            }
        }
    }
    if let Some(caps) = entry.get("capabilities") {
        if let Some(found) = bool_field(caps, VISION_BOOL_KEYS) {
            return Some(found);
        }
        for key in MODALITY_KEYS {
            if let Some(value) = caps.get(*key) {
                if let Some(result) = any_value_has_image(value) {
                    return Some(result);
                }
            }
        }
        if let Some(result) = map_has_image(caps) {
            return Some(result);
        }
    }
    if let Some(arch) = entry.get("architecture") {
        for key in MODALITY_KEYS.iter().chain(&["modality", "input_modality"]) {
            if let Some(value) = arch.get(*key) {
                if let Some(result) = any_value_has_image(value) {
                    return Some(result);
                }
            }
        }
    }
    None
}

/// Shape keys worth recording when diagnosing a provider's model
/// list. Values are only ever read from these whitelisted
/// capability keys — never from headers or credentials.
const SHAPE_KEYS: &[&str] = &[
    "input_modalities",
    "supported_input_types",
    "input_types",
    "supported_modalities",
    "modalities",
    "inputs",
    "input",
    "modality",
    "input_modality",
    "supports_vision",
    "supportsVision",
    "vision",
    "image_input",
    "imageInput",
    "supports_image_input",
    "capabilities",
    "architecture",
];

fn shape_fragment(value: &Value) -> String {
    let text = value.to_string();
    let truncated: String = text.chars().take(240).collect();
    if text.chars().count() > 240 {
        format!("{truncated}…")
    } else {
        truncated
    }
}

fn shape_for_object(obj: &serde_json::Map<String, Value>, prefix: &str) -> Vec<String> {
    let mut parts = Vec::new();
    for key in SHAPE_KEYS {
        if let Some(value) = obj.get(*key) {
            let inner = if *key == "capabilities" || *key == "architecture" {
                value.as_object()
            } else {
                None
            };
            if let Some(inner) = inner {
                parts.extend(shape_for_object(inner, "").into_iter().map(|p| {
                    if prefix.is_empty() {
                        format!("{key}.{p}")
                    } else {
                        format!("{prefix}.{key}.{p}")
                    }
                }));
            } else {
                parts.push(format!("{key}={}", shape_fragment(value)));
            }
        }
    }
    parts
}

/// Debug-only summary of one model-list entry's shape: its id, the
/// sorted keys present, and the values of whitelisted
/// modality/capability fields. No credential or header material is
/// ever read here; entries come from the already-parsed `/models`
/// body. Used behind the `MOLLY_DEBUG_MODEL_SHAPES` dev flag so a
/// provider whose spellings Molly does not recognize yet can be
/// diagnosed from a log line without leaking secrets.
pub fn model_entry_shape_summary(entry: &Value) -> String {
    let id = entry.get("id").and_then(Value::as_str).unwrap_or("<no id>");
    let mut keys: Vec<&str> = entry
        .as_object()
        .map(|obj| obj.keys().map(String::as_str).collect())
        .unwrap_or_default();
    keys.sort_unstable();
    let details = entry
        .as_object()
        .map(|obj| shape_for_object(obj, ""))
        .unwrap_or_default();
    format!(
        "model {id}: keys=[{}] {}",
        keys.join(","),
        details.join(" ")
    )
}

/// Debug-only shape summary for a whole model-list body (one line
/// per entry). See [`model_entry_shape_summary`].
pub fn model_list_shape_summary(body: &Value) -> String {
    let Some(entries) = body.get("data").and_then(Value::as_array) else {
        return "model-list shape: no data array".to_string();
    };
    let mut lines = vec![format!("model-list shape: {} entr(ies)", entries.len())];
    lines.extend(entries.iter().map(model_entry_shape_summary));
    lines.join("\n")
}

/// A model that survived catalog filtering, ready to persist.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogCandidate {
    pub model_id: String,
    /// `"provider"` when the provider reported image input,
    /// `"builtin"` when the known-vision list matched, or
    /// `"unreported"` in the all-unknown fallback (the provider
    /// reported nothing about any model, so the user picks).
    pub source: String,
    /// True only when vision capability is actually established
    /// (provider-reported or known-list). Fallback `"unreported"`
    /// candidates stay false: Molly must not claim they can see
    /// pictures until the user picks one by hand.
    pub vision_capable: bool,
}

impl CatalogCandidate {
    pub fn into_catalog_model(self, profile_id: &str) -> CatalogModel {
        CatalogModel {
            profile_id: profile_id.to_string(),
            model_id: self.model_id,
            vision_capable: self.vision_capable,
            source: self.source,
        }
    }
}

/// True when a model id is *clearly* not a chat model: embeddings,
/// moderation, rerankers, text-to-speech / transcription, and
/// image/video generation ids. Only used in the all-unknown
/// fallback, where the provider gave Molly nothing to go on; a
/// false here never claims vision capability, it only keeps
/// obvious non-chat ids out of an unfiltered picker. Matching is
/// on the id suffix after the last slash, split into tokens.
pub fn is_obviously_non_chat_model(model_id: &str) -> bool {
    let suffix = model_id
        .trim()
        .rsplit('/')
        .next()
        .unwrap_or("")
        .to_lowercase();
    let normalized: String = suffix
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    for phrase in [
        "text-to-image",
        "text-to-video",
        "text-to-speech",
        "speech-to-text",
        "image-generation",
        "image-gen",
        "video-generation",
        "video-gen",
    ] {
        if normalized.contains(phrase) {
            return true;
        }
    }
    normalized.split('-').any(|token| {
        matches!(
            token,
            "embed"
                | "embedding"
                | "embeddings"
                | "moderation"
                | "rerank"
                | "reranking"
                | "reranker"
                | "tts"
                | "transcribe"
                | "transcription"
                | "whisper"
        )
    })
}

/// True when an id is a plausible chat model for the all-unknown
/// fallback picker: non-empty and not obviously a non-chat model.
pub fn looks_like_chat_model(model_id: &str) -> bool {
    let id = model_id.trim();
    !id.is_empty() && !is_obviously_non_chat_model(id)
}

/// The outcome of applying catalog rules to one provider list:
/// the picker models, how many models the provider listed in
/// total, and whether the list is unfiltered (the provider
/// reported no input-type info for *any* model).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogSelection {
    pub candidates: Vec<CatalogCandidate>,
    pub listed_count: usize,
    pub unfiltered: bool,
}

/// Applies the full catalog rule to raw `(id, reported_vision)`
/// pairs:
///
/// - every model unknown (`None` for all): unfiltered fallback —
///   every chat-like model is offered with source `"unreported"`
///   so the UI can say the service does not say which models can
///   see pictures and let the user pick (never auto-selected,
///   never claimed vision-capable);
/// - otherwise: the filtered rule of [`filter_vision_models`]
///   (provider-reported vision, plus known-list matches among the
///   unknowns; explicitly text-only models stay out).
pub fn catalog_from_raw<'a>(
    raw: impl IntoIterator<Item = (&'a str, Option<bool>)>,
) -> CatalogSelection {
    let mut entries: Vec<(String, Option<bool>)> = Vec::new();
    for (id, reported) in raw {
        let id = id.trim();
        if id.is_empty() || entries.iter().any(|(seen, _)| seen == id) {
            continue;
        }
        entries.push((id.to_string(), reported));
    }
    let listed_count = entries.len();
    if listed_count == 0 {
        return CatalogSelection {
            candidates: Vec::new(),
            listed_count,
            unfiltered: false,
        };
    }
    if entries.iter().all(|(_, reported)| reported.is_none()) {
        let candidates = entries
            .into_iter()
            .filter(|(id, _)| looks_like_chat_model(id))
            .map(|(id, _)| CatalogCandidate {
                model_id: id,
                source: "unreported".to_string(),
                vision_capable: false,
            })
            .collect();
        return CatalogSelection {
            candidates,
            listed_count,
            unfiltered: true,
        };
    }
    let candidates = filter_vision_models(entries.iter().map(|(id, r)| (id.as_str(), *r)));
    CatalogSelection {
        candidates,
        listed_count,
        unfiltered: false,
    }
}

/// Trims model ids, drops empties, and de-duplicates while keeping
/// first-seen order. Used for generation-service model lists,
/// where the service's own list is the only source.
pub fn dedupe_model_ids<'a>(raw: impl IntoIterator<Item = &'a str>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for id in raw {
        let id = id.trim();
        if !id.is_empty() && !out.iter().any(|existing| existing == id) {
            out.push(id.to_string());
        }
    }
    out
}

/// Applies the catalog rule to raw `(id, reported_vision)` pairs:
/// keeps provider-reported vision models and known-list matches,
/// drops everything else (including provider-reported text-only
/// models that happen to sit near a listed name).
pub fn filter_vision_models<'a>(
    raw: impl IntoIterator<Item = (&'a str, Option<bool>)>,
) -> Vec<CatalogCandidate> {
    let mut out = Vec::new();
    for (id, reported) in raw {
        let id = id.trim();
        if id.is_empty() {
            continue;
        }
        match reported {
            Some(true) => out.push(CatalogCandidate {
                model_id: id.to_string(),
                source: "provider".to_string(),
                vision_capable: true,
            }),
            Some(false) => {}
            None => {
                if is_known_vision_model(id) {
                    out.push(CatalogCandidate {
                        model_id: id.to_string(),
                        source: "builtin".to_string(),
                        vision_capable: true,
                    });
                }
            }
        }
    }
    out
}

// -- Residency seam (Architecture section 7.3) -------------------------
//
// Local load/unload lands in version 2. Version 1 designs the hook
// only: an optional residency capability on a profile, and a planner
// the job engine asks before each generation step. Cloud/API
// profiles use the null implementation; the planner is empty.

/// What the residency planner decided for one generation step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResidencyAction {
    /// Do nothing (the only outcome in version 1).
    None,
    Load(String),
    Unload(String),
}

/// One generation step the planner is consulted about.
#[derive(Debug, Clone)]
pub struct GenerationStep {
    pub profile_id: String,
    pub adapter: String,
    pub model_id: Option<String>,
    /// True only for profiles running on the user's own machine.
    pub local: bool,
}

/// Asks, before a generation step, whether a local model must be
/// loaded or unloaded. Empty in version 1.
pub trait ResidencyPlanner: Send + Sync {
    fn plan(&self, step: &GenerationStep) -> ResidencyAction;
}

/// The version 1 planner: always `None`, never loads or unloads.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoopResidencyPlanner;

impl ResidencyPlanner for NoopResidencyPlanner {
    fn plan(&self, _step: &GenerationStep) -> ResidencyAction {
        ResidencyAction::None
    }
}

/// Optional local residency capability. Cloud and API profiles carry
/// the null implementation, which does nothing.
pub trait ModelResidency: Send + Sync {
    fn can_load_unload(&self) -> bool;
    fn load(&self, _model: &str) -> Result<(), String> {
        Ok(())
    }
    fn unload(&self, _model: &str) -> Result<(), String> {
        Ok(())
    }
    fn state(&self, _model: &str) -> ResidencyState;
}

/// Where a local model currently lives. `NotApplicable` for cloud
/// and API profiles.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResidencyState {
    Loaded,
    Unloaded,
    NotApplicable,
}

/// Null residency for cloud/API profiles: every call is a no-op and
/// nothing is ever loaded or unloaded on the user's behalf.
#[derive(Debug, Default, Clone, Copy)]
pub struct NullModelResidency;

impl ModelResidency for NullModelResidency {
    fn can_load_unload(&self) -> bool {
        false
    }
    fn state(&self, _model: &str) -> ResidencyState {
        ResidencyState::NotApplicable
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vision_filter_provider_known_and_unknown() {
        let raw = [
            ("vision-a", Some(true)),
            ("text-only-b", Some(false)),
            ("gpt-4o", None),
            ("provider/gpt-4o-mini", None),
            ("mystery-model", None),
            ("gpt-4o-lookalike", None),
        ];
        let kept = filter_vision_models(raw);
        let ids: Vec<&str> = kept.iter().map(|c| c.model_id.as_str()).collect();
        assert_eq!(ids, vec!["vision-a", "gpt-4o", "provider/gpt-4o-mini"]);
        assert_eq!(kept[0].source, "provider");
        assert_eq!(kept[1].source, "builtin");
    }

    #[test]
    fn dedupe_model_ids_trims_skips_blanks_and_dedupes() {
        assert_eq!(
            dedupe_model_ids([" a ", "b", "a", "", "  ", "b", "c"]),
            vec!["a".to_string(), "b".to_string(), "c".to_string()]
        );
        assert!(dedupe_model_ids(Vec::<&str>::new()).is_empty());
    }

    #[test]
    fn reported_vision_reads_common_spellings() {
        assert_eq!(
            reported_vision(&serde_json::json!({"input_modalities": ["text", "image"]})),
            Some(true)
        );
        assert_eq!(
            reported_vision(&serde_json::json!({"modalities": ["text"]})),
            Some(false)
        );
        assert_eq!(
            reported_vision(&serde_json::json!({"capabilities": {"vision": true}})),
            Some(true)
        );
        assert_eq!(
            reported_vision(
                &serde_json::json!({"architecture": {"input_modalities": ["text", "image"]}})
            ),
            Some(true)
        );
        assert_eq!(reported_vision(&serde_json::json!({"id": "x"})), None);
    }

    #[test]
    fn reported_vision_reads_object_arrays_and_boolean_switches() {
        // Modalities as objects.
        assert_eq!(
            reported_vision(&serde_json::json!({
                "input_modalities": [{"type": "text"}, {"type": "image"}]
            })),
            Some(true)
        );
        assert_eq!(
            reported_vision(&serde_json::json!({
                "modalities": [{"modality": "text"}]
            })),
            Some(false)
        );
        assert_eq!(
            reported_vision(&serde_json::json!({"input": [{"name": "image_url"}]})),
            Some(true)
        );
        // Boolean switches at the top level and inside capabilities.
        assert_eq!(
            reported_vision(&serde_json::json!({"supports_vision": true})),
            Some(true)
        );
        assert_eq!(
            reported_vision(&serde_json::json!({"supports_vision": false})),
            Some(false)
        );
        assert_eq!(
            reported_vision(&serde_json::json!({"image_input": true})),
            Some(true)
        );
        assert_eq!(
            reported_vision(&serde_json::json!({
                "capabilities": {"supportsVision": true}
            })),
            Some(true)
        );
        assert_eq!(
            reported_vision(&serde_json::json!({
                "capabilities": {"image_input": false}
            })),
            Some(false)
        );
        // Capability / input maps and single-string modalities.
        assert_eq!(
            reported_vision(&serde_json::json!({
                "capabilities": {"text": true, "image": true}
            })),
            Some(true)
        );
        assert_eq!(
            reported_vision(&serde_json::json!({
                "capabilities": {"text": true, "image": false}
            })),
            Some(false)
        );
        assert_eq!(
            reported_vision(&serde_json::json!({
                "capabilities": {"input": ["text", "image"]}
            })),
            Some(true)
        );
        assert_eq!(
            reported_vision(&serde_json::json!({"modality": "text+image"})),
            Some(true)
        );
        assert_eq!(
            reported_vision(&serde_json::json!({"architecture": {"modality": "text"}})),
            Some(false)
        );
        // Output-only image mentions must not count as image input.
        assert_eq!(
            reported_vision(&serde_json::json!({"output_modalities": ["image"]})),
            None
        );
        assert_eq!(
            reported_vision(&serde_json::json!({"outputs": ["image"]})),
            None
        );
    }

    #[test]
    fn all_unknown_models_fall_back_to_unfiltered_chat_like_list() {
        let raw = [
            ("muse-ember-1.1", None),
            ("muse-spark-1.3", None),
            ("example-embedding-model", None),
            ("example-moderation", None),
            ("example-tts-voice", None),
            ("example-text-to-image", None),
            ("example-reranker", None),
            ("plain-chat-model", None),
        ];
        let selection = catalog_from_raw(raw);
        assert!(selection.unfiltered);
        assert_eq!(selection.listed_count, 8);
        let ids: Vec<&str> = selection
            .candidates
            .iter()
            .map(|c| c.model_id.as_str())
            .collect();
        assert_eq!(
            ids,
            vec!["muse-ember-1.1", "muse-spark-1.3", "plain-chat-model"]
        );
        assert!(selection
            .candidates
            .iter()
            .all(|c| c.source == "unreported" && !c.vision_capable));
    }

    #[test]
    fn some_explicit_text_only_keeps_the_filtered_rule() {
        let raw = [
            ("vision-a", Some(true)),
            ("text-only-b", Some(false)),
            ("muse-ember-1.1", None),
            ("mystery-model", None),
        ];
        let selection = catalog_from_raw(raw);
        assert!(!selection.unfiltered);
        assert_eq!(selection.listed_count, 4);
        let ids: Vec<&str> = selection
            .candidates
            .iter()
            .map(|c| c.model_id.as_str())
            .collect();
        // Provider-reported plus known-list; mystery stays out.
        assert_eq!(ids, vec!["vision-a", "muse-ember-1.1"]);
        assert!(selection.candidates.iter().all(|c| c.vision_capable));
    }

    #[test]
    fn known_vision_list_covers_the_confirmed_muse_ids() {
        for id in [
            "muse-ember-1.1",
            "muse-ember-1.0",
            "muse-spark-1.3",
            "muse-spark-1.2",
            "muse-spark-1.1",
            "muse-spark-1.3-contributor",
            "muse-spark-1.2-contributor",
        ] {
            assert!(is_known_vision_model(id), "{id} should be known-vision");
        }
        // Not added: the live response for this one was not confirmed
        // to accept image input and generate text.
        assert!(!is_known_vision_model("muse-wonder-1.0"));
        // Full-id rule only: lookalikes do not match.
        assert!(!is_known_vision_model("muse-ember-9.9"));
        assert!(!is_known_vision_model("muse-spark-9.9"));
        assert!(is_known_vision_model("someone/muse-ember-1.1"));
    }

    #[test]
    fn non_chat_ids_are_excluded_from_the_fallback_picker() {
        for id in [
            "text-embedding-3-small",
            "example-embedding",
            "example-moderation-latest",
            "example-tts",
            "example-text-to-speech",
            "example-image-generation",
            "example-image-gen-v2",
            "example-rerank",
            "provider/example-reranker-2",
        ] {
            assert!(is_obviously_non_chat_model(id), "{id}");
            assert!(!looks_like_chat_model(id), "{id}");
        }
        for id in ["muse-ember-1.1", "plain-chat-model", "gpt-4o"] {
            assert!(looks_like_chat_model(id), "{id}");
        }
    }

    #[test]
    fn shape_summary_records_keys_without_any_secret_material() {
        let body = serde_json::json!({
            "data": [
                {"id": "muse-ember-1.1", "object": "model",
                 "capabilities": {"vision": true},
                 "api_key": "must-never-appear"},
                {"id": "plain-chat-model", "input_modalities": ["text"]}
            ]
        });
        let summary = model_list_shape_summary(&body);
        assert!(summary.contains("muse-ember-1.1"), "{summary}");
        assert!(summary.contains("capabilities.vision=true"), "{summary}");
        assert!(summary.contains("input_modalities=[\"text\"]"), "{summary}");
        assert!(
            !summary.contains("must-never-appear"),
            "shape summary leaked a value it must not record: {summary}"
        );
        let entry = model_entry_shape_summary(&serde_json::json!({"id": "x"}));
        assert!(entry.contains("keys=[id]"), "{entry}");
    }

    #[test]
    fn empty_planner_and_null_residency_do_nothing() {
        let planner = NoopResidencyPlanner;
        let step = GenerationStep {
            profile_id: "p1".to_string(),
            adapter: "protocol".to_string(),
            model_id: None,
            local: false,
        };
        assert_eq!(planner.plan(&step), ResidencyAction::None);
        let residency = NullModelResidency;
        assert!(!residency.can_load_unload());
        residency.load("anything").expect("load is a no-op");
        residency.unload("anything").expect("unload is a no-op");
        assert_eq!(residency.state("anything"), ResidencyState::NotApplicable);
    }
}
