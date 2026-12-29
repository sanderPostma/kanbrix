# Changelog

All notable changes to Kanbrix will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [1.4.0] - 2026-12-29

### Added

- **Native Rust In-Memory `RwLock<HashMap>` + Tiered Redis Cache (`CACHE_BACKEND`)**:
  - Implemented dependency-free `InMemoryCache` (`get`, `set`, `remove`, `remove_prefix`, `contains`, `clear`, `len`, `is_empty`, TTL expiration, bounded eviction, memory accounting) and zero-copy `InMemoryBytesCache` (`bytes::Bytes`) in `apps/api/src/common/cache.rs`.
  - Added configurable `CACHE_BACKEND=memory|redis|tiered|disabled` (defaulting to `tiered` when `REDIS_URL` is set and `memory` when unset), wired into projects, workspace configuration, project docs, issue attachments (storage-stamped for range/mutation consistency), and user avatars.
  - Exposed cache backend, entry/file counts, hits/misses, and estimated memory usage in `GET /api/v1/system/status`, `/settings?view=system`, and Prometheus `/metrics`, plus a multi-threaded benchmark (`apps/api/examples/cache_benchmark.rs`) and `docs/CACHING.md`.
- **MariaDB 10.11+ / 11.x Compatibility Bridge & Schema**:
  - Added backend detection (`DB_BACKEND=mariadb`, `MARIADB_BRIDGE_URL`, `SKIP_MIGRATIONS`) and PostgreSQL-to-MariaDB SQL dialect translation in `apps/api/src/common/db.rs`.
  - Added standalone Rust PostgreSQL v3 wire-protocol compatibility bridge (`apps/mariadb-bridge/`), complete generated 79-table MariaDB schema (`deploy/mariadb/schema.sql`, generator/verifier in `scripts/generate-mariadb-schema.mjs` and `scripts/test-mariadb-schema.mjs`), `docker-compose.mariadb.yml`, and `docs/MARIADB.md`.
- **Zero-npm Pure Rust WebAssembly Frontend (`apps/web-wasm/`)**:
  - Added a standalone, zero-npm, zero-external-crate pure Rust WebAssembly client covering auth, workspaces, projects, Kanban board (drag-and-drop & WIP limits), issue details/comments, sprints/backlog, project docs, and system/cache diagnostics with strict CSP (`script-src 'self' 'wasm-unsafe-eval'`).
  - Added optional `FRONTEND_STATIC_DIR` support in `kanbrix-api` (`apps/api/src/routes.rs`) to serve the compiled WASM UI directly without Node.js or Nginx, plus `scripts/build-wasm-web.sh`, `deploy/Dockerfile.web-wasm`, and `docs/WASM-FRONTEND.md`.
- **Bare-Metal / Jail Manual Install Guide (No Docker, Podman, or Kubernetes)**:
  - Added step-by-step installation instructions for **Arch Linux (`pacman`)**, **Debian/Ubuntu (`apt`)**, and minimal security jails/chroots in `docs/MANUAL-INSTALL.md` with hardened `systemd` units and Nginx/Caddy configs.

### Changed

- Promoted all packages (`kanbrix-api`, `kanbrix-web`, `kanbrix-mcp-server`, `kanbrix-web-wasm`, `kanbrix-mariadb-bridge`, `@kanbrix/api-contract`), Helm chart, OpenAPI spec, and landing page stable version to `1.4.0`.

### Security

- Upgraded `hono` to `4.13.28` in `apps/mcp/package-lock.json` (GHSA-fchq-xxfc-3c5m).
- Added strict integer type & immature-timestamp validation for OIDC `exp`/`nbf` claims in `apps/api/src/domain/auth/oidc.rs` (defense against CVE-2026-25537).
- Hardened Alpine container builds in `deploy/upgrade-alpine-openssl.sh` (`busybox`, `sqlite-libs`, `nodejs`, `openssl`), replaced Go-compiled `/usr/local/bin/gosu` in `deploy/Dockerfile.service` with pure-C `su-exec` (eliminating 30 Go stdlib CVEs including CRITICAL CVE-2025-68121), hardened `Dockerfile.web-wasm` and `apps/mariadb-bridge/Dockerfile` to run non-root, and capped incoming PostgreSQL wire frames in `apps/mariadb-bridge`.

## [1.3.0] - 2026-12-08

### Added

