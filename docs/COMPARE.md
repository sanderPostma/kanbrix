# Kanbrix vs Jira Cloud, Linear, Plane & Forgejo

Comparing self-hosted open-source issue tracking and project management tools for software engineering teams.

## Side-by-Side Feature & Cost Comparison

| Feature | Kanbrix (v1.4.0) | Jira Cloud | Linear | Plane (CE) | Forgejo |
| --- | :---: | :---: | :---: | :---: | :---: |
| **License** | **GNU AGPL-3.0** | Proprietary | Proprietary | AGPL-3.0 | GPL-3.0 |
| **Per-seat pricing** | **$0 (Self-hosted)** | \$8–\$17+/user/mo | \$8–\$14+/user/mo | Paid tiers | \$0 (Self-hosted) |
| **Minimum hardware** | **1 vCPU · 1 GB RAM · 10 GB SSD** | Cloud SaaS | Cloud SaaS | 2+ vCPU · 4–8 GB RAM | 1–2 vCPU · 1–2 GB RAM |
| **Backend stack** | **Rust (Axum) + PostgreSQL** | Cloud SaaS | Cloud SaaS | Python / Next.js | Go |
| **Single Docker Compose deploy** | **Yes (~15s prebuilt)** | No | No | Yes (multi-container) | Yes |
| **Kanban, Scrum, Sprints, WIP, Swimlanes** | **Yes** | Yes | Partial | Yes | Basic boards |
| **Multi-board per project + Portfolio** | **Yes** | Enterprise | Business | Paid | No |
| **Project Docs + Public Share & Highlight Comments** | **Yes (Built-in)** | Confluence (extra \$) | No | Basic pages | Git Wiki |
| **Public Customer Roadmap & Feature Voting** | **Yes (Built-in)** | Add-on (extra \$) | No | Paid | No |
| **SLA Countdown Policies & Recurring Issues** | **Yes (Built-in)** | JSM (extra \$) | No | Paid | No |
| **Milestones, Org Teams & SHA-256 Release Assets** | **Yes (Built-in)** | Partial | Cycles | Cycles | Yes |
| **Native Git Hosting (Smart HTTP, Code Browser, SSH Keys)** | **Yes (Built-in)** | Bitbucket (extra \$) | No | No | Yes |
| **Pull Requests, Inline Diff Review & AI Code Reviewer** | **Yes (with AI Bot)** | Bitbucket (extra \$) | No | No | Yes (no AI) |
| **Self-Hosted CI/CD Actions Runners & AI Failure Triage** | **Yes (with AI Bot)** | Pipelines (extra \$) | No | No | Yes (no AI) |
| **Package & OCI Container Registry (`/v2/`, npm, Cargo)** | **Yes (Built-in)** | External | No | No | Yes |
| **ForgeFed / ActivityPub & Enterprise SCIM 2.0** | **Yes (Included)** | Atlassian Guard (\$\$) | Enterprise (\$\$) | Paid | Beta |
| **Built-in AI Bot (BYO OpenAI/Grok/OpenRouter)** | **Yes** | Rovo (extra \$) | Limited | Paid | No |
| **Native MCP Server (OAuth 2.1 + stdio)** | **Yes** | Beta | Limited | No | No |
| **OIDC / Keycloak SSO + 2FA + Audit CSV/JSON** | **Yes (Included)** | Atlassian Guard (\$\$) | Enterprise (\$\$) | Paid | Yes |
| **Import from Jira, GitHub, Linear, Forgejo/Gitea** | **Yes** | — | Jira/GitHub | Jira/GitHub | GitHub/GitLab |

## Why Engineering Teams & Companies Choose Kanbrix

1. **Zero per-seat SaaS lock-in:** Deploy a single Rust binary + PostgreSQL on your own VPC, on-premise server, Kubernetes cluster (`deploy/helm/kanbrix`), or Docker host under **GNU AGPL-3.0**.
2. **All-in-one without paid add-ons:** Jira requires separate Confluence, Bitbucket, Pipelines, Jira Service Management (SLA), and Atlassian Guard (SSO/SCIM) licenses. Kanbrix v1.4.0 bundles boards, project docs, native Git hosting, pull requests with AI review, CI/CD Actions, OCI/npm/Cargo/generic package registry, public roadmaps, SLA countdowns, recurring issues, milestones, release binary assets, ForgeFed federation, SCIM 2.0, and Keycloak SSO out of the box.
3. **Built for AI-assisted development:** Connect ChatGPT, Claude, Cursor, GitHub Copilot, and Claude Code directly to your board via the built-in **Model Context Protocol (MCP)** server, or run your own OpenAI-compatible AI Bot directly inside tickets.
4. **Low memory footprint:** Rust + Axum + PostgreSQL runs comfortably on a small VPS with fast sub-millisecond query latency and real-time WebSocket board updates.

## Migrate in Minutes

- [Self-host Kanbrix with Docker Compose](DEPLOYMENT.md)
- [Import existing projects from Jira](IMPORT-FROM-JIRA.md)
- [Connect coding assistants via MCP](MCP.md)
- [Configure Keycloak OIDC SSO](KEYCLOAK.md)
