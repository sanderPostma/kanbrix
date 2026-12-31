-- ============================================================================
-- Kanbrix Complete MariaDB 10.11+ / 11.x Compatibility Schema
-- Auto-generated from 60 PostgreSQL migrations in apps/api/migrations/
-- Regenerate with: node scripts/generate-mariadb-schema.mjs
-- ============================================================================

SET NAMES utf8mb4;
SET time_zone = '+00:00';
SET foreign_key_checks = 0;
SET sql_mode = 'STRICT_TRANS_TABLES,NO_ENGINE_SUBSTITUTION,ANSI_QUOTES';

-- SQLx migrations ledger (pre-populated so kanbrix-api via kanbrix-mariadb-bridge
-- recognizes all 60 schema revisions as applied).
CREATE TABLE IF NOT EXISTS _sqlx_migrations (
    version BIGINT PRIMARY KEY,
    description TEXT NOT NULL,
    installed_on DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6),
    success TINYINT(1) NOT NULL,
    checksum BLOB NOT NULL,
    execution_time BIGINT NOT NULL
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;

-- Migration: 20240101000000_init_schema.sql
CREATE TABLE IF NOT EXISTS users (
    id CHAR(36) PRIMARY KEY DEFAULT (UUID()),
    name VARCHAR(255) NOT NULL,
    email VARCHAR(255) UNIQUE NOT NULL,
    password_hash VARCHAR(255) NOT NULL,
    avatar_url VARCHAR(1024),
    created_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6),
    updated_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6)
)
  ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;

CREATE INDEX IF NOT EXISTS idx_users_email ON users(email);

CREATE TABLE IF NOT EXISTS sessions (
    id CHAR(36) PRIMARY KEY DEFAULT (UUID()),
    user_id CHAR(36) NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    token_hash VARCHAR(64) UNIQUE NOT NULL,
    expires_at DATETIME(6) NOT NULL,
    revoked_at DATETIME(6),
    created_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6)
)
  ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;

CREATE INDEX IF NOT EXISTS idx_sessions_token_hash ON sessions(token_hash);

CREATE INDEX IF NOT EXISTS idx_sessions_user_id ON sessions(user_id);

CREATE TABLE IF NOT EXISTS workspaces (
    id CHAR(36) PRIMARY KEY DEFAULT (UUID()),
    name VARCHAR(255) NOT NULL,
    slug VARCHAR(64) UNIQUE NOT NULL,
    owner_id CHAR(36) NOT NULL REFERENCES users(id) ON DELETE RESTRICT,
    created_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6),
    updated_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6)
)
  ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;

CREATE INDEX IF NOT EXISTS idx_workspaces_slug ON workspaces(slug);

CREATE TABLE IF NOT EXISTS workspace_members (
    workspace_id CHAR(36) NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
    user_id CHAR(36) NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    role VARCHAR(32) NOT NULL DEFAULT 'Member', 
    joined_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6),
    PRIMARY KEY (workspace_id, user_id)
)
  ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;

CREATE INDEX IF NOT EXISTS idx_workspace_members_user ON workspace_members(user_id);

CREATE TABLE IF NOT EXISTS workspace_invitations (
    id CHAR(36) PRIMARY KEY DEFAULT (UUID()),
    workspace_id CHAR(36) NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
    email VARCHAR(255) NOT NULL,
    role VARCHAR(32) NOT NULL DEFAULT 'Member',
    token_hash VARCHAR(64) UNIQUE NOT NULL,
    expires_at DATETIME(6) NOT NULL,
    accepted_at DATETIME(6),
    created_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6)
)
  ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;

CREATE INDEX IF NOT EXISTS idx_workspace_invitations_token ON workspace_invitations(token_hash);

CREATE TABLE IF NOT EXISTS projects (
    id CHAR(36) PRIMARY KEY DEFAULT (UUID()),
    workspace_id CHAR(36) NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
    name VARCHAR(255) NOT NULL,
    project_key VARCHAR(16) NOT NULL,
    description TEXT,
    issue_counter INT NOT NULL DEFAULT 0,
    archived_at DATETIME(6),
    created_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6),
    updated_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6),
    UNIQUE (workspace_id, project_key)
)
  ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;

CREATE INDEX IF NOT EXISTS idx_projects_workspace ON projects(workspace_id);

CREATE TABLE IF NOT EXISTS project_members (
    project_id CHAR(36) NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    user_id CHAR(36) NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    role VARCHAR(32) NOT NULL DEFAULT 'Member',
    PRIMARY KEY (project_id, user_id)
)
  ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;

CREATE TABLE IF NOT EXISTS issue_statuses (
    id CHAR(36) PRIMARY KEY DEFAULT (UUID()),
    project_id CHAR(36) NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    name VARCHAR(64) NOT NULL,
    category VARCHAR(32) NOT NULL DEFAULT 'Todo', 
    position DOUBLE NOT NULL DEFAULT 1000.0,
    UNIQUE (project_id, name)
)
  ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;

CREATE INDEX IF NOT EXISTS idx_issue_statuses_project ON issue_statuses(project_id, position);

CREATE TABLE IF NOT EXISTS sprints (
    id CHAR(36) PRIMARY KEY DEFAULT (UUID()),
    project_id CHAR(36) NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    name VARCHAR(255) NOT NULL,
    goal TEXT,
    start_date DATETIME(6),
    end_date DATETIME(6),
    status VARCHAR(32) NOT NULL DEFAULT 'planned', 
    created_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6)
)
  ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;

CREATE INDEX IF NOT EXISTS idx_sprints_project ON sprints(project_id, status);

CREATE TABLE IF NOT EXISTS issues (
    id CHAR(36) PRIMARY KEY DEFAULT (UUID()),
    project_id CHAR(36) NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    issue_number INT NOT NULL,
    title VARCHAR(255) NOT NULL,
    description TEXT,
    type VARCHAR(32) NOT NULL DEFAULT 'Task', 
    priority VARCHAR(32) NOT NULL DEFAULT 'Medium', 
    status_id CHAR(36) NOT NULL REFERENCES issue_statuses(id) ON DELETE RESTRICT,
    assignee_id CHAR(36) REFERENCES users(id) ON DELETE SET NULL,
    reporter_id CHAR(36) NOT NULL REFERENCES users(id) ON DELETE RESTRICT,
    parent_issue_id CHAR(36) REFERENCES issues(id) ON DELETE SET NULL,
    sprint_id CHAR(36) REFERENCES sprints(id) ON DELETE SET NULL,
    position DOUBLE NOT NULL DEFAULT 1000.0,
    due_date DATETIME(6),
    created_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6),
    updated_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6),
    archived_at DATETIME(6),
    UNIQUE (project_id, issue_number)
)
  ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;

CREATE INDEX IF NOT EXISTS idx_issues_project_status ON issues(project_id, status_id, position);

CREATE INDEX IF NOT EXISTS idx_issues_assignee ON issues(assignee_id);

CREATE INDEX IF NOT EXISTS idx_issues_sprint ON issues(sprint_id);

CREATE TABLE IF NOT EXISTS labels (
    id CHAR(36) PRIMARY KEY DEFAULT (UUID()),
    workspace_id CHAR(36) NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
    name VARCHAR(64) NOT NULL,
    color VARCHAR(16) NOT NULL DEFAULT '#6366f1',
    UNIQUE (workspace_id, name)
)
  ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;

CREATE TABLE IF NOT EXISTS issue_labels (
    issue_id CHAR(36) NOT NULL REFERENCES issues(id) ON DELETE CASCADE,
    label_id CHAR(36) NOT NULL REFERENCES labels(id) ON DELETE CASCADE,
    PRIMARY KEY (issue_id, label_id)
)
  ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;

CREATE TABLE IF NOT EXISTS comments (
    id CHAR(36) PRIMARY KEY DEFAULT (UUID()),
    issue_id CHAR(36) NOT NULL REFERENCES issues(id) ON DELETE CASCADE,
    author_id CHAR(36) NOT NULL REFERENCES users(id) ON DELETE RESTRICT,
    body TEXT NOT NULL,
    created_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6),
    updated_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6)
)
  ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;

CREATE INDEX IF NOT EXISTS idx_comments_issue ON comments(issue_id, created_at ASC);

CREATE TABLE IF NOT EXISTS notifications (
    id CHAR(36) PRIMARY KEY DEFAULT (UUID()),
    recipient_id CHAR(36) NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    actor_id CHAR(36) REFERENCES users(id) ON DELETE SET NULL,
    type VARCHAR(64) NOT NULL,
    payload JSON NOT NULL DEFAULT '{}',
    read_at DATETIME(6),
    created_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6)
)
  ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;

CREATE INDEX IF NOT EXISTS idx_notifications_recipient ON notifications(recipient_id, read_at, created_at DESC);

CREATE TABLE IF NOT EXISTS activity_logs (
    id CHAR(36) PRIMARY KEY DEFAULT (UUID()),
    workspace_id CHAR(36) NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
    actor_id CHAR(36) REFERENCES users(id) ON DELETE SET NULL,
    entity_type VARCHAR(64) NOT NULL,
    entity_id CHAR(36) NOT NULL,
    action VARCHAR(64) NOT NULL,
    metadata JSON NOT NULL DEFAULT '{}',
    created_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6)
)
  ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;

CREATE INDEX IF NOT EXISTS idx_activity_logs_workspace ON activity_logs(workspace_id, created_at DESC);

CREATE INDEX IF NOT EXISTS idx_activity_logs_entity ON activity_logs(entity_type, entity_id);

CREATE TABLE IF NOT EXISTS attachments (
    id CHAR(36) PRIMARY KEY DEFAULT (UUID()),
    issue_id CHAR(36) NOT NULL REFERENCES issues(id) ON DELETE CASCADE,
    uploader_id CHAR(36) NOT NULL REFERENCES users(id) ON DELETE RESTRICT,
    storage_key VARCHAR(512) NOT NULL,
    filename VARCHAR(255) NOT NULL,
    content_type VARCHAR(128) NOT NULL,
    size BIGINT NOT NULL,
    created_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6)
)
  ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;

CREATE INDEX IF NOT EXISTS idx_attachments_issue ON attachments(issue_id);

-- Migration: 20261123000000_issue_scope.sql
ALTER TABLE issue_statuses ADD UNIQUE (project_id, id);

ALTER TABLE sprints ADD UNIQUE (project_id, id);

ALTER TABLE issues ADD UNIQUE (project_id, id);

ALTER TABLE issues
    ADD CONSTRAINT issue_status_scope FOREIGN KEY (project_id, status_id)
        REFERENCES issue_statuses (project_id, id),
    ADD CONSTRAINT issue_sprint_scope FOREIGN KEY (project_id, sprint_id)
        REFERENCES sprints (project_id, id) ON DELETE SET NULL (sprint_id),
    ADD CONSTRAINT issue_parent_scope FOREIGN KEY (project_id, parent_issue_id)
        REFERENCES issues (project_id, id) ON DELETE SET NULL (parent_issue_id);

CREATE INDEX IF NOT EXISTS issues_open_deadlines ON issues (project_id, due_date, id);

ALTER TABLE users ADD COLUMN IF NOT EXISTS login_window DATETIME(6),
                  ADD COLUMN IF NOT EXISTS login_attempts integer NOT NULL DEFAULT 0;

-- Migration: 20261124000000_configuration.sql
CREATE TABLE IF NOT EXISTS personal_preferences (
    user_id CHAR(36) PRIMARY KEY REFERENCES users ON DELETE CASCADE,
    timezone TEXT NOT NULL DEFAULT (''),
    language TEXT NOT NULL DEFAULT (''),
    notify TINYINT(1) NOT NULL DEFAULT 1
)
  ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;

CREATE TABLE IF NOT EXISTS configuration_revisions (
    workspace_id CHAR(36) NOT NULL REFERENCES workspaces ON DELETE CASCADE,
    revision bigint NOT NULL,
    configuration JSON NOT NULL,
    author_id CHAR(36) REFERENCES users ON DELETE SET NULL,
    created_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6),
    PRIMARY KEY(workspace_id, revision)
)
  ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;

ALTER TABLE issues ADD COLUMN IF NOT EXISTS custom_values JSON NOT NULL DEFAULT '{}';

ALTER TABLE projects ADD COLUMN IF NOT EXISTS sprint_enabled TINYINT(1) NOT NULL DEFAULT 1;

ALTER TABLE projects ADD COLUMN IF NOT EXISTS workflow_revision bigint NOT NULL DEFAULT 0;

ALTER TABLE projects ADD COLUMN IF NOT EXISTS transitions JSON NOT NULL DEFAULT '[]';

CREATE TABLE IF NOT EXISTS integration_settings (
    workspace_id CHAR(36) PRIMARY KEY REFERENCES workspaces ON DELETE CASCADE,
    events JSON NOT NULL DEFAULT '{}',
    destination TEXT NOT NULL DEFAULT (''),
    token_hash VARCHAR(255),
    notify_assignee TINYINT(1) NOT NULL DEFAULT 0
)
  ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;

CREATE TABLE IF NOT EXISTS integration_events (
    id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    workspace_id CHAR(36) NOT NULL REFERENCES workspaces ON DELETE CASCADE,
    issue_id CHAR(36) NOT NULL REFERENCES issues ON DELETE CASCADE,
    event text NOT NULL, payload JSON NOT NULL, destination text NOT NULL,
    attempts integer NOT NULL DEFAULT 0, next_attempt DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6),
    delivered TINYINT(1) NOT NULL DEFAULT 0, created_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6),
    due_key date
)
  ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;

