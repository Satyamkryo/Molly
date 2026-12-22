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
/// OpenAI-compatible HTTP adapter (chat models endpoint for image
/// generation services: `/images/generations`). Generation profiles
/// only; chat profiles always speak the OpenAI-compatible chat API.
pub const ADAPTER_OPENAI: &str = "openai";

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

/// The address checks shared by manual saving and Molly's
/// add-connection action: non-empty, http/https, no `#fragment`,
/// at most one `?`. Returns the trimmed address without a trailing
/// slash. Manual saving may still carry query parameters; the
/// stricter secret-in-address rules are Molly-action-only (see
/// [`checked_molly_address`]).
fn checked_base_url(raw: &str) -> Result<String, String> {
    // Trailing slashes come off the path part only; a slash inside
    // a query value (`?path=a/`) is data and is preserved.
    let base_url = crate::net::normalize_base_url(raw);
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
    Ok(base_url)
}

/// The stricter address rule for connections Molly adds herself:
/// the shared checks plus no embedded credentials (userinfo) and
/// no secret-looking query parameters — keys belong in the
/// credential store via Settings, never in an address Molly saw.
fn checked_molly_address(raw: &str) -> Result<String, String> {
    let base_url = checked_base_url(raw)?;
    let rest = base_url
        .split_once("://")
        .map(|(_, rest)| rest)
        .unwrap_or(&base_url);
    let authority = rest.split(['/', '?', '#']).next().unwrap_or(rest);
    if authority.contains('@') {
        return Err(
            "That address includes sign-in details. Enter keys in Settings → Models \
             instead — never put a key or password in the address."
                .to_string(),
        );
    }
    if let Some((_, query)) = base_url.split_once('?') {
        for pair in query.split('&') {
            let raw_key = pair.split('=').next().unwrap_or("");
            // Compare decoded/normalized names so encoded
            // spellings (`api%5Fkey`) cannot slip past.
            if crate::net::query_key_is_credential(raw_key) {
                return Err(
                    "That address has a secret-looking part in it. Enter keys in \
                     Settings → Models instead — never put a key or token in the address."
                        .to_string(),
                );
            }
        }
    }
    Ok(base_url)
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
    save_profile_inner(store, secrets, input, false)
}

