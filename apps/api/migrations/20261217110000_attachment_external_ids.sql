-- Source identifiers for attachments copied from Jira, so re-running an import
-- skips files that were already copied.
ALTER TABLE attachments ADD COLUMN IF NOT EXISTS external_id TEXT;
CREATE UNIQUE INDEX IF NOT EXISTS idx_attachments_issue_external
    ON attachments(issue_id, external_id) WHERE external_id IS NOT NULL;
