CREATE TABLE import_runs (
    id uuid PRIMARY KEY DEFAULT uuid_generate_v4(),
    workspace_id uuid NOT NULL REFERENCES workspaces ON DELETE CASCADE,
    created_by uuid REFERENCES users ON DELETE SET NULL,
    started_by uuid REFERENCES users ON DELETE SET NULL,  -- fallback reporter and comment author
    provider text NOT NULL,
    source_id text CHECK (source_id IS NULL OR octet_length(source_id) BETWEEN 1 AND 1024),
    base_url text, api_version smallint,                  -- Jira only: 3 or 2
    source_project_id text, source_project_key text NOT NULL, source_project_name text NOT NULL,
    status text NOT NULL CHECK (status IN
        ('uploading','listing','scanning','ready','importing','finished','cancelled')),
    list_cursor text, estimated_total integer,
    batch_size smallint NOT NULL DEFAULT 100 CHECK (batch_size BETWEEN 1 AND 100),
    project_id uuid REFERENCES projects ON DELETE CASCADE,
    status_ids jsonb, keep_source_ids boolean, import_attachments boolean,
    import_sprints boolean,
    sprints_state text NOT NULL DEFAULT 'none'
        CHECK (sprints_state IN ('none','pending','done','failed','skipped')),
    sprints_reason text,                                  -- why the sprints are skipped or failed, or not known
    sprints_imported integer NOT NULL DEFAULT 0,          -- how many sprints were imported
    sprints_attempts smallint NOT NULL DEFAULT 0,         -- unexpected failures of the sprint unit so far
    sprints_partial boolean NOT NULL DEFAULT false,       -- the sprint unit only places the issues that were not placed yet, in the sprints that exist
    prepare_error text,
    sprint_field text,                                    -- Jira's sprint field; NULL: the site has none, or it is not known
    sprint_field_known boolean NOT NULL DEFAULT false,    -- the lookup of that field worked
    list_claim uuid, list_claimed_until timestamptz,      -- the lease of the lane that reads the next page
    created_at timestamptz NOT NULL DEFAULT now(),
    finished_at timestamptz
);
CREATE INDEX import_runs_workspace ON import_runs (workspace_id, created_at DESC);
CREATE UNIQUE INDEX import_runs_one_per_project ON import_runs (project_id) WHERE status = 'importing';

CREATE TABLE import_run_issues (
    run_id uuid NOT NULL REFERENCES import_runs ON DELETE CASCADE,
    seq integer NOT NULL,                                 -- source order, starting at 1
    source_issue_id text,                                 -- Jira's numeric ID
    external_id text, title text, issue_type text, source_status text,
    attachment_count integer NOT NULL DEFAULT 0, attachment_bytes bigint NOT NULL DEFAULT 0,
    planned_number integer,
    requested_number integer,                             -- the number of its key, when that one was taken and the planned one is another
    state text NOT NULL DEFAULT 'listed' CHECK (state IN
        ('listed','pending','created','updated','skipped','failed')),
    reason text,
    sprint_ids text[],                                    -- every sprint of the issue; NULL: the field was missing or unreadable
    sprints_placed boolean NOT NULL DEFAULT false,        -- the sprint unit need not look at this issue (again): it has placed it, or a later start leaves it as it is
    unknown_source boolean NOT NULL DEFAULT false,
    issue_id uuid,                                        -- no foreign key: the issue may be deleted
    comments_state text NOT NULL DEFAULT 'none' CHECK (comments_state IN ('none','pending','done','failed')),
    comments_error text,
    thread_phase boolean NOT NULL DEFAULT false,          -- the thread of this issue goes to the thread phase (it is read there, or it was)
    thread_for_files boolean NOT NULL DEFAULT false,      -- a retry reads this thread again only because a file of the issue failed
    restricted_comments integer NOT NULL DEFAULT 0,
    removed_comments integer NOT NULL DEFAULT 0,          -- copies deleted because Jira no longer returns the comment
    empty_comments integer NOT NULL DEFAULT 0,            -- comments Jira returns without any content, which are not stored
    comment_files jsonb,                                  -- what the file phase needs from the comments of the issue; NULL: the thread was not read yet
    comments_reader text,                                 -- which Jira account comment_files comes from: a hash (see JiraSource::reader), never the email; NULL: not known
    removed_files text[] NOT NULL DEFAULT '{}',           -- names of the copied files removed because restricted comments may embed them
    attempts smallint NOT NULL DEFAULT 0,
    attempted_at timestamptz,                             -- when the last attempt was charged
    alone boolean NOT NULL DEFAULT false,                 -- read this issue by itself
    claim uuid, claimed_until timestamptz,
    PRIMARY KEY (run_id, seq)
);
CREATE UNIQUE INDEX import_run_issues_source ON import_run_issues (run_id, source_issue_id)
    WHERE source_issue_id IS NOT NULL;