CREATE INDEX IF NOT EXISTS integration_due_once ON integration_events (issue_id,due_key);

CREATE INDEX IF NOT EXISTS integration_feed ON integration_events(workspace_id,id);

CREATE INDEX IF NOT EXISTS integration_pending ON integration_events(next_attempt,id);

ALTER TABLE projects ADD COLUMN IF NOT EXISTS form_overrides JSON NOT NULL DEFAULT '{}';

-- Migration: 20261125000000_issue_history.sql
CREATE TABLE IF NOT EXISTS issue_history (
    seq bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    project_id CHAR(36) NOT NULL REFERENCES projects ON DELETE CASCADE,
    issue_id CHAR(36) NOT NULL,
    sprint_id CHAR(36),
    category text NOT NULL,
    archived TINYINT(1) NOT NULL,
    observed_at DATETIME(6) NOT NULL DEFAULT clock_timestamp(),
    baseline TINYINT(1) NOT NULL DEFAULT 0
)
  ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;

CREATE INDEX IF NOT EXISTS issue_history_lookup ON issue_history(project_id,issue_id,observed_at DESC,seq DESC);

-- Migration: 20261126000000_performance_indexes.sql
CREATE INDEX IF NOT EXISTS idx_issue_labels_label_id ON issue_labels(label_id);

CREATE INDEX IF NOT EXISTS idx_issues_status_id ON issues(status_id);

CREATE INDEX IF NOT EXISTS idx_issue_history_project_observed ON issue_history(project_id, observed_at);

CREATE INDEX IF NOT EXISTS idx_activity_logs_entity_created ON activity_logs(workspace_id, entity_type, entity_id, created_at DESC);

-- Migration: 20261126010000_sync_external_id.sql
ALTER TABLE issues ADD COLUMN IF NOT EXISTS external_id VARCHAR(128);

CREATE INDEX IF NOT EXISTS idx_issues_project_external_id
  ON issues(project_id, external_id);

-- Migration: 20261126020000_email_settings.sql
CREATE TABLE IF NOT EXISTS workspace_email_settings (
    workspace_id CHAR(36) PRIMARY KEY REFERENCES workspaces(id) ON DELETE CASCADE,
    enabled TINYINT(1) NOT NULL DEFAULT 0,
    provider VARCHAR(32) NOT NULL DEFAULT 'resend',
    from_email TEXT NOT NULL DEFAULT (''),
    from_name TEXT NOT NULL DEFAULT 'Kanbrix',
    reply_to TEXT,
    api_url TEXT,
    domain TEXT,
    api_key TEXT,
    send_invites TINYINT(1) NOT NULL DEFAULT 1,
    send_notifications TINYINT(1) NOT NULL DEFAULT 1,
    updated_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6)
)
  ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;

-- Migration: 20261126030000_jira_features.sql
ALTER TABLE issues ADD COLUMN IF NOT EXISTS story_points INTEGER;

CREATE INDEX IF NOT EXISTS idx_issues_parent_issue_id ON issues(parent_issue_id);

ALTER TABLE issue_statuses ADD COLUMN IF NOT EXISTS wip_limit INTEGER;

CREATE TABLE IF NOT EXISTS issue_links (
    id CHAR(36) PRIMARY KEY DEFAULT (UUID()),
    source_issue_id CHAR(36) NOT NULL REFERENCES issues(id) ON DELETE CASCADE,
    target_issue_id CHAR(36) NOT NULL REFERENCES issues(id) ON DELETE CASCADE,
    link_type VARCHAR(32) NOT NULL CHECK (link_type IN ('blocks', 'is_blocked_by', 'relates_to', 'duplicates')),
    created_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6),
    UNIQUE (source_issue_id, target_issue_id, link_type)
)
  ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;

CREATE INDEX IF NOT EXISTS idx_issue_links_source ON issue_links(source_issue_id);

CREATE INDEX IF NOT EXISTS idx_issue_links_target ON issue_links(target_issue_id);

CREATE TABLE IF NOT EXISTS project_saved_filters (
    id CHAR(36) PRIMARY KEY DEFAULT (UUID()),
    project_id CHAR(36) NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    user_id CHAR(36) NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    name VARCHAR(80) NOT NULL,
    query_params JSON NOT NULL DEFAULT ('{}'),
    created_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6)
)
  ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;

CREATE INDEX IF NOT EXISTS idx_saved_filters_project ON project_saved_filters(project_id, user_id);

-- Migration: 20261126040000_project_labels.sql
CREATE TABLE IF NOT EXISTS project_labels (
    project_id CHAR(36) NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    label_id CHAR(36) NOT NULL REFERENCES labels(id) ON DELETE CASCADE,
    PRIMARY KEY (project_id, label_id)
)
  ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;

-- Migration: 20261126050000_git_transitions.sql
ALTER TABLE projects
    ADD COLUMN IF NOT EXISTS git_opened_status CHAR(36) REFERENCES issue_statuses(id) ON DELETE SET NULL,
    ADD COLUMN IF NOT EXISTS git_merged_status CHAR(36) REFERENCES issue_statuses(id) ON DELETE SET NULL;

-- Migration: 20261126060000_pending_workspace_invitations.sql
CREATE INDEX IF NOT EXISTS idx_workspace_invitations_pending_email
    ON workspace_invitations (workspace_id, email);

-- Migration: 20261126070000_jira_allowed_origins.sql
ALTER TABLE integration_settings
    ADD COLUMN IF NOT EXISTS jira_allowed_origins JSON NOT NULL DEFAULT '{}';

-- Migration: 20261201000000_system_backups.sql
CREATE TABLE IF NOT EXISTS system_backup_settings (
    id TINYINT(1) PRIMARY KEY DEFAULT 1 CHECK (id),
    enabled TINYINT(1) NOT NULL DEFAULT 0,
    interval_hours INTEGER NOT NULL DEFAULT 24
        CHECK (interval_hours IN (6, 12, 24, 168)),
    retention_count INTEGER NOT NULL DEFAULT 7
        CHECK (retention_count BETWEEN 1 AND 30),
    next_run_at DATETIME(6),
    updated_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6),
    updated_by CHAR(36) REFERENCES users(id) ON DELETE SET NULL
)
  ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;

CREATE TABLE IF NOT EXISTS system_backups (
    id CHAR(36) PRIMARY KEY,
    created_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6),
    finished_at DATETIME(6),
    created_by CHAR(36) REFERENCES users(id) ON DELETE SET NULL,
    trigger VARCHAR(255) NOT NULL CHECK (trigger IN ('manual', 'scheduled')),
    status TEXT NOT NULL CHECK (status IN ('running', 'ready', 'failed')),
    filename TEXT,
    size_bytes BIGINT,
    error TEXT,
    storage_key TEXT
)
  ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;

CREATE INDEX IF NOT EXISTS system_backups_created_at_idx
    ON system_backups (created_at DESC);

-- Migration: 20261201010000_project_theme_color.sql
ALTER TABLE projects
    ADD COLUMN IF NOT EXISTS theme_color VARCHAR(7);

-- Migration: 20261201020000_workspace_avatar.sql
ALTER TABLE workspaces
    ADD COLUMN IF NOT EXISTS avatar_url TEXT;

-- Migration: 20261201030000_workspace_invitation_notifications.sql
ALTER TABLE workspace_invitations
    ADD COLUMN IF NOT EXISTS declined_at DATETIME(6);

CREATE INDEX IF NOT EXISTS idx_workspace_invitations_pending_email
    ON workspace_invitations (workspace_id, email);

-- Migration: 20261201040000_workflow_categories.sql
ALTER TABLE issue_statuses
    MODIFY COLUMN category VARCHAR(64);

-- Migration: 20261201050000_project_docs.sql
CREATE TABLE IF NOT EXISTS project_docs (
    id CHAR(36) PRIMARY KEY DEFAULT (UUID()),
    project_id CHAR(36) NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    parent_id CHAR(36) REFERENCES project_docs(id) ON DELETE SET NULL,
    title VARCHAR(255) NOT NULL,
    content TEXT NOT NULL DEFAULT (''),
    position DOUBLE NOT NULL DEFAULT 0,
    created_by CHAR(36) REFERENCES users(id) ON DELETE SET NULL,
    updated_by CHAR(36) REFERENCES users(id) ON DELETE SET NULL,
    created_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6),
    updated_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6)
)
  ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;

CREATE INDEX IF NOT EXISTS idx_project_docs_project_id
    ON project_docs(project_id, position, updated_at DESC);

-- Migration: 20261201060000_project_doc_versions.sql
CREATE TABLE IF NOT EXISTS project_doc_versions (
    id CHAR(36) PRIMARY KEY DEFAULT (UUID()),
    doc_id CHAR(36) NOT NULL REFERENCES project_docs(id) ON DELETE CASCADE,
    project_id CHAR(36) NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    version_number INT NOT NULL,
    title VARCHAR(255) NOT NULL,
    content TEXT NOT NULL DEFAULT (''),
    created_by CHAR(36) REFERENCES users(id) ON DELETE SET NULL,
    created_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6)
)
  ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;

CREATE INDEX IF NOT EXISTS idx_project_doc_versions_doc_id
    ON project_doc_versions(doc_id, version_number DESC);

-- Migration: 20261201070000_ticket_tools.sql
CREATE INDEX IF NOT EXISTS integration_events_ticket_history ON integration_events (workspace_id, issue_id, id DESC);

CREATE TABLE IF NOT EXISTS issue_time_estimates (
    issue_id CHAR(36) PRIMARY KEY REFERENCES issues(id) ON DELETE CASCADE,
    original_minutes INTEGER NOT NULL CHECK (original_minutes >= 0)
)
  ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;

CREATE TABLE IF NOT EXISTS issue_time_entries (
    id BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    issue_id CHAR(36) NOT NULL REFERENCES issues(id) ON DELETE CASCADE,
    user_id CHAR(36) REFERENCES users(id) ON DELETE SET NULL,
    started_at DATETIME(6) NOT NULL DEFAULT clock_timestamp(),
    stopped_at DATETIME(6),
    CHECK (stopped_at >= started_at)
)
  ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;

CREATE INDEX IF NOT EXISTS issue_time_one_active_per_user ON issue_time_entries (user_id);

CREATE INDEX IF NOT EXISTS issue_time_entries_issue ON issue_time_entries (issue_id);

-- Migration: 20261201090000_claim_workspace_invitations.sql
ALTER TABLE workspace_invitations
    ADD COLUMN IF NOT EXISTS claimed_by CHAR(36) REFERENCES users(id) ON DELETE SET NULL;

-- Migration: 20261201100000_scope_imported_issue_ids.sql
ALTER TABLE issues ADD COLUMN IF NOT EXISTS external_source VARCHAR(255)
    CHECK (external_source IS NULL OR octet_length(external_source) BETWEEN 1 AND 1024);

-- Migration: 20261201120000_user_personal_access_tokens.sql
CREATE TABLE IF NOT EXISTS personal_access_tokens (
    id CHAR(36) PRIMARY KEY DEFAULT (UUID()),
    user_id CHAR(36) NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    name VARCHAR(100) NOT NULL,
    token_hash VARCHAR(64) UNIQUE NOT NULL,
    token_prefix VARCHAR(32) NOT NULL,
    created_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6),
    revoked_at DATETIME(6),
    last_used_at DATETIME(6)
)
  ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;

CREATE INDEX IF NOT EXISTS idx_personal_access_tokens_user
    ON personal_access_tokens(user_id);

CREATE INDEX IF NOT EXISTS idx_personal_access_tokens_hash
    ON personal_access_tokens(token_hash);

-- Migration: 20261201140000_project_boards.sql
CREATE TABLE IF NOT EXISTS project_boards (
    id CHAR(36) PRIMARY KEY DEFAULT (UUID()),
    project_id CHAR(36) NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    name VARCHAR(120) NOT NULL,
    description TEXT,
    position DOUBLE NOT NULL DEFAULT 1000,
    filter_params JSON NOT NULL DEFAULT ('{}'),
    is_default TINYINT(1) NOT NULL DEFAULT 0,
    created_by CHAR(36) REFERENCES users(id) ON DELETE SET NULL,
    created_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6),
    updated_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6)
)
  ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;

CREATE INDEX IF NOT EXISTS idx_project_boards_project_position
    ON project_boards(project_id, position);

CREATE INDEX IF NOT EXISTS idx_project_boards_one_default
    ON project_boards(project_id);

-- Migration: 20261201150000_auth_sessions_pat_reset.sql
CREATE TABLE IF NOT EXISTS password_reset_tokens (
    id CHAR(36) PRIMARY KEY DEFAULT (UUID()),
    user_id CHAR(36) NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    token_hash VARCHAR(64) NOT NULL UNIQUE,
    expires_at DATETIME(6) NOT NULL,
    used_at DATETIME(6),
    created_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6)
)
  ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;

CREATE INDEX IF NOT EXISTS idx_password_reset_tokens_user
    ON password_reset_tokens(user_id);

ALTER TABLE sessions
    ADD COLUMN IF NOT EXISTS user_agent TEXT,
    ADD COLUMN IF NOT EXISTS ip_address TEXT;

ALTER TABLE personal_access_tokens
    ADD COLUMN IF NOT EXISTS expires_at DATETIME(6),
    ADD COLUMN IF NOT EXISTS scopes JSON NOT NULL DEFAULT ('["read","write"]');