/// Shared save path. `migration` is true only for the shared-profile
/// split, the one writer allowed to set `splitFrom`; every ordinary
/// create/update keeps the stored marker (or none) regardless of
/// what the incoming options carry.
fn save_profile_inner(
    store: &Store,
    secrets: &dyn SecretStore,
    input: &SaveProfileInput,
    migration: bool,
) -> Result<ConnectionProfile, String> {
    let label = input.label.trim().to_string();
    if label.is_empty() {
        return Err("Give this connection a name first.".to_string());
    }
    let base_url = checked_base_url(&input.base_url)?;
    let kind = input.kind.trim().to_string();
    if kind != KIND_CHAT && kind != KIND_GENERATION {
        return Err(plain_kind_error(&kind));
    }
    let adapter = match (kind.as_str(), input.adapter.as_deref()) {
        (_, Some(a)) if !a.trim().is_empty() => a.trim().to_string(),
        (KIND_GENERATION, _) => ADAPTER_PROTOCOL.to_string(),
        _ => ADAPTER_PROTOCOL.to_string(),
    };
    if adapter != ADAPTER_PROTOCOL && adapter != ADAPTER_WORKFLOW && adapter != ADAPTER_OPENAI {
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
    // Remember the previous profile to bind the catalog to this
    // revision: a changed address/adapter starts with an empty
    // catalog so a late fetch for the old endpoint (or the old
    // entries themselves) can never authorize the successor's
    // model choices.
    let mut previous_profile: Option<ConnectionProfile> = None;
    let profile = match &input.id {
        Some(existing_id) => {
            let existing = store
                .get_profile(existing_id)
                .map_err(|e| e.to_string())?
                .ok_or_else(|| "That connection no longer exists. Add it again.".to_string())?;
            previous_profile = Some(existing.clone());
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
                options_json: if migration {
                    options_json
                } else {
                    keep_shared_role(
                        &existing.options_json,
                        carry_split_marker(&existing.options_json, options_json),
                    )
                },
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
            options_json: if migration {
                options_json
            } else {
                carry_split_marker("", options_json)
            },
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
    // Snapshot only when a replacement key is about to be written,
    // and propagate read errors: treating a failed read as "no
    // previous key" could delete the real key on rollback.
    let previous_key = if new_key.is_some() {
        saved_key_before(&profile_id, secrets)?
    } else {
        None
    };
    if let Some(key) = new_key {
        secrets
            .set_secret(&secret_name(&profile_id), key)
            .map_err(|e| e.to_string())?;
    }
    let saved = match store.upsert_profile(profile) {
        Ok(saved) => saved,
        Err(error) => {
            if new_key.is_some() {
                let _ = restore_key(&profile_id, previous_key.as_deref(), secrets);
            }
            return Err(error.to_string());
        }
    };
    // A new endpoint revision starts with no catalog entries: the
    // previous endpoint's entries must not authorize the successor.
    // Manually added models always survive the invalidation itself
    // (see `replace_catalog`); only provider entries are cleared.
    // The endpoint change and the invalidation commit together: if
    // the invalidation fails, the endpoint update rolls back and
    // the failure is reported, so a stale catalog can never
    // authorize the new endpoint.
    if let Some(previous) = previous_profile {
        if previous.base_url != saved.base_url || previous.adapter != saved.adapter {
            if let Err(error) = store.replace_catalog(&saved.id, Vec::new()) {
                // Profile rollback stays best-effort (the store write
                // just succeeded once, so a retry usually lands); the
                // credential restore result is reported, without
                // exposing either key value.
                let _ = store.upsert_profile(previous);
                if new_key.is_some() {
                    if let Err(key_error) =
                        restore_key(&profile_id, previous_key.as_deref(), secrets)
                    {
                        return Err(format!(
                            "Molly couldn't finish saving that connection just now ({error}). \
                             The connection itself was restored, but its saved key needs \
                             checking in Settings → Models ({key_error})."
                        ));
                    }
                }
                return Err(format!(
                    "Molly couldn't finish saving that connection just now ({error}). \
                     Nothing was changed — try again."
                ));
            }
        }
    }
    Ok(saved)
}

/// The key saved for a profile right now (compensation snapshot).
/// A genuine absence (`NotFound` / empty) is `Ok(None)`; any other
/// credential-store read error propagates so callers do not act
/// on a guessed snapshot.
fn saved_key_before(profile_id: &str, secrets: &dyn SecretStore) -> Result<Option<String>, String> {
    match secrets.get_secret(&secret_name(profile_id)) {
        Ok(Some(key)) if !key.trim().is_empty() => Ok(Some(key)),
        Ok(_) => Ok(None),
        Err(SecretError::NotFound(_)) => Ok(None),
        Err(error) => Err(format!(
            "Molly couldn't read the saved key for that connection just now ({error}). \
             Nothing was changed — try again."
        )),
    }
}

/// Key restore after a failed profile write: put the previous key
/// back, or remove the just-written one if there was none before.
/// The result is returned so callers can report incomplete
/// credential recovery; key values never appear in errors.
fn restore_key(
    profile_id: &str,
    previous: Option<&str>,
    secrets: &dyn SecretStore,
) -> Result<(), String> {
    match previous {
        Some(key) => secrets
            .set_secret(&secret_name(profile_id), key)
            .map_err(|e| e.to_string()),
        None => secrets
            .delete_secret(&secret_name(profile_id))
            .map_err(|e| e.to_string()),
    }
}

/// Deletes a profile, its catalog, and its saved key. The key
/// snapshot is taken first (read errors abort before anything is
/// touched); the profile row is removed next, and only then is
/// the credential deleted — so a database failure leaves the
/// saved connection's key intact (restored defensively if the
/// row removal fails after any partial step). Success is never
/// reported while credential cleanup remains incomplete: if the
/// credential delete fails after the row went, the error says so
/// and a retry of the whole deletion finishes the cleanup.
pub fn delete_profile(
    store: &Store,
    secrets: &dyn SecretStore,
    profile_id: &str,
) -> Result<(), String> {
    let key_snapshot = saved_key_before(profile_id, secrets)?;
    if let Err(error) = store.delete_profile(profile_id) {
        if let Some(key) = &key_snapshot {
            let _ = secrets.set_secret(&secret_name(profile_id), key);
        }
        return Err(error.to_string());
    }
    match secrets.delete_secret(&secret_name(profile_id)) {
        Ok(()) => {}
        Err(SecretError::NotFound(_)) => {}
        Err(error) => {
            return Err(format!(
                "That connection was removed, but its saved key couldn't be \
                 removed from this computer's credential store just now \
                 ({error}). Try removing the connection again to finish cleanup."
            ));
        }
    }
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
/// first saved generation profile. An explicitly requested profile
/// passes the same role policy as the fallback: a picture-only
/// connection is never silently reused for 3D models, no matter
/// which IPC caller named it. Legacy roles still answer for both
/// (`"model"` and `"both"` plus profiles saved before cards
/// existed, which carry no role).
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
            if !profile_role(&profile)
                .as_deref()
                .is_none_or(|role| role == "model" || role == "both")
            {
                return Err("That connection makes pictures, not 3D models. \
                     Connect a 3D service in Settings → Models."
                    .to_string());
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

/// Settings keys that remember which connection each generation
/// card last saved as active (set by `save_profile`), so choosing a
/// different connection in Settings actually switches to it.
pub const IMAGE_PROFILE_SETTING: &str = "image_profile_id";
pub const MODEL_PROFILE_SETTING: &str = "model_profile_id";

/// Whether a generation profile may answer for the picture card.
fn fits_image_slot(profile: &ConnectionProfile) -> bool {
    match profile_role(profile).as_deref() {
        Some("image") | Some("both") => true,
        None => profile.adapter != ADAPTER_WORKFLOW,
        _ => false,
    }
}

/// Whether a generation profile may answer for the 3D model card.
fn fits_model_slot(profile: &ConnectionProfile) -> bool {
    matches!(
        profile_role(profile).as_deref(),
        Some("model") | Some("both") | None
    )
}

/// The profile that makes reference pictures: the connection saved
/// as the active picture choice in Settings, otherwise the one saved
/// on the Image generation card, otherwise the first direct
/// (protocol) generation service, which is the kind that can make
/// pictures.
pub fn resolve_image_profile(store: &Store) -> Result<Option<ConnectionProfile>, String> {
    let profiles = store.list_profiles().map_err(|e| e.to_string())?;
    let generation: Vec<&ConnectionProfile> = profiles
        .iter()
        .filter(|p| p.kind == KIND_GENERATION)
        .collect();
    if let Ok(Some(preferred)) = store.get_setting(IMAGE_PROFILE_SETTING) {
        if let Some(found) = generation
            .iter()
            .find(|p| p.id == preferred && fits_image_slot(p))
        {
            return Ok(Some((*found).clone()));
        }
    }
    // Each card owns its profiles: a profile saved for 3D models
    // (role "model") is never silently reused for pictures.
    // Legacy profiles with no role (or a not-yet-split "both")
    // still answer here so old setups keep working.
    if let Some(found) = generation
        .iter()
        .find(|p| matches!(profile_role(p).as_deref(), Some("image") | Some("both")))
    {
        return Ok(Some((*found).clone()));
    }
    Ok(generation
        .iter()
        .find(|p| profile_role(p).is_none() && p.adapter != ADAPTER_WORKFLOW)
        .map(|p| (*p).clone()))
}

fn with_role(options_json: &str, role: &str) -> String {
    let mut value: serde_json::Value =
        serde_json::from_str(options_json).unwrap_or(serde_json::Value::Null);
    if !value.is_object() {
        value = serde_json::json!({});
    }
    value["role"] = serde_json::Value::String(role.to_string());
    value.to_string()
}

/// Migration identity is system-owned, not an editable option.
/// Whatever the incoming options carry (absent, null, or another
/// value) the stored `splitFrom` marker wins on update, and a row
/// with no stored marker ends up with none: only the split
/// migration (`save_profile_inner` with `migration`) may set one.
fn carry_split_marker(existing_json: &str, incoming_json: String) -> String {
    let existing: serde_json::Value =
        serde_json::from_str(existing_json).unwrap_or(serde_json::Value::Null);
    let marker = existing
        .get("splitFrom")
        .and_then(|v| v.as_str())
        .map(str::to_string);
    let mut incoming: serde_json::Value =
        serde_json::from_str(&incoming_json).unwrap_or(serde_json::json!({}));
    let Some(object) = incoming.as_object_mut() else {
        // Not an object: nothing to strip, and nothing to attach to.
        return match marker {
            Some(marker) => serde_json::json!({ "splitFrom": marker }).to_string(),
            None => incoming_json,
        };
    };
    object.remove("splitFrom");
    if let Some(marker) = marker {
        object.insert("splitFrom".to_string(), serde_json::Value::String(marker));
    }
    incoming.to_string()
}

/// A still-shared ("both") row is an unresolved migration handoff,
/// not an ordinary card choice. An ordinary save (a key correction
/// from the Picture card, say) keeps the shared role so it cannot
/// quietly drop 3D service before the split has made its 3D
/// successor; only the split migration narrows it.
fn keep_shared_role(existing_json: &str, incoming_json: String) -> String {
    let existing: serde_json::Value =
        serde_json::from_str(existing_json).unwrap_or(serde_json::Value::Null);
    if existing.get("role").and_then(|v| v.as_str()) != Some("both") {
        return incoming_json;
    }
    let mut incoming: serde_json::Value =
        serde_json::from_str(&incoming_json).unwrap_or(serde_json::json!({}));
    if !incoming.is_object() {
        incoming = serde_json::json!({});
    }
    incoming["role"] = serde_json::Value::String("both".to_string());
    incoming.to_string()
}

/// Re-attaches the `splitFrom` marker to a successor row's own
/// options, keeping every other field untouched.
fn add_split_marker(options_json: &str, source_id: &str) -> String {
    let mut value: serde_json::Value =
        serde_json::from_str(options_json).unwrap_or(serde_json::json!({}));
    if !value.is_object() {
        value = serde_json::json!({});
    }
    value["splitFrom"] = serde_json::Value::String(source_id.to_string());
    value.to_string()
}

/// Options for a split's 3D copy: role "model" plus a stable
/// `splitFrom` marker naming the source profile id. The marker
/// is the copy's migration identity — a retry after an
/// interruption finds and resumes the same copy instead of
/// creating another one.
fn split_copy_options(options_json: &str, source_id: &str) -> String {
    let mut value: serde_json::Value =
        serde_json::from_str(options_json).unwrap_or(serde_json::Value::Null);
    if !value.is_object() {
        value = serde_json::json!({});
    }
    value["role"] = serde_json::Value::String("model".to_string());
    value["splitFrom"] = serde_json::Value::String(source_id.to_string());
    value.to_string()
}

fn split_source_id(profile: &ConnectionProfile) -> Option<String> {
    let options: serde_json::Value =
        serde_json::from_str(&profile.options_json).unwrap_or(serde_json::Value::Null);
    options
        .get("splitFrom")
        .and_then(serde_json::Value::as_str)
        .map(str::to_string)
}

/// Migrates legacy shared generation profiles (one profile saved
/// with role `"both"` for both the picture and 3D cards) into two
/// independent profiles: the original keeps its id and becomes the
/// picture profile; a copy becomes the 3D profile with the same
/// label, address, chosen model, catalog and saved key (copied
/// through the credential store — the key value never leaves this
/// module and is never printed). Idempotent: profiles already
/// split have no `"both"` role left. Returns how many were split.
pub fn split_shared_generation_profiles(
    store: &Store,
    secrets: &dyn SecretStore,
) -> Result<usize, String> {
    let profiles = store.list_profiles().map_err(|e| e.to_string())?;
    let mut split = 0usize;
    // Successor rows already claimed by an earlier source in this
    // run: `profiles` is a pre-loop snapshot, so an adopted row
    // still looks unmarked there.
    let mut claimed: std::collections::HashSet<String> = std::collections::HashSet::new();
    for profile in &profiles {
        if profile.kind != KIND_GENERATION || profile_role(profile).as_deref() != Some("both") {
            continue;
        }
        // Fallible key read, only when a fresh copy needs the
        // source's key: only a genuine absence (NotFound) means "no
        // key to copy". A read error aborts the whole split with the
        // source still "both", so the next startup retries instead
        // of silently losing the 3D copy's key. Adopted rows keep
        // their own saved key untouched.
        // Resolve this source's 3D successor row without
        // duplicating it: an interrupted copy (the `splitFrom`
        // marker), else a single same-label model-role successor
        // (its marker predates preservation, e.g. dropped by an
        // earlier Settings save), else a fresh copy. Several
        // same-label successors is ambiguous: make nothing and
        // leave the shared source for the operator to resolve in
        // Settings, rather than piling up a third row and then
        // narrowing the source onto an unverified handoff.
        let successor_id: Option<String> = match profiles.iter().find(|p| {
            p.id != profile.id
                && profile_role(p).as_deref() == Some("model")
                && split_source_id(p).as_deref() == Some(profile.id.as_str())
        }) {
            Some(found) => Some(found.id.clone()),
            None => {
                let mut same_label = profiles.iter().filter(|p| {
                    p.id != profile.id
                        && p.kind == KIND_GENERATION
                        && profile_role(p).as_deref() == Some("model")
                        && p.label == profile.label
                        // Only an unmarked row: a marker names the
                        // source that owns it. And not one an earlier
                        // source in this run already took.
                        && split_source_id(p).is_none()
                        && !claimed.contains(&p.id)
                        // Provenance: a copy of this source serves the
                        // same endpoint. A same-label row pointing
                        // elsewhere is an independently configured
                        // connection and must not become the 3D
                        // recipient; this source gets a fresh copy.
                        && p.base_url == profile.base_url
                        && p.adapter == profile.adapter
                });
                match (same_label.next(), same_label.next()) {
                    (Some(one), None) => Some(one.id.clone()),
                    (Some(_), Some(_)) => continue,
                    (None, _) => None,
                }
            }
        };
        if let Some(id) = &successor_id {
            claimed.insert(id.clone());
        }
        // Copy first: if anything here fails, the original "both"
        // profile is untouched and the next startup retries.
        // Catalog replacement (below) is transactional and the
        // original is narrowed only after it, so a resumed copy
        // is completed before the source leaves "both".
        let _copy = match successor_id {
            Some(id) => {
                // Adopt the existing row: re-attach the marker while
                // keeping every operator edit (label, address,
                // model, key). Nothing is overwritten from the
                // source, so an edit made while the source was
                // still shared survives in its row.
                let current = store
                    .get_profile(&id)
                    .map_err(|e| e.to_string())?
                    .ok_or_else(|| "That connection no longer exists. Add it again.".to_string())?;
                let adopted = save_profile_inner(
                    store,
                    secrets,
                    &SaveProfileInput {
                        id: Some(current.id.clone()),
                        label: current.label.clone(),
                        kind: current.kind.clone(),
                        base_url: current.base_url.clone(),
                        model_id: current.model_id.clone(),
                        clear_model: current.model_id.is_none(),
                        adapter: Some(current.adapter.clone()),
                        options_json: Some(add_split_marker(&current.options_json, &profile.id)),
                        api_key: None,
                    },
                    true,
                )?;
                // An adopted row keeps the catalog it already has: it
                // was fetched with its own address, key and 3D filter.
                // The source catalog only seeds a successor that has
                // none yet (an interrupted copy), and only onto an
                // identical endpoint — provider rows from the old
                // endpoint must never authorize an edited address.
                if adopted.base_url == profile.base_url
                    && adopted.adapter == profile.adapter
                    && store
                        .list_catalog(&adopted.id)
                        .map_err(|e| e.to_string())?
                        .is_empty()
                {
                    let catalog = store.list_catalog(&profile.id).map_err(|e| e.to_string())?;
                    let copied: Vec<crate::store::CatalogModel> = catalog
                        .into_iter()
                        .map(|m| crate::store::CatalogModel {
                            profile_id: adopted.id.clone(),
                            ..m
                        })
                        .collect();
                    store
                        .replace_catalog(&adopted.id, copied)
                        .map_err(|e| e.to_string())?;
                }
                adopted
            }
            None => {
                let key = saved_key_before(&profile.id, secrets)?;
                let fresh = save_profile_inner(
                    store,
                    secrets,
                    &SaveProfileInput {
                        id: None,
                        label: profile.label.clone(),
                        kind: profile.kind.clone(),
                        base_url: profile.base_url.clone(),
                        model_id: profile.model_id.clone(),
                        clear_model: profile.model_id.is_none(),
                        adapter: Some(profile.adapter.clone()),
                        options_json: Some(split_copy_options(&profile.options_json, &profile.id)),
                        api_key: key,
                    },
                    true,
                )?;
                let catalog = store.list_catalog(&profile.id).map_err(|e| e.to_string())?;
                let copied: Vec<crate::store::CatalogModel> = catalog
                    .into_iter()
                    .map(|m| crate::store::CatalogModel {
                        profile_id: fresh.id.clone(),
                        ..m
                    })
                    .collect();
                store
                    .replace_catalog(&fresh.id, copied)
                    .map_err(|e| e.to_string())?;
                fresh
            }
        };
        // Then narrow the original to the picture card only.
        save_profile_inner(
            store,
            secrets,
            &SaveProfileInput {
                id: Some(profile.id.clone()),
                label: profile.label.clone(),
                kind: profile.kind.clone(),
                base_url: profile.base_url.clone(),
                model_id: profile.model_id.clone(),
                clear_model: profile.model_id.is_none(),
                adapter: Some(profile.adapter.clone()),
                options_json: Some(with_role(&profile.options_json, "image")),
                api_key: None,
            },
            true,
        )?;
        split += 1;
    }
    Ok(split)
}

/// Plain display kind for one saved connection, as Molly may name
/// it: chat, reference pictures, 3D models, or both picture kinds.
/// A legacy no-role workflow profile answers only for 3D models
/// (mirroring `resolve_image_profile`, which excludes unroled
/// workflow profiles from the picture slot), so it displays as
/// 3D-only rather than both.
pub fn connection_display_kind(profile: &ConnectionProfile) -> &'static str {
    if profile.kind == KIND_CHAT {
        return "chat";
    }
    match profile_role(profile).as_deref() {
        Some("image") => "reference pictures",
        Some("model") => "3D models",
        Some("both") => "reference pictures and 3D models",
        _ if profile.adapter == ADAPTER_WORKFLOW => "3D models",
        _ => "reference pictures and 3D models",
    }
}

/// Strips userinfo and any query/fragment from a service address,
/// keeping only scheme, host (with port) and path. Token-bearing
/// query parameters and embedded credentials never survive.
pub fn redacted_url(raw: &str) -> String {
    let trimmed = raw.trim();
    let (scheme, rest) = match trimmed.split_once("://") {
        Some((scheme, rest)) => (format!("{scheme}://"), rest),
        None => (String::new(), trimmed),
    };
    let authority_path = match rest.find(['?', '#']) {
        Some(index) => &rest[..index],
        None => rest,
    };
    let (authority, path) = match authority_path.find('/') {
        Some(index) => (&authority_path[..index], &authority_path[index..]),
        None => (authority_path, ""),
    };
    let host = authority.rsplit('@').next().unwrap_or(authority);
    format!("{scheme}{host}{path}")
}

/// The redacted view of the user's connections handed to Molly's
/// prompts: a deliberately small type with **no secret fields at
/// all** — no key, no token, no credential-bearing query, no
/// free-form options. What is not in the type cannot leak through
/// it. The display name is the user's own label for the profile.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RedactedConnection {
    /// The name the user gave this connection.
    pub name: String,
    /// Plain kind: "chat", "reference pictures", "3D models", or
    /// "reference pictures and 3D models".
    pub kind: String,
    /// Saved role ("image", "model", "both", or none for legacy).
    /// Carried only to mirror the resolver's priority (an explicit
    /// role="model" wins over a legacy no-role workflow for 3D);
    /// never shown to the user.
    #[serde(skip)]
    pub role: Option<String>,
    /// A saved profile exists for this service.
    pub connected: bool,
    /// The model the user selected for this connection, if any.
    pub model: Option<String>,
    /// Whether a key is saved for it (never the key itself).
    pub key_saved: bool,
    /// Scheme/host/path only; credentials and token parameters
    /// are stripped (see [`redacted_url`]).
    pub address: Option<String>,
}

impl RedactedConnection {
    pub fn from_profile(profile: &ConnectionProfile, has_key: bool) -> Self {
        RedactedConnection {
            name: profile.label.clone(),
            kind: connection_display_kind(profile).to_string(),
            role: profile_role(profile),
            connected: true,
            model: profile
                .model_id
                .as_deref()
                .map(str::trim)
                .filter(|m| !m.is_empty())
                .map(str::to_string),
            key_saved: has_key,
            address: Some(redacted_url(&profile.base_url)),
        }
    }

    /// One plain line for Molly's prompt context. The chat
    /// connection is named (it is the user's own saved service)
    /// but its model is deliberately not stated here: Molly must
    /// never identify which model she herself is. Picture/3D
    /// chosen models are the user's own selections and may be
    /// named.
    pub fn prompt_line(&self) -> String {
        if self.kind == "chat" {
            return format!("Chat service '{}' is connected.", self.name);
        }
        match &self.model {
            Some(model) => format!(
                "{} service '{}' is connected, with chosen model '{}'.",
                self.kind, self.name, model
            ),
            None => format!(
                "{} service '{}' is connected, with no model chosen yet.",
                self.kind, self.name
            ),
        }
    }
}

/// Every saved profile as a redacted connection, in saved order.
pub fn redacted_connections(store: &Store, secrets: &dyn SecretStore) -> Vec<RedactedConnection> {
    match store.list_profiles() {
        Ok(profiles) => profiles
            .iter()
            .map(|p| RedactedConnection::from_profile(p, profile_has_key(secrets, &p.id)))
            .collect(),
        Err(_) => Vec::new(),
    }
}

/// Plain status lines for Molly covering chat, picture and 3D
/// services — present ones by their user-given names, absent ones
/// said plainly ("not connected yet"). Safe to hand to a prompt:
/// built only from [`RedactedConnection`] data.
pub fn connection_status_lines(connections: &[RedactedConnection]) -> Vec<String> {
    // Role-aware selection mirroring `resolve_image_profile` /
    // `resolve_model_profile`: a dedicated card profile (exact kind)
    // wins over an older combined/no-role entry (the combined kind)
    // for its slot, so a legacy entry saved first cannot override
    // the dedicated 3D (or picture) profile the resolvers would
    // actually use. For 3D, an explicit role="model" profile wins
    // over a legacy no-role workflow entry even though both display
    // as 3D-only, matching `resolve_model_profile` priority.
    let pick = |slot: &str| -> Option<usize> {
        let exact = |c: &RedactedConnection| match slot {
            "chat" => c.kind == "chat",
            "image" => c.kind == "reference pictures",
            _ => c.kind == "3D models",
        };
        let contains = |c: &RedactedConnection| match slot {
            "chat" => c.kind == "chat",
            "image" => c.kind.contains("reference pictures"),
            _ => c.kind.contains("3D models"),
        };
        if slot == "model" {
            // Prefer an explicit model-role 3D profile over a legacy
            // no-role workflow with the same 3D-only display wording.
            if let Some(index) = connections.iter().position(|c| {
                c.kind == "3D models" && matches!(c.role.as_deref(), Some("model") | Some("both"))
            }) {
                return Some(index);
            }
        }
        connections
            .iter()
            .position(exact)
            .or_else(|| connections.iter().position(contains))
    };
    let mut lines = Vec::new();
    let mut picked: Vec<usize> = Vec::new();
    match pick("chat") {
        Some(index) => {
            picked.push(index);
            lines.push(connections[index].prompt_line());
        }
        None => lines.push("Chat service: not connected yet.".to_string()),
    }
    match pick("image") {
        Some(index) => {
            picked.push(index);
            lines.push(connections[index].prompt_line());
        }
        None => lines.push("Reference picture service: not connected yet.".to_string()),
    }
    match pick("model") {
        Some(index) => {
            // Deduplicate by entry identity (slice index), never
            // by display name: two distinct connections may share
            // a label, and one combined entry already named on
            // the picture line is not named twice.
            if !picked.contains(&index) {
                lines.push(connections[index].prompt_line());
            }
        }
        None => lines.push("3D service: not connected yet.".to_string()),
    }
    lines
}

/// Whether a profile belongs on a Settings card, mirroring the UI:
/// chat profiles only on the chat card; generation profiles on
/// the card matching their saved role (legacy no-role profiles
/// belong to the picture card). Used for Molly's duplicate check.
fn profile_belongs_to_slot(profile: &ConnectionProfile, slot: &str) -> bool {
    if slot == "chat" {
        return profile.kind == KIND_CHAT;
    }
    if profile.kind != KIND_GENERATION {
        return false;
    }
    matches!(
        (slot, profile_role(profile).as_deref()),
        (_, Some("both")) | ("image", Some("image") | None) | ("model", Some("model"))
    )
}

/// The kind/adapter/options a new Molly-added connection saves
/// with, per card. Defaults: chat and pictures use the
/// OpenAI-compatible endpoint, 3D uses the Molly service protocol.
/// A user-named type maps to the same choices the card offers;
/// anything else is refused in plain words.
fn molly_connection_plan(
    slot: &str,
    connection_type: Option<&str>,
) -> Result<(String, String, String), String> {
    let named = connection_type
        .map(|t| t.trim().to_lowercase())
        .filter(|t| !t.is_empty());
    let unsupported = |slot: &str| -> String {
        let choices = match slot {
            "chat" => "OpenAI-compatible endpoint or Local server",
            "image" => "OpenAI-compatible endpoint or Molly service protocol",
            _ => "Molly service protocol or Local server (workflow adapter)",
        };
        format!("That isn't a connection type Molly knows for that card. Choose {choices}.")
    };
    // (connectionType option, adapter) per named family.
    let plan: Option<(&str, &str)> = match named.as_deref() {
        None => match slot {
            "chat" => Some(("openai-compatible", ADAPTER_PROTOCOL)),
            "image" => Some(("openai", ADAPTER_OPENAI)),
            _ => Some(("protocol", ADAPTER_PROTOCOL)),
        },
        Some("openai-compatible endpoint" | "openai-compatible" | "openai") => match slot {
            "chat" => Some(("openai-compatible", ADAPTER_PROTOCOL)),
            "image" => Some(("openai", ADAPTER_OPENAI)),
            _ => None,
        },
        Some("molly service protocol" | "protocol" | "direct service") => match slot {
            "image" | "model" => Some(("protocol", ADAPTER_PROTOCOL)),
            _ => None,
        },
        Some("local server" | "local") => match slot {
            "chat" => Some(("local", ADAPTER_PROTOCOL)),
            "model" => Some(("workflow", ADAPTER_WORKFLOW)),
            _ => None,
        },
        Some("workflow" | "workflow adapter" | "local server (workflow adapter)") => {
            if slot == "model" {
                Some(("workflow", ADAPTER_WORKFLOW))
            } else {
                None
            }
        }
        Some(_) => None,
    };
    let (connection_type_value, adapter) = plan.ok_or_else(|| unsupported(slot))?;
    let options = if slot == "chat" {
        serde_json::json!({ "connectionType": connection_type_value })
    } else {
        serde_json::json!({ "role": slot, "connectionType": connection_type_value })
    };
    let kind = if slot == "chat" {
        KIND_CHAT.to_string()
    } else {
        KIND_GENERATION.to_string()
    };
    Ok((kind, adapter.to_string(), options.to_string()))
}

/// Adds a NEW keyless connection at Molly's request (the user named
/// the name, address and card in chat). She can only ever create:
/// no key is taken, read or stored here — the function never
/// touches the secret store, so nothing resembling a key can be
/// saved through it. The address passes the stricter Molly rule
/// (no embedded credentials, no secret-looking query parameters),
/// and a label already used on the same card is refused instead
/// of duplicated. `card` is "chat", "image" or "model".
pub fn add_connection_keyless(
    store: &Store,
    label: &str,
    base_url: &str,
    card: &str,
    connection_type: Option<&str>,
) -> Result<ConnectionProfile, String> {
    let slot = card.trim().to_lowercase();
    if slot != "chat" && slot != "image" && slot != "model" {
        return Err(
            "Tell Molly whether this connection is for chat, pictures or 3D models.".to_string(),
        );
    }
    let label = label.trim();
    if label.is_empty() || label.chars().count() > 60 || label.chars().any(|c| c.is_control()) {
        return Err(
            "Give the new connection a short name first — a few words is plenty.".to_string(),
        );
    }
    if label.contains("[secret removed]") {
        return Err(
            "That name looks like it carries a secret. Enter keys in Settings → Models \
             instead — never put a key in a name or address."
                .to_string(),
        );
    }
    let base_url = checked_molly_address(base_url)?;
    let profiles = store.list_profiles().map_err(|e| e.to_string())?;
    if profiles
        .iter()
        .any(|p| profile_belongs_to_slot(p, &slot) && p.label.trim().eq_ignore_ascii_case(label))
    {
        return Err(format!(
            "You already have a connection called \"{label}\" on that card, so I \
             didn't add another one."
        ));
    }
    let (kind, adapter, options_json) = molly_connection_plan(&slot, connection_type)?;
    let now_ms = crate::clock::system_now_ms();
    store
        .upsert_profile(ConnectionProfile {
            id: uuid::Uuid::new_v4().to_string(),
            label: label.to_string(),
            kind,
            base_url,
            model_id: None,
            adapter,
            options_json,
            created_at_ms: now_ms,
            updated_at_ms: now_ms,
        })
        .map_err(|e| e.to_string())
}

/// Switches the chosen model on one generation card ("image" or
/// "model") to `model_id`, only among the models that card's
/// connection has already listed (its fetched catalog, as
/// filtered for that card). Nothing else changes: the saved key,
/// address and type are untouched, and a job that already started
/// keeps the model it built its client with — the new choice is
/// read when the next job starts. Refusals name the available
/// models; ids are never invented.
pub fn switch_generation_model_to(
    store: &Store,
    slot: &str,
    model_id: &str,
) -> Result<ConnectionProfile, String> {
    let model_id = model_id.trim();
    if model_id.is_empty() {
        return Err("No model name was given.".to_string());
    }
    let (profile, noun) = match slot {
        "image" => (resolve_image_profile(store)?, "picture service"),
        "model" => (resolve_model_profile(store)?, "3D service"),
        _ => {
            return Err(
                "Tell Molly whether you mean the picture model or the 3D model.".to_string(),
            )
        }
    };
    let profile = profile.ok_or_else(|| {
        format!("No {noun} is connected yet. Add one in Settings → Models, then ask me again.")
    })?;
    let listed: Vec<String> = store
        .list_catalog(&profile.id)
        .map_err(|e| e.to_string())?
        .into_iter()
        .map(|m| m.model_id)
        .collect();
    if !listed.iter().any(|id| id == model_id) {
        return Err(if listed.is_empty() {
            format!(
                "'{model_id}' isn't listed by your {noun} \"{}\". It hasn't listed \
                 any models yet — fetch its models in Settings → Models, then ask me again.",
                profile.label
            )
        } else {
            format!(
                "'{model_id}' isn't listed by your {noun} \"{}\". Available \
                 models: {}.",
                profile.label,
                listed.join(", ")
            )
        });
    }
    // Update-only, in one transaction against the current row:
    // catalog membership is re-verified by the writer, only the
    // model + timestamp change (a concurrent Settings save of
    // the address is preserved), and a since-deleted profile is
    // never recreated from this snapshot.
    match store.update_profile_model(&profile.id, model_id, crate::clock::system_now_ms()) {
        Ok(Some(updated)) => Ok(updated),
        Ok(None) => Err(format!(
            "'{model_id}' isn't listed by your {noun} \"{}\" anymore. Fetch its \
             models in Settings → Models, then ask me again.",
            profile.label
        )),
        Err(error) => Err(error.to_string()),
    }
}

/// The profile that makes 3D models: the connection saved as the
/// active 3D choice in Settings, otherwise the one saved on the 3D
/// asset generation card, otherwise the first saved generation
/// profile.
pub fn resolve_model_profile(store: &Store) -> Result<Option<ConnectionProfile>, String> {
    let profiles = store.list_profiles().map_err(|e| e.to_string())?;
    let generation: Vec<&ConnectionProfile> = profiles
        .iter()
        .filter(|p| p.kind == KIND_GENERATION)
        .collect();
    if let Ok(Some(preferred)) = store.get_setting(MODEL_PROFILE_SETTING) {
        if let Some(found) = generation
            .iter()
            .find(|p| p.id == preferred && fits_model_slot(p))
        {
            return Ok(Some((*found).clone()));
        }
    }
    // Mirror of [`resolve_image_profile`]: role "image" profiles
    // are never silently reused for 3D models.
    if let Some(found) = generation
        .iter()
        .find(|p| matches!(profile_role(p).as_deref(), Some("model") | Some("both")))
    {
        return Ok(Some((*found).clone()));
    }
    Ok(generation
        .iter()
        .find(|p| profile_role(p).is_none())
        .map(|p| (*p).clone()))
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
    fn saved_active_generation_choice_wins_over_the_earliest_saved() {
        let (store, secrets, root) = setup();
        let save = |label: &str, adapter: &str, role: &str| {
            save_profile(
                &store,
                &secrets,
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
        let first_image = save("Pictures one", ADAPTER_PROTOCOL, "image");
        let second_image = save("Pictures two", ADAPTER_PROTOCOL, "image");
        let first_model = save("Models one", ADAPTER_PROTOCOL, "model");
        let second_model = save("Models two", ADAPTER_PROTOCOL, "model");

        // Before any choice is saved, the earliest profile wins.
        assert_eq!(
            resolve_image_profile(&store)
                .expect("image")
                .expect("found")
                .id,
            first_image.id
        );
        assert_eq!(
            resolve_model_profile(&store)
                .expect("model")
                .expect("found")
                .id,
            first_model.id
        );

        // Saving a choice switches the resolver to it.
        store
            .set_setting(IMAGE_PROFILE_SETTING, &second_image.id)
            .expect("setting");
        store
            .set_setting(MODEL_PROFILE_SETTING, &second_model.id)
            .expect("setting");
        assert_eq!(
            resolve_image_profile(&store)
                .expect("image")
                .expect("found")
                .id,
            second_image.id
        );
        assert_eq!(
            resolve_model_profile(&store)
                .expect("model")
                .expect("found")
                .id,
            second_model.id
        );

        // A choice naming a connection that cannot fill the slot (a
        // deleted or wrong-role profile) falls back to the normal pick.
        store
            .set_setting(IMAGE_PROFILE_SETTING, &second_model.id)
            .expect("setting");
        assert_eq!(
            resolve_image_profile(&store)
                .expect("image")
                .expect("found")
                .id,
            first_image.id
        );
        let _ = std::fs::remove_dir_all(&root);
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
    fn redacted_view_has_no_secret_fields_and_strips_url_credentials() {
        let (store, secrets, root) = setup();
        let planted = "FAKEPLANTEDSECRET9f8e7d6c";
        let profile = save_profile(
            &store,
            &secrets,
            &SaveProfileInput {
                label: "Meta".to_string(),
                kind: KIND_CHAT.to_string(),
                base_url: format!(
                    "https://user:{planted}@api.example.com:8443/v1?token={planted}&x=1"
                ),
                model_id: Some("muse-ember-1.1".to_string()),
                api_key: Some(planted.to_string()),
                options_json: Some(format!("{{\"note\":\"{planted}\"}}")),
                ..Default::default()
            },
        )
        .expect("save");
        let view = redacted_connections(&store, &secrets);
        assert_eq!(view.len(), 1);
        let rendered = serde_json::to_string(&view[0]).expect("json");
        let debug = format!("{:?}", view[0]);
        assert!(!rendered.contains(planted), "json leaked: {rendered}");
        assert!(!debug.contains(planted), "debug leaked: {debug}");
        // Structural: exactly these fields exist, nothing secret-shaped.
        let object = serde_json::from_str::<serde_json::Value>(&rendered)
            .expect("value")
            .as_object()
            .expect("object")
            .clone();
        let mut keys: Vec<&str> = object.keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            vec!["address", "connected", "keySaved", "kind", "model", "name"]
        );
        assert_eq!(
            view[0].address.as_deref(),
            Some("https://api.example.com:8443/v1")
        );
        assert!(view[0].key_saved);
        assert_eq!(view[0].name, "Meta");
        let _ = profile;
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn redacted_url_cases() {
        assert_eq!(
            redacted_url("https://user:pass@host.example/v1?token=abc#x"),
            "https://host.example/v1"
        );
        assert_eq!(
            redacted_url("http://localhost:1234/v1"),
            "http://localhost:1234/v1"
        );
        assert_eq!(
            redacted_url("http://localhost:1234/v1?key=abc"),
            "http://localhost:1234/v1"
        );
        assert_eq!(redacted_url("host.example/v1"), "host.example/v1");
        assert_eq!(redacted_url("  https://h.example  "), "https://h.example");
    }

    #[test]
    fn status_lines_name_user_connections_without_the_chat_model() {
        let chat = RedactedConnection {
            name: "Meta".to_string(),
            kind: "chat".to_string(),
            role: None,
            connected: true,
            model: Some("muse-ember-1.1".to_string()),
            key_saved: true,
            address: Some("https://api.example.com/v1".to_string()),
        };
        let lines = connection_status_lines(&[chat]);
        assert!(
            lines.iter().any(|l| l.contains("'Meta' is connected")),
            "{lines:?}"
        );
        // The chat model's own name is Molly's identity — never in her lines.
        assert!(
            lines.iter().all(|l| !l.contains("muse-ember-1.1")),
            "chat model leaked into prompt lines: {lines:?}"
        );
        assert!(
            lines
                .iter()
                .any(|l| l.contains("Reference picture service: not connected")),
            "{lines:?}"
        );
        assert!(
            lines
                .iter()
                .any(|l| l.contains("3D service: not connected")),
            "{lines:?}"
        );

        let model3d = RedactedConnection {
            name: "DrawBot".to_string(),
            kind: "3D models".to_string(),
            role: Some("model".to_string()),
            connected: true,
            model: Some("model-3d-x".to_string()),
            key_saved: false,
            address: None,
        };
        let lines = connection_status_lines(&[model3d]);
        assert!(
            lines
                .iter()
                .any(|l| l.contains("'DrawBot'") && l.contains("model-3d-x")),
            "{lines:?}"
        );
    }

    #[test]
    fn status_lines_prefer_dedicated_profiles_and_dedupe_by_identity() {
        let legacy = RedactedConnection {
            name: "Fast".to_string(),
            kind: "reference pictures and 3D models".to_string(),
            role: None,
            connected: true,
            model: Some("legacy-model".to_string()),
            key_saved: true,
            address: None,
        };
        let dedicated = RedactedConnection {
            name: "Fast".to_string(),
            kind: "3D models".to_string(),
            role: Some("model".to_string()),
            connected: true,
            model: Some("shaper-3d".to_string()),
            key_saved: true,
            address: None,
        };
        // The older combined entry must not override the dedicated
        // 3D profile (same display name, different identity):
        // both are named, once each.
        let lines = connection_status_lines(&[legacy.clone(), dedicated]);
        let fast_lines: Vec<&String> = lines.iter().filter(|l| l.contains("'Fast'")).collect();
        assert_eq!(fast_lines.len(), 2, "{lines:?}");
        assert!(
            lines.iter().any(|l| l.contains("shaper-3d")),
            "dedicated 3D profile must be the 3D line: {lines:?}"
        );
        // A lone combined entry is named once, not twice.
        let lines = connection_status_lines(&[legacy]);
        assert_eq!(
            lines.iter().filter(|l| l.contains("'Fast'")).count(),
            1,
            "{lines:?}"
        );
    }

    #[test]
    fn switch_generation_model_only_uses_listed_models_and_freezes_running_jobs() {
        let (store, secrets, root) = setup();
        let created = save_profile(
            &store,
            &secrets,
            &SaveProfileInput {
                label: "Pictures".to_string(),
                kind: KIND_GENERATION.to_string(),
                base_url: "http://localhost:1234/v1".to_string(),
                model_id: Some("old-image".to_string()),
                adapter: Some(ADAPTER_OPENAI.to_string()),
                options_json: Some("{\"role\":\"image\"}".to_string()),
                api_key: Some("keep-me".to_string()),
                ..Default::default()
            },
        )
        .expect("create");
        for id in ["old-image", "flux-pro", "muse-image-1.0"] {
            store
                .upsert_catalog_model(crate::store::CatalogModel {
                    profile_id: created.id.clone(),
                    model_id: id.to_string(),
                    vision_capable: false,
                    source: "id-type".to_string(),
                })
                .expect("catalog");
        }
        // A running job built its client with the model it started
        // with: that frozen copy never changes when the choice does.
        let frozen_job_model = created.model_id.clone();
        // Unknown model: refused with the available list, nothing changes.
        let err = switch_generation_model_to(&store, "image", "never-fetched")
            .expect_err("unlisted refused");
        assert!(
            err.contains("flux-pro") && err.contains("muse-image-1.0"),
            "{err}"
        );
        assert_eq!(
            store
                .get_profile(&created.id)
                .expect("get")
                .expect("row")
                .model_id
                .as_deref(),
            Some("old-image")
        );
        // Listed model: switched for the NEXT job; key untouched.
        let switched = switch_generation_model_to(&store, "image", "flux-pro").expect("switch");
        assert_eq!(switched.model_id.as_deref(), Some("flux-pro"));
        assert_eq!(frozen_job_model.as_deref(), Some("old-image"));
        assert_eq!(
            resolve_image_profile(&store)
                .expect("resolve")
                .expect("found")
                .model_id
                .as_deref(),
            Some("flux-pro")
        );
        assert_eq!(
            profile_key(&secrets, &created.id).as_deref(),
            Some("keep-me")
        );
        // The chat card is never a generation-switch target.
        assert!(switch_generation_model_to(&store, "chat", "flux-pro").is_err());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn explicit_generation_selection_refuses_picture_only_connections() {
        let (store, _secrets, root) = setup();
        let save = |label: &str, role: Option<&str>| {
            save_profile(
                &store,
                &_secrets,
                &SaveProfileInput {
                    label: label.to_string(),
                    kind: KIND_GENERATION.to_string(),
                    base_url: "http://localhost:8000".to_string(),
                    adapter: Some(ADAPTER_PROTOCOL.to_string()),
                    options_json: Some(match role {
                        Some(role) => {
                            format!("{{\"role\":\"{role}\",\"connectionType\":\"protocol\"}}")
                        }
                        None => "{}".to_string(),
                    }),
                    ..Default::default()
                },
            )
            .expect("save")
        };
        let image = save("Pictures", Some("image"));
        let model = save("Models", Some("model"));
        let both = save("Shared", Some("both"));
        let legacy = save("Legacy", None);
        // Explicit selection enforces the fallback role policy:
        // picture-only connections are refused, legacy roles pass.
        let error = resolve_generation_profile(&store, Some(&image.id)).expect_err("image refused");
        assert!(error.contains("pictures"), "{error}");
        for allowed in [&model, &both, &legacy] {
            let resolved = resolve_generation_profile(&store, Some(&allowed.id))
                .expect("allowed")
                .expect("found");
            assert_eq!(resolved.id, allowed.id);
        }
        // Unknown ids and non-generation kinds stay refused.
        assert!(resolve_generation_profile(&store, Some("missing")).is_err());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn settings_save_keeps_the_split_marker() {
        let (store, secrets, root) = setup();
        let shared = save_profile(
            &store,
            &secrets,
            &SaveProfileInput {
                label: "SharedGen".to_string(),
                kind: KIND_GENERATION.to_string(),
                base_url: "http://localhost:8000".to_string(),
                adapter: Some(ADAPTER_PROTOCOL.to_string()),
                options_json: Some(
                    "{\"role\":\"both\",\"connectionType\":\"protocol\"}".to_string(),
                ),
                ..Default::default()
            },
        )
        .expect("shared");
        assert_eq!(
            split_shared_generation_profiles(&store, &secrets).expect("split"),
            1
        );
        let model_id = resolve_model_profile(&store)
            .expect("resolve")
            .expect("found")
            .id;
        // A Settings-style save rebuilds the options from the form
        // (no marker field): the system-owned marker must survive.
        let edited = save_profile(
            &store,
            &secrets,
            &SaveProfileInput {
                id: Some(model_id.clone()),
                label: "Shaper".to_string(),
                kind: KIND_GENERATION.to_string(),
                base_url: "http://localhost:8000".to_string(),
                adapter: Some(ADAPTER_PROTOCOL.to_string()),
                options_json: Some(
                    "{\"role\":\"model\",\"connectionType\":\"protocol\"}".to_string(),
                ),
                api_key: None,
                ..Default::default()
            },
        )
        .expect("settings save");
        assert_eq!(edited.label, "Shaper");
        let reread = store.get_profile(&model_id).expect("get").expect("row");
        assert_eq!(
            split_source_id(&reread).as_deref(),
            Some(shared.id.as_str()),
            "marker dropped: {}",
            reread.options_json
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn split_reconciles_a_markerless_successor_instead_of_duplicating() {
        let (store, secrets, root) = setup();
        let shared = save_profile(
            &store,
            &secrets,
            &SaveProfileInput {
                label: "SharedGen".to_string(),
                kind: KIND_GENERATION.to_string(),
                base_url: "http://localhost:8000".to_string(),
                model_id: Some("gen-model".to_string()),
                adapter: Some(ADAPTER_PROTOCOL.to_string()),
                options_json: Some(
                    "{\"role\":\"both\",\"connectionType\":\"protocol\"}".to_string(),
                ),
                ..Default::default()
            },
        )
        .expect("shared");
        // A successor that lost its marker before preservation
        // existed (e.g. an earlier Settings save), with an
        // operator edit the split must not overwrite.
        let successor = save_profile(
            &store,
            &secrets,
            &SaveProfileInput {
                label: "Shaper".to_string(),
                kind: KIND_GENERATION.to_string(),
                base_url: "http://localhost:8000".to_string(),
                adapter: Some(ADAPTER_PROTOCOL.to_string()),
                options_json: Some(
                    "{\"role\":\"model\",\"connectionType\":\"protocol\"}".to_string(),
                ),
                ..Default::default()
            },
        )
        .expect("successor");
        // Same label as the source, so the split adopts it.
        let relabelled_source = save_profile(
            &store,
            &secrets,
            &SaveProfileInput {
                id: Some(shared.id.clone()),
                label: "Shaper".to_string(),
                kind: KIND_GENERATION.to_string(),
                base_url: "http://localhost:8000".to_string(),
                model_id: Some("gen-model".to_string()),
                adapter: Some(ADAPTER_PROTOCOL.to_string()),
                options_json: Some(
                    "{\"role\":\"both\",\"connectionType\":\"protocol\"}".to_string(),
                ),
                ..Default::default()
            },
        )
        .expect("relabel");
        assert_eq!(relabelled_source.label, "Shaper");
        assert_eq!(
            split_shared_generation_profiles(&store, &secrets).expect("split"),
            1
        );
        let profiles = store.list_profiles().expect("list");
        assert_eq!(
            profiles.len(),
            2,
            "no second copy may be created: {profiles:?}"
        );
        // The operator's row is the successor, marker re-attached,
        // source narrowed to pictures.
        let adopted = store.get_profile(&successor.id).expect("get").expect("row");
        assert_eq!(
            split_source_id(&adopted).as_deref(),
            Some(shared.id.as_str())
        );
        assert_eq!(profile_role(&adopted).as_deref(), Some("model"));
        let narrowed = store.get_profile(&shared.id).expect("get").expect("row");
        assert_eq!(profile_role(&narrowed).as_deref(), Some("image"));
        let _ = std::fs::remove_dir_all(&root);
    }

    fn gen_input(label: &str, url: &str, options: &str) -> SaveProfileInput {
        SaveProfileInput {
            label: label.to_string(),
            kind: KIND_GENERATION.to_string(),
            base_url: url.to_string(),
            adapter: Some(ADAPTER_PROTOCOL.to_string()),
            options_json: Some(options.to_string()),
            ..Default::default()
        }
    }

    const BOTH: &str = "{\"role\":\"both\",\"connectionType\":\"protocol\"}";
    const MODEL: &str = "{\"role\":\"model\",\"connectionType\":\"protocol\"}";

    #[test]
    fn ordinary_saves_cannot_set_or_clear_the_split_marker() {
        let (store, secrets, root) = setup();
        // A create with an incoming marker discards it.
        let created = save_profile(
            &store,
            &secrets,
            &gen_input(
                "Fresh",
                "http://localhost:8000",
                "{\"role\":\"model\",\"splitFrom\":\"someone\"}",
            ),
        )
        .expect("create");
        assert!(
            split_source_id(&created).is_none(),
            "{}",
            created.options_json
        );
        // An update cannot attach one either.
        let mut update = gen_input("Fresh", "http://localhost:8000", "{\"splitFrom\":\"x\"}");
        update.id = Some(created.id.clone());
        let updated = save_profile(&store, &secrets, &update).expect("update");
        assert!(split_source_id(&updated).is_none());
        // A stored marker survives null and different incoming values.
        let marked = store
            .upsert_profile(ConnectionProfile {
                options_json: add_split_marker(&updated.options_json, "src-1"),
                ..updated.clone()
            })
            .expect("mark");
        for incoming in [
            "{\"splitFrom\":null}",
            "{\"splitFrom\":\"other\"}",
            "{\"role\":\"model\"}",
        ] {
            let mut input = gen_input("Fresh", "http://localhost:8000", incoming);
            input.id = Some(marked.id.clone());
            let saved = save_profile(&store, &secrets, &input).expect("save");
            assert_eq!(
                split_source_id(&saved).as_deref(),
                Some("src-1"),
                "{incoming}"
            );
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn split_does_not_adopt_a_row_marked_for_another_source() {
        let (store, secrets, root) = setup();
        let shared = save_profile(
            &store,
            &secrets,
            &gen_input("Shared", "http://localhost:8000", BOTH),
        )
        .expect("shared");
        let other = save_profile(
            &store,
            &secrets,
            &gen_input("Shared", "http://localhost:8000", MODEL),
        )
        .expect("other");
        store
            .upsert_profile(ConnectionProfile {
                options_json: add_split_marker(&other.options_json, "another-source"),
                ..other.clone()
            })
            .expect("mark");
        assert_eq!(
            split_shared_generation_profiles(&store, &secrets).expect("split"),
            1
        );
        let kept = store.get_profile(&other.id).expect("get").expect("row");
        assert_eq!(split_source_id(&kept).as_deref(), Some("another-source"));
        let successors: Vec<_> = store
            .list_profiles()
            .expect("list")
            .into_iter()
            .filter(|p| split_source_id(p).as_deref() == Some(shared.id.as_str()))
            .collect();
        assert_eq!(successors.len(), 1, "a fresh copy is made for this source");
        assert_ne!(successors[0].id, other.id);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn one_unmarked_row_is_claimed_by_only_one_source() {
        let (store, secrets, root) = setup();
        let a = save_profile(
            &store,
            &secrets,
            &gen_input("Shared", "http://localhost:8000", BOTH),
        )
        .expect("a");
        let b = save_profile(
            &store,
            &secrets,
            &gen_input("Shared", "http://localhost:8000", BOTH),
        )
        .expect("b");
        let loose = save_profile(
            &store,
            &secrets,
            &gen_input("Shared", "http://localhost:8000", MODEL),
        )
        .expect("loose");
        assert_eq!(
            split_shared_generation_profiles(&store, &secrets).expect("split"),
            2
        );
        let profiles = store.list_profiles().expect("list");
        let count_for = |id: &str| {
            profiles
                .iter()
                .filter(|p| split_source_id(p).as_deref() == Some(id))
                .count()
        };
        assert_eq!(count_for(&a.id), 1);
        assert_eq!(count_for(&b.id), 1);
        // The loose row belongs to exactly one of them.
        let loose_now = store.get_profile(&loose.id).expect("get").expect("row");
        let owner = split_source_id(&loose_now).expect("claimed");
        assert!(owner == a.id || owner == b.id);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn split_does_not_adopt_a_same_label_row_on_another_endpoint() {
        let (store, secrets, root) = setup();
        let shared = save_profile(
            &store,
            &secrets,
            &gen_input("Shared", "http://localhost:8000", BOTH),
        )
        .expect("shared");
        let independent = save_profile(
            &store,
            &secrets,
            &gen_input("Shared", "http://other-host:9000", MODEL),
        )
        .expect("independent");
        assert_eq!(
            split_shared_generation_profiles(&store, &secrets).expect("split"),
            1
        );
        let untouched = store
            .get_profile(&independent.id)
            .expect("get")
            .expect("row");
        assert!(
            split_source_id(&untouched).is_none(),
            "independent row stays unmarked"
        );
        assert_eq!(untouched.base_url, "http://other-host:9000");
        let successors: Vec<_> = store
            .list_profiles()
            .expect("list")
            .into_iter()
            .filter(|p| split_source_id(p).as_deref() == Some(shared.id.as_str()))
            .collect();
        assert_eq!(successors.len(), 1);
        assert_eq!(successors[0].base_url, "http://localhost:8000");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn ordinary_save_keeps_an_unresolved_shared_role_until_the_split() {
        let (store, secrets, root) = setup();
        let shared = save_profile(
            &store,
            &secrets,
            &gen_input("Shared", "http://localhost:8000", BOTH),
        )
        .expect("shared");
        // A Picture-card save (e.g. a key correction) tries to narrow it.
        let mut picture = gen_input(
            "Shared",
            "http://localhost:8000",
            "{\"role\":\"image\",\"connectionType\":\"protocol\"}",
        );
        picture.id = Some(shared.id.clone());
        let saved = save_profile(&store, &secrets, &picture).expect("picture save");
        assert_eq!(profile_role(&saved).as_deref(), Some("both"));
        // The migration still runs and creates the 3D successor.
        assert_eq!(
            split_shared_generation_profiles(&store, &secrets).expect("split"),
            1
        );
        let narrowed = store.get_profile(&shared.id).expect("get").expect("row");
        assert_eq!(profile_role(&narrowed).as_deref(), Some("image"));
        assert!(resolve_model_profile(&store).expect("resolve").is_some());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn adopting_a_successor_keeps_its_own_catalog() {
        let (store, secrets, root) = setup();
        let shared = save_profile(
            &store,
            &secrets,
            &gen_input("Shared", "http://localhost:8000", BOTH),
        )
        .expect("shared");
        let successor = save_profile(
            &store,
            &secrets,
            &gen_input("Shared", "http://localhost:8000", MODEL),
        )
        .expect("successor");
        let row = |profile_id: &str, model: &str| crate::store::CatalogModel {
            profile_id: profile_id.to_string(),
            model_id: model.to_string(),
            vision_capable: false,
            source: "provider".to_string(),
        };
        store
            .replace_catalog(&shared.id, vec![row(&shared.id, "source-only")])
            .expect("source catalog");
        store
            .replace_catalog(&successor.id, vec![row(&successor.id, "own-3d")])
            .expect("successor catalog");
        assert_eq!(
            split_shared_generation_profiles(&store, &secrets).expect("split"),
            1
        );
        let kept: Vec<String> = store
            .list_catalog(&successor.id)
            .expect("catalog")
            .into_iter()
            .map(|m| m.model_id)
            .collect();
        assert_eq!(kept, vec!["own-3d".to_string()]);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn split_leaves_ambiguous_successors_for_the_operator() {
        let (store, secrets, root) = setup();
        let shared = save_profile(
            &store,
            &secrets,
            &SaveProfileInput {
                label: "SharedGen".to_string(),
                kind: KIND_GENERATION.to_string(),
                base_url: "http://localhost:8000".to_string(),
                adapter: Some(ADAPTER_PROTOCOL.to_string()),
                options_json: Some(
                    "{\"role\":\"both\",\"connectionType\":\"protocol\"}".to_string(),
                ),
                ..Default::default()
            },
        )
        .expect("shared");
        for label in ["SharedGen", "SharedGen"] {
            save_profile(
                &store,
                &secrets,
                &SaveProfileInput {
                    label: label.to_string(),
                    kind: KIND_GENERATION.to_string(),
                    base_url: "http://localhost:8000".to_string(),
                    adapter: Some(ADAPTER_PROTOCOL.to_string()),
                    options_json: Some(
                        "{\"role\":\"model\",\"connectionType\":\"protocol\"}".to_string(),
                    ),
                    ..Default::default()
                },
            )
            .expect("successor");
        }
        assert_eq!(
            split_shared_generation_profiles(&store, &secrets).expect("split"),
            0
        );
        assert_eq!(store.list_profiles().expect("list").len(), 3);
        let untouched = store.get_profile(&shared.id).expect("get").expect("row");
        assert_eq!(profile_role(&untouched).as_deref(), Some("both"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn molly_add_connection_creates_keyless_profiles_per_card() {
        let (store, secrets, root) = setup();
        let chat = add_connection_keyless(
            &store,
            "Local chat",
            "http://localhost:11434/v1",
            "chat",
            None,
        )
        .expect("chat add");
        assert_eq!(chat.kind, KIND_CHAT);
        assert_eq!(chat.model_id, None);
        assert_eq!(profile_key(&secrets, &chat.id), None);
        assert!(chat.options_json.contains("openai-compatible"));
        let image = add_connection_keyless(
            &store,
            "Drawings",
            "https://images.example/v1",
            "image",
            None,
        )
        .expect("image add");
        assert_eq!(image.kind, KIND_GENERATION);
        assert_eq!(image.adapter, ADAPTER_OPENAI);
        assert_eq!(profile_role(&image).as_deref(), Some("image"));
        assert_eq!(profile_key(&secrets, &image.id), None);
        let model = add_connection_keyless(
            &store,
            "Shaper",
            "http://localhost:8000",
            "model",
            Some("Molly service protocol"),
        )
        .expect("3d add");
        assert_eq!(model.adapter, ADAPTER_PROTOCOL);
        assert_eq!(profile_role(&model).as_deref(), Some("model"));
        assert_eq!(profile_key(&secrets, &model.id), None);
        // The redacted view sees each new connection (name/kind/status,
        // never a key).
        let lines = connection_status_lines(&redacted_connections(&store, &secrets));
        assert!(
            lines.iter().any(|l| l.contains("'Local chat'")),
            "{lines:?}"
        );
        assert!(lines.iter().any(|l| l.contains("'Drawings'")), "{lines:?}");
        assert!(lines.iter().any(|l| l.contains("'Shaper'")), "{lines:?}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn molly_add_connection_refuses_duplicates_and_secret_addresses() {
        let (store, _secrets, root) = setup();
        add_connection_keyless(&store, "Meta", "https://api.example/v1", "chat", None)
            .expect("first add");
        // Duplicate label on the same card (case-insensitive): refused.
        let dup =
            add_connection_keyless(&store, " meta ", "https://other.example/v1", "chat", None)
                .expect_err("duplicate");
        assert!(dup.contains("already have"), "{dup}");
        // Same label on a different card is a different connection.
        add_connection_keyless(&store, "Meta", "https://img.example/v1", "image", None)
            .expect("other card add");
        // Bad schemes, fragments and double ? marks: shared checks.
        for bad in [
            "ftp://host.example/v1",
            "host.example/v1",
            "https://host.example/v1#frag",
            "https://host.example/v1?a=1?b=2",
        ] {
            assert!(
                add_connection_keyless(&store, "N", bad, "chat", None).is_err(),
                "accepted {bad}"
            );
        }
        // Embedded credentials and secret-looking query parameters:
        // refused by the stricter Molly rule, pointing at Settings.
        for bad in [
            "https://user:pass@host.example/v1",
            "https://host.example/v1?token=abc123",
            "https://host.example/v1?api_key=abc123",
            "https://host.example/v1?key=abc123",
            "https://host.example/v1?sig=abc123",
            "https://host.example/v1?signature=abc123",
            "https://host.example/v1?auth=abc123",
            "https://host.example/v1?x=1&secret=abc123",
        ] {
            let err = add_connection_keyless(&store, "N2", bad, "chat", None)
                .expect_err("secret address");
            assert!(err.contains("Settings"), "{err}");
        }
        // Unusable names and unknown connection types: refused.
        assert!(add_connection_keyless(&store, "  ", "https://h.example", "chat", None).is_err());
        assert!(
            add_connection_keyless(&store, &"x".repeat(61), "https://h.example", "chat", None)
                .is_err()
        );
        assert!(add_connection_keyless(
            &store,
            "N3",
            "https://h.example",
            "image",
            Some("workflow")
        )
        .is_err());
        // Nothing extra was created along the way.
        assert_eq!(store.list_profiles().expect("list").len(), 2);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn split_shared_both_profile_into_independent_cards() {
        let (store, secrets, root) = setup();
        let shared = save_profile(
            &store,
            &secrets,
            &SaveProfileInput {
                label: "SharedGen".to_string(),
                kind: KIND_GENERATION.to_string(),
                base_url: "http://localhost:8000".to_string(),
                model_id: Some("gen-model".to_string()),
                api_key: Some("keep-me-secret".to_string()),
                adapter: Some(ADAPTER_PROTOCOL.to_string()),
                options_json: Some(
                    "{\"role\":\"both\",\"connectionType\":\"protocol\"}".to_string(),
                ),
                ..Default::default()
            },
        )
        .expect("shared");
        store
            .upsert_catalog_model(crate::store::CatalogModel {
                profile_id: shared.id.clone(),
                model_id: "gen-model".to_string(),
                vision_capable: false,
                source: "provider".to_string(),
            })
            .expect("catalog");

        assert_eq!(
            split_shared_generation_profiles(&store, &secrets).expect("split"),
            1
        );
        // Idempotent: nothing left with role "both".
        assert_eq!(
            split_shared_generation_profiles(&store, &secrets).expect("again"),
            0
        );

        let profiles = store.list_profiles().expect("list");
        assert_eq!(profiles.len(), 2);
        let image = profiles
            .iter()
            .find(|p| profile_role(p).as_deref() == Some("image"))
            .expect("image profile");
        let model = profiles
            .iter()
            .find(|p| profile_role(p).as_deref() == Some("model"))
            .expect("model profile");
        // Original keeps its id (now the picture profile); the
        // copy is new. Both keep label/model and the saved key.
        assert_eq!(image.id, shared.id);
        assert_eq!(image.label, "SharedGen");
        assert_eq!(model.label, "SharedGen");
        assert_eq!(model.base_url, "http://localhost:8000");
        assert_eq!(model.model_id.as_deref(), Some("gen-model"));
        assert_eq!(
            profile_key(&secrets, &image.id).as_deref(),
            Some("keep-me-secret")
        );
        assert_eq!(
            profile_key(&secrets, &model.id).as_deref(),
            Some("keep-me-secret")
        );
        assert_eq!(
            store.list_catalog(&model.id).expect("catalog copy").len(),
            1
        );
        // Resolution now keeps the cards apart.
        assert_eq!(
            resolve_image_profile(&store)
                .expect("resolve")
                .expect("found")
                .id,
            image.id
        );
        assert_eq!(
            resolve_model_profile(&store)
                .expect("resolve")
                .expect("found")
                .id,
            model.id
        );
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
        // Cleanup failure after row removal: error reported (never
        // success), key retained, whole deletion retryable.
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
        // Staged deletion: the row is removed first, so a failed
        // credential cleanup after that reports "removed but key
        // cleanup incomplete" (never success), the key is still
        // there for a retry, and the profile row itself is gone.
        assert!(error.contains("was removed"), "error: {error}");
        assert!(
            store.get_profile(&created.id).expect("get").is_none(),
            "profile row is removed before credential cleanup"
        );
        assert_eq!(
            profile_key(&failing, &created.id).as_deref(),
            Some("keep"),
            "the key remains for the retry to finish cleanup"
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
