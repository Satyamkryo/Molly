//! Connection-profile saving rules (Settings → Models).
//!
//! Profiles hold labels, addresses, model choices and adapter
//! options in the store. API keys never touch the store: they go to
//! the [`SecretStore`](crate::secrets::SecretStore) under a
//! per-profile name, and every read path in this module returns a
//! profile plus an optional key in memory only. Saving with an
//! empty key field keeps the saved key, so replacing an expired
//! address never loses the key, the chosen model, or the catalog.

use crate::secrets::{SecretError, SecretStore};
use crate::store::{ConnectionProfile, Store};

pub const KIND_CHAT: &str = "chat";
pub const KIND_GENERATION: &str = "generation";
pub const ADAPTER_PROTOCOL: &str = "protocol";
pub const ADAPTER_WORKFLOW: &str = "workflow";

/// Credential-store name for one profile's key.
pub fn secret_name(profile_id: &str) -> String {
    format!("profile:{profile_id}:api-key")
}

/// Input for creating or updating a profile. `api_key: None` or an
/// empty string means "keep whatever is saved" on update.
/// `model_id: None` on update also preserves the saved model —
/// unless `clear_model` is set, the explicit clear that stores no
/// model, distinct from preserving the existing one.
#[derive(Debug, Clone, Default)]
pub struct SaveProfileInput {
    pub id: Option<String>,
    pub label: String,
    pub kind: String,
    pub base_url: String,
    pub model_id: Option<String>,
    /// Explicitly clear the stored model on update.
    pub clear_model: bool,
    pub adapter: Option<String>,
    pub options_json: Option<String>,
    pub api_key: Option<String>,
}

fn plain_kind_error(kind: &str) -> String {
    format!("\"{kind}\" isn't a kind Molly knows. Choose Chat or Generation.")
}

/// Creates or updates a profile and, when a non-empty key was
/// supplied, stores it in the credential store. On update every
/// omitted field keeps its saved value except label/address/kind/
/// adapter/options, which the form always sends. The returned
/// profile never contains the key.
pub fn save_profile(
    store: &Store,
    secrets: &dyn SecretStore,
    input: &SaveProfileInput,
) -> Result<ConnectionProfile, String> {
    let label = input.label.trim().to_string();
    if label.is_empty() {
        return Err("Give this connection a name first.".to_string());
    }
    let base_url = input.base_url.trim().trim_end_matches('/').to_string();
    if base_url.is_empty() {
        return Err("Add the service address for this connection.".to_string());
    }
    if !base_url.starts_with("http://") && !base_url.starts_with("https://") {
        return Err(
            "That address doesn't look right. It should start with http:// or https://."
                .to_string(),
        );
    }
    // Query parameters are supported (the endpoint path is inserted
    // before them when joining — see `net::join_url`), but a
    // fragment has no place in a service address.
    if base_url.contains('#') {
        return Err("That address includes a # mark, which Molly can't use. \
             Paste the address without anything after a #."
            .to_string());
    }
    if base_url.matches('?').count() > 1 {
        return Err(
            "That address doesn't look right — it has more than one ? mark. \
             Check the address in Settings → Models."
                .to_string(),
        );
    }
    let kind = input.kind.trim().to_string();
    if kind != KIND_CHAT && kind != KIND_GENERATION {
        return Err(plain_kind_error(&kind));
    }
    let adapter = match (kind.as_str(), input.adapter.as_deref()) {
        (_, Some(a)) if !a.trim().is_empty() => a.trim().to_string(),
        (KIND_GENERATION, _) => ADAPTER_PROTOCOL.to_string(),
        _ => ADAPTER_PROTOCOL.to_string(),
    };
    if adapter != ADAPTER_PROTOCOL && adapter != ADAPTER_WORKFLOW {
        return Err(format!(
            "\"{adapter}\" isn't a generation adapter Molly knows. \
             Choose a direct service or the workflow adapter."
        ));
    }
    let model_id = input
        .model_id
        .as_deref()
        .map(str::trim)
        .filter(|m| !m.is_empty())
        .map(str::to_string);
    let options_json = input.options_json.clone().unwrap_or_default();

    let now_ms = crate::clock::system_now_ms();
    let profile = match &input.id {
        Some(existing_id) => {
            let existing = store
                .get_profile(existing_id)
                .map_err(|e| e.to_string())?
                .ok_or_else(|| "That connection no longer exists. Add it again.".to_string())?;
            ConnectionProfile {
                id: existing.id.clone(),
                label,
                kind,
                base_url,
                model_id: if input.clear_model {
                    None
                } else {
                    model_id.or(existing.model_id)
                },
                adapter,
                options_json,
                created_at_ms: existing.created_at_ms,
                updated_at_ms: now_ms,
            }
        }
        None => ConnectionProfile {
            id: uuid::Uuid::new_v4().to_string(),
            label,
            kind,
            base_url,
            model_id,
            adapter,
            options_json,
            created_at_ms: now_ms,
            updated_at_ms: now_ms,
        },
    };

    // Profile row + key become visible only once BOTH writes have
    // succeeded: write the new key first (remembering the previous
    // one), then the profile; if the profile write fails, restore
    // the previous key so the old profile keeps working with its
    // old key. A blank key field writes no key at all (existing
    // address-only behavior).
    let new_key = input
        .api_key
        .as_deref()
        .map(str::trim)
        .filter(|key| !key.is_empty());
    let profile_id = profile.id.clone();
    let previous_key = saved_key_before(&profile_id, secrets);
    if let Some(key) = new_key {
        secrets
            .set_secret(&secret_name(&profile_id), key)
            .map_err(|e| e.to_string())?;
    }
    let saved = match store.upsert_profile(profile) {
        Ok(saved) => saved,
        Err(error) => {
            if new_key.is_some() {
                restore_key(&profile_id, previous_key.as_deref(), secrets);
            }
            return Err(error.to_string());
        }
    };
    Ok(saved)
}

