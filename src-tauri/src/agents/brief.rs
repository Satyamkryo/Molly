//! The asset brief (Architecture sections 8.1, Product Spec section 2).
//!
//! A small structured object — intended use, must-haves, preferences,
//! style, materials, polygon target — that Main Chat proposes and
//! updates from validated structured output. The user sees it before
//! any generation, and a running job carries a frozen copy: later
//! chat edits the persisted brief, never the copy a job started with.
//! Ordinary conversation never authorizes a generation; only the
//! explicit confirmation action reads the brief and starts a job.

use serde::{Deserialize, Serialize};

use crate::store::Store;

/// Maximum length of any single brief text field.
pub const MAX_FIELD_LEN: usize = 500;
/// Maximum number of entries in a list field.
pub const MAX_LIST_LEN: usize = 20;
/// Maximum length of one list entry.
pub const MAX_ENTRY_LEN: usize = 300;

/// The structured asset brief.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct Brief {
    /// Short working title for the asset.
    pub title: String,
    /// What the asset is for (website, game, print, …).
    pub intended_use: String,
    /// Requirements that must hold; kept separate from preferences.
    pub must_haves: Vec<String>,
    /// Nice-to-haves.
    pub preferences: Vec<String>,
    /// Visual style in plain words.
    pub style: String,
    /// Materials.
    pub materials: Vec<String>,
    /// Triangle target when the user gave one.
    pub polygon_target: Option<i64>,
}

impl Brief {
    pub fn is_empty(&self) -> bool {
        self.title.trim().is_empty()
            && self.intended_use.trim().is_empty()
            && self.must_haves.is_empty()
            && self.preferences.is_empty()
            && self.style.trim().is_empty()
            && self.materials.is_empty()
            && self.polygon_target.is_none()
    }

    /// A frozen copy for a running job. `Brief` values are cloned at
    /// confirmation time, so later edits to the persisted brief can
    /// never change what a running job was started with.
    pub fn frozen(&self) -> Brief {
        self.clone()
    }

    /// Short plain lines the UI shows before generation.
    pub fn summary_lines(&self) -> Vec<String> {
        let mut lines = Vec::new();
        if !self.title.trim().is_empty() {
            lines.push(format!("Make: {}", self.title.trim()));
        }
        if !self.intended_use.trim().is_empty() {
            lines.push(format!("For: {}", self.intended_use.trim()));
        }
        if !self.must_haves.is_empty() {
            lines.push(format!("Must have: {}", self.must_haves.join("; ")));
        }
        if !self.preferences.is_empty() {
            lines.push(format!("Would like: {}", self.preferences.join("; ")));
        }
        if !self.style.trim().is_empty() {
            lines.push(format!("Style: {}", self.style.trim()));
        }
        if !self.materials.is_empty() {
            lines.push(format!("Materials: {}", self.materials.join("; ")));
        }
        if let Some(target) = self.polygon_target {
            lines.push(format!("About {target} triangles"));
        }
        lines
    }

    /// One compact paragraph a generation prompt can start from.
    pub fn prompt_text(&self) -> String {
        let mut parts: Vec<String> = Vec::new();
        if !self.title.trim().is_empty() {
            parts.push(self.title.trim().to_string());
        }
        // Skip the first summary line only when it is the "Make:"
        // title line we just pushed; with no title, the first line
        // (For/Must have/…) carries real requirements ("four legs")
        // and must reach the prompt.
        let skip = usize::from(!self.title.trim().is_empty());
        for line in self.summary_lines().into_iter().skip(skip) {
            parts.push(line);
        }
        parts.join(". ")
    }

