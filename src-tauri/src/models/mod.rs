//! Models and connections (Architecture section 7): the model
//! catalog rules, connection-profile saving, and the empty
//! residency seam of section 7.3.
//!
//! Catalog rule: a model is offered for chat only when the provider
//! reported that it accepts image input, or when its exact id is in
//! the built-in known-vision list ([`KNOWN_VISION_MODELS`]), or when
//! the user added it by hand. Capabilities are never guessed from a
//! brand name beyond that list.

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

/// Reads provider-reported input types from one model-list entry.
/// Providers spell this differently (`input_modalities`,
/// `modalities`, `supported_input_types`, a `capabilities` object,
/// an `architecture` object); all are checked. Returns `Some(true)`
/// when image input is reported, `Some(false)` when input types are
/// reported but image is not among them, and `None` when the
/// provider reported nothing usable.
pub fn reported_vision(entry: &Value) -> Option<bool> {
    fn array_has_image(value: &Value) -> Option<bool> {
        let items = value.as_array()?;
        let mut saw_any = false;
        for item in items {
            let Some(text) = item.as_str() else { continue };
            saw_any = true;
            let lower = text.trim().to_lowercase();
            if lower == "image" || lower == "vision" || lower.contains("image") {
                return Some(true);
            }
        }
        if saw_any {
            Some(false)
        } else {
            None
        }
    }

    for key in [
        "input_modalities",
        "supported_input_types",
        "input_types",
        "modalities",
        "inputs",
    ] {
        if let Some(value) = entry.get(key) {
            if let Some(result) = array_has_image(value) {
                return Some(result);
            }
        }
    }
    if let Some(caps) = entry.get("capabilities") {
        if let Some(vision) = caps.get("vision").and_then(Value::as_bool) {
            return Some(vision);
        }
        if let Some(input) = caps.get("input") {
            if let Some(result) = array_has_image(input) {
                return Some(result);
            }
        }
    }
    if let Some(arch) = entry.get("architecture") {
        if let Some(modalities) = arch.get("input_modalities") {
            if let Some(result) = array_has_image(modalities) {
                return Some(result);
            }
        }
    }
    None
}

/// A model that survived catalog filtering, ready to persist.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogCandidate {
    pub model_id: String,
    /// `"provider"` when the provider reported image input,
    /// `"builtin"` when the known-vision list matched.
    pub source: String,
}

impl CatalogCandidate {
    pub fn into_catalog_model(self, profile_id: &str) -> CatalogModel {
        CatalogModel {
            profile_id: profile_id.to_string(),
            model_id: self.model_id,
            vision_capable: true,
            source: self.source,
        }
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
            }),
            Some(false) => {}
            None => {
                if is_known_vision_model(id) {
                    out.push(CatalogCandidate {
                        model_id: id.to_string(),
                        source: "builtin".to_string(),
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
