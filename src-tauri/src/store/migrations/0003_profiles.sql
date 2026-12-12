-- Molly schema, migration 3: connection profiles and model catalog.
-- Profiles hold labels, addresses, model choices and adapter options.
-- API keys are never stored here; they live in the system credential
-- store under a per-profile name (Architecture sections 7, 10, 13).

CREATE TABLE connection_profiles (
    id           TEXT PRIMARY KEY,
    label        TEXT NOT NULL,
    kind         TEXT NOT NULL,
    base_url     TEXT NOT NULL,
    model_id     TEXT,
    adapter      TEXT NOT NULL DEFAULT 'protocol',
    options_json TEXT NOT NULL DEFAULT '',
    created_at   INTEGER NOT NULL,
    updated_at   INTEGER NOT NULL
);

CREATE TABLE catalog_models (
    profile_id     TEXT NOT NULL REFERENCES connection_profiles(id) ON DELETE CASCADE,
    model_id       TEXT NOT NULL,
    vision_capable INTEGER NOT NULL DEFAULT 0,
    source         TEXT NOT NULL,
    PRIMARY KEY (profile_id, model_id)
);

CREATE INDEX idx_connection_profiles_kind ON connection_profiles(kind, created_at);
CREATE INDEX idx_catalog_models_profile ON catalog_models(profile_id);