- **Kanbrix Forge+ — Phase 1 (Dev Hub Foundations)**:
  - **Project Milestones** (`project_milestones`, `issues.milestone_id`): Create, close/reopen, and track open/closed issue progress rollups inside the Releases & Milestones view.
  - **Release Binary Assets** (`release_assets`): Upload and download release artifacts up to 100 MiB via pluggable Local/S3 storage with automatic SHA-256 checksums and download counters.
  - **Organization Teams** (`workspace_teams`, `workspace_team_members`, `project_team_permissions`): Group members into permissioned teams directly from Team Members (`/members`).
  - **Forgejo / Gitea Importer**: Added SSRF-pinned Forgejo & Gitea (including Codeberg) issue preview/import support alongside Jira, GitHub, and Linear.
- **Kanbrix Forge+ — Phase 2 (Native Git Hosting & Code Browser)**:
  - **Self-Hosted Bare Git Hosting & Smart HTTP v1** (`/git/{workspace}/{repo}.git`): Safe bare-repository storage (`GIT_REPOS_PATH`, 250 MiB pack limit) supporting `git clone`/`push`/`pull` via Basic Auth (PAT `kbx_pat_...` or email+password), anonymous clones on `public` repos, `.tar.gz` archives, and `git` installed in the API Docker runtime.
  - **Code Browser UI (`/code`)**: Repository switcher, New Repository modal (auto-initialized with `README.md`), HTTPS clone URL copy, branch/tag selector, file tree & breadcrumb navigation, line-numbered code viewer, inline `README.md` preview, commits log with syntax-colored diffs, and **Branch Protection Rules** (`block_deletion`, `block_force_push`, `require_pr`, `required_approvals`, `require_status_checks`).
  - **SSH Public Keys** (`/api/v1/auth/ssh-keys`): Manage OpenSSH public keys (ED25519, RSA, ECDSA, SK) with automatic `SHA256:` fingerprints in Personal Settings.
- **Kanbrix Forge+ — Phase 3 (Native Pull Requests, Inline Code Review & AI Code Reviewer)**:
  - **Pull Requests & Merge Engine**: Open/close/reopen PRs across branches, inspect changed files & unified diffs, submit Approve/Request Changes/Comment reviews, post resolvable inline line comments, merge with **Merge Commit**, **Squash & Merge**, or **Rebase & Merge** (enforcing branch protection approvals and CI status checks), and auto-close linked Kanbrix issues (`Closes|Fixes|Resolves KEY-123`) on merge.
  - **AI Code Reviewer**: One-click **Review with AI Bot** (`POST /api/v1/repositories/{repo_id}/pulls/{pr_id}/ai-review`) analyzing PR diffs for panic hotspots, debug leftovers, TODOs, security patterns, and test coverage.
- **Kanbrix Forge+ — Phase 4 (Kanbrix Actions CI/CD & Self-Hosted Runners)**:
  - **Workflow Runs, Self-Hosted Runners & Commit Statuses**: Register workspace runners (`kbx_run_...`), claim queued jobs atomically (`FOR UPDATE SKIP LOCKED`), stream job completion logs, report commit check statuses, manage write-only masked CI secrets, and diagnose failed runs with one-click **Explain failure with AI Bot** (`POST /api/v1/repositories/{repo_id}/runs/{run_id}/ai-triage`).
- **Kanbrix Forge+ — Phase 5 (Built-In Package & OCI Container Registry)**:
  - **Multi-Ecosystem Registry (`/packages`)**: Built-in **OCI / Docker Registry v2** (`/v2/`), **npm** metadata, **Cargo Sparse Index**, **PyPI**, and **Generic** package upload/download backed by zero-copy streaming Local/S3 storage with automatic SHA-256 digests and CLI setup snippets.
- **Kanbrix Forge+ — Phase 6 (ForgeFed / ActivityPub Federation & Enterprise SCIM 2.0)**:
  - **ForgeFed & WebFinger**: RFC 7033 WebFinger (`/.well-known/webfinger`) and ActivityPub Repository actor, inbox, and outbox (`/ap/repos/{workspace}/{repo}`) for public repositories, plus `Verified` GPG/SSH commit signature badges in the Code Browser.
  - **Enterprise SCIM 2.0 Provisioning**: RFC 7644 `/api/v1/scim/v2/Users` endpoint authenticated with workspace `kbx_scim_...` Bearer tokens, managed in Team Members (`/members`).