    /// Trims and validates. Rejects oversized or empty proposals so a
    /// malformed model reply can never become the working brief.
    pub fn validated(&self) -> Result<Brief, String> {
        let clean_field = |value: &str, field: &str| -> Result<String, String> {
            let trimmed = value.trim();
            if trimmed.len() > MAX_FIELD_LEN {
                return Err(format!("the brief's {field} is too long"));
            }
            Ok(trimmed.to_string())
        };
        let clean_list = |values: &[String], field: &str| -> Result<Vec<String>, String> {
            if values.len() > MAX_LIST_LEN {
                return Err(format!("the brief has too many {field} entries"));
            }
            let mut out = Vec::new();
            for value in values {
                let trimmed = value.trim();
                if trimmed.is_empty() {
                    continue;
                }
                if trimmed.len() > MAX_ENTRY_LEN {
                    return Err(format!("one of the {field} entries is too long"));
                }
                out.push(trimmed.to_string());
            }
            Ok(out)
        };
        let brief = Brief {
            title: clean_field(&self.title, "title")?,
            intended_use: clean_field(&self.intended_use, "intended use")?,
            must_haves: clean_list(&self.must_haves, "must-have")?,
            preferences: clean_list(&self.preferences, "preference")?,
            style: clean_field(&self.style, "style")?,
            materials: clean_list(&self.materials, "material")?,
            polygon_target: self.polygon_target,
        };
        if let Some(target) = brief.polygon_target {
            if target <= 0 || target > 2_000_000_000 {
                return Err("the polygon target is not a sensible number".to_string());
            }
        }
        if brief.is_empty() {
            return Err("the brief is empty".to_string());
        }
        // A proposal needs at least something to make: a title/use or
        // a must-have. Pure style words alone are not a brief.
        if brief.title.is_empty() && brief.intended_use.is_empty() && brief.must_haves.is_empty() {
            return Err("the brief does not say what to make".to_string());
        }
        Ok(brief)
    }
}

/// Fields a structured brief proposal may carry. Anything else —
/// most importantly tool requests smuggled inside the brief — makes
/// the whole proposal malformed and it is rejected.
const BRIEF_FIELDS: &[&str] = &[
    "title",
    "intendedUse",
    "mustHaves",
    "preferences",
    "style",
    "materials",
    "polygonTarget",
];

/// Parses and validates one `brief` object out of a model's structured
/// reply. Unknown fields, wrong types and injected instructions are
/// refused; the caller may offer one repair attempt and otherwise
/// keeps the previous brief.
pub fn parse_brief_value(value: &serde_json::Value) -> Result<Brief, String> {
    let object = value
        .as_object()
        .ok_or_else(|| "the brief proposal was not an object".to_string())?;
    for key in object.keys() {
        if !BRIEF_FIELDS.contains(&key.as_str()) {
            return Err(format!(
                "the brief proposal carried an unexpected field: {key}"
            ));
        }
    }
    let string_field = |key: &str| -> Result<String, String> {
        match object.get(key) {
            None | Some(serde_json::Value::Null) => Ok(String::new()),
            Some(serde_json::Value::String(text)) => Ok(text.clone()),
            Some(_) => Err(format!("the brief's {key} was not text")),
        }
    };
    let list_field = |key: &str| -> Result<Vec<String>, String> {
        match object.get(key) {
            None | Some(serde_json::Value::Null) => Ok(Vec::new()),
            Some(serde_json::Value::Array(items)) => {
                let mut out = Vec::new();
                for item in items {
                    match item.as_str() {
                        Some(text) => out.push(text.to_string()),
                        None => return Err(format!("the brief's {key} held a non-text entry")),
                    }
                }
                Ok(out)
            }
            Some(_) => Err(format!("the brief's {key} was not a list")),
        }
    };
    let polygon_target = match object.get("polygonTarget") {
        None | Some(serde_json::Value::Null) => None,
        Some(value) => Some(
            value
                .as_i64()
                .ok_or_else(|| "the polygon target was not a number".to_string())?,
        ),
    };
    let brief = Brief {
        title: string_field("title")?,
        intended_use: string_field("intendedUse")?,
        must_haves: list_field("mustHaves")?,
        preferences: list_field("preferences")?,
        style: string_field("style")?,
        materials: list_field("materials")?,
        polygon_target,
    };
    brief.validated()
}

/// Persists a validated brief for a workspace.
pub fn save_brief(store: &Store, workspace_id: &str, brief: &Brief) -> Result<Brief, String> {
    let validated = brief.validated()?;
    let json = serde_json::to_string(&validated).map_err(|e| e.to_string())?;
    store
        .upsert_brief_json(workspace_id, &json)
        .map_err(|e| e.to_string())?;
    Ok(validated)
}

