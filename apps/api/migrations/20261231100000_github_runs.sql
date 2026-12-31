-- The runs of GitHub Actions of the ticked repositories, and for each repository how far they
-- are read.

CREATE TABLE github_runs (
    repository_id UUID NOT NULL REFERENCES github_repositories(id) ON DELETE CASCADE,
    run_id BIGINT NOT NULL,
    workflow_id BIGINT NOT NULL,
    workflow VARCHAR(255) NOT NULL,
    title TEXT,
    number BIGINT NOT NULL,
    attempt INTEGER NOT NULL,
    event VARCHAR(64) NOT NULL,
    branch VARCHAR(255),
    -- GitHub's id of the repository that has the branch.
    head_repository_id BIGINT,
    commit_id VARCHAR(64) NOT NULL,
    state VARCHAR(16) NOT NULL CHECK (state IN ('queued', 'running', 'success', 'failure',
        'cancelled', 'skipped', 'neutral', 'action_required')),
    created_at TIMESTAMPTZ NOT NULL,
    started_at TIMESTAMPTZ,
    updated_at TIMESTAMPTZ NOT NULL,
    -- When GitHub last told of the run.
    asked_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (repository_id, run_id)
);
CREATE INDEX github_runs_commit_idx ON github_runs (repository_id, commit_id);
CREATE INDEX github_runs_branch_idx ON github_runs (repository_id, branch);
CREATE INDEX github_runs_created_idx ON github_runs (repository_id, created_at);

-- For the branches that pull requests go into, whose runs belong to other work.
CREATE INDEX github_pull_requests_target_idx
    ON github_pull_requests (repository_id, target_branch);

ALTER TABLE github_repositories
    -- The ETag of the newest page of runs.
    ADD COLUMN runs_etag TEXT,
    -- Up to where new runs are known.
    ADD COLUMN runs_newest_at TIMESTAMPTZ,
    -- Where the history of the runs goes on: before this time, at this page of it.
    ADD COLUMN runs_oldest_at TIMESTAMPTZ,
    ADD COLUMN runs_history_page INTEGER NOT NULL DEFAULT 1,
    ADD COLUMN runs_done_at TIMESTAMPTZ,
    -- When the runs of the last week were asked for again, and where that goes on while it is
    -- under way, as for the history.
    ADD COLUMN runs_checked_at TIMESTAMPTZ,
    ADD COLUMN runs_week_until TIMESTAMPTZ,
    ADD COLUMN runs_week_page INTEGER NOT NULL DEFAULT 1,
    -- When the newest runs and those that had not ended were last asked for.
    ADD COLUMN runs_listed_at TIMESTAMPTZ,
    -- When the runs were last asked for at all.
    ADD COLUMN runs_turn_at TIMESTAMPTZ,
    -- 'actions' without the permission, or 'failed'.
    ADD COLUMN runs_error VARCHAR(32),
    -- The failures in a row of the newest and the last week, and those of the history, which
    -- is paced on its own.
    ADD COLUMN runs_attempts INTEGER NOT NULL DEFAULT 0,
    ADD COLUMN runs_history_attempts INTEGER NOT NULL DEFAULT 0,
    ADD COLUMN runs_history_next_at TIMESTAMPTZ,
    -- Until when the runs are not asked for.
    ADD COLUMN runs_next_at TIMESTAMPTZ,
    -- When a message about a run arrived, and one about anything else.
    ADD COLUMN runs_event_at TIMESTAMPTZ,
    ADD COLUMN pull_event_at TIMESTAMPTZ;

UPDATE github_repositories SET pull_event_at = last_event_at;