-- Migration: 20261201160000_webhook_destinations_automations.sql
CREATE TABLE IF NOT EXISTS workspace_webhook_destinations (
    id CHAR(36) PRIMARY KEY DEFAULT (UUID()),
    workspace_id CHAR(36) NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
    name VARCHAR(255) NOT NULL CHECK (length(name) BETWEEN 1 AND 64),
    url text NOT NULL CHECK (length(url) <= 2048),
    bearer_token text,
    enabled TINYINT(1) NOT NULL DEFAULT 1,
    created_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6),
    UNIQUE (workspace_id, name)
)
  ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;

CREATE TABLE IF NOT EXISTS workspace_automation_rules (
    id CHAR(36) PRIMARY KEY DEFAULT (UUID()),
    workspace_id CHAR(36) NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
    name VARCHAR(255) NOT NULL CHECK (length(name) BETWEEN 1 AND 100),
    enabled TINYINT(1) NOT NULL DEFAULT 1,
    trigger VARCHAR(255) NOT NULL CHECK (trigger IN ('issue.created', 'issue.status_changed')),
    action_type text NOT NULL CHECK (action_type IN ('webhook', 'set_status')),
    action_config JSON NOT NULL DEFAULT '{}',
    created_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6)
)
  ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;

CREATE INDEX IF NOT EXISTS workspace_automation_rules_lookup
    ON workspace_automation_rules (workspace_id, trigger);

ALTER TABLE integration_events ADD COLUMN IF NOT EXISTS delivered_to JSON NOT NULL DEFAULT '{}';

CREATE INDEX IF NOT EXISTS integration_pending ON integration_events (next_attempt, id);

CREATE TABLE IF NOT EXISTS automation_events (
    id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    workspace_id CHAR(36) NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
    issue_id CHAR(36) NOT NULL REFERENCES issues(id) ON DELETE CASCADE,
    trigger VARCHAR(255) NOT NULL,
    from_status_id CHAR(36),
    to_status_id CHAR(36),
    depth integer NOT NULL DEFAULT 0,
    created_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6)
)
  ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;

-- Migration: 20261201170000_oidc_sso.sql
CREATE TABLE IF NOT EXISTS oidc_login_states (
    state_hash VARCHAR(64) PRIMARY KEY,
    nonce VARCHAR(128) NOT NULL,
    code_verifier VARCHAR(128) NOT NULL,
    expires_at DATETIME(6) NOT NULL,
    created_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6)
)
  ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;

CREATE INDEX IF NOT EXISTS idx_oidc_login_states_expires
    ON oidc_login_states(expires_at);

CREATE TABLE IF NOT EXISTS oidc_identities (
    id CHAR(36) PRIMARY KEY DEFAULT (UUID()),
    user_id CHAR(36) NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    issuer VARCHAR(255) NOT NULL,
    subject VARCHAR(255) NOT NULL,
    created_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6),
    UNIQUE (issuer, subject)
)
  ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;

CREATE INDEX IF NOT EXISTS idx_oidc_identities_user ON oidc_identities(user_id);

-- Migration: 20261202010000_features_pack.sql
CREATE TABLE IF NOT EXISTS project_releases (
    id CHAR(36) PRIMARY KEY DEFAULT (UUID()),
    project_id CHAR(36) NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    name VARCHAR(120) NOT NULL,
    description TEXT,
    status VARCHAR(20) NOT NULL DEFAULT 'unreleased'
        CHECK (status IN ('unreleased', 'released', 'archived')),
    start_date DATETIME(6),
    release_date DATETIME(6),
    released_at DATETIME(6),
    created_by CHAR(36) REFERENCES users(id) ON DELETE SET NULL,
    created_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6),
    updated_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6),
    UNIQUE (project_id, name)
)
  ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;

CREATE INDEX IF NOT EXISTS idx_project_releases_project
    ON project_releases (project_id, release_date ASC , created_at DESC);

ALTER TABLE issues
    ADD COLUMN IF NOT EXISTS release_id CHAR(36) REFERENCES project_releases(id) ON DELETE SET NULL;

CREATE INDEX IF NOT EXISTS idx_issues_release_id
    ON issues (release_id);

CREATE TABLE IF NOT EXISTS project_issue_templates (
    id CHAR(36) PRIMARY KEY DEFAULT (UUID()),
    project_id CHAR(36) NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    name VARCHAR(120) NOT NULL,
    description TEXT,
    issue_type VARCHAR(30) NOT NULL DEFAULT 'Task',
    priority VARCHAR(30) NOT NULL DEFAULT 'Medium',
    default_title VARCHAR(255) NOT NULL DEFAULT '',
    default_description TEXT NOT NULL DEFAULT (''),
    created_by CHAR(36) REFERENCES users(id) ON DELETE SET NULL,
    created_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6),
    updated_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6),
    UNIQUE (project_id, name)
)
  ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;

CREATE INDEX IF NOT EXISTS idx_project_issue_templates_project
    ON project_issue_templates (project_id, name);

ALTER TABLE workspace_automation_rules
    ADD COLUMN IF NOT EXISTS conditions JSON NOT NULL DEFAULT ('{}');

CREATE TABLE IF NOT EXISTS automation_executions (
    id BIGINT AUTO_INCREMENT PRIMARY KEY,
    workspace_id CHAR(36) NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
    rule_id CHAR(36) REFERENCES workspace_automation_rules(id) ON DELETE SET NULL,
    rule_name VARCHAR(120) NOT NULL,
    issue_id CHAR(36) REFERENCES issues(id) ON DELETE SET NULL,
    trigger VARCHAR(64) NOT NULL,
    action_type VARCHAR(64) NOT NULL,
    status VARCHAR(24) NOT NULL,
    message TEXT,
    created_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6)
)
  ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;

CREATE INDEX IF NOT EXISTS idx_automation_executions_workspace
    ON automation_executions (workspace_id, created_at DESC, id DESC);

ALTER TABLE users
    ADD COLUMN IF NOT EXISTS totp_secret TEXT,
    ADD COLUMN IF NOT EXISTS totp_enabled TINYINT(1) NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS totp_recovery_hashes JSON NOT NULL DEFAULT '{}';

-- Migration: 20261202020000_jira_parity.sql
CREATE TABLE IF NOT EXISTS project_components (
    id CHAR(36) PRIMARY KEY DEFAULT (UUID()),
    project_id CHAR(36) NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    name VARCHAR(120) NOT NULL,
    description TEXT,
    lead_user_id CHAR(36) REFERENCES users(id) ON DELETE SET NULL,
    created_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6),
    updated_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6),
    UNIQUE (project_id, name)
)
  ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;

CREATE INDEX IF NOT EXISTS idx_project_components_project
    ON project_components (project_id, name);

ALTER TABLE issues
    ADD COLUMN IF NOT EXISTS component_id CHAR(36) REFERENCES project_components(id) ON DELETE SET NULL,
    ADD COLUMN IF NOT EXISTS resolution VARCHAR(40),
    ADD COLUMN IF NOT EXISTS start_date DATETIME(6),
    ADD COLUMN IF NOT EXISTS security_level VARCHAR(32) NOT NULL DEFAULT 'workspace';

CREATE INDEX IF NOT EXISTS idx_issues_component_id
    ON issues (component_id);

CREATE TABLE IF NOT EXISTS issue_watchers (
    issue_id CHAR(36) NOT NULL REFERENCES issues(id) ON DELETE CASCADE,
    user_id CHAR(36) NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    created_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6),
    PRIMARY KEY (issue_id, user_id)
)
  ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;

CREATE TABLE IF NOT EXISTS issue_votes (
    issue_id CHAR(36) NOT NULL REFERENCES issues(id) ON DELETE CASCADE,
    user_id CHAR(36) NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    created_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6),
    PRIMARY KEY (issue_id, user_id)
)
  ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;

CREATE TABLE IF NOT EXISTS issue_key_redirects (
    id CHAR(36) PRIMARY KEY DEFAULT (UUID()),
    workspace_id CHAR(36) NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
    old_key VARCHAR(40) NOT NULL,
    issue_id CHAR(36) NOT NULL REFERENCES issues(id) ON DELETE CASCADE,
    created_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6),
    UNIQUE (workspace_id, old_key)
)
  ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;

CREATE TABLE IF NOT EXISTS project_intake_forms (
    id CHAR(36) PRIMARY KEY DEFAULT (UUID()),
    project_id CHAR(36) NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    slug VARCHAR(80) NOT NULL UNIQUE,
    title VARCHAR(160) NOT NULL,
    description TEXT,
    default_status_id CHAR(36) REFERENCES issue_statuses(id) ON DELETE SET NULL,
    default_type VARCHAR(30) NOT NULL DEFAULT 'Task',
    default_priority VARCHAR(30) NOT NULL DEFAULT 'Medium',
    is_public TINYINT(1) NOT NULL DEFAULT 1,
    enabled TINYINT(1) NOT NULL DEFAULT 1,
    created_by CHAR(36) REFERENCES users(id) ON DELETE SET NULL,
    created_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6),
    updated_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6)
)
  ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;

CREATE INDEX IF NOT EXISTS idx_project_intake_forms_project
    ON project_intake_forms (project_id, created_at DESC);

ALTER TABLE project_boards
    ADD COLUMN IF NOT EXISTS card_fields JSON NOT NULL DEFAULT ('[]'),
    ADD COLUMN IF NOT EXISTS card_density VARCHAR(16) NOT NULL DEFAULT 'comfortable',
    ADD COLUMN IF NOT EXISTS project_ids CHAR(36)[] NOT NULL DEFAULT '{}';

ALTER TABLE projects
    ADD COLUMN IF NOT EXISTS allow_parallel_sprints TINYINT(1) NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS workflow_rules JSON NOT NULL DEFAULT ('[]');

ALTER TABLE workspace_automation_rules
    ADD COLUMN IF NOT EXISTS schedule_interval_minutes INTEGER,
    ADD COLUMN IF NOT EXISTS last_run_at DATETIME(6);

-- Migration: 20261202030000_cloud_backup_targets.sql
ALTER TABLE system_backup_settings
    ADD COLUMN IF NOT EXISTS cloud_provider TEXT NOT NULL DEFAULT 'none',
    ADD COLUMN IF NOT EXISTS cloud_folder TEXT NOT NULL DEFAULT 'Kanbrix Backups',
    ADD COLUMN IF NOT EXISTS cloud_access_token TEXT;

ALTER TABLE system_backups
    ADD COLUMN IF NOT EXISTS cloud_provider TEXT,
    ADD COLUMN IF NOT EXISTS cloud_status TEXT,
    ADD COLUMN IF NOT EXISTS cloud_remote_id TEXT,
    ADD COLUMN IF NOT EXISTS cloud_web_url TEXT,
    ADD COLUMN IF NOT EXISTS cloud_error TEXT;

-- Migration: 20261202040000_oauth_mcp_provider.sql
CREATE TABLE IF NOT EXISTS oauth_clients (
    id CHAR(36) PRIMARY KEY DEFAULT (UUID()),
    client_id VARCHAR(255) NOT NULL UNIQUE,
    client_secret_hash TEXT,
    client_name TEXT NOT NULL,
    client_uri TEXT,
    redirect_uris JSON NOT NULL,
    grant_types JSON NOT NULL DEFAULT ('["authorization_code","refresh_token"]'),
    response_types JSON NOT NULL DEFAULT ('["code"]'),
    token_endpoint_auth_method TEXT NOT NULL DEFAULT 'none',
    scope TEXT NOT NULL DEFAULT 'kanbrix.read kanbrix.write',
    created_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6)
)
  ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;

CREATE TABLE IF NOT EXISTS oauth_authorization_codes (
    id CHAR(36) PRIMARY KEY DEFAULT (UUID()),
    code_hash VARCHAR(255) NOT NULL UNIQUE,
    client_id VARCHAR(255) NOT NULL REFERENCES oauth_clients(client_id) ON DELETE CASCADE,
    user_id CHAR(36) NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    redirect_uri TEXT NOT NULL,
    scopes JSON NOT NULL,
    resource TEXT,
    code_challenge TEXT NOT NULL,
    code_challenge_method TEXT NOT NULL DEFAULT 'S256',
    expires_at DATETIME(6) NOT NULL,
    used_at DATETIME(6),
    created_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6)
)
  ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;

CREATE INDEX IF NOT EXISTS idx_oauth_auth_codes_client_user
    ON oauth_authorization_codes (client_id, user_id);

CREATE INDEX IF NOT EXISTS idx_oauth_auth_codes_expires_at
    ON oauth_authorization_codes (expires_at);

CREATE TABLE IF NOT EXISTS oauth_access_tokens (
    id CHAR(36) PRIMARY KEY DEFAULT (UUID()),
    token_hash VARCHAR(255) NOT NULL UNIQUE,
    client_id VARCHAR(255) NOT NULL REFERENCES oauth_clients(client_id) ON DELETE CASCADE,
    user_id CHAR(36) NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    scopes JSON NOT NULL,
    resource TEXT,
    expires_at DATETIME(6) NOT NULL,
    revoked_at DATETIME(6),
    last_used_at DATETIME(6),
    created_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6)
)
  ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;

CREATE INDEX IF NOT EXISTS idx_oauth_access_tokens_user_active
    ON oauth_access_tokens (user_id, client_id);

CREATE INDEX IF NOT EXISTS idx_oauth_access_tokens_expires_at
    ON oauth_access_tokens (expires_at);

CREATE TABLE IF NOT EXISTS oauth_refresh_tokens (
    id CHAR(36) PRIMARY KEY DEFAULT (UUID()),
    token_hash VARCHAR(255) NOT NULL UNIQUE,
    access_token_id CHAR(36) REFERENCES oauth_access_tokens(id) ON DELETE SET NULL,
    client_id VARCHAR(255) NOT NULL REFERENCES oauth_clients(client_id) ON DELETE CASCADE,
    user_id CHAR(36) NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    scopes JSON NOT NULL,
    resource TEXT,
    expires_at DATETIME(6) NOT NULL,
    revoked_at DATETIME(6),
    created_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6)
)
  ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;

