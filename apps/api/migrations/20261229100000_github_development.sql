-- The link to GitHub: connections of a workspace, what their webhooks told about the chosen
-- repositories, and the corrections that people make to the links of an issue.

CREATE TABLE github_connections (
    id UUID PRIMARY KEY DEFAULT uuid_generate_v4(),
    workspace_id UUID NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
    name VARCHAR(100) NOT NULL,
    -- Sealed with SECRETS_ENCRYPTION_KEY.
    webhook_secret TEXT NOT NULL,
    created_by UUID REFERENCES users(id) ON DELETE SET NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    last_event_at TIMESTAMPTZ
);
CREATE INDEX github_connections_workspace_idx ON github_connections (workspace_id);
CREATE INDEX github_connections_created_by_idx ON github_connections (created_by);

CREATE TABLE github_repositories (
    id UUID PRIMARY KEY DEFAULT uuid_generate_v4(),
    connection_id UUID NOT NULL REFERENCES github_connections(id) ON DELETE CASCADE,
    workspace_id UUID NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
    github_id BIGINT NOT NULL,
    full_name VARCHAR(255) NOT NULL,
    private BOOLEAN NOT NULL DEFAULT TRUE,
    default_branch VARCHAR(255) NOT NULL DEFAULT '',
    url TEXT NOT NULL DEFAULT '',
    enabled BOOLEAN NOT NULL DEFAULT FALSE,
    UNIQUE (workspace_id, github_id)
);
CREATE INDEX github_repositories_connection_idx ON github_repositories (connection_id);

CREATE TABLE github_pull_requests (
    repository_id UUID NOT NULL REFERENCES github_repositories(id) ON DELETE CASCADE,
    number BIGINT NOT NULL,
    title TEXT NOT NULL,
    state VARCHAR(16) NOT NULL CHECK (state IN ('open', 'merged', 'closed')),
    draft BOOLEAN NOT NULL DEFAULT FALSE,
    source_branch VARCHAR(255) NOT NULL,
    target_branch VARCHAR(255) NOT NULL,
    author VARCHAR(255) NOT NULL DEFAULT '',
    -- The last commit of the source branch, GitHub's id of the repository that has that
    -- branch and the commit that the merge made. NULL while no message told them.
    head_id VARCHAR(64),
    head_repository_id BIGINT,
    merge_commit_id VARCHAR(64),
    reviews JSONB NOT NULL DEFAULT '[]',
    created_at TIMESTAMPTZ NOT NULL,
    updated_at TIMESTAMPTZ NOT NULL,
    merged_at TIMESTAMPTZ,
    PRIMARY KEY (repository_id, number)
);
CREATE INDEX github_pull_requests_source_idx
    ON github_pull_requests (repository_id, source_branch);

CREATE TABLE github_branches (
    repository_id UUID NOT NULL REFERENCES github_repositories(id) ON DELETE CASCADE,
    name VARCHAR(255) NOT NULL,
    commit_id VARCHAR(64),
    commit_title TEXT,
    commit_at TIMESTAMPTZ,
    commit_author VARCHAR(255),
    first_seen_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    deleted_at TIMESTAMPTZ,
    -- When GitHub says the repository was last pushed to, as of the newest message applied.
    pushed_at TIMESTAMPTZ,
    -- The sequence number of the last delivery applied to the branch.
    applied_sequence BIGINT NOT NULL DEFAULT 0,
    PRIMARY KEY (repository_id, name)
);

-- The issue keys that a branch or pull request names. There is no reference to an issue: a key
-- can be named before its issue exists.
CREATE TABLE github_named_keys (
    workspace_id UUID NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
    project_key VARCHAR(16) NOT NULL,
    number INTEGER NOT NULL,
    repository_id UUID NOT NULL REFERENCES github_repositories(id) ON DELETE CASCADE,
    kind VARCHAR(16) NOT NULL CHECK (kind IN ('pull_request', 'branch', 'commit')),
    -- The number of the pull request, the name of the branch or the id of the commit.
    item VARCHAR(255) NOT NULL,
    place VARCHAR(16) NOT NULL CHECK (place IN ('branch', 'title', 'description', 'commit')),
    -- When the text with the key was written. NULL when that is not known.
    written_at TIMESTAMPTZ,
    PRIMARY KEY (repository_id, kind, item, project_key, number)
);
CREATE INDEX github_named_keys_key_idx
    ON github_named_keys (workspace_id, project_key, number);

-- There is no reference to a repository, so a correction outlives a disconnection.
CREATE TABLE development_corrections (
    workspace_id UUID NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
    issue_id UUID NOT NULL REFERENCES issues(id) ON DELETE CASCADE,
    source VARCHAR(16) NOT NULL CHECK (source IN ('github', 'kanbrix')),
    -- GitHub's numeric id of the repository, or the id of the Kanbrix repository.
    repository VARCHAR(64) NOT NULL,
    kind VARCHAR(16) NOT NULL CHECK (kind IN ('pull_request', 'branch', 'commit')),
    item VARCHAR(255) NOT NULL,
    created_by UUID REFERENCES users(id) ON DELETE SET NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (issue_id, source, repository, kind, item)
);
CREATE INDEX development_corrections_workspace_idx ON development_corrections (workspace_id);
CREATE INDEX development_corrections_created_by_idx ON development_corrections (created_by);

-- Messages received from GitHub, waiting to be handled or handled recently.
CREATE TABLE github_deliveries (
    connection_id UUID NOT NULL REFERENCES github_connections(id) ON DELETE CASCADE,
    delivery_id VARCHAR(64) NOT NULL,
    sequence BIGINT GENERATED ALWAYS AS IDENTITY,
    event VARCHAR(64) NOT NULL,
    -- GitHub's id of the repository the message is about.
    github_repository_id BIGINT,
    payload JSONB,
    received_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    handled_at TIMESTAMPTZ,
    attempts INTEGER NOT NULL DEFAULT 0,
    next_attempt_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    error TEXT,
    PRIMARY KEY (connection_id, delivery_id)
);
CREATE INDEX github_deliveries_pending_idx
    ON github_deliveries (sequence) WHERE handled_at IS NULL;
CREATE INDEX github_deliveries_handled_idx
    ON github_deliveries (handled_at) WHERE handled_at IS NOT NULL;
