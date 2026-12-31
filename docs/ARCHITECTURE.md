# Kanbrix Architecture & Design

Kanbrix is architected as a modular monolith balancing high developer velocity, extreme runtime efficiency, and clean domain isolation.

## Architectural Principles

1. **Modular Monolith over Microservices**: Single deployable binary for the backend, eliminating distributed transaction overhead, network latency, and operational sprawl.
2. **Explicit Domain Boundaries**: Code is grouped into cohesive domain modules:
   - `auth`: Registration, session lifecycle, password reset, Argon2id security, TOTP MFA, OAuth 2.1 provider, and OIDC SSO (Keycloak single logout, back-channel `OIDC_INTERNAL_URL`, workspace role sync, optional `AUTH_ALLOW_LOCAL_LOGIN`).
   - `workspaces`: Multi-tenant boundary, organization lifecycle, workspace settings, webhooks, automations, organization teams (`workspace_teams`), external importers (Jira, GitHub, Linear, Forgejo/Gitea) + full-showcase demo seeder (`sync`), portfolio analytics, and built-in AI Bot configuration (`ai_bot`).
   - `projects`: Project spaces, project keys (e.g. `PROJ`), multi-board management (`project_boards`), saved quick filters, version releases (`project_releases`) with SHA-256 binary assets (`release_assets`), project milestones (`project_milestones`), SLA policies, recurring issues, public roadmaps, intake forms, inbound email, project docs with public sharing (`view`/`comment`/`edit`), guest-attributed version history (`project_doc_versions`), inline highlighted comments (`project_doc_comments`), and issue counter sequencing.
   - `issues`: Issue CRUD, types (Task, Bug, Story, Epic), priorities, multiple assignees (`issue_assignees`), board scoping (`board_id`), milestone/release/component links, impediment flags, attachments (Local/S3 streaming), and parent-child links.
   - `comments`: Discussion threads on issues, `@mentions`, and optional `@bot` AI auto-replies.
   - `labels`: Workspace-scoped tags with custom colors.
   - `sprints`: Agile planning, backlog organization, sprint lifecycle.
   - `git` *(v1.3.0)*: Bare Git repository engine (`engine.rs`, stored under `GIT_REPOS_PATH`), Smart HTTP v1 transport (`smart_http.rs`), SSH public keys (`ssh_keys.rs`), branch protection rules, commit GPG/SSH signature verification, and native Pull Requests with reviews, inline diff comments, merge strategies, and AI Code Reviewer (`pull_requests.rs`).
   - `actions` *(v1.3.0)*: Kanbrix Actions CI/CD workflow runs, per-job logs, commit statuses, AES-256-GCM encrypted repository secrets, self-hosted runner polling protocol (`FOR UPDATE SKIP LOCKED`), and AI CI failure triage.
   - `github`: Connections to GitHub with an access token, a webhook or both: the signed webhook address, the client that only reads GitHub's API, and the background workers that store the branches, pull requests and builds of chosen repositories, from messages and answers, with the issue keys they name.
   - `development`: The branches, pull requests and builds of an issue, from GitHub and from Kanbrix's own repositories, and the corrections people make to them.
   - `packages` *(v1.3.0)*: Built-in Package & OCI Container Registry (`oci`, `npm`, `cargo`, `pypi`, `generic`) with zero-copy streaming downloads via Local/S3 storage and OCI Distribution Spec `/v2/` endpoints.
   - `federation` *(v1.3.0)*: ForgeFed / ActivityPub repository actors (`/ap/repos/...`), WebFinger discovery (`/.well-known/webfinger`), and Enterprise SCIM 2.0 directory sync (`/api/v1/scim/v2/Users`).
   - `system`: Health/readiness checks, live system status (`/api/v1/system/status`), Prometheus `/metrics`, and automated local + cloud (Google Drive / OneDrive) instance backups.
   - `notifications`: In-app notification triggers and unread counters.
   - `audit`: Immutable activity tracking and CSV/JSON export for workspace events.
3. **Tenant Isolation**: Every database interaction enforces the workspace boundary. Client requests are never trusted regarding tenant access; access is verified against authenticated session state (or scoped PAT, runner, or SCIM token).
4. **Strong Typing & Safety**: SQLx provides compile-time query verification and parameterized execution preventing SQL injection. Serde and TypeScript/Zod guarantee strict contract serialization. Bare Git repositories are keyed by UUID on disk (`GIT_REPOS_PATH/<uuid>.git`) with strict ref/OID/path validation to prevent path traversal or shell injection.

## Backend Layers