/// The key saved for a profile right now (compensation snapshot).
fn saved_key_before(profile_id: &str, secrets: &dyn SecretStore) -> Option<String> {
    secrets
        .get_secret(&secret_name(profile_id))
        .ok()
        .flatten()
        .filter(|key| !key.trim().is_empty())
}

/// Best-effort key restore after a failed profile write: put the
/// previous key back, or remove the just-written one if there was
/// none before.
fn restore_key(profile_id: &str, previous: Option<&str>, secrets: &dyn SecretStore) {
    match previous {
        Some(key) => {
            let _ = secrets.set_secret(&secret_name(profile_id), key);
        }
        None => {
            let _ = secrets.delete_secret(&secret_name(profile_id));
        }
    }
}

/// Deletes a profile, its catalog, and its saved key. The key is
/// removed first: if credential cleanup fails (other than the key
/// already being gone), the profile stays put and deletion can be
/// retried — success is never reported with the key left behind.
pub fn delete_profile(
    store: &Store,
    secrets: &dyn SecretStore,
    profile_id: &str,
) -> Result<(), String> {
    match secrets.delete_secret(&secret_name(profile_id)) {
        Ok(()) => {}
        Err(SecretError::NotFound(_)) => {}
        Err(error) => {
            return Err(format!(
                "That connection wasn't removed because its saved key \
                 couldn't be removed from this computer's credential \
                 store just now ({error}). Try again."
            ));
        }
    }
    store
        .delete_profile(profile_id)
        .map_err(|e| e.to_string())?;
    Ok(())
}

/// The saved key for a profile, in memory only. `None` when the
/// profile has no key or the credential store cannot be read.
pub fn profile_key(secrets: &dyn SecretStore, profile_id: &str) -> Option<String> {
    secrets
        .get_secret(&secret_name(profile_id))
        .ok()
        .flatten()
        .filter(|k| !k.trim().is_empty())
}

/// Whether a profile has a saved key (never returns the key).
pub fn profile_has_key(secrets: &dyn SecretStore, profile_id: &str) -> bool {
    profile_key(secrets, profile_id).is_some()
}

/// First profile of a kind, in saved order. Used when the UI has not
/// picked one explicitly: the earliest saved connection of that kind.
pub fn first_profile_of_kind(
    store: &Store,
    kind: &str,
) -> Result<Option<ConnectionProfile>, String> {
    Ok(store
        .list_profiles()
        .map_err(|e| e.to_string())?
        .into_iter()
        .find(|p| p.kind == kind))
}