- **Full Showcase "Load sample project"**: Upgraded `POST /api/v1/workspaces/{id}/sync/seed-demo` to seed 10 enriched issues, 3 sprints, Bug Triage board, saved filters, SLA policies, Public Roadmap, 3 docs with Mermaid diagram, milestones, releases + SHA-256 binary asset, components, intake form, team, live multi-file bare Git repo (`main`, `feature/oauth-pkce`, `v1.0.0`), PR `#1` with reviews & inline comment, CI runner + passing/failing runs, OCI/npm/generic packages, and ForgeFed outbox activity.
- **Live System Status & Prometheus Metrics**: Added `GET /api/v1/system/status` (registered in OpenAPI), `GET /metrics` (Prometheus text format), and a live **System status** panel on `/settings?view=system` showing API uptime, PostgreSQL latency & connection pool metrics, Redis cache status, storage backend, and active WebSocket subscribers.
- **Kubernetes Helm Chart & Render Blueprint**: Added a production Helm chart (`deploy/helm/kanbrix/`, updated with Git persistence, `/git`, `/v2`, `/ap` Ingress routes, and federation toggles) and 1-click Render Blueprint (`render.yaml`).
- **Technical SEO & Static Prerendering**: Added prerendered guide pages (`/compare`, `/docs/deployment`, `/docs/import-from-jira`, `/docs/mcp`, `/docs/keycloak`, `/docs/api`), rich JSON-LD (`SoftwareApplication`, `FAQPage`, `BreadcrumbList`, `TechArticle`), `sitemap.xml`, `llms.txt`, and `docs/COMPARE.md`.
- **Frontend i18n Foundation**: Added a zero-dependency typed localization layer (`apps/web/src/i18n/`) with English locale defaults.
- **Open-Source Community & CI Automation**: Added `.github/PULL_REQUEST_TEMPLATE.md`, `.github/dependabot.yml`, `lefthook.yml`, Trivy container scanning, automated GitHub Releases on `v*` tags, and `docs/OAUTH-GITHUB-GITLAB.md`.

### Changed

- Switched license to **GNU AGPL-3.0** (`LICENSE`).
- Promoted all packages (`kanbrix-api`, `kanbrix-web`, `kanbrix-mcp-server`, `@kanbrix/api-contract`), Helm chart, and the landing page stable version to `1.3.0`.
- Redesigned the landing page interactive preview board to match the real Kanbrix workspace shell (`Header`, collapsible `Sidebar`, `KanbanBoard`, `IssueCard`, and dark/light theme support).
- Resolved **100 Biome warnings**, **37 info diagnostics**, all **Clippy `-D warnings`** diagnostics, and Vite chunk size warnings (letting Mermaid split dynamically into small on-demand diagram chunks instead of one monolithic bundle).
- Optimized Nginx upstream keepalive/caching & SPA/Git/OCI/ActivityPub proxy routes, Vite chunk splitting (`es2022`), `IssueCard` memoization, `MarkdownEditor` HTML conversion gating, React Query cache defaults, Cargo release profile (`panic = "abort"`), and PostgreSQL composite/partial indexes.

### Fixed

- Fixed HTTP 500 on `GET /api/v1/projects/{project_id}` caused by decoding `workflow_revision` (`BIGINT`) into `i32` instead of `i64`.
- Fixed SQL queries referencing nonexistent `issues.identifier` instead of `issue_number` in SLA, roadmap, recurring issues, inbound email, and AI Bot handlers.
- Hardened AI Bot outbound requests through SSRF-pinned destinations and redacted `inbound_email_token` for non-admin workspace members.

## [1.2.0] - 2026-12-07

### Added