CREATE INDEX IF NOT EXISTS idx_oauth_refresh_tokens_user_active
    ON oauth_refresh_tokens (user_id, client_id);

CREATE INDEX IF NOT EXISTS idx_oauth_refresh_tokens_expires_at
    ON oauth_refresh_tokens (expires_at);

-- Migration: 20261207000000_issue_board_id.sql
ALTER TABLE issues
    ADD COLUMN IF NOT EXISTS board_id CHAR(36) REFERENCES project_boards(id) ON DELETE SET NULL;

CREATE INDEX IF NOT EXISTS idx_issues_project_board_status
    ON issues (project_id, board_id, status_id, position);

-- Migration: 20261207010000_issue_assignees.sql
CREATE TABLE IF NOT EXISTS issue_assignees (
    issue_id CHAR(36) NOT NULL REFERENCES issues(id) ON DELETE CASCADE,
    user_id CHAR(36) NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    position INTEGER NOT NULL DEFAULT 0,
    assigned_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6),
    PRIMARY KEY (issue_id, user_id)
)
  ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;

CREATE INDEX IF NOT EXISTS idx_issue_assignees_user
    ON issue_assignees (user_id, issue_id);

-- Migration: 20261207020000_issue_flag.sql
ALTER TABLE issues
    ADD COLUMN IF NOT EXISTS flagged TINYINT(1) NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS flag_reason TEXT;

CREATE INDEX IF NOT EXISTS idx_issues_project_flagged
    ON issues (project_id);

-- Migration: 20261207030000_workspace_ai_bot.sql
CREATE TABLE IF NOT EXISTS workspace_ai_bot_settings (
    workspace_id CHAR(36) PRIMARY KEY REFERENCES workspaces(id) ON DELETE CASCADE,
    enabled TINYINT(1) NOT NULL DEFAULT 0,
    provider VARCHAR(40) NOT NULL DEFAULT 'openai',
    bot_name VARCHAR(80) NOT NULL DEFAULT 'Kanbrix AI',
    bot_handle VARCHAR(40) NOT NULL DEFAULT 'bot',
    api_base_url TEXT NOT NULL DEFAULT 'https://api.openai.com/v1',
    model VARCHAR(120) NOT NULL DEFAULT 'gpt-4o-mini',
    api_key TEXT,
    system_prompt TEXT,
    auto_reply_mentions TINYINT(1) NOT NULL DEFAULT 1,
    updated_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6)
)
  ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;

-- Migration: 20261207040000_project_doc_sharing_and_comments.sql
ALTER TABLE project_docs
    ADD COLUMN IF NOT EXISTS share_enabled TINYINT(1) NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS share_token VARCHAR(64),
    ADD COLUMN IF NOT EXISTS share_access VARCHAR(16) NOT NULL DEFAULT 'view'
        CHECK (share_access IN ('view', 'comment', 'edit')),
    ADD COLUMN IF NOT EXISTS updated_by_guest_name VARCHAR(120);

CREATE INDEX IF NOT EXISTS idx_project_docs_share_token
    ON project_docs(share_token);

ALTER TABLE project_doc_versions
    ADD COLUMN IF NOT EXISTS created_by_guest_name VARCHAR(120);

CREATE TABLE IF NOT EXISTS project_doc_comments (
    id CHAR(36) PRIMARY KEY DEFAULT (UUID()),
    doc_id CHAR(36) NOT NULL REFERENCES project_docs(id) ON DELETE CASCADE,
    project_id CHAR(36) NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    author_user_id CHAR(36) REFERENCES users(id) ON DELETE SET NULL,
    author_name VARCHAR(120) NOT NULL,
    quote TEXT,
    body TEXT NOT NULL,
    resolved TINYINT(1) NOT NULL DEFAULT 0,
    resolved_by CHAR(36) REFERENCES users(id) ON DELETE SET NULL,
    resolved_at DATETIME(6),
    created_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6)
)
  ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;

CREATE INDEX IF NOT EXISTS idx_project_doc_comments_doc
    ON project_doc_comments(doc_id, created_at ASC);

-- Migration: 20261207050000_public_roadmap_voting.sql
ALTER TABLE projects
    ADD COLUMN IF NOT EXISTS roadmap_enabled TINYINT(1) NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS roadmap_slug VARCHAR(120),
    ADD COLUMN IF NOT EXISTS roadmap_title VARCHAR(200),
    ADD COLUMN IF NOT EXISTS roadmap_description TEXT;

CREATE INDEX IF NOT EXISTS idx_projects_roadmap_slug
    ON projects(roadmap_slug);

CREATE TABLE IF NOT EXISTS issue_public_votes (
    id CHAR(36) PRIMARY KEY DEFAULT (UUID()),
    issue_id CHAR(36) NOT NULL REFERENCES issues(id) ON DELETE CASCADE,
    project_id CHAR(36) NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    voter_key VARCHAR(128) NOT NULL,
    created_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6),
    UNIQUE (issue_id, voter_key)
)
  ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;

CREATE INDEX IF NOT EXISTS idx_issue_public_votes_project
    ON issue_public_votes(project_id, issue_id);

-- Migration: 20261207060000_private_projects.sql
ALTER TABLE projects
    ADD COLUMN IF NOT EXISTS is_private TINYINT(1) NOT NULL DEFAULT 0;

-- Migration: 20261207070000_sla_and_recurring_issues.sql
CREATE TABLE IF NOT EXISTS project_sla_policies (
    id CHAR(36) PRIMARY KEY DEFAULT (UUID()),
    project_id CHAR(36) NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    priority VARCHAR(32) NOT NULL CHECK (priority IN ('Lowest', 'Low', 'Medium', 'High', 'Urgent')),
    first_response_minutes INTEGER NOT NULL CHECK (first_response_minutes > 0),
    resolution_minutes INTEGER NOT NULL CHECK (resolution_minutes > 0),
    enabled TINYINT(1) NOT NULL DEFAULT 1,
    updated_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6),
    UNIQUE (project_id, priority)
)
  ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;

CREATE INDEX IF NOT EXISTS idx_project_sla_policies_project
    ON project_sla_policies(project_id);

CREATE TABLE IF NOT EXISTS recurring_issues (
    id CHAR(36) PRIMARY KEY DEFAULT (UUID()),
    project_id CHAR(36) NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    status_id CHAR(36) NOT NULL REFERENCES issue_statuses(id) ON DELETE CASCADE,
    title VARCHAR(255) NOT NULL,
    description TEXT,
    issue_type VARCHAR(32) NOT NULL DEFAULT 'Task',
    priority VARCHAR(32) NOT NULL DEFAULT 'Medium',
    assignee_id CHAR(36) REFERENCES users(id) ON DELETE SET NULL,
    cadence VARCHAR(16) NOT NULL CHECK (cadence IN ('daily', 'weekly', 'monthly')),
    next_run_at DATETIME(6) NOT NULL,
    last_run_at DATETIME(6),
    enabled TINYINT(1) NOT NULL DEFAULT 1,
    created_by CHAR(36) REFERENCES users(id) ON DELETE SET NULL,
    created_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6),
    updated_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6)
)
  ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;

CREATE INDEX IF NOT EXISTS idx_recurring_issues_due
    ON recurring_issues(enabled, next_run_at);

-- Migration: 20261208000000_project_inbound_email.sql
ALTER TABLE projects
    ADD COLUMN IF NOT EXISTS inbound_email_enabled TINYINT(1) NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS inbound_email_token VARCHAR(64);

CREATE INDEX IF NOT EXISTS idx_projects_inbound_email_token
    ON projects(inbound_email_token);

-- Migration: 20261208010000_query_performance_indexes.sql
CREATE INDEX IF NOT EXISTS idx_projects_workspace_active
    ON projects(workspace_id, created_at ASC);

CREATE INDEX IF NOT EXISTS idx_project_members_user_project
    ON project_members(user_id, project_id);

-- Migration: 20261208020000_forge_phase1_dev_hub.sql
CREATE TABLE IF NOT EXISTS workspace_teams (
    id CHAR(36) PRIMARY KEY DEFAULT (UUID()),
    workspace_id CHAR(36) NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
    name VARCHAR(120) NOT NULL,
    slug VARCHAR(120) NOT NULL,
    description TEXT,
    permission VARCHAR(16) NOT NULL DEFAULT 'write' CHECK (permission IN ('read', 'write', 'admin')),
    created_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6),
    updated_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6),
    UNIQUE (workspace_id, slug)
)
  ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;

CREATE INDEX IF NOT EXISTS idx_workspace_teams_workspace
    ON workspace_teams(workspace_id, name);

CREATE TABLE IF NOT EXISTS workspace_team_members (
    team_id CHAR(36) NOT NULL REFERENCES workspace_teams(id) ON DELETE CASCADE,
    user_id CHAR(36) NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    added_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6),
    PRIMARY KEY (team_id, user_id)
)
  ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;

CREATE INDEX IF NOT EXISTS idx_workspace_team_members_user
    ON workspace_team_members(user_id);

CREATE TABLE IF NOT EXISTS project_team_permissions (
    project_id CHAR(36) NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    team_id CHAR(36) NOT NULL REFERENCES workspace_teams(id) ON DELETE CASCADE,
    permission VARCHAR(16) NOT NULL DEFAULT 'write' CHECK (permission IN ('read', 'write', 'admin')),
    PRIMARY KEY (project_id, team_id)
)
  ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;

CREATE TABLE IF NOT EXISTS project_milestones (
    id CHAR(36) PRIMARY KEY DEFAULT (UUID()),
    project_id CHAR(36) NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    title VARCHAR(180) NOT NULL,
    description TEXT,
    due_date DATETIME(6),
    state VARCHAR(16) NOT NULL DEFAULT 'open' CHECK (state IN ('open', 'closed')),
    closed_at DATETIME(6),
    created_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6),
    updated_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6)
)
  ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;

CREATE INDEX IF NOT EXISTS idx_project_milestones_project
    ON project_milestones(project_id, state, due_date);

ALTER TABLE issues
    ADD COLUMN IF NOT EXISTS milestone_id CHAR(36) REFERENCES project_milestones(id) ON DELETE SET NULL;

CREATE INDEX IF NOT EXISTS idx_issues_milestone_id
    ON issues(milestone_id);

CREATE TABLE IF NOT EXISTS release_assets (
    id CHAR(36) PRIMARY KEY DEFAULT (UUID()),
    release_id CHAR(36) NOT NULL REFERENCES project_releases(id) ON DELETE CASCADE,
    project_id CHAR(36) NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    filename VARCHAR(255) NOT NULL,
    content_type VARCHAR(255) NOT NULL DEFAULT 'application/octet-stream',
    size_bytes BIGINT NOT NULL CHECK (size_bytes > 0),
    sha256 VARCHAR(64) NOT NULL,
    storage_key VARCHAR(255) NOT NULL UNIQUE,
    download_count BIGINT NOT NULL DEFAULT 0,
    uploaded_by CHAR(36) REFERENCES users(id) ON DELETE SET NULL,
    created_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6)
)
  ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;

CREATE INDEX IF NOT EXISTS idx_release_assets_release
    ON release_assets(release_id, created_at DESC);

-- Migration: 20261208030000_forge_phase2_git_hosting.sql
CREATE TABLE IF NOT EXISTS repositories (
    id CHAR(36) PRIMARY KEY DEFAULT (UUID()),
    workspace_id CHAR(36) NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
    project_id CHAR(36) NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    name VARCHAR(120) NOT NULL,
    slug VARCHAR(120) NOT NULL,
    description TEXT NOT NULL DEFAULT (''),
    default_branch VARCHAR(120) NOT NULL DEFAULT 'main',
    visibility VARCHAR(20) NOT NULL DEFAULT 'workspace'
        CHECK (visibility IN ('private', 'workspace', 'public')),
    mirror_url TEXT,
    is_archived TINYINT(1) NOT NULL DEFAULT 0,
    size_bytes BIGINT NOT NULL DEFAULT 0,
    created_by CHAR(36) REFERENCES users(id) ON DELETE SET NULL,
    created_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6),
    updated_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6),
    UNIQUE (workspace_id, slug)
)
  ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;

CREATE INDEX IF NOT EXISTS idx_repositories_project
    ON repositories (project_id, updated_at DESC);

CREATE INDEX IF NOT EXISTS idx_repositories_workspace_slug
    ON repositories (workspace_id, slug);

CREATE TABLE IF NOT EXISTS user_ssh_keys (
    id CHAR(36) PRIMARY KEY DEFAULT (UUID()),
    user_id CHAR(36) NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    title VARCHAR(120) NOT NULL,
    key_type VARCHAR(40) NOT NULL,
    public_key TEXT NOT NULL,
    fingerprint VARCHAR(128) NOT NULL UNIQUE,
    last_used_at DATETIME(6),
    created_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6)
)
  ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;

CREATE INDEX IF NOT EXISTS idx_user_ssh_keys_user
    ON user_ssh_keys (user_id, created_at DESC);