/// Loads the persisted brief for a workspace, if one was proposed.
pub fn load_brief(store: &Store, workspace_id: &str) -> Result<Option<Brief>, String> {
    let Some(json) = store
        .get_brief_json(workspace_id)
        .map_err(|e| e.to_string())?
    else {
        return Ok(None);
    };
    // A stored brief that no longer validates is treated as absent
    // rather than trusted: storage is ours, but defence in depth is
    // cheap here.
    match serde_json::from_str::<Brief>(&json) {
        Ok(brief) => Ok(brief.validated().ok()),
        Err(_) => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Brief {
        Brief {
            title: "Worn treasure chest".to_string(),
            intended_use: "mobile game".to_string(),
            must_haves: vec!["curved lid".to_string(), "iron bands".to_string()],
            preferences: vec!["slightly worn wood".to_string()],
            style: "stylised".to_string(),
            materials: vec!["wood".to_string(), "iron".to_string()],
            polygon_target: Some(5000),
        }
    }

    #[test]
    fn validates_and_trims_a_good_brief() {
        let mut brief = sample();
        brief.title = "  Worn treasure chest  ".to_string();
        let validated = brief.validated().expect("valid");
        assert_eq!(validated.title, "Worn treasure chest");
        assert_eq!(validated.must_haves.len(), 2);
        assert!(validated.summary_lines().iter().any(|l| l.contains("5000")));
    }

    #[test]
    fn rejects_malformed_and_injected_briefs() {
        // Empty brief.
        assert!(Brief::default().validated().is_err());
        // Style alone says nothing about what to make.
        let style_only = Brief {
            style: "rustic".to_string(),
            ..Default::default()
        };
        assert!(style_only.validated().is_err());
        // Absurd polygon target.
        let mut bad_target = sample();
        bad_target.polygon_target = Some(-4);
        assert!(bad_target.validated().is_err());
        // Oversized field.
        let mut long = sample();
        long.title = "x".repeat(MAX_FIELD_LEN + 1);
        assert!(long.validated().is_err());
        // Unknown field smuggled into the JSON (e.g. a tool request).
        let injected = serde_json::json!({
            "title": "Chest",
            "requestedTool": "generate",
            "consented": true
        });
        assert!(parse_brief_value(&injected).is_err());
        // Wrong types.
        let wrong = serde_json::json!({"title": 42});
        assert!(parse_brief_value(&wrong).is_err());
        let wrong_list = serde_json::json!({"title": "Chest", "mustHaves": "lid"});
        assert!(parse_brief_value(&wrong_list).is_err());
    }

    #[test]
    fn parses_a_well_formed_proposal() {
        let value = serde_json::json!({
            "title": "Chest",
            "intendedUse": "game",
            "mustHaves": ["lid"],
            "materials": ["wood"],
            "polygonTarget": 1200
        });
        let brief = parse_brief_value(&value).expect("brief");
        assert_eq!(brief.title, "Chest");
        assert_eq!(brief.polygon_target, Some(1200));
    }

    #[test]
    fn prompt_text_keeps_first_requirement_when_title_is_empty() {
        let brief = Brief {
            title: String::new(),
            intended_use: String::new(),
            must_haves: vec!["four legs".to_string(), "a curved back".to_string()],
            ..Default::default()
        };
        let text = brief.prompt_text();
        assert!(text.contains("four legs"), "prompt text: {text}");
        assert!(text.contains("a curved back"), "prompt text: {text}");
        // With a title, it leads and the Make: line is not repeated.
        let mut titled = brief.clone();
        titled.title = "Small stool".to_string();
        let titled_text = titled.prompt_text();
        assert!(titled_text.starts_with("Small stool"), "{titled_text}");
        assert!(titled_text.contains("four legs"), "{titled_text}");
        assert!(!titled_text.contains("Make:"), "{titled_text}");
    }

    #[test]
    fn frozen_copy_is_unaffected_by_later_edits() {
        let mut brief = sample();
        let frozen = brief.frozen();
        brief.title = "Something else".to_string();
        brief.must_haves.push("wheels".to_string());
        assert_eq!(frozen.title, "Worn treasure chest");
        assert_eq!(frozen.must_haves.len(), 2);
    }

    #[test]
    fn brief_persists_per_workspace() {
        let root = std::env::temp_dir().join(format!("molly-brief-{}", uuid::Uuid::new_v4()));
        let store = Store::open(root.clone()).expect("store");
        let ws = store.create_workspace("B").expect("ws");
        let saved = save_brief(&store, &ws.id, &sample()).expect("save");
        let loaded = load_brief(&store, &ws.id).expect("load").expect("some");
        assert_eq!(loaded, saved);
        // Another workspace has no brief.
        let other = store.create_workspace("C").expect("ws2");
        assert!(load_brief(&store, &other.id).expect("load").is_none());
        drop(store);
        let _ = std::fs::remove_dir_all(&root);
    }
}