/// The generation profile to use: the requested one when given,
/// otherwise the profile saved for making 3D models, otherwise the
/// first saved generation profile.
pub fn resolve_generation_profile(
    store: &Store,
    requested_id: Option<&str>,
) -> Result<Option<ConnectionProfile>, String> {
    match requested_id {
        Some(id) => {
            let profile = store
                .get_profile(id)
                .map_err(|e| e.to_string())?
                .ok_or_else(|| "That connection no longer exists.".to_string())?;
            if profile.kind != KIND_GENERATION {
                return Err("That connection isn't a generation service.".to_string());
            }
            Ok(Some(profile))
        }
        None => resolve_model_profile(store),
    }
}

/// Which Settings card a generation profile was saved from, kept in
/// its free-form options ("image", "model" or "both"). Profiles
/// saved before the cards existed have no role and answer for both.
pub fn profile_role(profile: &ConnectionProfile) -> Option<String> {
    let options: serde_json::Value =
        serde_json::from_str(&profile.options_json).unwrap_or(serde_json::Value::Null);
    options
        .get("role")
        .and_then(|v| v.as_str())
        .map(str::to_string)
}

/// The profile that makes reference pictures: the one saved on the
/// Image generation card, otherwise the first direct (protocol)
/// generation service, which is the kind that can make pictures.
pub fn resolve_image_profile(store: &Store) -> Result<Option<ConnectionProfile>, String> {
    let profiles = store.list_profiles().map_err(|e| e.to_string())?;
    let generation: Vec<&ConnectionProfile> = profiles
        .iter()
        .filter(|p| p.kind == KIND_GENERATION)
        .collect();
    if let Some(found) = generation
        .iter()
        .find(|p| matches!(profile_role(p).as_deref(), Some("image") | Some("both")))
    {
        return Ok(Some((*found).clone()));
    }
    Ok(generation
        .iter()
        .find(|p| p.adapter != ADAPTER_WORKFLOW)
        .or_else(|| generation.first())
        .map(|p| (*p).clone()))
}