- **Routes / Handlers**: Thin Axum handlers deserializing input, applying auth extractors, invoking domain services, and returning structured responses.
- **Extractors & Middleware**: Authenticated user extractor, workspace permission guard, rate limiting, request tracing, CORS, security headers.
- **Domain Services**: Business logic, status state transitions, atomic issue number generation, notification dispatch.
- **Repositories**: Direct SQLx queries using PostgreSQL connection pools (or MariaDB 10.11+ / 11.x via the `kanbrix-mariadb-bridge` wire-protocol compatibility layer in `apps/mariadb-bridge`; see [MARIADB.md](MARIADB.md)).
- **Caching**: Configurable native Rust in-memory `std::sync::RwLock<HashMap>` metadata & zero-copy `Bytes` file cache (`CACHE_BACKEND=memory|redis|tiered|disabled`), operating standalone without external services or paired with Redis/Valkey L2 (see [CACHING.md](CACHING.md)).
- **Frontends**: Full React/TypeScript SPA (`apps/web`) plus a zero-npm, zero-external-crate pure Rust WebAssembly frontend (`apps/web-wasm`, optionally served directly by `kanbrix-api` via `FRONTEND_STATIC_DIR`; see [WASM-FRONTEND.md](WASM-FRONTEND.md)).
- **Database Migrations**: Versioned SQL files managed by SQLx migrations (with a generated MariaDB schema in `deploy/mariadb/schema.sql`).

## Database Schema Model

```mermaid
erDiagram
    USERS ||--o{ SESSIONS : has
    USERS ||--o{ USER_SSH_KEYS : registers
    USERS ||--o{ WORKSPACE_MEMBERS : belongs_to
    WORKSPACES ||--o{ WORKSPACE_MEMBERS : contains
    WORKSPACES ||--o{ WORKSPACE_TEAMS : groups
    WORKSPACES ||--o{ PROJECTS : contains
    WORKSPACES ||--o{ LABELS : defines
    WORKSPACES ||--o| WORKSPACE_AI_BOT_SETTINGS : configures
    WORKSPACES ||--o{ CI_RUNNERS : registers
    WORKSPACES ||--o{ REGISTRY_PACKAGES : hosts
    WORKSPACES ||--o{ SCIM_TOKENS : provisions
    PROJECTS ||--o{ PROJECT_BOARDS : organizes
    PROJECTS ||--o{ PROJECT_MILESTONES : tracks_goals
    PROJECTS ||--o{ PROJECT_RELEASES : ships
    PROJECT_RELEASES ||--o{ RELEASE_ASSETS : attaches
    PROJECTS ||--o{ PROJECT_DOCS : documents
    PROJECT_DOCS ||--o{ PROJECT_DOC_VERSIONS : versions
    PROJECT_DOCS ||--o{ PROJECT_DOC_COMMENTS : discusses
    PROJECTS ||--o{ ISSUE_STATUSES : configures
    PROJECTS ||--o{ SPRINTS : plans
    PROJECTS ||--o{ ISSUES : tracks
    PROJECTS ||--o{ REPOSITORIES : hosts_code
    REPOSITORIES ||--o{ BRANCH_PROTECTION_RULES : protects
    REPOSITORIES ||--o{ PULL_REQUESTS : reviews
    PULL_REQUESTS ||--o{ PR_REVIEWS : receives
    PULL_REQUESTS ||--o{ PR_COMMENTS : annotates
    REPOSITORIES ||--o{ CI_WORKFLOW_RUNS : executes
    CI_WORKFLOW_RUNS ||--o{ CI_JOBS : splits_into
    REGISTRY_PACKAGES ||--o{ REGISTRY_PACKAGE_VERSIONS : publishes
    ISSUES ||--o{ ISSUE_ASSIGNEES : assigned_to
    ISSUES ||--o{ COMMENTS : has
    ISSUES ||--o{ ISSUE_LABELS : tagged_with
    LABELS ||--o{ ISSUE_LABELS : tags
    ISSUES ||--o{ ACTIVITY_LOGS : logs
    USERS ||--o{ NOTIFICATIONS : receives
```

## Concurrency & Data Integrity

- **Per-Project Issue Numbers**: Generated inside transactions with `UPDATE projects SET issue_counter = issue_counter + 1 WHERE id = $1 RETURNING issue_counter`. This guarantees gapless, collision-free human identifiers (e.g., `APP-101`) even under heavy concurrent load.
- **Kanban Order**: Manual ordering uses numeric `position` floating coordinates or dense indexing updated via reorder requests.
- **Optimistic Concurrency**: Issues track `updated_at` timestamps to reject stale edits and prevent conflicting overrides.