- **Multi-Board Support & Per-Board Dashboards**: Manage multiple boards per project with dedicated tickets (`board_id`), saved board filters, bulk "Move to board", and per-board Dashboard scoping (`/dashboard?board=<id>`).
- **Multiple Assignees**: Assign multiple teammates to a ticket (`issue_assignees`) with an autocomplete multi-select picker, stacked avatars, and multi-assignee search/filtering.
- **Built-in AI Bot**: Native workspace AI Bot supporting **OpenAI**, **Grok (xAI)**, **OpenRouter**, and custom OpenAI-compatible endpoints with ticket Summarize/Triage/Suggest reply/Ask actions and automatic `@bot` comment replies.
- **Jira-Style Board Releases**: One-click **Release** modal on the board to bundle completed Done issues into a version, a dedicated **Releases** view tab, and a board Release filter.
- **Ticket Flags & Custom Quick Filters**: Add/remove impediment flags with optional reasons on tickets and manage custom quick filters per project.
- **Linked Issue Autocomplete**: Live ticket suggestions when linking related issues.
- **Keycloak SSO & Identity Stack**: Added a one-command Keycloak Docker overlay (`docker-compose.keycloak.yml`) with a pre-configured `kanbrix` realm (`deploy/keycloak/kanbrix-realm.json`), `OIDC_INTERNAL_URL` back-channel support, RP-Initiated Single Logout (`OIDC_SINGLE_LOGOUT`), optional Keycloak role/group-to-workspace-role sync (`OIDC_ROLE_SYNC_WORKSPACE_SLUG`), optional `AUTH_ALLOW_LOCAL_LOGIN` toggle (keeping email/password login and registration enabled by default), MCP OAuth Keycloak configuration, and a full setup guide (`docs/KEYCLOAK.md`).
- **Public Shared Docs & Highlight-to-Comment**: Share any project doc publicly at `/shared/docs/:token` with per-doc access control (**View only**, **Can comment**, or **Can edit**), revocable/regeneratable links, and optimistic concurrency conflict protection (`expected_updated_at`); external edits automatically record version history snapshots attributed to the guest's name (restorable by workspace members), and both guests and members can highlight any section to post inline quoted comments or turn highlighted text directly into a tracked project issue (**Highlight-to-Create-Issue**).
- **Public Customer Roadmap & Feature Voting Portal**: Enable an opt-in public roadmap per project (`/roadmap/:slug`) grouped into **Planned**, **In Progress**, and **Shipped** with one-click feature upvoting and automatic linking to public intake forms.
- **AI Breakdown → One-Click Subtasks & AI Release Notes**: Added a **Break down** action in ticket AI Bot with a one-click **Create N subtasks** button, plus a **Draft with AI** release notes generator inside the board Release modal.
- **Inline Quick-Edit in List View**: Edit ticket **Priority**, **Due Date**, and **Status** directly inline on List view rows without opening the detail modal.
- **Native Slack, Discord & Microsoft Teams Webhooks**: Outgoing webhooks to `hooks.slack.com`, `discord.com/api/webhooks`, and Microsoft Teams (`*.webhook.office.com` / `*.logic.azure.com`) automatically format as rich Slack Block Kit cards, Discord Embeds, and Teams Adaptive Cards.
- **Private Projects (`is_private`) & Project Members Manager**: Restrict sensitive projects to workspace Owners/Admins and explicit project members, with a per-project Members picker modal.
- **Prebuilt Multi-Arch GHCR Compose Overlay**: Added `docker-compose.prebuilt.yml` and automatic `:main` multi-arch image publishing in `.github/workflows/publish.yml` for ~15-second production deployments without compiling on the server.
- **SLA Policies & Live Countdown Badges**: Configure per-priority first-response and resolution SLA targets per project, view live compliance % / breached counts, and see live SLA countdown / breach badges directly on Kanban cards and List view rows.
- **Recurring / Scheduled Issues**: Schedule repeating tasks (`daily`, `weekly`, `monthly`) per project with a 60-second background worker and one-click **Run now** trigger.
- **Workspace Portfolio Dashboard & Audit Log Export**: Added a cross-project `/portfolio` executive dashboard (project health, overdue alerts, team workload, upcoming releases) plus an **Audit Log** tab with search/filter and one-click **CSV / JSON** export.
- **Inbound Email-to-Ticket Webhook**: Enable a secret per-project webhook (`POST /api/v1/public/inbound-email/{token}`) to turn incoming support emails (Resend, Postmark, Mailgun, custom) into tickets or thread email replies by issue key (`KEY-123`).

### Changed

- Promoted all packages (`kanbrix-api`, `kanbrix-web`, `kanbrix-mcp-server`, `@kanbrix/api-contract`) and the landing page stable version to `1.2.0`.
- Redesigned the ticket modal header to a compact Jira-style breadcrumb and action bar, aligned typography across the app with Jira's Atlassian Design System scale, eliminated horizontal viewport overflow across Settings and workspace pages, and improved board search debouncing, avatar sizing, mobile close buttons, and dropdown spacing.

