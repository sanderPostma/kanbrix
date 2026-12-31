-- A connection to GitHub can read repositories with an access token, instead of or besides
-- receiving webhook messages, and what is loaded with it is followed for each repository.

-- A connection without a webhook has no secret. The change of type changes nothing in
-- PostgreSQL; it is what drops NOT NULL in the MariaDB schema, which is generated from here.
ALTER TABLE github_connections ALTER COLUMN webhook_secret DROP NOT NULL;
ALTER TABLE github_connections ALTER COLUMN webhook_secret TYPE TEXT;

ALTER TABLE github_connections
    -- Sealed with SECRETS_ENCRYPTION_KEY. NULL without a token.
    ADD COLUMN access_token TEXT,
    ADD COLUMN token_login VARCHAR(255),
    ADD COLUMN token_expires_at TIMESTAMPTZ,
    -- 'refused' when GitHub does not accept the token.
    ADD COLUMN token_error VARCHAR(32),
    -- How far back history is loaded. NULL is everything.
    ADD COLUMN history_months SMALLINT DEFAULT 12,
    -- When the token's list of repositories was read.
    ADD COLUMN listed_at TIMESTAMPTZ,
    -- The full names of repositories that the token reads but another connection has.
    ADD COLUMN elsewhere JSONB NOT NULL DEFAULT '[]'::jsonb,
    -- Until when GitHub is not asked, and until when a server has taken the connection.
    ADD COLUMN paused_until TIMESTAMPTZ,
    ADD COLUMN claimed_until TIMESTAMPTZ;

ALTER TABLE github_repositories
    -- GitHub's id for queries. NULL while the token does not read the repository.
    ADD COLUMN node_id VARCHAR(255),
    ADD COLUMN last_event_at TIMESTAMPTZ,
    ADD COLUMN missed_at TIMESTAMPTZ,
    ADD COLUMN next_sync_at TIMESTAMPTZ,
    ADD COLUMN synced_at TIMESTAMPTZ,
    -- 'pull_requests', 'contents', 'gone' or 'failed'.
    ADD COLUMN sync_error VARCHAR(32),
    ADD COLUMN sync_attempts INTEGER NOT NULL DEFAULT 0,
    -- Up to where changes are known.
    ADD COLUMN newest_at TIMESTAMPTZ,
    ADD COLUMN history_from TIMESTAMPTZ,
    ADD COLUMN history_cursor TEXT,
    ADD COLUMN history_done_at TIMESTAMPTZ,
    ADD COLUMN history_loaded INTEGER NOT NULL DEFAULT 0,
    -- How often the running load was started over because GitHub did not take the cursor.
    ADD COLUMN history_restarts INTEGER NOT NULL DEFAULT 0,
    ADD COLUMN branches_at TIMESTAMPTZ,
    ADD COLUMN branches_pushed_at TIMESTAMPTZ,
    -- NULL while the list of branches is not complete.
    ADD COLUMN branches_count INTEGER;

-- The messages of one repository, for the listings that give way to later ones.
CREATE INDEX github_deliveries_repository_idx
    ON github_deliveries (connection_id, github_repository_id, sequence);