/// The profile that makes 3D models: the one saved on the 3D asset
/// generation card, otherwise the first saved generation profile.
pub fn resolve_model_profile(store: &Store) -> Result<Option<ConnectionProfile>, String> {
    let profiles = store.list_profiles().map_err(|e| e.to_string())?;
    let generation: Vec<&ConnectionProfile> = profiles
        .iter()
        .filter(|p| p.kind == KIND_GENERATION)
        .collect();
    if let Some(found) = generation
        .iter()
        .find(|p| matches!(profile_role(p).as_deref(), Some("model") | Some("both")))
    {
        return Ok(Some((*found).clone()));
    }
    Ok(generation.first().map(|p| (*p).clone()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::secrets::MemorySecretStore;

    fn setup() -> (Store, MemorySecretStore, std::path::PathBuf) {
        let root = std::env::temp_dir().join(format!("molly-profiles-{}", uuid::Uuid::new_v4()));
        let store = Store::open(root.clone()).expect("open store");
        (store, MemorySecretStore::default(), root)
    }

    #[test]
    fn creating_saves_the_key_only_in_the_secret_store() {
        let (store, secrets, root) = setup();
        let profile = save_profile(
            &store,
            &secrets,
            &SaveProfileInput {
                label: "My chat".to_string(),
                kind: KIND_CHAT.to_string(),
                base_url: "http://localhost:11434/v1".to_string(),
                model_id: Some("vision-a".to_string()),
                api_key: Some("top-secret".to_string()),
                ..Default::default()
            },
        )
        .expect("save");
        let rendered = format!("{profile:?}");
        assert!(
            !rendered.contains("top-secret"),
            "key in profile: {rendered}"
        );
        assert_eq!(
            profile_key(&secrets, &profile.id).as_deref(),
            Some("top-secret")
        );
        // The serialized profile (what the UI and logs see) is clean too.
        let json = serde_json::to_string(&profile).expect("json");
        assert!(!json.contains("top-secret"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn replacing_the_address_preserves_key_model_and_catalog() {
        let (store, secrets, root) = setup();
        let created = save_profile(
            &store,
            &secrets,
            &SaveProfileInput {
                label: "Notebook".to_string(),
                kind: KIND_GENERATION.to_string(),
                base_url: "http://old.example:8000".to_string(),
                model_id: Some("chosen-model".to_string()),
                api_key: Some("keep-me".to_string()),
                ..Default::default()
            },
        )
        .expect("create");
        store
            .upsert_catalog_model(crate::store::CatalogModel {
                profile_id: created.id.clone(),
                model_id: "manual-one".to_string(),
                vision_capable: true,
                source: "manual".to_string(),
            })
            .expect("catalog insert");

        // The expired notebook URL is replaced; nothing else is sent.
        let updated = save_profile(
            &store,
            &secrets,
            &SaveProfileInput {
                id: Some(created.id.clone()),
                label: "Notebook".to_string(),
                kind: KIND_GENERATION.to_string(),
                base_url: "http://new.example:9000".to_string(),
                model_id: None,
                api_key: None,
                ..Default::default()
            },
        )
        .expect("url replacement");
        assert_eq!(updated.base_url, "http://new.example:9000");
        assert_eq!(updated.model_id.as_deref(), Some("chosen-model"));
        assert_eq!(
            profile_key(&secrets, &created.id).as_deref(),
            Some("keep-me")
        );
        assert_eq!(store.list_catalog(&created.id).expect("catalog").len(), 1);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn role_resolution_prefers_the_profile_saved_for_each_card() {
        let (store, _secrets, root) = setup();
        let save = |label: &str, adapter: &str, role: &str| {
            save_profile(
                &store,
                &_secrets,
                &SaveProfileInput {
                    label: label.to_string(),
                    kind: KIND_GENERATION.to_string(),
                    base_url: "http://localhost:8000".to_string(),
                    adapter: Some(adapter.to_string()),
                    options_json: Some(format!("{{\"role\":\"{role}\"}}")),
                    ..Default::default()
                },
            )
            .expect("save")
        };
        let image = save("Pictures", ADAPTER_PROTOCOL, "image");
        let model = save("Models", ADAPTER_WORKFLOW, "model");
        let _ = model;
        assert_eq!(
            resolve_image_profile(&store)
                .expect("image")
                .expect("found")
                .id,
            image.id
        );
        assert_eq!(
            resolve_model_profile(&store)
                .expect("model")
                .expect("found")
                .id,
            model.id
        );
        // A profile saved before roles existed answers for both.
        let (store2, secrets2, root2) = setup();
        let legacy = save_profile(
            &store2,
            &secrets2,
            &SaveProfileInput {
                label: "Legacy".to_string(),
                kind: KIND_GENERATION.to_string(),
                base_url: "http://localhost:9000".to_string(),
                ..Default::default()
            },
        )
        .expect("legacy");
        assert_eq!(
            resolve_image_profile(&store2)
                .expect("image")
                .expect("found")
                .id,
            legacy.id
        );
        assert_eq!(
            resolve_model_profile(&store2)
                .expect("model")
                .expect("found")
                .id,
            legacy.id
        );
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&root2);
    }

    #[test]
    fn delete_removes_profile_and_key() {
        let (store, secrets, root) = setup();
        let created = save_profile(
            &store,
            &secrets,
            &SaveProfileInput {
                label: "Temp".to_string(),
                kind: KIND_CHAT.to_string(),
                base_url: "http://localhost:1234/v1".to_string(),
                api_key: Some("gone-soon".to_string()),
                ..Default::default()
            },
        )
        .expect("create");
        delete_profile(&store, &secrets, &created.id).expect("delete");
        assert!(store.get_profile(&created.id).expect("get").is_none());
        assert_eq!(profile_key(&secrets, &created.id), None);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn bad_inputs_are_rejected_in_plain_words() {
        let (store, secrets, root) = setup();
        let no_label = save_profile(
            &store,
            &secrets,
            &SaveProfileInput {
                kind: KIND_CHAT.to_string(),
                base_url: "http://x/v1".to_string(),
                ..Default::default()
            },
        );
        assert!(no_label.expect_err("label").contains("name"));
        let bad_url = save_profile(
            &store,
            &secrets,
            &SaveProfileInput {
                label: "x".to_string(),
                kind: KIND_CHAT.to_string(),
                base_url: "localhost:1234".to_string(),
                ..Default::default()
            },
        );
        assert!(bad_url.expect_err("url").contains("http"));
        let fragment_url = save_profile(
            &store,
            &secrets,
            &SaveProfileInput {
                label: "x".to_string(),
                kind: KIND_CHAT.to_string(),
                base_url: "http://x/v1#frag".to_string(),
                ..Default::default()
            },
        );
        assert!(fragment_url.expect_err("fragment").contains('#'));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn query_addresses_are_accepted_and_models_clear_explicitly() {
        let (store, secrets, root) = setup();
        let created = save_profile(
            &store,
            &secrets,
            &SaveProfileInput {
                label: "Query chat".to_string(),
                kind: KIND_CHAT.to_string(),
                base_url: "http://localhost:1234/v1?key=abc".to_string(),
                model_id: Some("vision-a".to_string()),
                ..Default::default()
            },
        )
        .expect("query address saves");
        assert_eq!(created.base_url, "http://localhost:1234/v1?key=abc");
        // Omitting the model on update preserves it...
        let preserved = save_profile(
            &store,
            &secrets,
            &SaveProfileInput {
                id: Some(created.id.clone()),
                label: "Query chat".to_string(),
                kind: KIND_CHAT.to_string(),
                base_url: "http://localhost:1234/v1?key=abc".to_string(),
                ..Default::default()
            },
        )
        .expect("preserve update");
        assert_eq!(preserved.model_id.as_deref(), Some("vision-a"));
        // ...while the explicit clear stores none.
        let cleared = save_profile(
            &store,
            &secrets,
            &SaveProfileInput {
                id: Some(created.id.clone()),
                label: "Query chat".to_string(),
                kind: KIND_CHAT.to_string(),
                base_url: "http://localhost:1234/v1?key=abc".to_string(),
                clear_model: true,
                ..Default::default()
            },
        )
        .expect("clear update");
        assert_eq!(cleared.model_id, None);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn delete_reports_secret_cleanup_failure_and_keeps_profile() {
        use crate::secrets::SecretError;
        struct FailingDelete {
            inner: MemorySecretStore,
            mode: u8,
        }
        impl crate::secrets::SecretStore for FailingDelete {
            fn set_secret(&self, name: &str, value: &str) -> Result<(), SecretError> {
                self.inner.set_secret(name, value)
            }
            fn get_secret(&self, name: &str) -> Result<Option<String>, SecretError> {
                self.inner.get_secret(name)
            }
            fn delete_secret(&self, name: &str) -> Result<(), SecretError> {
                match self.mode {
                    1 => Err(SecretError::StoreUnavailable("locked".to_string())),
                    2 => Err(SecretError::NotFound(name.to_string())),
                    _ => self.inner.delete_secret(name),
                }
            }
        }
        let root =
            std::env::temp_dir().join(format!("molly-profiles-del-{}", uuid::Uuid::new_v4()));
        let store = Store::open(root.clone()).expect("store");
        // Cleanup failure: error reported, profile survives, retryable.
        let failing = FailingDelete {
            inner: MemorySecretStore::default(),
            mode: 1,
        };
        let created = save_profile(
            &store,
            &failing,
            &SaveProfileInput {
                label: "Del chat".to_string(),
                kind: KIND_CHAT.to_string(),
                base_url: "http://localhost:1234/v1".to_string(),
                api_key: Some("keep".to_string()),
                ..Default::default()
            },
        )
        .expect("create");
        let error = delete_profile(&store, &failing, &created.id)
            .expect_err("cleanup failure must be reported");
        assert!(error.contains("wasn't removed"), "error: {error}");
        assert!(
            store.get_profile(&created.id).expect("get").is_some(),
            "profile remains after failed cleanup"
        );
        // Already-missing key counts as deleted: profile goes.
        let missing = FailingDelete {
            inner: MemorySecretStore::default(),
            mode: 2,
        };
        delete_profile(&store, &missing, &created.id).expect("missing key deletes");
        assert!(store.get_profile(&created.id).expect("get").is_none());
        let _ = std::fs::remove_dir_all(&root);
    }
}