CREATE INDEX import_run_issues_open ON import_run_issues (run_id, state, seq)
    WHERE state IN ('listed','pending');
CREATE INDEX import_run_issues_comments ON import_run_issues (run_id, seq) WHERE comments_state = 'pending';
CREATE INDEX import_run_issues_claim ON import_run_issues (run_id, claim) WHERE claim IS NOT NULL;
-- The status counts the number collisions and the report reads them by keyset: without reading
-- the rows that have none.
CREATE INDEX import_run_issues_collisions ON import_run_issues (run_id, seq) WHERE requested_number IS NOT NULL;

-- Likewise for the removed files.
CREATE INDEX import_run_issues_removed_files ON import_run_issues (run_id, seq) WHERE removed_files <> '{}';

CREATE TABLE import_run_files (
    run_id uuid NOT NULL, seq integer NOT NULL, source_file_id text NOT NULL,
    position integer NOT NULL,                            -- order in Jira, decides same-named files
    filename text NOT NULL, size bigint NOT NULL, mime_type text,
    state text NOT NULL DEFAULT 'pending' CHECK (state IN ('pending','done','failed','left_out')),
    reason text, attempts smallint NOT NULL DEFAULT 0,
    attempted_at timestamptz,                             -- when the last attempt was charged
    checked boolean NOT NULL DEFAULT false,               -- looked at once: what needs no download is settled, the rest waits for a job
    claim uuid, claimed_until timestamptz,
    PRIMARY KEY (run_id, seq, source_file_id),
    FOREIGN KEY (run_id, seq) REFERENCES import_run_issues ON DELETE CASCADE
);
CREATE INDEX import_run_files_open ON import_run_files (run_id, seq, position) WHERE state = 'pending';
-- The first look takes files nobody has looked at. Without this index, the empty look that ends it
-- goes through every file that waits for a download.
CREATE INDEX import_run_files_unchecked ON import_run_files (run_id, seq, position)
    WHERE state = 'pending' AND NOT checked;
CREATE INDEX import_run_files_claim ON import_run_files (run_id, claim) WHERE claim IS NOT NULL;

CREATE TABLE import_run_people (
    run_id uuid NOT NULL REFERENCES import_runs ON DELETE CASCADE,
    account_id text NOT NULL, display_name text NOT NULL, email text,
    PRIMARY KEY (run_id, account_id)
);
CREATE TABLE import_run_sprints (
    run_id uuid NOT NULL REFERENCES import_runs ON DELETE CASCADE,
    external_id varchar(128) NOT NULL,
    name varchar(255) NOT NULL, goal text,
    status varchar(32) NOT NULL CHECK (status IN ('planned', 'active', 'completed')),
    start_date timestamptz, end_date timestamptz,
    seq integer NOT NULL,                                 -- the lowest seq of an issue that gave this definition
    PRIMARY KEY (run_id, external_id)
);