CREATE TABLE IF NOT EXISTS branch_protection_rules (
    id CHAR(36) PRIMARY KEY DEFAULT (UUID()),
    repository_id CHAR(36) NOT NULL REFERENCES repositories(id) ON DELETE CASCADE,
    branch_pattern VARCHAR(120) NOT NULL,
    require_pr TINYINT(1) NOT NULL DEFAULT 0,
    required_approvals INT NOT NULL DEFAULT 1
        CHECK (required_approvals >= 0 AND required_approvals <= 20),
    require_status_checks TINYINT(1) NOT NULL DEFAULT 0,
    block_force_push TINYINT(1) NOT NULL DEFAULT 1,
    block_deletion TINYINT(1) NOT NULL DEFAULT 1,
    created_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6),
    updated_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6),
    UNIQUE (repository_id, branch_pattern)
)
  ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;

CREATE INDEX IF NOT EXISTS idx_branch_protection_rules_repo
    ON branch_protection_rules (repository_id, created_at ASC);

-- Migration: 20261208040000_forge_phase3_pull_requests.sql
CREATE TABLE IF NOT EXISTS pull_requests (
    id CHAR(36) PRIMARY KEY DEFAULT (UUID()),
    repository_id CHAR(36) NOT NULL REFERENCES repositories(id) ON DELETE CASCADE,
    number INT NOT NULL,
    title VARCHAR(255) NOT NULL,
    body TEXT NOT NULL DEFAULT (''),
    state VARCHAR(20) NOT NULL DEFAULT 'open'
        CHECK (state IN ('open', 'merged', 'closed')),
    is_draft TINYINT(1) NOT NULL DEFAULT 0,
    source_branch VARCHAR(120) NOT NULL,
    target_branch VARCHAR(120) NOT NULL,
    head_sha VARCHAR(64) NOT NULL DEFAULT '',
    base_sha VARCHAR(64) NOT NULL DEFAULT '',
    merge_commit_sha VARCHAR(64),
    merge_strategy VARCHAR(20),
    author_id CHAR(36) REFERENCES users(id) ON DELETE SET NULL,
    merged_by CHAR(36) REFERENCES users(id) ON DELETE SET NULL,
    merged_at DATETIME(6),
    created_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6),
    updated_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6),
    UNIQUE (repository_id, number)
)
  ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;

CREATE INDEX IF NOT EXISTS idx_pull_requests_repo_state
    ON pull_requests (repository_id, state, updated_at DESC);

CREATE TABLE IF NOT EXISTS pull_request_reviews (
    id CHAR(36) PRIMARY KEY DEFAULT (UUID()),
    pull_request_id CHAR(36) NOT NULL REFERENCES pull_requests(id) ON DELETE CASCADE,
    reviewer_id CHAR(36) REFERENCES users(id) ON DELETE SET NULL,
    reviewer_label VARCHAR(120),
    state VARCHAR(30) NOT NULL DEFAULT 'commented'
        CHECK (state IN ('approved', 'changes_requested', 'commented')),
    body TEXT NOT NULL DEFAULT (''),
    commit_sha VARCHAR(64) NOT NULL DEFAULT '',
    created_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6)
)
  ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;

CREATE INDEX IF NOT EXISTS idx_pr_reviews_pr
    ON pull_request_reviews (pull_request_id, created_at ASC);

CREATE TABLE IF NOT EXISTS pull_request_line_comments (
    id CHAR(36) PRIMARY KEY DEFAULT (UUID()),
    pull_request_id CHAR(36) NOT NULL REFERENCES pull_requests(id) ON DELETE CASCADE,
    review_id CHAR(36) REFERENCES pull_request_reviews(id) ON DELETE SET NULL,
    path VARCHAR(500) NOT NULL,
    side VARCHAR(10) NOT NULL DEFAULT 'new' CHECK (side IN ('old', 'new')),
    line INT NOT NULL CHECK (line > 0),
    body TEXT NOT NULL,
    resolved_at DATETIME(6),
    author_id CHAR(36) REFERENCES users(id) ON DELETE SET NULL,
    created_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6)
)
  ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;

CREATE INDEX IF NOT EXISTS idx_pr_line_comments_pr
    ON pull_request_line_comments (pull_request_id, path, line);

CREATE TABLE IF NOT EXISTS pull_request_issues (
    pull_request_id CHAR(36) NOT NULL REFERENCES pull_requests(id) ON DELETE CASCADE,
    issue_id CHAR(36) NOT NULL REFERENCES issues(id) ON DELETE CASCADE,
    auto_close TINYINT(1) NOT NULL DEFAULT 1,
    created_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6),
    PRIMARY KEY (pull_request_id, issue_id)
)
  ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;

CREATE INDEX IF NOT EXISTS idx_pr_issues_issue
    ON pull_request_issues (issue_id);

-- Migration: 20261208050000_forge_phase4_actions_ci.sql
CREATE TABLE IF NOT EXISTS ci_runners (
    id CHAR(36) PRIMARY KEY DEFAULT (UUID()),
    workspace_id CHAR(36) NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
    name VARCHAR(120) NOT NULL,
    token_hash VARCHAR(128) NOT NULL UNIQUE,
    token_prefix VARCHAR(24) NOT NULL,
    labels JSON NOT NULL DEFAULT ('["linux","docker"]'),
    status VARCHAR(20) NOT NULL DEFAULT 'offline'
        CHECK (status IN ('online', 'busy', 'offline')),
    last_heartbeat_at DATETIME(6),
    created_by CHAR(36) REFERENCES users(id) ON DELETE SET NULL,
    created_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6)
)
  ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;

CREATE INDEX IF NOT EXISTS idx_ci_runners_workspace
    ON ci_runners (workspace_id, created_at DESC);

CREATE TABLE IF NOT EXISTS ci_workflow_runs (
    id CHAR(36) PRIMARY KEY DEFAULT (UUID()),
    repository_id CHAR(36) NOT NULL REFERENCES repositories(id) ON DELETE CASCADE,
    run_number INT NOT NULL,
    workflow_name VARCHAR(160) NOT NULL,
    workflow_path VARCHAR(255) NOT NULL DEFAULT '.kanbrix/workflows/ci.yml',
    event VARCHAR(40) NOT NULL DEFAULT 'workflow_dispatch',
    git_ref VARCHAR(120) NOT NULL,
    commit_sha VARCHAR(64) NOT NULL DEFAULT '',
    status VARCHAR(20) NOT NULL DEFAULT 'queued'
        CHECK (status IN ('queued', 'in_progress', 'success', 'failure', 'cancelled')),
    triggered_by CHAR(36) REFERENCES users(id) ON DELETE SET NULL,
    started_at DATETIME(6),
    completed_at DATETIME(6),
    created_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6),
    UNIQUE (repository_id, run_number)
)
  ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;

CREATE INDEX IF NOT EXISTS idx_ci_runs_repo
    ON ci_workflow_runs (repository_id, created_at DESC);

CREATE TABLE IF NOT EXISTS ci_jobs (
    id CHAR(36) PRIMARY KEY DEFAULT (UUID()),
    run_id CHAR(36) NOT NULL REFERENCES ci_workflow_runs(id) ON DELETE CASCADE,
    name VARCHAR(160) NOT NULL,
    required_labels JSON NOT NULL DEFAULT ('["linux"]'),
    runner_id CHAR(36) REFERENCES ci_runners(id) ON DELETE SET NULL,
    status VARCHAR(20) NOT NULL DEFAULT 'queued'
        CHECK (status IN ('queued', 'in_progress', 'success', 'failure', 'cancelled')),
    logs TEXT NOT NULL DEFAULT (''),
    exit_code INT,
    started_at DATETIME(6),
    completed_at DATETIME(6),
    created_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6)
)
  ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;

CREATE INDEX IF NOT EXISTS idx_ci_jobs_run
    ON ci_jobs (run_id, created_at ASC);

CREATE INDEX IF NOT EXISTS idx_ci_jobs_status
    ON ci_jobs (status, created_at ASC);

CREATE TABLE IF NOT EXISTS ci_commit_statuses (
    id CHAR(36) PRIMARY KEY DEFAULT (UUID()),
    repository_id CHAR(36) NOT NULL REFERENCES repositories(id) ON DELETE CASCADE,
    commit_sha VARCHAR(64) NOT NULL,
    context VARCHAR(120) NOT NULL,
    state VARCHAR(20) NOT NULL CHECK (state IN ('pending', 'success', 'failure', 'error')),
    description VARCHAR(500) NOT NULL DEFAULT '',
    target_url TEXT,
    created_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6),
    updated_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6),
    UNIQUE (repository_id, commit_sha, context)
)
  ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;

CREATE INDEX IF NOT EXISTS idx_ci_statuses_repo_sha
    ON ci_commit_statuses (repository_id, commit_sha);

CREATE TABLE IF NOT EXISTS ci_secrets (
    id CHAR(36) PRIMARY KEY DEFAULT (UUID()),
    repository_id CHAR(36) NOT NULL REFERENCES repositories(id) ON DELETE CASCADE,
    name VARCHAR(120) NOT NULL,
    encrypted_value TEXT NOT NULL,
    created_by CHAR(36) REFERENCES users(id) ON DELETE SET NULL,
    created_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6),
    updated_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6),
    UNIQUE (repository_id, name)
)
  ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;

CREATE INDEX IF NOT EXISTS idx_ci_secrets_repo
    ON ci_secrets (repository_id, name ASC);

-- Migration: 20261208060000_forge_phase5_package_registry.sql
CREATE TABLE IF NOT EXISTS registry_packages (
    id CHAR(36) PRIMARY KEY DEFAULT (UUID()),
    workspace_id CHAR(36) NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
    project_id CHAR(36) REFERENCES projects(id) ON DELETE SET NULL,
    ecosystem VARCHAR(20) NOT NULL
        CHECK (ecosystem IN ('oci', 'npm', 'cargo', 'pypi', 'generic')),
    name VARCHAR(200) NOT NULL,
    description TEXT NOT NULL DEFAULT (''),
    visibility VARCHAR(20) NOT NULL DEFAULT 'workspace'
        CHECK (visibility IN ('private', 'workspace', 'public')),
    created_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6),
    updated_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6),
    UNIQUE (workspace_id, ecosystem, name)
)
  ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;

CREATE INDEX IF NOT EXISTS idx_registry_packages_workspace
    ON registry_packages (workspace_id, ecosystem, updated_at DESC);

CREATE TABLE IF NOT EXISTS registry_package_versions (
    id CHAR(36) PRIMARY KEY DEFAULT (UUID()),
    package_id CHAR(36) NOT NULL REFERENCES registry_packages(id) ON DELETE CASCADE,
    version VARCHAR(120) NOT NULL,
    filename VARCHAR(255) NOT NULL,
    content_type VARCHAR(160) NOT NULL DEFAULT 'application/octet-stream',
    digest_sha256 VARCHAR(128) NOT NULL,
    size_bytes BIGINT NOT NULL DEFAULT 0,
    storage_key TEXT NOT NULL,
    metadata JSON NOT NULL DEFAULT ('{}'),
    download_count BIGINT NOT NULL DEFAULT 0,
    uploaded_by CHAR(36) REFERENCES users(id) ON DELETE SET NULL,
    created_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6),
    UNIQUE (package_id, version, filename)
)
  ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;

CREATE INDEX IF NOT EXISTS idx_registry_versions_package
    ON registry_package_versions (package_id, created_at DESC);

CREATE INDEX IF NOT EXISTS idx_registry_versions_digest
    ON registry_package_versions (digest_sha256);

-- Migration: 20261208070000_forge_phase6_federation_enterprise.sql
CREATE TABLE IF NOT EXISTS federation_followers (
    id CHAR(36) PRIMARY KEY DEFAULT (UUID()),
    repository_id CHAR(36) NOT NULL REFERENCES repositories(id) ON DELETE CASCADE,
    actor_uri VARCHAR(255) NOT NULL,
    inbox_uri TEXT NOT NULL,
    created_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6),
    UNIQUE (repository_id, actor_uri)
)
  ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;

CREATE INDEX IF NOT EXISTS idx_federation_followers_repo
    ON federation_followers (repository_id, created_at DESC);

CREATE TABLE IF NOT EXISTS federation_activities (
    id CHAR(36) PRIMARY KEY DEFAULT (UUID()),
    repository_id CHAR(36) NOT NULL REFERENCES repositories(id) ON DELETE CASCADE,
    direction VARCHAR(16) NOT NULL CHECK (direction IN ('inbound', 'outbound')),
    activity_type VARCHAR(64) NOT NULL,
    actor_uri VARCHAR(255) NOT NULL,
    payload JSON NOT NULL DEFAULT ('{}'),
    created_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6)
)
  ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;

CREATE INDEX IF NOT EXISTS idx_federation_activities_repo
    ON federation_activities (repository_id, created_at DESC);

CREATE TABLE IF NOT EXISTS scim_tokens (
    id CHAR(36) PRIMARY KEY DEFAULT (UUID()),
    workspace_id CHAR(36) NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
    name VARCHAR(120) NOT NULL,
    token_hash VARCHAR(128) NOT NULL UNIQUE,
    token_prefix VARCHAR(24) NOT NULL,
    created_by CHAR(36) REFERENCES users(id) ON DELETE SET NULL,
    last_used_at DATETIME(6),
    created_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6)
)
  ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;

CREATE INDEX IF NOT EXISTS idx_scim_tokens_workspace
    ON scim_tokens (workspace_id, created_at DESC);

-- Migration: 20261217100000_import_external_ids.sql
ALTER TABLE comments ADD COLUMN IF NOT EXISTS external_id VARCHAR(255);

CREATE INDEX IF NOT EXISTS idx_comments_issue_external
    ON comments(issue_id, external_id);

-- Migration: 20261217110000_attachment_external_ids.sql
ALTER TABLE attachments ADD COLUMN IF NOT EXISTS external_id VARCHAR(255);

