-- Migration 6: deleting a chat removes its own data.
-- Asset versions and blobs stay immutable (no UPDATE is ever allowed),
-- but a chat the user deletes may have its version rows removed and the
-- blobs no other version references dropped, in one transaction
-- (`Store::delete_workspace`). The change log stays append-only.

DROP TRIGGER IF EXISTS asset_versions_no_delete;
DROP TRIGGER IF EXISTS blobs_no_delete;
