# Development Guide

Welcome to local development on Kanbrix!

## Prerequisites & Workstation Specs

- **Runtime tools:** Git, Docker + Compose v2, Node.js 24+, and Rust 1.94+ (`cargo`, `rustfmt`, `clippy`).
- **Recommended machine specs:** **2+ CPU cores, 8 GB+ RAM** (minimum 4 GB RAM + 2 GB swap for full Rust debug builds and Docker Compose stacks), and **10 GB+ free disk space** for `target/` and `node_modules/`.

## Monorepo Layout

- `apps/api`: Axum backend in Rust (issue tracking, native bare-Git engine, Smart HTTP, Pull Requests, Kanbrix Actions CI/CD, Package/OCI Registry, ForgeFed/SCIM 2.0, tiered native `RwLock<HashMap>` + Redis cache, and optional static WASM serving via `FRONTEND_STATIC_DIR`).
- `apps/web`: React + Vite + TypeScript frontend (also prerenders landing and docs pages via `scripts/render-home.mjs`).
- `apps/web-wasm`: Zero-npm, zero-external-crate pure Rust WebAssembly frontend (see [WASM-FRONTEND.md](WASM-FRONTEND.md)).
- `apps/mariadb-bridge`: Standalone PostgreSQL v3 wire-protocol compatibility bridge for MariaDB 10.11+ / 11.x (see [MARIADB.md](MARIADB.md)).
- `apps/mcp`: Model Context Protocol (MCP) server for AI assistants (stdio and HTTPS OAuth 2.1).
- `packages/api-contract`: OpenAPI specification and TypeScript interface generator.
- `scripts`: Setup scripts, SQLx offline prepare scripts, PostgreSQL seed scripts, WASM build script (`build-wasm-web.sh`), and MariaDB schema generator (`generate-mariadb-schema.mjs`).
- `deploy`: Dockerfiles, Nginx config, Caddyfile, MariaDB schema (`deploy/mariadb/schema.sql`), and Helm chart (`deploy/helm/kanbrix/`).

> Developing without Docker? See [docs/MANUAL-INSTALL.md](MANUAL-INSTALL.md) for Arch Linux and Debian/Ubuntu native toolchain instructions.

## Windows PowerShell Setup

If developing on Windows with PowerShell:

```powershell
# 1. Start local Postgres
docker compose up -d postgres

# 2. Run backend (requires `git` in PATH for native Git hosting)
cd apps/api
$env:DATABASE_URL="postgres://postgres:postgrespassword@localhost:5432/kanbrix"
$env:GIT_REPOS_PATH="./data/repos"
cargo run

# 3. In another terminal, run frontend (Vite proxies /api, /git, /v2, /ap, /.well-known/webfinger to :8080)
cd apps/web
npm ci
npm run dev
```

Existing local volumes initialized as `rusttrack` need the [one-time database rename](DEPLOYMENT.md#rename-an-existing-rusttrack-database) before you start the updated API.

## Docker image builds

API images use `SQLX_OFFLINE=true` and BuildKit cache mounts. Keep BuildKit enabled (`DOCKER_BUILDKIT=1`, default in current Docker Desktop).

When you change `sqlx::query!` / `sqlx::query_as!` macros or migrations that affect those queries, refresh the offline cache and commit it:

```powershell
.\scripts\sqlx-prepare.ps1
git add .sqlx/
```

Docker copies the workspace `.sqlx` cache into `apps/api/.sqlx` (where sqlx macros look via `CARGO_MANIFEST_DIR`).

Then rebuild:

```sh
docker compose build api web
```

## OpenAPI and the generated web client

The API publishes its OpenAPI document at `/api/v1/openapi.json` (see `ApiDoc` in `apps/api/src/routes.rs`). Every handler that should appear in the contract needs a `#[utoipa::path]` annotation (with a unique `operation_id` when the function name is not unique), plus an entry in the `paths(...)` list; request/response DTOs need `ToSchema` and an entry in `components(schemas(...))`.

After any OpenAPI change, run the API locally and regenerate the frontend types:

```bash
cd apps/web
npm run generate:api        # fetches the live spec and rewrites src/lib/api-schema.d.ts
```

`src/lib/generated-api.ts` (`typedFetch` / `apiHooks`) is the preferred client for new calls. It is typed from `api-schema.d.ts`, so endpoints added to the spec (auth password reset, sessions, OIDC config, workspace webhooks and automations) become available there only after regenerating. Until then the hand-written `src/lib/api.ts` wrappers (for example `api.auth.listSessions`) remain the source for those calls.

## Running Tests & Quality Checks

Kanbrix v1.3.0 enforces **zero-warning** formatting, linting, and static analysis across both Rust and TypeScript:

```bash
# Rust API formatting, strict Clippy, and unit/integration tests
cd apps/api
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked

# Frontend typechecking, Biome zero-warning linting, formatting, tests, and static build/prerender
cd apps/web
npm run lint        # runs tsc --noEmit && biome lint src (0 errors, 0 warnings)
npm run format      # runs biome format --write src
npm test
npm run build       # runs tsc, vite build, and scripts/render-home.mjs
```

If `cargo` is not installed locally, you can run the Rust checks inside Docker with `rust:1.94.0-alpine` (mounting the repo and cached cargo/target volumes).

For detailed frontend Vitest patterns, test utilities, and jsdom shims, see [apps/web/TESTING.md](../apps/web/TESTING.md).
