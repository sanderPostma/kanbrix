-- The history of issue keys that changed hands. A key can have had several holders, and the
-- fact that it was given up outlives the issue that held it.
ALTER TABLE issue_key_redirects
    DROP CONSTRAINT issue_key_redirects_workspace_id_old_key_key;

CREATE INDEX issue_key_redirects_key_idx
    ON issue_key_redirects (workspace_id, old_key);
-- Deleting an issue sets issue_id to null, which looks its rows up by issue.
CREATE INDEX issue_key_redirects_issue_id_idx
    ON issue_key_redirects (issue_id);

ALTER TABLE issue_key_redirects
    ALTER COLUMN issue_id DROP NOT NULL,
    DROP CONSTRAINT issue_key_redirects_issue_id_fkey,
    ADD CONSTRAINT issue_key_redirects_issue_id_fkey
        FOREIGN KEY (issue_id) REFERENCES issues(id) ON DELETE SET NULL,
    ADD COLUMN reason TEXT NOT NULL DEFAULT 'moved'
        CHECK (reason IN ('moved', 'renumbered', 'assigned'));

ALTER TABLE issue_key_redirects
    ALTER COLUMN reason DROP DEFAULT;
