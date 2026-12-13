-- Molly schema, migration 2: lookup indexes and immutability triggers.
-- Asset versions and blobs are point-in-time facts; the database itself
-- refuses any UPDATE or DELETE against them.

CREATE INDEX idx_assets_workspace ON assets(workspace_id);
CREATE INDEX idx_versions_asset ON asset_versions(asset_id, version_number);
CREATE INDEX idx_versions_workspace ON asset_versions(workspace_id);
CREATE INDEX idx_jobs_status ON jobs(status);
CREATE INDEX idx_exports_version ON exports(version_id);

CREATE TRIGGER asset_versions_no_update
BEFORE UPDATE ON asset_versions
BEGIN
    SELECT RAISE(ABORT, 'asset_versions are immutable');
END;

CREATE TRIGGER asset_versions_no_delete
BEFORE DELETE ON asset_versions
BEGIN
    SELECT RAISE(ABORT, 'asset_versions are immutable');
END;

CREATE TRIGGER blobs_no_update
BEFORE UPDATE ON blobs
BEGIN
    SELECT RAISE(ABORT, 'blobs are immutable');
END;

CREATE TRIGGER blobs_no_delete
BEFORE DELETE ON blobs
BEGIN
    SELECT RAISE(ABORT, 'blobs are immutable');
END;

CREATE TRIGGER change_log_no_update
BEFORE UPDATE ON change_log
BEGIN
    SELECT RAISE(ABORT, 'change_log is append-only');
END;

CREATE TRIGGER change_log_no_delete
BEFORE DELETE ON change_log
BEGIN
    SELECT RAISE(ABORT, 'change_log is append-only');
END;