CREATE INDEX IF NOT EXISTS idx_attachments_issue_external
    ON attachments(issue_id, external_id);

-- Migration: 20261218110000_sprint_external_ids.sql
ALTER TABLE sprints
    ADD COLUMN IF NOT EXISTS external_id VARCHAR(128),
    ADD COLUMN IF NOT EXISTS external_source VARCHAR(255)
        CHECK (external_source IS NULL OR octet_length(external_source) BETWEEN 1 AND 1024),
    ADD CONSTRAINT sprint_external_pair CHECK ((external_id IS NULL) = (external_source IS NULL));

CREATE INDEX IF NOT EXISTS idx_sprints_project_external_id
    ON sprints (project_id, external_source, external_id);

-- Migration: 20261222000000_issue_key_history.sql
CREATE INDEX IF NOT EXISTS issue_key_redirects_key_idx
    ON issue_key_redirects (workspace_id, old_key);

CREATE INDEX IF NOT EXISTS issue_key_redirects_issue_id_idx
    ON issue_key_redirects (issue_id);

ALTER TABLE issue_key_redirects
    ALTER reason DROP DEFAULT;

-- Migration: 20261223100000_import_runs.sql
CREATE TABLE IF NOT EXISTS import_runs (
    id CHAR(36) PRIMARY KEY DEFAULT (UUID()),
    workspace_id CHAR(36) NOT NULL REFERENCES workspaces ON DELETE CASCADE,
    created_by CHAR(36) REFERENCES users ON DELETE SET NULL,
    started_by CHAR(36) REFERENCES users ON DELETE SET NULL,  
    provider text NOT NULL,
    source_id text CHECK (source_id IS NULL OR octet_length(source_id) BETWEEN 1 AND 1024),
    base_url text, api_version smallint,                  
    source_project_id text, source_project_key text NOT NULL, source_project_name text NOT NULL,
    status text NOT NULL CHECK (status IN
        ('uploading','listing','scanning','ready','importing','finished','cancelled')),
    list_cursor text, estimated_total integer,
    batch_size smallint NOT NULL DEFAULT 100 CHECK (batch_size BETWEEN 1 AND 100),
    project_id CHAR(36) REFERENCES projects ON DELETE CASCADE,
    status_ids JSON, keep_source_ids TINYINT(1), import_attachments TINYINT(1),
    import_sprints TINYINT(1),
    sprints_state text NOT NULL DEFAULT 'none'
        CHECK (sprints_state IN ('none','pending','done','failed','skipped')),
    sprints_reason text,                                  
    sprints_imported integer NOT NULL DEFAULT 0,          
    sprints_attempts smallint NOT NULL DEFAULT 0,         
    sprints_partial TINYINT(1) NOT NULL DEFAULT 0,       
    prepare_error text,
    sprint_field text,                                    
    sprint_field_known TINYINT(1) NOT NULL DEFAULT 0,    
    list_claim CHAR(36), list_claimed_until DATETIME(6),      
    created_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6),
    finished_at DATETIME(6)
)
  ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;

CREATE INDEX IF NOT EXISTS import_runs_workspace ON import_runs (workspace_id, created_at DESC);

CREATE INDEX IF NOT EXISTS import_runs_one_per_project ON import_runs (project_id);

CREATE TABLE IF NOT EXISTS import_run_issues (
    run_id CHAR(36) NOT NULL REFERENCES import_runs ON DELETE CASCADE,
    seq integer NOT NULL,                                 
    source_issue_id VARCHAR(255),                                 
    external_id VARCHAR(255), title text, issue_type text, source_status text,
    attachment_count integer NOT NULL DEFAULT 0, attachment_bytes bigint NOT NULL DEFAULT 0,
    planned_number integer,
    requested_number integer,                             
    state VARCHAR(255) NOT NULL DEFAULT 'listed' CHECK (state IN
        ('listed','pending','created','updated','skipped','failed')),
    reason text,
    sprint_ids JSON,                                    
    sprints_placed TINYINT(1) NOT NULL DEFAULT 0,        
    unknown_source TINYINT(1) NOT NULL DEFAULT 0,
    issue_id CHAR(36),                                        
    comments_state text NOT NULL DEFAULT 'none' CHECK (comments_state IN ('none','pending','done','failed')),
    comments_error text,
    thread_phase TINYINT(1) NOT NULL DEFAULT 0,          
    thread_for_files TINYINT(1) NOT NULL DEFAULT 0,      
    restricted_comments integer NOT NULL DEFAULT 0,
    removed_comments integer NOT NULL DEFAULT 0,          
    empty_comments integer NOT NULL DEFAULT 0,            
    comment_files JSON,                                  
    comments_reader text,                                 
    removed_files JSON NOT NULL DEFAULT '{}',           
    attempts smallint NOT NULL DEFAULT 0,
    attempted_at DATETIME(6),                             
    alone TINYINT(1) NOT NULL DEFAULT 0,                 
    claim CHAR(36), claimed_until DATETIME(6),
    PRIMARY KEY (run_id, seq)
)
  ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;

CREATE INDEX IF NOT EXISTS import_run_issues_source ON import_run_issues (run_id, source_issue_id);

CREATE INDEX IF NOT EXISTS import_run_issues_open ON import_run_issues (run_id, state, seq);

CREATE INDEX IF NOT EXISTS import_run_issues_comments ON import_run_issues (run_id, seq);

CREATE INDEX IF NOT EXISTS import_run_issues_claim ON import_run_issues (run_id, claim);

CREATE INDEX IF NOT EXISTS import_run_issues_collisions ON import_run_issues (run_id, seq);

CREATE INDEX IF NOT EXISTS import_run_issues_removed_files ON import_run_issues (run_id, seq);

CREATE TABLE IF NOT EXISTS import_run_files (
    run_id CHAR(36) NOT NULL, seq integer NOT NULL, source_file_id VARCHAR(255) NOT NULL,
    position integer NOT NULL,                            
    filename text NOT NULL, size bigint NOT NULL, mime_type text,
    state VARCHAR(255) NOT NULL DEFAULT 'pending' CHECK (state IN ('pending','done','failed','left_out')),
    reason text, attempts smallint NOT NULL DEFAULT 0,
    attempted_at DATETIME(6),                             
    checked TINYINT(1) NOT NULL DEFAULT 0,               
    claim CHAR(36), claimed_until DATETIME(6),
    PRIMARY KEY (run_id, seq, source_file_id),
    FOREIGN KEY (run_id, seq) REFERENCES import_run_issues ON DELETE CASCADE
)
  ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;

CREATE INDEX IF NOT EXISTS import_run_files_open ON import_run_files (run_id, seq, position);

CREATE INDEX IF NOT EXISTS import_run_files_unchecked ON import_run_files (run_id, seq, position);

CREATE INDEX IF NOT EXISTS import_run_files_claim ON import_run_files (run_id, claim);

CREATE TABLE IF NOT EXISTS import_run_people (
    run_id CHAR(36) NOT NULL REFERENCES import_runs ON DELETE CASCADE,
    account_id VARCHAR(255) NOT NULL, display_name text NOT NULL, email VARCHAR(255),
    PRIMARY KEY (run_id, account_id)
)
  ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;

CREATE TABLE IF NOT EXISTS import_run_sprints (
    run_id CHAR(36) NOT NULL REFERENCES import_runs ON DELETE CASCADE,
    external_id varchar(128) NOT NULL,
    name varchar(255) NOT NULL, goal text,
    status varchar(32) NOT NULL CHECK (status IN ('planned', 'active', 'completed')),
    start_date DATETIME(6), end_date DATETIME(6),
    seq integer NOT NULL,                                 
    PRIMARY KEY (run_id, external_id)
)
  ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;

-- Migration: 20261229100000_github_development.sql
CREATE TABLE IF NOT EXISTS github_connections (
    id CHAR(36) PRIMARY KEY DEFAULT (UUID()),
    workspace_id CHAR(36) NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
    name VARCHAR(100) NOT NULL,
    
    webhook_secret TEXT NOT NULL,
    created_by CHAR(36) REFERENCES users(id) ON DELETE SET NULL,
    created_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6),
    last_event_at DATETIME(6)
)
  ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;

CREATE INDEX IF NOT EXISTS github_connections_workspace_idx ON github_connections (workspace_id);

CREATE INDEX IF NOT EXISTS github_connections_created_by_idx ON github_connections (created_by);

CREATE TABLE IF NOT EXISTS github_repositories (
    id CHAR(36) PRIMARY KEY DEFAULT (UUID()),
    connection_id CHAR(36) NOT NULL REFERENCES github_connections(id) ON DELETE CASCADE,
    workspace_id CHAR(36) NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
    github_id BIGINT NOT NULL,
    full_name VARCHAR(255) NOT NULL,
    private TINYINT(1) NOT NULL DEFAULT 1,
    default_branch VARCHAR(255) NOT NULL DEFAULT '',
    url TEXT NOT NULL DEFAULT (''),
    enabled TINYINT(1) NOT NULL DEFAULT 0,
    UNIQUE (workspace_id, github_id)
)
  ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;

CREATE INDEX IF NOT EXISTS github_repositories_connection_idx ON github_repositories (connection_id);

CREATE TABLE IF NOT EXISTS github_pull_requests (
    repository_id CHAR(36) NOT NULL REFERENCES github_repositories(id) ON DELETE CASCADE,
    number BIGINT NOT NULL,
    title TEXT NOT NULL,
    state VARCHAR(16) NOT NULL CHECK (state IN ('open', 'merged', 'closed')),
    draft TINYINT(1) NOT NULL DEFAULT 0,
    source_branch VARCHAR(255) NOT NULL,
    target_branch VARCHAR(255) NOT NULL,
    author VARCHAR(255) NOT NULL DEFAULT '',
    
    
    head_id VARCHAR(64),
    head_repository_id BIGINT,
    merge_commit_id VARCHAR(64),
    reviews JSON NOT NULL DEFAULT '[]',
    created_at DATETIME(6) NOT NULL,
    updated_at DATETIME(6) NOT NULL,
    merged_at DATETIME(6),
    PRIMARY KEY (repository_id, number)
)
  ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;

CREATE INDEX IF NOT EXISTS github_pull_requests_source_idx
    ON github_pull_requests (repository_id, source_branch);

CREATE TABLE IF NOT EXISTS github_branches (
    repository_id CHAR(36) NOT NULL REFERENCES github_repositories(id) ON DELETE CASCADE,
    name VARCHAR(255) NOT NULL,
    commit_id VARCHAR(64),
    commit_title TEXT,
    commit_at DATETIME(6),
    commit_author VARCHAR(255),
    first_seen_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6),
    deleted_at DATETIME(6),
    
    pushed_at DATETIME(6),
    
    applied_sequence BIGINT NOT NULL DEFAULT 0,
    PRIMARY KEY (repository_id, name)
)
  ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;

CREATE TABLE IF NOT EXISTS github_named_keys (
    workspace_id CHAR(36) NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
    project_key VARCHAR(16) NOT NULL,
    number INTEGER NOT NULL,
    repository_id CHAR(36) NOT NULL REFERENCES github_repositories(id) ON DELETE CASCADE,
    kind VARCHAR(16) NOT NULL CHECK (kind IN ('pull_request', 'branch', 'commit')),
    
    item VARCHAR(255) NOT NULL,
    place VARCHAR(16) NOT NULL CHECK (place IN ('branch', 'title', 'description', 'commit')),
    
    written_at DATETIME(6),
    PRIMARY KEY (repository_id, kind, item, project_key, number)
)
  ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;

CREATE INDEX IF NOT EXISTS github_named_keys_key_idx
    ON github_named_keys (workspace_id, project_key, number);

CREATE TABLE IF NOT EXISTS development_corrections (
    workspace_id CHAR(36) NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
    issue_id CHAR(36) NOT NULL REFERENCES issues(id) ON DELETE CASCADE,
    source VARCHAR(16) NOT NULL CHECK (source IN ('github', 'kanbrix')),
    
    repository VARCHAR(64) NOT NULL,
    kind VARCHAR(16) NOT NULL CHECK (kind IN ('pull_request', 'branch', 'commit')),
    item VARCHAR(255) NOT NULL,
    created_by CHAR(36) REFERENCES users(id) ON DELETE SET NULL,
    created_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6),
    PRIMARY KEY (issue_id, source, repository, kind, item)
)
  ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;

CREATE INDEX IF NOT EXISTS development_corrections_workspace_idx ON development_corrections (workspace_id);

CREATE INDEX IF NOT EXISTS development_corrections_created_by_idx ON development_corrections (created_by);

CREATE TABLE IF NOT EXISTS github_deliveries (
    connection_id CHAR(36) NOT NULL REFERENCES github_connections(id) ON DELETE CASCADE,
    delivery_id VARCHAR(64) NOT NULL,
    sequence BIGINT GENERATED ALWAYS AS IDENTITY,
    event VARCHAR(64) NOT NULL,
    
    github_repository_id BIGINT,
    payload JSON,
    received_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6),
    handled_at DATETIME(6),
    attempts INTEGER NOT NULL DEFAULT 0,
    next_attempt_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6),
    error TEXT,
    PRIMARY KEY (connection_id, delivery_id)
)
  ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;

CREATE INDEX IF NOT EXISTS github_deliveries_pending_idx
    ON github_deliveries (sequence);

CREATE INDEX IF NOT EXISTS github_deliveries_handled_idx
    ON github_deliveries (handled_at);

-- Migration: 20261230100000_github_token.sql
ALTER TABLE github_connections MODIFY COLUMN webhook_secret TEXT;

