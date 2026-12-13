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
/// Only direction-neutral keys (`image`, `vision`) and
/// input-specific keys (`image_input`, `input_image`, …)
/// count: an output-scoped key such as `image_output` inside a
/// capabilities object must never imply image *input*.
fn map_has_image(value: &Value) -> Option<bool> {
    let obj = value.as_object()?;
    let mut saw_image_key = false;
    for (key, val) in obj {
        let lower = key.trim().to_lowercase();
        let input_scoped = lower == "vision"
            || lower == "image"
            || (lower.contains("image") && lower.contains("input"));
        if input_scoped {
            // Only a real boolean counts as a report: explicit
            // `false` is "reported text-only", while null and other
            // non-boolean values are unknown, not a report.
            if val.as_bool().is_some() {
                saw_image_key = true;
                if val.as_bool() == Some(true) {
                    return Some(true);
                }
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

const OUTPUT_KEYS: &[&str] = &[
    "output_modalities",
    "supported_output_types",
    "output_types",
    "outputs",
    "output",
];

fn value_reports_word(value: &Value, words: &[&str]) -> Option<bool> {
    fn text_matches(text: &str, words: &[&str]) -> bool {
        let lower = text.trim().to_lowercase();
        words.iter().any(|w| lower == *w || lower.contains(w))
    }
    if let Some(items) = value.as_array() {
        let mut saw_any = false;
        for item in items {
            let Some(text) = modality_text(item) else {
                continue;
            };
            saw_any = true;
            if text_matches(&text, words) {
                return Some(true);
            }
        }
        return if saw_any { Some(false) } else { None };
    }
    if let Some(text) = value.as_str() {
        if text.trim().is_empty() {
            return None;
        }
        return Some(text_matches(text, words));
    }
    if let Some(obj) = value.as_object() {
        // Object keys count only when output-scoped (or the exact
        // direction-neutral word): an input-only key such as
        // `image_input` in a capabilities object must never mark
        // a model as an image *generator*. Only a real boolean
        // counts as a report: explicit `false` is reported,
        // while null and other non-boolean values are unknown.
        let mut saw_word = false;
        for (key, val) in obj {
            let lower = key.trim().to_lowercase();
            let output_scoped = words
                .iter()
                .any(|w| lower == *w || (lower.contains(w) && lower.contains("output")));
            if output_scoped && val.as_bool().is_some() {
                saw_word = true;
                if val.as_bool() == Some(true) {
                    return Some(true);
                }
            }
        }
        return if saw_word { Some(false) } else { None };
    }
    None
}

fn reported_output_words(entry: &Value, words: &[&str], bool_keys: &[&str]) -> Option<bool> {
    if let Some(found) = bool_field(entry, bool_keys) {
        return Some(found);
    }
    for key in OUTPUT_KEYS {
        if let Some(value) = entry.get(*key) {
            if let Some(result) = value_reports_word(value, words) {
                return Some(result);
            }
        }
    }
    if let Some(caps) = entry.get("capabilities") {
        if let Some(found) = bool_field(caps, bool_keys) {
            return Some(found);
        }
        for key in OUTPUT_KEYS {
            if let Some(value) = caps.get(*key) {
                if let Some(result) = value_reports_word(value, words) {
                    return Some(result);
                }
            }
        }
        if let Some(result) = value_reports_word(caps, words) {
            return Some(result);
        }
    }
    if let Some(arch) = entry.get("architecture") {
        for key in OUTPUT_KEYS {
            if let Some(value) = arch.get(*key) {
                if let Some(result) = value_reports_word(value, words) {
                    return Some(result);
                }
            }
        }
    }
    None
}

/// Whether the provider reported that this model outputs images.
/// `Some(false)` only when outputs were reported and image is not
/// among them; `None` when nothing usable was reported.
pub fn reported_image_output(entry: &Value) -> Option<bool> {
    reported_output_words(
        entry,
        &["image"],
        &["image_output", "outputs_image", "supports_image_output"],
    )
}

/// Whether the provider reported that this model outputs 3D
/// (glb/gltf/mesh/3d). Same contract as [`reported_image_output`].
pub fn reported_3d_output(entry: &Value) -> Option<bool> {
    reported_output_words(
        entry,
        &["3d", "glb", "gltf", "mesh"],
        &[
            "outputs_3d",
            "model_output",
            "supports_3d_output",
            "glb_output",
        ],
    )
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
    "output_modalities",
    "supported_output_types",
    "output_types",
    "outputs",
    "output",
    "image_output",
    "outputs_3d",
    "capabilities",
    "architecture",
];

/// Modality names the shape summary may record verbatim when a
/// provider spells them inside a string value. Anything else a
/// provider sends is summarized structurally, never quoted.
const RECOGNIZED_MODALITY_NAMES: &[&str] = &[
    "text", "image", "vision", "audio", "video", "3d", "glb", "gltf", "mesh",
];

fn recognized_modality_tokens(text: &str) -> Vec<String> {
    let lower = text.to_lowercase();
    let mut tokens: Vec<String> = Vec::new();
    for token in lower.split(|c: char| !c.is_ascii_alphanumeric()) {
        if RECOGNIZED_MODALITY_NAMES.contains(&token) && !tokens.iter().any(|t| t == token) {
            tokens.push(token.to_string());
        }
    }
    tokens
}

/// Structural summary of one whitelisted field value: JSON types,
/// array/object counts, and recognized modality names only. Raw
/// provider text — at the top level or nested in objects/arrays
/// under an allowed field — is never copied into the summary.
fn shape_fragment(value: &Value) -> String {
    match value {
        Value::Null => "null".to_string(),
        Value::Bool(_) => "bool".to_string(),
        Value::Number(_) => "number".to_string(),
        Value::String(text) => {
            let tokens = recognized_modality_tokens(text);
            if tokens.is_empty() {
                "string".to_string()
            } else {
                tokens.join("+")
            }
        }
        Value::Array(items) => {
            let inner: Vec<String> = items.iter().map(shape_fragment).collect();
            format!("array[{}]:{}", items.len(), inner.join(","))
        }
        Value::Object(obj) => {
            let tokens = modality_text(value)
                .map(|text| recognized_modality_tokens(&text))
                .unwrap_or_default();
            if tokens.is_empty() {
                format!("object[{}]", obj.len())
            } else {
                format!("object[{}:({})]", obj.len(), tokens.join("+"))
            }
        }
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

fn normalized_id_suffix(model_id: &str) -> String {
    let suffix = model_id
        .trim()
        .rsplit('/')
        .next()
        .unwrap_or("")
        .to_lowercase();
    suffix
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect()
}

/// True when a model id's own type words say it generates images
/// (image, diffusion, flux, sdxl, …). This is a model-*type* word
/// in the id the provider itself listed, never a brand guess: it
/// is only consulted when the provider reported nothing.
pub fn id_says_image_generation(model_id: &str) -> bool {
    let normalized = normalized_id_suffix(model_id);
    normalized.contains("image")
        || normalized
            .split('-')
            .any(|token| matches!(token, "diffusion" | "flux" | "sdxl" | "imagen"))
}

/// True when a model id's own type words say it makes 3D models
/// (3d, mesh, glb, trellis, shape, …), consulted only when the
/// provider reported nothing.
pub fn id_says_3d_model(model_id: &str) -> bool {
    let normalized = normalized_id_suffix(model_id);
    normalized.contains("3d")
        || normalized.contains("mesh")
        || normalized.contains("glb")
        || normalized.contains("gltf")
        || normalized.contains("trellis")
        || normalized.split('-').any(|token| token == "shape")
}

/// True when a model id is *clearly* not a chat model: embeddings,
/// moderation, rerankers, text-to-speech / transcription, and
/// image/video/3D generation ids (by the same type words the
/// picture and 3D cards use to include them). Only used in the
/// all-unknown fallback, where the provider gave Molly nothing
/// to go on; a false here never claims vision capability, it
/// only keeps obvious non-chat ids out of an unfiltered picker.
/// Matching is on the id suffix after the last slash.
pub fn is_obviously_non_chat_model(model_id: &str) -> bool {
    if id_says_image_generation(model_id) || id_says_3d_model(model_id) {
        return true;
    }
    let normalized = normalized_id_suffix(model_id);
    for phrase in [
        "text-to-image",
        "text-to-video",
        "text-to-speech",
        "speech-to-text",
        "image-generation",
        "image-gen",
        "video-generation",
        "video-gen",
        "text-to-3d",
        "image-to-3d",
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

/// Which card a catalog is for. The reported-capability flag in
/// each raw entry means the thing that card needs: chat = accepts
/// image input, image = outputs images, 3D = outputs 3D/GLB.
/// `Any` is the legacy shared generation list (no filtering).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CatalogKind {
    Chat,
    Image,
    Model3d,
    Any,
}

impl CatalogKind {
    /// Short status label for counts: "support image input" for
    /// chat, "image models" / "3D models" for generation cards.
    pub fn short_label(self) -> &'static str {
        match self {
            CatalogKind::Chat => "support image input",
            CatalogKind::Image => "image models",
            CatalogKind::Model3d => "3D models",
            CatalogKind::Any => "models",
        }
    }

    fn id_matches_by_type_words(self, id: &str) -> bool {
        match self {
            CatalogKind::Chat => looks_like_chat_model(id),
            CatalogKind::Image => id_says_image_generation(id),
            CatalogKind::Model3d => id_says_3d_model(id),
            CatalogKind::Any => true,
        }
    }
}

/// The outcome of applying catalog rules to one provider list:
/// the picker models, every listed id (for a “show all” view),
/// how many models the provider listed in total, and whether the
/// list is unfiltered (the full list is shown because nothing
/// matched by report or by type words).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogSelection {
    pub candidates: Vec<CatalogCandidate>,
    pub all_ids: Vec<String>,
    pub listed_count: usize,
    pub unfiltered: bool,
}

/// Applies the catalog rule for one card kind to raw
/// `(id, reported)` pairs, where `reported` is the kind-relevant
/// provider report (see [`CatalogKind`]):
///
/// 1. If the provider reports capabilities for any model, keep
///    only models reported capable (chat additionally keeps
///    known-list matches among the unknowns).
/// 2. If it reports nothing for any model, keep models whose id
///    type words match the card (chat-like for chat, image words
///    for pictures, 3D words for models), sourced `"id-type"`.
/// 3. If nothing matches either way, show the full list sourced
///    `"unreported"` with `unfiltered: true` so the UI can say so
///    plainly and let the user choose. Nothing is ever claimed
///    capable unless the provider reported it (or, for chat, the
///    known list matched).
pub fn catalog_from_raw_kind<'a>(
    kind: CatalogKind,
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
    let all_ids: Vec<String> = entries.iter().map(|(id, _)| id.clone()).collect();
    if listed_count == 0 {
        return CatalogSelection {
            candidates: Vec::new(),
            all_ids,
            listed_count,
            unfiltered: false,
        };
    }
    if kind == CatalogKind::Any {
        return CatalogSelection {
            candidates: entries
                .into_iter()
                .map(|(id, _)| CatalogCandidate {
                    model_id: id,
                    source: "provider".to_string(),
                    vision_capable: false,
                })
                .collect(),
            all_ids,
            listed_count,
            unfiltered: false,
        };
    }
    let all_unknown = entries.iter().all(|(_, reported)| reported.is_none());
    if all_unknown {
        let matched: Vec<(String, Option<bool>)> = entries
            .iter()
            .filter(|(id, _)| kind.id_matches_by_type_words(id))
            .cloned()
            .collect();
        if !matched.is_empty() && kind != CatalogKind::Chat {
            return CatalogSelection {
                candidates: matched
                    .into_iter()
                    .map(|(id, _)| CatalogCandidate {
                        model_id: id,
                        source: "id-type".to_string(),
                        vision_capable: false,
                    })
                    .collect(),
                all_ids,
                listed_count,
                unfiltered: false,
            };
        }
        // Chat (and generation with no type-word matches at all):
        // the full chat-like/full list, flagged unreported.
        let candidates = entries
            .into_iter()
            .filter(|(id, _)| kind.id_matches_by_type_words(id) || kind != CatalogKind::Chat)
            .map(|(id, _)| CatalogCandidate {
                model_id: id,
                source: "unreported".to_string(),
                vision_capable: false,
            })
            .collect();
        return CatalogSelection {
            candidates,
            all_ids,
            listed_count,
            unfiltered: true,
        };
    }
    let candidates = match kind {
        CatalogKind::Chat => filter_vision_models(entries.iter().map(|(id, r)| (id.as_str(), *r))),
        _ => entries
            .iter()
            .filter(|(_, reported)| *reported == Some(true))
            .map(|(id, _)| CatalogCandidate {
                model_id: id.clone(),
                source: "provider".to_string(),
                vision_capable: false,
            })
            .collect(),
    };
    CatalogSelection {
        candidates,
        all_ids,
        listed_count,
        unfiltered: false,
    }
}

/// Chat catalog rules (see [`catalog_from_raw_kind`]).
pub fn catalog_from_raw<'a>(
    raw: impl IntoIterator<Item = (&'a str, Option<bool>)>,
) -> CatalogSelection {
    catalog_from_raw_kind(CatalogKind::Chat, raw)
}

/// The one short count sentence shared by backend messages and
/// mirrored in the UI: counts come from the same selection the
/// picker shows, so words and list can never disagree.
pub fn short_catalog_status(kind: CatalogKind, selection: &CatalogSelection) -> String {
    let picked = selection.candidates.len();
    if selection.listed_count == 0 {
        return "That service listed no models.".to_string();
    }
    if selection.unfiltered {
        return if picked == selection.listed_count {
            format!("{} models listed.", picked)
        } else {
            format!(
                "Listed {}; {} look like chat models.",
                selection.listed_count, picked
            )
        };
    }
    if picked == selection.listed_count {
        format!("{} {}.", picked, kind.short_label())
    } else {
        format!(
            "Listed {}; {} {}.",
            selection.listed_count,
            picked,
            kind.short_label()
        )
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

    /// Follow-up B: five differently shaped lists per generation
    /// card kind, reusing the Meta-like mix (chat models plus
    /// `muse-image-1.0`). Reported outputs win; otherwise type
    /// words in the id; otherwise the full list, flagged.
    #[test]
    fn per_kind_catalogs_filter_by_report_then_type_words_then_all() {
        // --- Image card ---
        // 1. Reported output modalities (string arrays).
        let s = catalog_from_raw_kind(
            CatalogKind::Image,
            [
                ("muse-image-1.0", Some(true)),
                ("muse-ember-1.1", Some(false)),
                ("mystery", None),
            ],
        );
        assert_eq!(s.listed_count, 3);
        assert!(!s.unfiltered);
        assert_eq!(
            s.candidates
                .iter()
                .map(|c| c.model_id.as_str())
                .collect::<Vec<_>>(),
            vec!["muse-image-1.0"]
        );
        assert_eq!(s.all_ids.len(), 3);

        // 2. Reported outputs as objects / capabilities.
        let body = serde_json::json!({"data": [
            {"id": "muse-image-1.0", "output_modalities": [{"type": "image"}]},
            {"id": "muse-ember-1.1", "capabilities": {"image_output": false}},
        ]});
        let entries: Vec<(String, Option<bool>)> = body["data"]
            .as_array()
            .expect("data")
            .iter()
            .map(|e| {
                (
                    e["id"].as_str().expect("id").to_string(),
                    reported_image_output(e),
                )
            })
            .collect();
        let s = catalog_from_raw_kind(
            CatalogKind::Image,
            entries.iter().map(|(id, r)| (id.as_str(), *r)),
        );
        assert_eq!(
            s.candidates
                .iter()
                .map(|c| c.model_id.as_str())
                .collect::<Vec<_>>(),
            vec!["muse-image-1.0"]
        );

        // 3. No info at all: type words pick the image model only.
        let s = catalog_from_raw_kind(
            CatalogKind::Image,
            [
                ("muse-ember-1.1", None),
                ("muse-spark-1.3", None),
                ("muse-image-1.0", None),
                ("example-embedding-model", None),
                ("flux-pro", None),
            ],
        );
        assert!(!s.unfiltered);
        assert_eq!(
            s.candidates
                .iter()
                .map(|c| c.model_id.as_str())
                .collect::<Vec<_>>(),
            vec!["muse-image-1.0", "flux-pro"]
        );
        assert!(s.candidates.iter().all(|c| c.source == "id-type"));

        // 4. No info and no image type words: the full list, flagged.
        let s = catalog_from_raw_kind(CatalogKind::Image, [("chat-a", None), ("chat-b", None)]);
        assert!(s.unfiltered);
        assert_eq!(s.candidates.len(), 2);
        assert!(s.candidates.iter().all(|c| c.source == "unreported"));

        // 5. Mixed reported + unknown: reported wins; also the
        // short status sentence agrees with the picker.
        let s = catalog_from_raw_kind(
            CatalogKind::Image,
            [
                ("text-out", Some(false)),
                ("muse-image-1.0", None),
                ("img-x", Some(true)),
            ],
        );
        assert_eq!(
            s.candidates
                .iter()
                .map(|c| c.model_id.as_str())
                .collect::<Vec<_>>(),
            vec!["img-x"]
        );
        assert_eq!(
            short_catalog_status(CatalogKind::Image, &s),
            "Listed 3; 1 image models."
        );

        // --- 3D card (same five shapes, 3D words) ---
        let s = catalog_from_raw_kind(
            CatalogKind::Model3d,
            [
                ("trellis-3d", Some(true)),
                ("muse-image-1.0", Some(false)),
                ("mystery", None),
            ],
        );
        assert_eq!(
            s.candidates
                .iter()
                .map(|c| c.model_id.as_str())
                .collect::<Vec<_>>(),
            vec!["trellis-3d"]
        );
        let s = catalog_from_raw_kind(
            CatalogKind::Model3d,
            [
                ("muse-ember-1.1", None),
                ("muse-image-1.0", None),
                ("mesh-gen-2", None),
                ("shape-model-x", None),
            ],
        );
        assert!(!s.unfiltered);
        assert_eq!(
            s.candidates
                .iter()
                .map(|c| c.model_id.as_str())
                .collect::<Vec<_>>(),
            vec!["mesh-gen-2", "shape-model-x"]
        );
        let s = catalog_from_raw_kind(
            CatalogKind::Model3d,
            [("chat-a", None), ("muse-image-1.0", None)],
        );
        assert!(s.unfiltered);
        assert_eq!(s.candidates.len(), 2);
        assert_eq!(
            short_catalog_status(CatalogKind::Model3d, &s),
            "2 models listed."
        );

        // --- Chat card on the Meta-like mixed list (all unknown):
        // chat models only; the image model is excluded by the
        // same type words the image card includes it by.
        let s = catalog_from_raw_kind(
            CatalogKind::Chat,
            [
                ("muse-ember-1.1", None),
                ("muse-spark-1.3", None),
                ("muse-image-1.0", None),
                ("example-embedding-model", None),
            ],
        );
        assert!(s.unfiltered);
        assert_eq!(
            s.candidates
                .iter()
                .map(|c| c.model_id.as_str())
                .collect::<Vec<_>>(),
            vec!["muse-ember-1.1", "muse-spark-1.3"]
        );
        assert_eq!(
            short_catalog_status(CatalogKind::Chat, &s),
            "Listed 4; 2 look like chat models."
        );
    }

    #[test]
    fn reported_outputs_read_common_spellings() {
        assert_eq!(
            reported_image_output(&serde_json::json!({"output_modalities": ["text", "image"]})),
            Some(true)
        );
        assert_eq!(
            reported_image_output(&serde_json::json!({"outputs": [{"type": "text"}]})),
            Some(false)
        );
        assert_eq!(
            reported_image_output(&serde_json::json!({"capabilities": {"image_output": true}})),
            Some(true)
        );
        assert_eq!(
            reported_3d_output(&serde_json::json!({"output_modalities": ["glb"]})),
            Some(true)
        );
        assert_eq!(
            reported_3d_output(&serde_json::json!({"outputs": ["image"]})),
            Some(false)
        );
        // Input modalities must not count as outputs.
        assert_eq!(
            reported_image_output(&serde_json::json!({"input_modalities": ["image"]})),
            None
        );
        // Input-only capability metadata must not count as output…
        assert_eq!(
            reported_image_output(&serde_json::json!({"capabilities": {"image_input": true}})),
            None
        );
        // …and output-only metadata must not count as input,
        // while vision/input spellings still do.
        assert_eq!(
            reported_vision(&serde_json::json!({"capabilities": {"image_output": true}})),
            None
        );
        assert_eq!(
            reported_vision(&serde_json::json!({"capabilities": {"vision": true}})),
            Some(true)
        );
        assert_eq!(
            reported_vision(&serde_json::json!({"input_modalities": ["image"]})),
            Some(true)
        );
        assert!(id_says_image_generation("muse-image-1.0"));
        assert!(id_says_image_generation("someone/flux-pro-1.1"));
        assert!(!id_says_image_generation("muse-ember-1.1"));
        assert!(id_says_3d_model("trellis-3d-v2"));
        assert!(id_says_3d_model("shape-model-x"));
        assert!(!id_says_3d_model("muse-image-1.0"));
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
        // Structural types and recognized modality names only —
        // never raw provider values.
        assert!(summary.contains("capabilities.vision=bool"), "{summary}");
        assert!(
            summary.contains("input_modalities=array[1]:text"),
            "{summary}"
        );
        // Text nested under an allowed modality field (inside an
        // object in the array) is likewise never quoted verbatim.
        let nested = model_entry_shape_summary(&serde_json::json!({
            "id": "x",
            "input_modalities": [{"type": "image", "note": "must-never-appear-nested"}]
        }));
        assert!(!nested.contains("must-never-appear-nested"), "{nested}");
        assert!(
            nested.contains("input_modalities=array[1]:object[2:(image)]"),
            "{nested}"
        );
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