## [1.1.0] - 2026-12-03

### Added

- **MCP Resources & Workflow Prompts** (`apps/mcp`): Exposed `kanbrix://workspaces`, `kanbrix://projects`, `kanbrix://projects/{project}/docs`, `kanbrix://projects/{project}/sprints`, and `kanbrix://tickets/{reference}` resources plus `triage_backlog`, `break_down_epic`, and `draft_release_notes` prompts.
- **Copy for AI**: One-click **Copy for AI** button in ticket details to copy a formatted Markdown context bundle (metadata, description, and recent comments) for coding agents.
- **Calendar View**: Monthly due-date Calendar view (`CalendarView`) on the project board with month navigation, overdue styling, and an unscheduled issues section.
- **CSV & JSON Issue Export**: Export filtered project issues directly from the board toolbar as RFC-4180 CSV (with spreadsheet formula-injection neutralization) or JSON.
- **JQL-Style Query Operators**: Upgraded client query filtering (`queryFilter.ts`) with `OR` clauses, comma-separated multi-value lists (`priority:high,urgent`), relative duration shorthand (`updated:-7d`, `created:-24h`), story-point comparisons (`points:>=5`, `points:none`), and `resolution` filtering.
- **Epic & Parent Progress Rollups**: Rolled-up child issue completion bars and story-point totals in `BoardSummary`.
- **Control Chart**: Added a **Control Chart (rolling cycle time)** view in Project Reports plotting daily cycle time against a 7-day rolling average.
- **Transition Prompt Modal**: Added `TransitionPromptModal` for prompting resolution and an optional closing comment when completing issues.
- **UI/UX Upgrades**: Replaced board/My Work spinners with shimmer `BoardSkeleton` / `ListSkeleton` loaders, added interactive **Undo** action buttons to move toasts, added a hover **Copy key** button on Kanban cards, added `1`–`5` keyboard shortcuts for view switching, added view/theme actions to the Command Palette, made Mermaid diagrams dark-mode aware, and added a PWA `manifest.webmanifest`.
- **List Virtualization**: Added automatic windowing to `IssueList` when status sections exceed 40 issues.
- **Biome Linting & Expanded Tests**: Added Biome (`biome.json`) to `apps/web`'s `npm run lint`, fixed `useButtonType`, `noUnusedVariables`, `useIterableCallbackReturn`, and `noAssignInExpressions` diagnostics, and expanded frontend Vitest coverage to 60 test files (184 tests).

### Changed

- Promoted all packages (`kanbrix-api`, `kanbrix-web`, `kanbrix-mcp-server`, `@kanbrix/api-contract`) and the landing page stable version to `1.1.0`.
- Modularized `IssueDetailModal.tsx` (extracted `IssueActivitySection` and `MoveIssueModal`) and split `apps/web/src/lib/api.ts` into domain modules under `src/lib/api/`.

## [1.0.1] - 2026-12-02

### Added

- Cloud backup destinations for **Google Drive** and **Microsoft OneDrive** in **Settings → System → Instance backups**, including automatic upload on scheduled/manual backups and on-demand upload (`POST /api/v1/system/backups/{id}/upload-cloud`).
- Move project documentation pages between projects in the same workspace (`POST /api/v1/projects/{project_id}/docs/{doc_id}/move`).
- Subtask removal (`DELETE /api/v1/issues/{issue_id}/subtasks/{subtask_id}`) and direct attachment upload/removal for members with edit access on ticket details.
- GitHub Flavored Markdown (`remark-gfm`) table rendering in docs and issue descriptions, plus formatted Markdown and unsandboxed PDF attachment previews.

### Changed

- Restricted single-ticket deletion and bulk archiving to workspace **Owners**.
- Updated repository license to the **Kanbrix Non-Commercial License** (personal/non-commercial use; commercial use requires permission from `sachindilshan040@gmail.com`).
- Standardized workspace page container widths (`max-w-[112rem]`) and scrollbar gutters across all pages to match the Kanban board.

### Fixed

- Fixed the **Edit issue** button in ticket details reusing its DOM node as the **Save** submit button and immediately exiting edit mode.
- Fixed `SelectBox` dropdown width/alignment, single-line ellipsis truncation without overlapping the chevron, and docs sidebar tree hierarchy spacing.
- Fixed **Review changes** inline validation feedback and `<Button isLoading>` spinner sizing; polished **Integrations** settings cards.
- Fixed Kanban board drag-and-drop so cards can be dragged from anywhere on the card body and dropped reliably into empty column areas.

