<div align="center">

# Kanbrix

**Self-hosted Jira + GitHub + CI/CD Actions + OCI/Package Registry in one Rust binary (~40 MB RAM).**

[![CI](https://github.com/toozuuu/kanbrix/actions/workflows/ci.yml/badge.svg)](https://github.com/toozuuu/kanbrix/actions/workflows/ci.yml)
[![Container Images](https://github.com/toozuuu/kanbrix/actions/workflows/publish.yml/badge.svg)](https://github.com/toozuuu/kanbrix/pkgs/container/kanbrix-api)
[![License: AGPL v3](https://img.shields.io/badge/License-AGPL_v3-blue.svg)](LICENSE)
[![GitHub Pages Demo](https://img.shields.io/badge/Demo-Live-brightgreen.svg)](https://toozuuu.github.io/kanbrix/#demo)
[![Deploy to Render](https://render.com/images/deploy-to-render-button.svg)](https://render.com/deploy?repo=https://github.com/toozuuu/kanbrix)

Run Kanban & Scrum boards, shareable docs, native Git hosting, AI-reviewed pull requests, self-hosted CI/CD runners, an OCI/npm/Cargo registry, Keycloak SSO, SCIM 2.0, and an MCP server on a $4/mo VPS or Kubernetes—with **zero per-seat fees** and **no enterprise paywall** under AGPL-3.0.

[Live Demo](https://toozuuu.github.io/kanbrix/#demo) · [15s Quick Start](#quick-start) · [Manual Install (No Docker)](docs/MANUAL-INSTALL.md) · [WASM UI (Zero npm)](docs/WASM-FRONTEND.md) · [MariaDB Bridge](docs/MARIADB.md) · [Caching](docs/CACHING.md) · [Compare vs Jira & Linear](docs/COMPARE.md) · [Import from Jira](docs/IMPORT-FROM-JIRA.md) · [GitHub Link](docs/GITHUB.md) · [MCP for AI Agents](docs/MCP.md) · [Roadmap](docs/ROADMAP.md)

</div>

```mermaid
flowchart LR
  Clients["Browser UI · Git CLI · Docker/npm/Cargo · AI Agents (MCP)"] --> Proxy["Nginx / Caddy"]
  Proxy -->|"/api · /git · /v2 · /ap · WS"| API["Kanbrix API (Rust / Axum ~40 MB RAM)"]
  API --> PG["PostgreSQL"]
  API --> Redis["Redis"]
  API --> Store["Local / S3 Storage + Bare Git Repos"]
  API -.->|"FOR UPDATE SKIP LOCKED"| Runners["Self-Hosted CI Runners"]
  Proxy -.->|"Optional OIDC"| SSO["Keycloak SSO"]
```

## Quick start

Runs on **1 vCPU / 1 GB RAM** (`linux/amd64` & `linux/arm64`) in ~15 seconds using prebuilt GHCR images (requires Git and Docker Compose):

```sh
git clone https://github.com/toozuuu/kanbrix.git
cd kanbrix
docker compose -f docker-compose.yml -f docker-compose.prebuilt.yml up -d --no-build --pull always --wait
```

1. Open [http://localhost:5173](http://localhost:5173) and register an account.
2. On the Projects page, click **Load sample project** to seed boards, sprints, docs with Mermaid diagrams, a live Git repo, an open PR with AI review, CI runs, and OCI/npm packages in one click.

<details>
<summary>Build from source instead (requires 2+ vCPU and 4 GB RAM)</summary>

```sh
git clone https://github.com/toozuuu/kanbrix.git
cd kanbrix
docker compose up --build --wait
```

</details>

| Service | Local URL |
| --- | --- |
| Web UI | http://localhost:5173 |
| Code & Git Smart HTTP | http://localhost:5173/code · `http://localhost:5173/git/<workspace>/<repo>.git` |
| Package & OCI Registry | http://localhost:5173/packages · `http://localhost:5173/v2/` |
| API readiness & Prometheus metrics | http://localhost:8080/ready · http://localhost:8080/metrics |
| Swagger UI | http://localhost:8080/swagger-ui |

## Why Kanbrix v1.4.0?

Everything—including **Keycloak SSO, SCIM 2.0, Private Projects, AI Bot, and MCP**—ships in the AGPL-3.0 open-source build with no feature paywalls.

| Capability | Kanbrix v1.4.0 | Jira Cloud | Linear | Plane (CE) | Forgejo |
| --- | :---: | :---: | :---: | :---: | :---: |
| Self-hosted single Docker Compose & Helm | Yes | No | No | Yes | Yes |
| Lightweight Rust + React stack | Yes | — | — | Python/Next | Go |
| Kanban, Scrum, List, Timeline, Calendar, Releases | Yes | Yes | Partial | Yes | Basic |
| Built-in Project Docs + public share links | Yes | Confluence ($$) | No | Pages | Wiki |
| Native Git Hosting (Smart HTTP, Code Browser, SSH Keys) | Yes | Bitbucket ($$) | No | No | Yes |
| Pull Requests, Inline Diff Review & AI Code Reviewer | Yes | Bitbucket ($$) | No | No | Yes (no AI) |
| Self-Hosted CI/CD Actions Runners & AI Failure Triage | Yes | Pipelines ($$) | No | No | Yes (no AI) |
| Built-In Package & OCI Container Registry (`/v2/`) | Yes | External | No | No | Yes |
| Milestones, Org Teams & SHA-256 Release Assets | Yes | Partial | Cycles | Cycles | Yes |
| Public Roadmap, SLA Countdowns & Recurring Issues | Yes | JSM ($$) | No | Paid | No |
| ForgeFed / ActivityPub & Enterprise SCIM 2.0 | Yes | Atlassian Guard ($$) | Enterprise | Paid | Beta |
| Native AI Bot + MCP OAuth 2.1 server | Yes | Rovo ($$) | Limited | Paid | No |
| Open-source license | AGPL-3.0 | Proprietary | Proprietary | AGPL-3.0 | GPL-3.0 |

## Features

- **Boards, sprints & roadmaps** — Multi-board projects, Workspace Portfolio dashboard, drag-and-drop Kanban with live SLA countdown badges, inline quick-edit List, Timeline, Calendar, Summary, Milestones & SHA-256 release assets, AI-drafted release notes, public customer Roadmap & feature voting (`/roadmap/:slug`), recurring issues, JQL-style filters (`OR`, lists, `points:>=5`), and CSV/JSON export
- **Native Git hosting & Code Browser (`/code`)** — Bare Git repos via Smart HTTP v1 (`git clone`/`push`/`pull` with PATs), branch/tag switcher, line-numbered code viewer, `README.md` preview, commit log with `Verified` signature badges and diffs, `.tar.gz` archives, Branch Protection Rules, and OpenSSH public key management
- **Pull Requests & AI Code Review** — Unified diffs, resolvable inline line comments, Merge / Squash / Rebase strategies, auto-closing `Closes KEY-123`, branch protection checks, and one-click **Review with AI Bot**
- **Kanbrix Actions (CI/CD)** — Self-hosted workspace runners (`kbx_run_...`) with atomic `FOR UPDATE SKIP LOCKED` job dispatch, live logs, commit check statuses, masked CI secrets, and one-click **Explain failure with AI Bot**
- **Package & OCI Registry (`/packages`)** — Built-in **OCI / Docker Registry v2** (`/v2/`), **npm**, **Cargo Sparse Index**, **PyPI**, and **Generic** artifact hosting backed by Local or S3 streaming with SHA-256 digests
- **Docs, AI Bot & MCP** — Shareable project docs (`View only`, `Can comment`, `Can edit`) with highlight-to-comment, highlight-to-issue, and dark-mode Mermaid; built-in AI Bot (OpenAI, Grok/xAI, OpenRouter, custom OpenAI-compatible); OAuth 2.1 + stdio MCP connector ([MCP guide](docs/MCP.md) · [Remote HTTPS OAuth](docs/MCP-OAUTH-HTTPS.md))
- **Enterprise, Federation & Migration** — Org Teams, SCIM 2.0 (`/api/v1/scim/v2/Users`), ForgeFed / ActivityPub & WebFinger, private projects, audit log CSV/JSON export, Prometheus `/metrics`, Slack/Discord/Teams cards, and importers for **Jira**, **GitHub**, **Forgejo/Gitea**, **Linear**, and CSV/JSON

## Screenshots

### Kanban board

![Customer Portal Kanban board with five workflow columns, color-coded labels, and issue priorities](docs/screenshots/kanban-board.png)

### Pull Requests & AI Code Review

![Pull request view showing auto-closed issues, merge controls, inline review approvals, and Kanbrix AI Bot code review](docs/screenshots/pull-request-review.png)

### Kanbrix Actions (CI/CD) & AI Failure Triage

![CI/CD workflow runs, terminal runner logs, and one-click AI failure diagnosis](docs/screenshots/ci-actions.png)

### Package & OCI Container Registry

![Built-in OCI/Docker v2, npm, Cargo, PyPI, and generic package registry with SHA-256 digests](docs/screenshots/package-registry.png)

<details>
<summary>More screenshots (Code Browser, Portfolio, Dashboard, Ticket Details, Docs, Settings)</summary>

### Native Git hosting & Code Browser

![Self-hosted bare Git repository browser with Smart HTTP clone URL, ForgeFed actor, file tree, and README preview](docs/screenshots/code-browser.png)

### Workspace Portfolio & Governance

![Cross-project portfolio health, team workload, overdue tracking, and upcoming releases](docs/screenshots/portfolio.png)

### Project dashboard

![Customer Portal dashboard showing issue counts, assignments, deadlines, and workload reports](docs/screenshots/project-dashboard.png)

### Ticket details

![Ticket details with a formatted description, member mentions, development commands, estimates, and time tracking](docs/screenshots/ticket-details.png)

### My Work

![My Work with open assignments organized by issue, project, status, and due date](docs/screenshots/my-work.png)

### Project docs

![Customer Portal docs with a page tree and the portal release checklist](docs/screenshots/project-docs.png)

### Settings

![Settings with section navigation, the workspace profile, and project management](docs/screenshots/settings.png)

### Landing page

![Kanbrix landing page with the interactive release board, project docs, and ticket tools](docs/screenshots/landing.png)

</details>

## Production & Cloud Deployment

Set `SITE_URL` (public HTTPS origin) and `POSTGRES_PASSWORD`, then deploy in ~15 seconds with prebuilt GHCR images:

```sh
docker compose -f docker-compose.production.yml -f docker-compose.prebuilt.yml up -d --pull always --wait
```

Optional HTTPS with Caddy:

```sh
# DOMAIN and SITE_URL=https://$DOMAIN in .env.production
docker compose --env-file .env.production \
  -f docker-compose.production.yml \
  -f docker-compose.caddy.yml up -d --build
```

Also included: 1-click [Render Blueprint](render.yaml), Kubernetes Helm chart (`deploy/helm/kanbrix/`), and full VPS/backup/upgrade steps in the [Deployment guide](docs/DEPLOYMENT.md).

## Hardware requirements

Because Kanbrix compiles to a native Rust binary (~40 MB runtime RAM) backed by PostgreSQL, Redis, and Nginx, it runs on modest hardware across `linux/amd64` and `linux/arm64`:

| Profile | Team Size | CPU | RAM | Disk | Notes |
| --- | --- | --- | --- | --- | --- |
| **Minimum (Prebuilt GHCR)** | 1–15 users | 1 vCPU | 1 GB | 10 GB SSD | ~350–500 MB idle RAM; great for a \$4–\$6/mo VPS or Raspberry Pi 4/5 |
| **Recommended (Team / Forge+)** | 15–100 users | 2 vCPU | 2–4 GB | 40 GB NVMe | Boards, Docs, Git hosting, Pull Requests, and Package Registry |
| **Organization / Cluster** | 100+ users | 4+ vCPU | 8 GB | 100 GB+ / S3 | Kubernetes Helm (`deploy/helm/kanbrix`), SCIM 2.0, heavy Git/OCI traffic |

- **Building from source** (`docker compose up --build`): **2+ vCPU and 4 GB RAM** (or 2 GB RAM + 2 GB swap) for Rust & Vite compilation.
- **Optional add-ons**: Bundled **Keycloak SSO** adds ~512 MB–1 GB RAM; **Kanbrix Actions CI runners** run on separate worker hosts sized for your pipelines.

## Everyday use

| Action | How |
| --- | --- |
| Create issue | Press **C** |
| Command palette | Press **.** or **/** |
| Switch board views | Press **1**–**5** (Board, List, Timeline, Calendar, Summary) or open **Releases** |
| Assign yourself | While editing, press **L**, then Save |
| Attachments | Drop files on an issue (up to 100 MiB each) |
| Share / AI context | **Copy issue link**, **Ask AI Bot**, or **Copy for AI** in the ticket header |
| Export issues | **CSV** / **JSON** in the board Display menu |
| Invite teammates & teams / SCIM | Team Members (`/members`) |
| Git, PRs & CI Actions | Code (`/code`) |
| OCI / npm / Cargo / Generic packages | Packages (`/packages`) |
| Import / AI Bot / sync | Settings → Integrations |
| Live System Status | Settings → System (`/settings?view=system`) |
| Try everything in one click | **Load sample project** on the Projects page |
| MCP for coding agents | [docs/MCP.md](docs/MCP.md) |

Boards refresh when teammates change issues. Dashboard reports cover up to 90 days of workflow history (lead time from creation, cycle time from first In Progress). The UI is English-only.

## Configuration highlights

- **Organization settings** — Draft branding, calendars, issue forms, roles, and templates; publish revisions; export/import history
- **Built-in AI Bot** — Configure OpenAI, Grok (xAI), OpenRouter, or custom OpenAI-compatible endpoints under Settings → Integrations for ticket assistance and `@bot` auto-replies
- **Webhooks & automation** — Manage destinations and rules under Settings → Integrations (env-based destinations still supported)
- **GitHub link** — Show the branches, pull requests and builds of an issue, set up with an access token or a webhook under Settings → Integrations ([guide](docs/GITHUB.md))
- **Email** — Configure SMTP/provider under Settings for invitations and password reset
- **OIDC SSO & Keycloak** — Set `OIDC_ISSUER` and `OIDC_CLIENT_ID` (see `.env.example`), or run `docker compose -f docker-compose.yml -f docker-compose.keycloak.yml up --build` for a pre-configured Keycloak stack with Single Logout and optional role sync ([Keycloak guide](docs/KEYCLOAK.md))
- **Attachments** — Local volume by default; set `STORAGE_BACKEND=s3` for S3-compatible storage

Details: [Deployment](docs/DEPLOYMENT.md) · [Manual Install (No Docker)](docs/MANUAL-INSTALL.md) · [Caching (In-Memory + Redis)](docs/CACHING.md) · [MariaDB Bridge](docs/MARIADB.md) · [WASM Frontend (Zero npm)](docs/WASM-FRONTEND.md) · [Keycloak](docs/KEYCLOAK.md) · [GitHub Link](docs/GITHUB.md) · [Architecture](docs/ARCHITECTURE.md) · [API](docs/API.md)

## Development

```sh
# API (Rust) — needs a migrated PostgreSQL database
cargo test

# Web (Node.js 24+)
cd apps/web
npm ci
npm run lint
npm test
npm run build

# Refresh OpenAPI client types with the API running
npm run generate:api
```

| Path | Role |
| --- | --- |
| `apps/api` | Rust / Axum API, native `RwLock<HashMap>` + Redis cache, and migrations |
| `apps/web` | Full React / Vite frontend |
| `apps/web-wasm` | Zero-npm, zero-external-crate pure Rust WebAssembly frontend |
| `apps/mariadb-bridge` | PostgreSQL v3 wire-protocol compatibility bridge for MariaDB 10.11+ / 11.x |
| `apps/mcp` | MCP ticket connector |
| `deploy` | Dockerfiles, Nginx, Caddy, Helm, and MariaDB schema (`deploy/mariadb/schema.sql`) |

More: [Development guide](docs/DEVELOPMENT.md) · [Contributing](CONTRIBUTING.md)

## Contributing & Community

Contributions are very welcome! Great starter areas:

- **Community translations** — Add new locale files alongside `apps/web/src/i18n/`
- **Importers & webhook formatters** — Expand issue importers or chat notification cards
- **Bug reports & feature requests** — Open an issue via [GitHub Issues](https://github.com/toozuuu/kanbrix/issues)

If Kanbrix saves your team time or per-seat fees, **give the repo a star** or [Buy Me a Coffee](https://buymeacoffee.com/toozuuu).

## License

Kanbrix is licensed under the [GNU Affero General Public License v3.0 (AGPL-3.0)](LICENSE). You are free to self-host, modify, and use Kanbrix for personal or commercial teams; if you run a modified version as a network service, you must make your modified source available under AGPL-3.0. For commercial licensing exceptions, contact `sachindilshan040@gmail.com`.
