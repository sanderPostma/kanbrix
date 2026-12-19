-- Source identifiers for imported comments, so re-running an import updates
-- rows in place instead of duplicating them.
ALTER TABLE comments ADD COLUMN IF NOT EXISTS external_id TEXT;
CREATE UNIQUE INDEX IF NOT EXISTS idx_comments_issue_external
    ON comments(issue_id, external_id) WHERE external_id IS NOT NULL;
