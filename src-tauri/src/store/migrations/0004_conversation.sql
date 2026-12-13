-- Molly schema, migration 4: conversation (Milestone 3).
-- The brief is persisted per workspace as validated JSON; a running
-- job carries its own frozen copy inside its params. Messages are the
-- durable transcript. Image cards track reference-picture state;
-- approvals record which exact image version the user approved (an
-- edit request is never an approval). Settings hold small app-level
-- values such as the configurable LLM token budget.

CREATE TABLE briefs (
    workspace_id TEXT PRIMARY KEY REFERENCES workspaces(id),
    brief_json   TEXT NOT NULL,
    updated_at   INTEGER NOT NULL
);

CREATE TABLE messages (
    id           TEXT PRIMARY KEY,
    workspace_id TEXT NOT NULL REFERENCES workspaces(id),
    role         TEXT NOT NULL,
    content      TEXT NOT NULL,
    created_at   INTEGER NOT NULL
);
CREATE INDEX idx_messages_workspace ON messages(workspace_id, created_at, id);

CREATE TABLE image_cards (
    id              TEXT PRIMARY KEY,
    workspace_id    TEXT NOT NULL REFERENCES workspaces(id),
    asset_id        TEXT,
    version_id      TEXT,
    state           TEXT NOT NULL,
    stage           TEXT NOT NULL,
    progress_percent INTEGER,
    prompt          TEXT NOT NULL DEFAULT '',
    error           TEXT,
    created_at      INTEGER NOT NULL,
    updated_at      INTEGER NOT NULL
);
CREATE INDEX idx_image_cards_workspace ON image_cards(workspace_id, created_at);

CREATE TABLE image_approvals (
    version_id   TEXT PRIMARY KEY,
    workspace_id TEXT NOT NULL REFERENCES workspaces(id),
    approved_at  INTEGER NOT NULL
);

CREATE TABLE app_settings (
    key        TEXT PRIMARY KEY,
    value      TEXT NOT NULL,
    updated_at INTEGER NOT NULL
);