## [1.0.0] - 2026-12-02

### Added

- Optional `KANBRIX_WORKSPACE` and `kanbrix_list_workspaces` tool for multi-workspace MCP usage.
- Workspace discovery tools `kanbrix_list_members` and `kanbrix_list_labels`, plus `assigneeId`, `sprintId`, `storyPoints`, `dueDate`, and `labelIds` support on issue creation and updates.
- Project docs (`kanbrix_list_docs`, `kanbrix_create_doc`, `kanbrix_update_doc`) and sprint management (`kanbrix_create_sprint`, `kanbrix_start_sprint`, `kanbrix_complete_sprint`) MCP tools.
- Direct Personal Access Token (`KANBRIX_MCP_ALLOW_PAT=true`) authentication and `GET /health` endpoint on the HTTP MCP server.

### Changed

- Promoted all packages (`kanbrix-api`, `kanbrix-web`, `kanbrix-mcp-server`, `@kanbrix/api-contract`) to `1.0.0`.

## [0.2.3] - 2026-12-01

### Added

- Workspace owners can assign Admin, Member, or Viewer roles from Team Members. The Owner role is protected.
- Notifications and board changes appear in open tabs over WebSockets, with polling when the connection is unavailable.

### Changed

- Dialogs, new notifications, and toasts use Motion transitions and respect the system's Reduced Motion setting.
- The default PostgreSQL database is now `kanbrix`. Before starting the updated services on an existing installation, back up your data and [rename the existing `rusttrack` database in place](docs/DEPLOYMENT.md#rename-an-existing-rusttrack-database).

### Fixed

- Workspace invitations appear in Notifications for matching existing accounts. New users still claim invitations through the invitation link.
- The workflow editor shows the full “No limit” placeholder in the WIP limit field.

## [0.2.2] - 2026-12-01

### Added

- Create and revoke personal access tokens in Settings for API and MCP access.
- Deploy the MCP connector in Docker and connect over SSH.

### Changed

- Configure one MCP entry per workspace and share the site URL and access token across entries.

## [0.2.1] - 2026-12-01

### Fixed

- Keep external issue IDs separate by source. Imports report older issues with an unknown source when their IDs collide.
- Follow pagination in GitHub and Linear import previews and report when the preview limit is exceeded.
- Allow new manual and scheduled backups after an interrupted run.
- Preserve a successful sign-in when an older session check completes, and send returning signed-in users to the dashboard.
- Correct the documented attachment limit to 100 MiB per file.
- Align dashboard empty-state styles.

### Security

- Restrict instance backups to the configured instance operator.
- Require the invitation link to claim a workspace invitation.
- Validate outbound email webhook destinations and use patched OpenSSL packages in Docker images.

## [0.2.0] - 2026-12-01

### Added

- Ticket development tools with copyable Git commands, coding-tool setup, story points, estimates, and automation history.
- Built-in ticket timers with persistent time logs.
- Project docs with version history, shareable links, and member mentions.
- In-app mention notifications that open the relevant ticket, comment, or document.
- Workspace invitations and workspace and profile avatars.

### Changed

- My Work and Settings use the available workspace width.
- The default theme uses blue accents in light and dark modes.
- The browser tab title follows the selected project, and chart tooltips follow the app font setting.
- Desktop form controls use a compact height, with larger touch targets on touchscreens.

### Fixed

- Toast notifications stay visible and dismissible above dialogs.

## [0.1.0] - 2026-11-23

### Added
- Modular monolith backend architecture using Axum and Tokio.
- Database schema and migrations covering workspaces, projects, issues, comments, sprints, and activity logs.
- Multi-tenant workspace isolation on all database queries.
- Argon2id password hashing and server-side session authentication with secure cookies.
- React + TypeScript + Vite frontend with Tailwind CSS and accessible component library.
- Interactive Kanban board with drag-and-drop support and persistent ordering.
- Issue management (Task, Bug, Story, Epic) with status transitions and comments.
- Sprint planning and backlog management.
- Workspace switcher, project directory, and responsive modern dashboard.
- Docker Compose configuration for development and deployment.
- Complete documentation suite and GitHub Actions CI workflow.
