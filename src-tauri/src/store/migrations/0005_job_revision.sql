-- Dedicated optimistic-concurrency revision for job rows: every
-- mutation increments it, and conditional transitions require the
-- exact revision that was read, so a stale snapshot can never
-- overwrite a committed change made in the same millisecond.
ALTER TABLE jobs ADD COLUMN revision INTEGER NOT NULL DEFAULT 0;