ALTER TABLE github_connections
    
    ADD COLUMN IF NOT EXISTS access_token TEXT,
    ADD COLUMN IF NOT EXISTS token_login VARCHAR(255),
    ADD COLUMN IF NOT EXISTS token_expires_at DATETIME(6),
    
    ADD COLUMN IF NOT EXISTS token_error VARCHAR(32),
    
    ADD COLUMN IF NOT EXISTS history_months SMALLINT DEFAULT 12,
    
    ADD COLUMN IF NOT EXISTS listed_at DATETIME(6),
    
    ADD COLUMN IF NOT EXISTS elsewhere JSON NOT NULL DEFAULT ('[]'),
    
    ADD COLUMN IF NOT EXISTS paused_until DATETIME(6),
    ADD COLUMN IF NOT EXISTS claimed_until DATETIME(6);

ALTER TABLE github_repositories
    
    ADD COLUMN IF NOT EXISTS node_id VARCHAR(255),
    ADD COLUMN IF NOT EXISTS last_event_at DATETIME(6),
    ADD COLUMN IF NOT EXISTS missed_at DATETIME(6),
    ADD COLUMN IF NOT EXISTS next_sync_at DATETIME(6),
    ADD COLUMN IF NOT EXISTS synced_at DATETIME(6),
    
    ADD COLUMN IF NOT EXISTS sync_error VARCHAR(32),
    ADD COLUMN IF NOT EXISTS sync_attempts INTEGER NOT NULL DEFAULT 0,
    
    ADD COLUMN IF NOT EXISTS newest_at DATETIME(6),
    ADD COLUMN IF NOT EXISTS history_from DATETIME(6),
    ADD COLUMN IF NOT EXISTS history_cursor TEXT,
    ADD COLUMN IF NOT EXISTS history_done_at DATETIME(6),
    ADD COLUMN IF NOT EXISTS history_loaded INTEGER NOT NULL DEFAULT 0,
    
    ADD COLUMN IF NOT EXISTS history_restarts INTEGER NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS branches_at DATETIME(6),
    ADD COLUMN IF NOT EXISTS branches_pushed_at DATETIME(6),
    
    ADD COLUMN IF NOT EXISTS branches_count INTEGER;

CREATE INDEX IF NOT EXISTS github_deliveries_repository_idx
    ON github_deliveries (connection_id, github_repository_id, sequence);

-- Migration: 20261231100000_github_runs.sql
CREATE TABLE IF NOT EXISTS github_runs (
    repository_id CHAR(36) NOT NULL REFERENCES github_repositories(id) ON DELETE CASCADE,
    run_id BIGINT NOT NULL,
    workflow_id BIGINT NOT NULL,
    workflow VARCHAR(255) NOT NULL,
    title TEXT,
    number BIGINT NOT NULL,
    attempt INTEGER NOT NULL,
    event VARCHAR(64) NOT NULL,
    branch VARCHAR(255),
    
    head_repository_id BIGINT,
    commit_id VARCHAR(64) NOT NULL,
    state VARCHAR(16) NOT NULL CHECK (state IN ('queued', 'running', 'success', 'failure',
        'cancelled', 'skipped', 'neutral', 'action_required')),
    created_at DATETIME(6) NOT NULL,
    started_at DATETIME(6),
    updated_at DATETIME(6) NOT NULL,
    
    asked_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6),
    PRIMARY KEY (repository_id, run_id)
)
  ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;

CREATE INDEX IF NOT EXISTS github_runs_commit_idx ON github_runs (repository_id, commit_id);

CREATE INDEX IF NOT EXISTS github_runs_branch_idx ON github_runs (repository_id, branch);

CREATE INDEX IF NOT EXISTS github_runs_created_idx ON github_runs (repository_id, created_at);

CREATE INDEX IF NOT EXISTS github_pull_requests_target_idx
    ON github_pull_requests (repository_id, target_branch);

ALTER TABLE github_repositories
    
    ADD COLUMN IF NOT EXISTS runs_etag TEXT,
    
    ADD COLUMN IF NOT EXISTS runs_newest_at DATETIME(6),
    
    ADD COLUMN IF NOT EXISTS runs_oldest_at DATETIME(6),
    ADD COLUMN IF NOT EXISTS runs_history_page INTEGER NOT NULL DEFAULT 1,
    ADD COLUMN IF NOT EXISTS runs_done_at DATETIME(6),
    
    
    ADD COLUMN IF NOT EXISTS runs_checked_at DATETIME(6),
    ADD COLUMN IF NOT EXISTS runs_week_until DATETIME(6),
    ADD COLUMN IF NOT EXISTS runs_week_page INTEGER NOT NULL DEFAULT 1,
    
    ADD COLUMN IF NOT EXISTS runs_listed_at DATETIME(6),
    
    ADD COLUMN IF NOT EXISTS runs_turn_at DATETIME(6),
    
    ADD COLUMN IF NOT EXISTS runs_error VARCHAR(32),
    
    
    ADD COLUMN IF NOT EXISTS runs_attempts INTEGER NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS runs_history_attempts INTEGER NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS runs_history_next_at DATETIME(6),
    
    ADD COLUMN IF NOT EXISTS runs_next_at DATETIME(6),
    
    ADD COLUMN IF NOT EXISTS runs_event_at DATETIME(6),
    ADD COLUMN IF NOT EXISTS pull_event_at DATETIME(6);

-- ============================================================================
-- MariaDB Stored Functions (PostgreSQL compatibility equivalents)
-- ============================================================================

DROP FUNCTION IF EXISTS workflow_category_bucket;
DELIMITER //
CREATE FUNCTION workflow_category_bucket(p_project_id CHAR(36), p_category VARCHAR(64))
RETURNS VARCHAR(64)
DETERMINISTIC
READS SQL DATA
BEGIN
    DECLARE v_bucket VARCHAR(64) DEFAULT NULL;
    DECLARE v_config JSON DEFAULT NULL;

    SELECT cr.configuration
      INTO v_config
      FROM projects p
      JOIN configuration_revisions cr ON cr.workspace_id = p.workspace_id
     WHERE p.id = p_project_id
     ORDER BY cr.revision DESC
     LIMIT 1;

    IF v_config IS NOT NULL AND JSON_TYPE(JSON_EXTRACT(v_config, '$.categories')) = 'ARRAY' THEN
        SELECT jt.bucket
          INTO v_bucket
          FROM JSON_TABLE(
              JSON_EXTRACT(v_config, '$.categories'),
              '$[*]' COLUMNS (
                  name VARCHAR(64) PATH '$.name',
                  bucket VARCHAR(64) PATH '$.bucket'
              )
          ) AS jt
         WHERE jt.name = p_category
           AND jt.bucket IN ('Backlog', 'Todo', 'InProgress', 'InReview', 'Done')
         LIMIT 1;
    END IF;

    IF v_bucket IS NOT NULL THEN
        RETURN v_bucket;
    END IF;

    IF p_category IN ('Backlog', 'Todo', 'InProgress', 'InReview', 'Done') THEN
        RETURN p_category;
    END IF;

    RETURN 'Todo';
END//
DELIMITER ;

