-- Molly schema, migration 1: initial tables.
-- Versions and blobs are immutable-by-trigger (migration 2); nothing is
-- ever overwritten, every change is a new row.

CREATE TABLE workspaces (
    id          TEXT PRIMARY KEY,
    title       TEXT NOT NULL,
    created_at  INTEGER NOT NULL,
    updated_at  INTEGER NOT NULL
);

CREATE TABLE blobs (
    hash        TEXT PRIMARY KEY,
    byte_len    INTEGER NOT NULL,
    created_at  INTEGER NOT NULL
);

CREATE TABLE assets (
    id           TEXT PRIMARY KEY,
    workspace_id TEXT NOT NULL REFERENCES workspaces(id),
    name         TEXT NOT NULL,
    created_at   INTEGER NOT NULL
);

CREATE TABLE asset_versions (
    id                TEXT PRIMARY KEY,
    asset_id          TEXT NOT NULL REFERENCES assets(id),
    workspace_id      TEXT NOT NULL REFERENCES workspaces(id),
    version_number    INTEGER NOT NULL,
    parent_version_id TEXT REFERENCES asset_versions(id),
    blob_hash         TEXT NOT NULL REFERENCES blobs(hash),
    kind              TEXT NOT NULL,
    mime              TEXT NOT NULL,
    tool_id           TEXT NOT NULL,
    job_id            TEXT,
    params_json       TEXT NOT NULL,
    traits_json       TEXT NOT NULL,
    byte_len          INTEGER NOT NULL,
    created_at        INTEGER NOT NULL,
    UNIQUE (asset_id, version_number)
);

CREATE TABLE jobs (
    id                 TEXT PRIMARY KEY,
    workspace_id       TEXT NOT NULL REFERENCES workspaces(id),
    tool_id            TEXT NOT NULL,
    status             TEXT NOT NULL,
    lease_token        TEXT,
    lease_expires_at   INTEGER,
    input_version_id   TEXT,
    result_version_id  TEXT,
    submission_unknown INTEGER NOT NULL DEFAULT 0,
    external_job_id    TEXT,
    attempt            INTEGER NOT NULL DEFAULT 0,
    max_attempts       INTEGER NOT NULL DEFAULT 3,
    next_retry_at      INTEGER,
    last_error         TEXT,
    params_json        TEXT NOT NULL,
    created_at         INTEGER NOT NULL,
    updated_at         INTEGER NOT NULL
);

CREATE TABLE exports (
    id          TEXT PRIMARY KEY,
    version_id  TEXT NOT NULL REFERENCES asset_versions(id),
    path        TEXT NOT NULL,
    byte_len    INTEGER NOT NULL,
    created_at  INTEGER NOT NULL
);

CREATE TABLE usage (
    id           INTEGER PRIMARY KEY AUTOINCREMENT,
    workspace_id TEXT,
    job_id       TEXT,
    tool_id      TEXT,
    kind         TEXT NOT NULL,
    amount       INTEGER NOT NULL,
    unit         TEXT NOT NULL,
    created_at   INTEGER NOT NULL
);

-- Append-only change log: the seam a later backup/sync feature reads
-- (Architecture section 10.4). Nothing updates or deletes from it.
CREATE TABLE change_log (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    entity      TEXT NOT NULL,
    entity_id   TEXT NOT NULL,
    op          TEXT NOT NULL,
    created_at  INTEGER NOT NULL
);