-- ============================================================================
-- Seed _sqlx_migrations ledger
-- ============================================================================
INSERT IGNORE INTO _sqlx_migrations (version, description, success, checksum, execution_time) VALUES (20240101000000, 'init schema', 1, UNHEX('e74ff12dc6066dcb2fb1e5daae8e7e6e9e021e9146a2f42418763d4462238a28fa31f9d4b453d93ccab340bcaddb7aa7'), 0);
INSERT IGNORE INTO _sqlx_migrations (version, description, success, checksum, execution_time) VALUES (20261123000000, 'issue scope', 1, UNHEX('b05beeae682c1e4c9130d526e3dc7907f4897ca370cc2a756ad5ca236b16c45ef40fdca9c5a26c4ea7f6db1ed13df566'), 0);
INSERT IGNORE INTO _sqlx_migrations (version, description, success, checksum, execution_time) VALUES (20261124000000, 'configuration', 1, UNHEX('47ff67fcbd6640d11efbfd32f7bdd1436ab07ed30ff668224310c7e3d7f69c1b8617ac66cb9a6d498a448f93b969cb09'), 0);
INSERT IGNORE INTO _sqlx_migrations (version, description, success, checksum, execution_time) VALUES (20261125000000, 'issue history', 1, UNHEX('8bf0d3e8a62a294b1dafe555564af23e4f578de8e08b5ecff0652c24c242f774b0248780440b990a31bd43bf6b87c10b'), 0);
INSERT IGNORE INTO _sqlx_migrations (version, description, success, checksum, execution_time) VALUES (20261126000000, 'performance indexes', 1, UNHEX('43f4a7c3f8cd0bb1b6669ea4edac319760638af7f2b85fcce0d678e69ac80bc0ae01338fca2193350349677a12c2e642'), 0);
INSERT IGNORE INTO _sqlx_migrations (version, description, success, checksum, execution_time) VALUES (20261126010000, 'sync external id', 1, UNHEX('2b1997927e34b8f9f0b28cc5b125c21c0ba19975619dd1c4e0a7a24ff7364ce092027a2026f22ecb798116e024c36d0a'), 0);
INSERT IGNORE INTO _sqlx_migrations (version, description, success, checksum, execution_time) VALUES (20261126020000, 'email settings', 1, UNHEX('f922aa370f1d3f904f92efa3d9b910f889ceb4fcfe98236f60d51b956a9648528b0b6909a12943c044ac1cb278f01d0f'), 0);
INSERT IGNORE INTO _sqlx_migrations (version, description, success, checksum, execution_time) VALUES (20261126030000, 'jira features', 1, UNHEX('0fb69ad21c8229da571d08f756d4387ebca1e74b455ed56674ba840f30b98882d6f432bb897c48f0d034f8772b30c0fa'), 0);
INSERT IGNORE INTO _sqlx_migrations (version, description, success, checksum, execution_time) VALUES (20261126040000, 'project labels', 1, UNHEX('4469bdfd573d9a9ebd93ba8a16eeea75cc178748954bf35b27cfe18ad0ec2409209233380a07c66c4ccd7c668336cc55'), 0);
INSERT IGNORE INTO _sqlx_migrations (version, description, success, checksum, execution_time) VALUES (20261126050000, 'git transitions', 1, UNHEX('1d7668bd16be8264db8764686110034f307426664173c0ca6e86c2c409d4e7768fdf872012bf2d927b72aa70d360f817'), 0);
INSERT IGNORE INTO _sqlx_migrations (version, description, success, checksum, execution_time) VALUES (20261126060000, 'pending workspace invitations', 1, UNHEX('12e884c5e0717ffd0293f5eaab0d3c89cf4df8c3d1c1c25ef0fd3276d62e31fbff14fc7c792d9e8bb663223765595671'), 0);
INSERT IGNORE INTO _sqlx_migrations (version, description, success, checksum, execution_time) VALUES (20261126070000, 'jira allowed origins', 1, UNHEX('fa802b0a6eb82dc34c330ed7aba72957df183142537ad9a72b555615182fac24cbfa8c28ff0a6564e641f83bb336a72c'), 0);
INSERT IGNORE INTO _sqlx_migrations (version, description, success, checksum, execution_time) VALUES (20261127000000, 'english only preferences', 1, UNHEX('ce9df073700ef981a6b17e9c0beb5ecd00909a86319622a55cf3a79adf87fc161ef8ddaef5f61c5ce705dca125973322'), 0);
INSERT IGNORE INTO _sqlx_migrations (version, description, success, checksum, execution_time) VALUES (20261201000000, 'system backups', 1, UNHEX('4942c50e0d050d2efe8d432720dbe03507c8c9125089bdd5c1287963aec0827e34e42ad778f56a42da419c9f84c8767a'), 0);
INSERT IGNORE INTO _sqlx_migrations (version, description, success, checksum, execution_time) VALUES (20261201010000, 'project theme color', 1, UNHEX('5fc28df9eae4c6b15d4ab92e836cc6e64a5b3efdbf26622dd5c469eb4f468a0c9a82bfa1a377eccb5b4654c277e5717b'), 0);
INSERT IGNORE INTO _sqlx_migrations (version, description, success, checksum, execution_time) VALUES (20261201020000, 'workspace avatar', 1, UNHEX('17ad591a299f0bc4e34a6fcf14fa4479a7bec743e1bbfb48ec7a2eec11f143551969e7cc5b501f0f112ccad1261cc13f'), 0);
INSERT IGNORE INTO _sqlx_migrations (version, description, success, checksum, execution_time) VALUES (20261201030000, 'workspace invitation notifications', 1, UNHEX('2d16e55a46b145cf8f352c94e453e6043ffa12a17475711e9b94848f15f7f4d7c1fa88281135eb062aea6d7d7b92dfb6'), 0);
INSERT IGNORE INTO _sqlx_migrations (version, description, success, checksum, execution_time) VALUES (20261201040000, 'workflow categories', 1, UNHEX('2c6a8b73c949fcaa0d57f16195f3fa6c467b222ceafe05a0b715bddfab846519b889a35964172a3bec6172468cd8214d'), 0);
INSERT IGNORE INTO _sqlx_migrations (version, description, success, checksum, execution_time) VALUES (20261201050000, 'project docs', 1, UNHEX('7f2ec87fe1fdba9a0774c29368f63dcc55c2526cb5cccfaad5a9103c777c0df35d332314d240d7605d9e36798ce400c3'), 0);
INSERT IGNORE INTO _sqlx_migrations (version, description, success, checksum, execution_time) VALUES (20261201060000, 'project doc versions', 1, UNHEX('5133b899c4c2317934e95e103a0c395d885e3e40829ef628ce9db71d912a99d734aa2c81a60f49485d2577ff0f89ab11'), 0);
INSERT IGNORE INTO _sqlx_migrations (version, description, success, checksum, execution_time) VALUES (20261201070000, 'ticket tools', 1, UNHEX('a6a0b86e6f9dbb89ebaa3b94de39fcb0846f34ab0d0ca09faf36f984b7ee0637d65dea7283bba3f635368e9f9d93f33b'), 0);
INSERT IGNORE INTO _sqlx_migrations (version, description, success, checksum, execution_time) VALUES (20261201080000, 'stop archived project timers', 1, UNHEX('7fecd495bdfeec7ed866de69db07e0a6de9c02a1dc46efa0a7d75a05ebf3ec1341c854d8b9cee7235ff3f2b060642ba6'), 0);
INSERT IGNORE INTO _sqlx_migrations (version, description, success, checksum, execution_time) VALUES (20261201090000, 'claim workspace invitations', 1, UNHEX('991f8ee9a4dc37c0c506dc1f9223ce2cec72f8748e9f0d5cc1beceadd9754d68a6717125621a8e56b1b6f1f6ab28de7d'), 0);
INSERT IGNORE INTO _sqlx_migrations (version, description, success, checksum, execution_time) VALUES (20261201100000, 'scope imported issue ids', 1, UNHEX('b88ad3468a58e74ee47fdd2582df6e359ee58a7127dbfa1a9402120aaad6506ba6e8f1ec25ab1c8de0d8cb685a89e810'), 0);
INSERT IGNORE INTO _sqlx_migrations (version, description, success, checksum, execution_time) VALUES (20261201120000, 'user personal access tokens', 1, UNHEX('54daebd31c92098f1dc790461e5bb261a4b69765e83ed07b9da9ee3c1dfe53cd565d8a5e9ce6ffd7b63e796cbc866542'), 0);
INSERT IGNORE INTO _sqlx_migrations (version, description, success, checksum, execution_time) VALUES (20261201130000, 'live notifications', 1, UNHEX('d2dae0abc568139735bc711f93de4e5a6da2de5a876a56a4529069d48e89c4681ae5d33be549afa2879ca8395fb89f36'), 0);
INSERT IGNORE INTO _sqlx_migrations (version, description, success, checksum, execution_time) VALUES (20261201140000, 'project boards', 1, UNHEX('f18a5781eb6994cefaefb3e41c4951a573d9dd261b9f6a782125b1ef22bf6cb4d9c66dc22ba1ecf486921216543a6c3d'), 0);
INSERT IGNORE INTO _sqlx_migrations (version, description, success, checksum, execution_time) VALUES (20261201150000, 'auth sessions pat reset', 1, UNHEX('75fbab98d94f0c366b1d176ff116bf388a28c5a2314919471b894e576e0f9d1265b08bfb163312f841bdd375135bfb6c'), 0);
INSERT IGNORE INTO _sqlx_migrations (version, description, success, checksum, execution_time) VALUES (20261201160000, 'webhook destinations automations', 1, UNHEX('ad321c9ba06c01baf067f722e8f13a4b1c0ec9fdb985eb986e8aa61027247bc557d06ba72eaf04642ae5a63b27f24a4d'), 0);
INSERT IGNORE INTO _sqlx_migrations (version, description, success, checksum, execution_time) VALUES (20261201170000, 'oidc sso', 1, UNHEX('5d729e4e4737af4940c1ccdf511e8ff05afa58d19f3dc60c2cdad8bce098466ba39356f8b3a42e50f4205519b019c4cd'), 0);
INSERT IGNORE INTO _sqlx_migrations (version, description, success, checksum, execution_time) VALUES (20261202000000, 'case insensitive email index', 1, UNHEX('1b88aa010af05f10278167bd0f2b5fdf88985ebabc67e768a8e3efb4f3f1402c14ef8fec23688e0e6214632dee898d32'), 0);
INSERT IGNORE INTO _sqlx_migrations (version, description, success, checksum, execution_time) VALUES (20261202010000, 'features pack', 1, UNHEX('0918c4da9fdaa666e2d23063e8894806e6a7c7875c654ba459a3608b861476c9b8b673c472b88594216e88c5e956f853'), 0);
INSERT IGNORE INTO _sqlx_migrations (version, description, success, checksum, execution_time) VALUES (20261202020000, 'jira parity', 1, UNHEX('17a7002fcdef01c488d8671c96efa8c4dcd3ec6058a8c393e8a149a1186294428ff96c67d30cf93a1b5d9d405085af2a'), 0);
INSERT IGNORE INTO _sqlx_migrations (version, description, success, checksum, execution_time) VALUES (20261202030000, 'cloud backup targets', 1, UNHEX('d7ac9cb93ed882f4c35428fea335e7282685bbfe3f04495c1b76ee39306d6141c68501ff6e4c423ddb4db3e280446b01'), 0);
INSERT IGNORE INTO _sqlx_migrations (version, description, success, checksum, execution_time) VALUES (20261202040000, 'oauth mcp provider', 1, UNHEX('9631595a4cb2bc9ecabcdaea46fc7bc792ec7b4b6a93eef3816f31a4ed947d234bfba8523500b82d572e025233bb1809'), 0);
INSERT IGNORE INTO _sqlx_migrations (version, description, success, checksum, execution_time) VALUES (20261207000000, 'issue board id', 1, UNHEX('22672d37d967748f9b970b47a83e16699d6b23c1bdec3bdf0e02d7722282da480d81aee559587c9b6a08d0c2fe7a2c5f'), 0);
INSERT IGNORE INTO _sqlx_migrations (version, description, success, checksum, execution_time) VALUES (20261207010000, 'issue assignees', 1, UNHEX('c491bb095363c9b228048cc571f61468d18e8ed172ec85ed045091d9daaf45ec976bf710a563a5491bf3a0b73751aa8d'), 0);
INSERT IGNORE INTO _sqlx_migrations (version, description, success, checksum, execution_time) VALUES (20261207020000, 'issue flag', 1, UNHEX('1574b5371984f7bc837c885d910df6fadb7b8560049344d6a265f159257982d55cc61cd05bc2e81913a7622e91b19858'), 0);
INSERT IGNORE INTO _sqlx_migrations (version, description, success, checksum, execution_time) VALUES (20261207030000, 'workspace ai bot', 1, UNHEX('bca96b4106f6158d3a5b4a5cbe31dada84155e7ecd2542dc180780697db236c4d8a199564dafee08f1ee8e5dab69278e'), 0);
INSERT IGNORE INTO _sqlx_migrations (version, description, success, checksum, execution_time) VALUES (20261207040000, 'project doc sharing and comments', 1, UNHEX('118ab218ee31be3a5aeb1bbd62570770cbda8755e79358b95e674b34b0f53d03d850f17a13cceadf8327fe9e76e69870'), 0);
INSERT IGNORE INTO _sqlx_migrations (version, description, success, checksum, execution_time) VALUES (20261207050000, 'public roadmap voting', 1, UNHEX('909c36bd15abdc4ebe97e738d7e8f875db8d920f819f3d9194aed79d0f5092d9f0e4544ea4c3a2648892339c1f2fff50'), 0);
INSERT IGNORE INTO _sqlx_migrations (version, description, success, checksum, execution_time) VALUES (20261207060000, 'private projects', 1, UNHEX('e022bfce34ef8140c8af2c1df010ea8bb671ad7439b6784b18f2d80a27b3de935216a92153eab37e61052a328ebb3540'), 0);
INSERT IGNORE INTO _sqlx_migrations (version, description, success, checksum, execution_time) VALUES (20261207070000, 'sla and recurring issues', 1, UNHEX('94e2a94653361a11336256bb4ccf055c07904533c2c768454d6c6c9dce8d43628831321820fd93ff92cbd360f0978c87'), 0);
INSERT IGNORE INTO _sqlx_migrations (version, description, success, checksum, execution_time) VALUES (20261208000000, 'project inbound email', 1, UNHEX('02a12becbfc868d53a8da3b98502d27a2fd3c9bb0165f3748bbadadd189d46191c2150db306b33bbb8a14e2ee62928bc'), 0);
INSERT IGNORE INTO _sqlx_migrations (version, description, success, checksum, execution_time) VALUES (20261208010000, 'query performance indexes', 1, UNHEX('d8768753400056cb3f290e8a0e91ad9a318b7ef494989d24f3e3e3bf0d5947a47a28c14dee89ed29754dbf63ce716710'), 0);
INSERT IGNORE INTO _sqlx_migrations (version, description, success, checksum, execution_time) VALUES (20261208020000, 'forge phase1 dev hub', 1, UNHEX('d84261222666f6416362bb76cd25aa233d7042f8e4df7826f9e7e28188d7e595e156ccd7da47a117c181e1bb87fabac1'), 0);
INSERT IGNORE INTO _sqlx_migrations (version, description, success, checksum, execution_time) VALUES (20261208030000, 'forge phase2 git hosting', 1, UNHEX('47be761eb15d886d5b769b1830ab2148a4cf83769260a987771d162f0c48d1c8ffaf5f97a05a52ec73a1f72bdcb921c5'), 0);
INSERT IGNORE INTO _sqlx_migrations (version, description, success, checksum, execution_time) VALUES (20261208040000, 'forge phase3 pull requests', 1, UNHEX('c4a62ce527b6140a1b4aa0c1b0eaedae73e9583230a987ddcb71b1b1fcac2233135d287a6954f23854d379d1f9d6afb6'), 0);
INSERT IGNORE INTO _sqlx_migrations (version, description, success, checksum, execution_time) VALUES (20261208050000, 'forge phase4 actions ci', 1, UNHEX('6d631844c9bd556cd028a7db41ad2d5103deb39b8a86b37bbfdd77778fcfab52c7876c41ee417546ba14e5eada62e651'), 0);
INSERT IGNORE INTO _sqlx_migrations (version, description, success, checksum, execution_time) VALUES (20261208060000, 'forge phase5 package registry', 1, UNHEX('a1af70eff0734d8d44537fcf6b3920410105dd7808bcef0941425d29a343b0f622cb4d120678fb7e886d0d0c39cfec8d'), 0);
INSERT IGNORE INTO _sqlx_migrations (version, description, success, checksum, execution_time) VALUES (20261208070000, 'forge phase6 federation enterprise', 1, UNHEX('873b27ccebbf948decd815468540f73d910fab875dc3f14f852fe14dcff6f448ef12cf62884de06bd6486d3127e5c191'), 0);
INSERT IGNORE INTO _sqlx_migrations (version, description, success, checksum, execution_time) VALUES (20261217100000, 'import external ids', 1, UNHEX('f275a162556d0b2b20efa22f037a631879b4994bd58875f9a2397f697023104bb1c875aed7593e6433c0fdc4ffd910b1'), 0);
INSERT IGNORE INTO _sqlx_migrations (version, description, success, checksum, execution_time) VALUES (20261217110000, 'attachment external ids', 1, UNHEX('3e505dc77df0153a10dedc82e9668414ab2cc40aa039bddb11cf180012e95d11d0d1fa779a7721f6280221121ecc739e'), 0);
INSERT IGNORE INTO _sqlx_migrations (version, description, success, checksum, execution_time) VALUES (20261218110000, 'sprint external ids', 1, UNHEX('6fafce9cccbf7a61c074d3958e13f79f25dac3ed7eba364b6ff7b48d00cf741443c88cca5fe9aab38f208d09d8bc59b7'), 0);
INSERT IGNORE INTO _sqlx_migrations (version, description, success, checksum, execution_time) VALUES (20261222000000, 'issue key history', 1, UNHEX('2a822911c707e0f54b5f07fe66f199e5e4494560469e847e56ddf1b22c17f169d252b332f2426bb5c7de04b7ff761026'), 0);
INSERT IGNORE INTO _sqlx_migrations (version, description, success, checksum, execution_time) VALUES (20261223100000, 'import runs', 1, UNHEX('de0e42922870de75337f7f93e0944df1163505d1171616361d85c39e1f1be646a9187852fe9b2fa229cbaca3945e9a35'), 0);
INSERT IGNORE INTO _sqlx_migrations (version, description, success, checksum, execution_time) VALUES (20261223110000, 'quiet imports', 1, UNHEX('51cee53551681709acbf74060e19b01036262252733b04f75243480c8f5258ba1e79e1fd9e3ff598afa888ce02344e2c'), 0);
INSERT IGNORE INTO _sqlx_migrations (version, description, success, checksum, execution_time) VALUES (20261229100000, 'github development', 1, UNHEX('d222093caf24a1a276fd68e9548b5088428d07e979bec48a205a5d861c1b89f3325b4847d3060f4f80e57708602e8e43'), 0);
INSERT IGNORE INTO _sqlx_migrations (version, description, success, checksum, execution_time) VALUES (20261230100000, 'github token', 1, UNHEX('bcfb559f59019ef24e28c64f5a6d92e2f87c4dd10e57eee462e0393ae259d3ec55cbbcf6a9601406b85e5b7c5015c029'), 0);
INSERT IGNORE INTO _sqlx_migrations (version, description, success, checksum, execution_time) VALUES (20261231100000, 'github runs', 1, UNHEX('af1ddd4649cd148c20208461b29cee8b36212373544b71b48809ee1d73899fbbce4bee56319684383a460c1850c422d8'), 0);

SET foreign_key_checks = 1;
