# Self-host Kanbrix

> **No Docker / Podman / Kubernetes?** Follow the dedicated [step-by-step bare-metal & jail manual install guide](MANUAL-INSTALL.md) for **Arch Linux (`pacman`)** and **Debian / Ubuntu (`apt`)**, including optional **zero-npm Rust/WASM UI** ([WASM-FRONTEND.md](WASM-FRONTEND.md)), **in-memory Rust cache without Redis** ([CACHING.md](CACHING.md)), and **MariaDB 10.11+ / 11.x** ([MARIADB.md](MARIADB.md)).

Use the local stack to try Kanbrix on one computer. Use the production stack for a team accessing a virtual server through a domain. Both build the Rust API and React frontend from this repository. Docker runs PostgreSQL and Redis alongside them.

| | Local computer | Linux virtual server |
|---|---|---|
| Compose file | `docker-compose.yml` (default) | `docker-compose.production.yml` |
| Browser address | `http://localhost:5173` | Your public HTTPS origin |
| Initial database | Includes development fixtures | Empty installation, then application migrations |
| Host ports | Loopback 5173, 8080, 5432 | Loopback 5173 behind a TLS proxy |
| Persistent data | PostgreSQL, uploads, and bare Git repos (`GIT_REPOS_PATH=/app/repos`) in Docker volumes | Separate production PostgreSQL, uploads, and Git repository volumes |

## Hardware & server requirements

Kanbrix runs natively as a compiled Rust API (~40 MB RAM idle), Nginx static frontend (~15 MB), PostgreSQL, and Redis on both `linux/amd64` and `linux/arm64`.

| Deployment Tier | Team Size | CPU | Memory | Storage | Notes |
| --- | --- | --- | --- | --- | --- |
| **Starter (Prebuilt GHCR images)** | 1–15 users | 1 vCPU | 1 GB RAM | 10 GB SSD | Runs smoothly on a small \$4–\$6/mo VPS or Raspberry Pi 4/5 |
| **Recommended (Team / Forge+)** | 15–100 users | 2 vCPU | 2–4 GB RAM | 40 GB NVMe SSD | Ideal for Kanban/Scrum, Docs, Git hosting, PRs, and Package Registry |
| **Organization / Kubernetes** | 100+ users | 4+ vCPU | 8 GB RAM | 100 GB+ NVMe or S3/R2 | Multi-replica API, Helm chart, SCIM 2.0, and heavy Git/OCI workloads |

- **Source builds (`docker compose up --build`):** Compiling the Rust backend and Vite bundle requires at least **2 vCPU, 4 GB RAM** (or 2 GB RAM with 2 GB swap), and **10 GB free disk space** for intermediate Cargo/Docker layers. On 1 GB VPS hosts, use **Section 2D (prebuilt GHCR images)** instead of compiling on the server.
- **Helm defaults:** [`deploy/helm/kanbrix/values.yaml`](../deploy/helm/kanbrix/values.yaml) requests `100m` CPU / `128Mi` RAM (limit `1000m` / `512Mi`) for `api` and `50m` CPU / `64Mi` RAM (limit `500m` / `256Mi`) for `web`, plus `10Gi` for uploads and `20Gi` for Git repos.
- **Optional services:** Running the `docker-compose.keycloak.yml` overlay adds **~512 MB–1 GB RAM** for Keycloak. Self-hosted **Kanbrix Actions** CI runners should be deployed on dedicated runner hosts/VMs sized to your build jobs.

## 1. Prepare the machine

Install Git and Docker with the Compose v2 plugin. On Windows or macOS, start Docker Desktop. Windows users should select Linux containers. On a Linux server, start Docker Engine and use an account permitted to manage containers. Check both commands before cloning. The first build needs internet access to fetch images and dependencies.

```sh
docker version
docker compose version
git clone https://github.com/toozuuu/kanbrix.git
cd kanbrix
```

Run subsequent commands from this directory. The local commands also work in PowerShell. The production and backup examples use a Linux shell.

## 2A. Run locally

```sh
docker compose up --build --wait
docker compose ps
docker compose logs --tail=100 api
```

Open [Kanbrix](http://localhost:5173), select Register, and create an account. Visit [API readiness](http://localhost:8080/ready) to check the backend, [Prometheus metrics](http://localhost:8080/metrics) for telemetry, and [Swagger UI](http://localhost:8080/swagger-ui/) to explore the API. Create or select a workspace, create a project (or click **Load sample project** to spin up a full Kanbrix + Forge+ showcase with issues, sprints, docs, a live Git repository, Pull Request, CI runs, and registry packages), then create an issue and reopen it. Refresh the page to confirm it was saved.

Stop with `docker compose stop` and resume with `docker compose up -d`. Docker retains the database, uploads (`/app/uploads`), and bare Git repositories (`/app/repos`) across these operations. To modify the application with Vite and Cargo, see the [development guide](DEVELOPMENT.md).

## 2B. Run on a virtual server

1. Point the domain's DNS A record at the server's public IPv4 address. If you publish an AAAA record, it must also reach this server. Allow inbound TCP 80 and 443 at the provider and host firewalls and retain your SSH access.
2. Install a TLS reverse proxy on the host. The example below assumes Caddy runs as a system service on the same Linux host as Docker. Use a dedicated domain such as `board.example.com`.
3. Create the production settings in the repository directory. Replace the example domain with your own. Run this **once on a new installation**. Keep the generated file private and preserve it for recovery.

```sh
( set -C; umask 077
  printf 'SITE_URL=https://board.example.com\nPOSTGRES_PASSWORD=%s\n' "$(openssl rand -hex 32)" > .env.production
)
```

Use the full HTTPS origin without a trailing slash. Compose uses it for the API's browser origin and the web build. PostgreSQL uses the password when it first initializes its volume. Changing the file later also requires updating the database role password.

4. Define a shell shortcut for this deployment. Run this definition again when opening a new shell in the repository.

```sh
kb() { docker compose --env-file .env.production -f docker-compose.production.yml "$@"; }
kb config --quiet
kb up -d --build
kb ps
kb logs --tail=100 api web
curl -I http://127.0.0.1:5173/
```

5. Add this site block to the host's Caddyfile (typically `/etc/caddy/Caddyfile`). Replace the domain here too. The bundled Nginx web container (`deploy/nginx.conf`) automatically proxies API requests (`/api/`), WebSocket upgrades, Git Smart HTTP (`/git/`), OCI Container Registry (`/v2/`), ForgeFed ActivityPub (`/ap/`), WebFinger (`/.well-known/webfinger`), and Prometheus `/metrics` to the private API service.

```caddyfile
board.example.com {
    reverse_proxy 127.0.0.1:5173
}
```

```sh
sudo caddy validate --config /etc/caddy/Caddyfile
sudo systemctl reload caddy
```

6. Visit your HTTPS domain and register an account. Registration is available through the public web UI. Once your own account exists, set `AUTH_ALLOW_REGISTRATION=false` in `.env.production` and run `kb up -d` to make sign-up invitation-only: people can then only create an account from a workspace invitation link. The value must be `true` or `false`; with anything else, also when it is empty, the API does not start and its log names the setting. For an internal-only installation, also restrict access at the network or proxy before sharing the address. Create an issue, open the same board in a second signed-in window, and move the issue. Check that both windows update. Upload and download a small attachment to verify file storage.

### 2C. Optional: one-command start with bundled Caddy TLS

Instead of a host-level Caddy (steps 2 and 5), run Caddy in Compose. It terminates TLS for `DOMAIN` and proxies to `web:80` using [`deploy/Caddyfile`](../deploy/Caddyfile). Point DNS at the server and open TCP 80, 443 and UDP 443 first. Stop any other service bound to those ports.

```sh
( set -C; umask 077
  printf 'DOMAIN=board.example.com\nSITE_URL=https://board.example.com\nEMAIL=ops@example.com\nPOSTGRES_PASSWORD=%s\n' "$(openssl rand -hex 32)" > .env.production
)
docker compose --env-file .env.production -f docker-compose.production.yml -f docker-compose.caddy.yml up -d --build
```

`DOMAIN` is required and `SITE_URL` must be `https://` plus the same domain. `EMAIL` is optional and is the ACME contact. Certificates persist in the `caddy_data` volume. Define `kb` with both `-f` files to use the other commands in this guide.

### 2D. Optional: run prebuilt images from GHCR

Pushing a `v*` tag (or running the **Publish images** workflow manually) publishes multi-arch (`linux/amd64`, `linux/arm64`) images to `ghcr.io/<owner>/kanbrix-api`, `kanbrix-web`, `kanbrix-postgres` and `kanbrix-redis`. Tags are the version (for example `1.4.0`) and `latest`. Images are private by default; make the packages public or run `docker login ghcr.io`. Use a lowercase owner name.

```sh
export KANBRIX_IMAGE_OWNER=toozuuu KANBRIX_VERSION=latest
kb() { docker compose --env-file .env.production -f docker-compose.production.yml -f docker-compose.production.images.yml "$@"; }
kb pull
kb up -d
```

Add `-f docker-compose.caddy.yml` to combine this with 2C. Needs Docker Compose 2.24 or newer. The prebuilt web image is built without `SITE_URL`, so build from source if you need it baked into the web bundle.

### 2E. Optional: Kubernetes (Helm) & Render Blueprint (v1.3.0)

- **Kubernetes / Helm:** Kanbrix ships a production Helm chart in [`deploy/helm/kanbrix/`](../deploy/helm/kanbrix/) (`Chart.yaml` v1.4.0) with configurable persistent volume claims for PostgreSQL, `/app/uploads`, and `/app/repos` (`GIT_REPOS_PATH`), TLS ingress, liveness/readiness probes (`/health`, `/ready`), and Prometheus scraping annotations (`/metrics`).
- **Render Blueprint:** One-click managed deployment is defined in [`render.yaml`](../render.yaml) (API web service, static web frontend, managed PostgreSQL, and Redis).

### 2F. Bare-Metal / Jail Manual Install (No Docker, Podman, or Kubernetes)

For security-focused operators compiling and installing directly on **Arch Linux (`pacman`)**, **Debian/Ubuntu (`apt`)**, or custom jails/chroots without any container runtime, see [`docs/MANUAL-INSTALL.md`](MANUAL-INSTALL.md).

### 2G. Monitoring & Live System Status (v1.3.0)

- Visit **Settings → System** (`/settings?view=system`) for live API uptime, database backend/pool metrics, native in-memory & Redis cache hit/miss stats, storage backend health, and backup controls.
- Point Prometheus or Grafana Agent at `/metrics` on the API service to scrape request counts, latency, cache hit/miss/memory telemetry, and connection pool metrics.

## 3. Back up and restore

To manage **Settings → System → Instance backups**, set `KANBRIX_BACKUP_ADMIN_USER_ID` to the trusted operator's account UUID and restart the API. The operator can obtain their account UUID from `GET /api/v1/auth/me` while signed in. Backup controls are disabled when the variable is empty. You can optionally configure **Google Drive** (OAuth Bearer token with `drive.file` scope) or **Microsoft OneDrive** (OAuth Bearer token with `Files.ReadWrite` scope) and a destination folder in the backup settings to automatically sync archives off-server, or upload existing backups on demand. The archives contain the entire instance database and uploads, so keep a protected off-server copy and use the restore steps below on a fresh host.

People who already have a matching Kanbrix account receive invitations in Notifications. New users open their invitation link before signing in or registering. Custom email webhooks must use HTTPS and resolve to public addresses. Mailgun accepts the official US, EU, and AU API origins.

For production, keep the database, attachments (`/app/uploads`), bare Git repositories (`/app/repos`), private environment file and deployed Git revision together. The commands below use the `kb` function from step 2B. Run during a maintenance window. Stopping the API pauses writes so the database, uploads, and Git repositories represent the same point in time.

```sh
(
  set -eu
  umask 077
  backup="backups/$(date -u +%Y%m%dT%H%M%SZ)"
  mkdir -p "$backup"
  cp .env.production "$backup/"
  git rev-parse HEAD > "$backup/revision"
  kb stop api
  trap 'kb up -d api' EXIT
  kb exec -T postgres pg_dump -U postgres -Fc kanbrix > "$backup/database.dump"
  kb run --rm -T --no-deps --entrypoint tar api -C /app/uploads -czf - . > "$backup/uploads.tar.gz"
  kb run --rm -T --no-deps --entrypoint tar api -C /app/repos -czf - . > "$backup/repos.tar.gz"
  kb exec -T postgres pg_restore --list < "$backup/database.dump" > /dev/null
  tar -tzf "$backup/uploads.tar.gz" > /dev/null
  tar -tzf "$backup/repos.tar.gz" > /dev/null
)
```

Store a protected copy off the server. Preserve any local source changes separately if deploying an uncommitted checkout.

**Restore to a fresh host or isolated VM with empty volumes.** Clone the repository, check out the recorded revision, copy the saved environment file into the checkout as `.env.production`, and define `kb` again. Set `backup` to the directory containing the recovered files. The commands assume the destination database is empty.

```sh
(
  set -eu
  backup=/path/to/recovered-backup
  kb up -d --wait postgres redis
  kb build api
  kb exec -T postgres sh -c 'exec pg_restore --exit-on-error --single-transaction -U "$POSTGRES_USER" -d "$POSTGRES_DB"' < "$backup/database.dump"
  kb run --rm -T --no-deps --entrypoint tar api -C /app/uploads -xzf - < "$backup/uploads.tar.gz"
  if [ -f "$backup/repos.tar.gz" ]; then
    kb run --rm -T --no-deps --entrypoint tar api -C /app/repos -xzf - < "$backup/repos.tar.gz"
  fi
  kb up -d --build
)
```

Verify sign-in, an existing issue and a downloaded attachment before switching traffic. For a **local** backup, use the same dump and archive commands with `docker compose` in place of `kb`. Restore a local dump into an empty database, since the local Compose file seeds a fresh database on startup.

## 4. Upgrade and operate

If the existing database is named `rusttrack`, follow the one-time rename below before starting the updated services.

Record the running revision and take a backup first. From a clean deployment checkout, run:

```sh
git pull --ff-only
kb build --pull --no-cache
kb up -d
kb ps
kb logs --tail=100 api
```

Image builds require the OpenSSL package fixes for CVE-2026-107493 and CVE-2026-124709. If the base image's Alpine branch lacks the fixed revision, the build uses Alpine 3.22's signed OpenSSL packages for that step.

The API applies database migrations at startup. If an upgrade requires rollback after migrating, restore the pre-upgrade backup with its matching code revision. Use `kb stop` for a temporary shutdown. The `down -v` option deletes the installation's named data volumes.

### Rename an existing `rusttrack` database

Run this once from the existing production checkout during a maintenance window, after the rename has been published to your deployment branch. Keep the same Compose project name and the existing volumes. Build first so the API can keep serving requests until the backup begins.

```sh
(
  set -eu
  umask 077
  kb() { docker compose --env-file .env.production -f docker-compose.production.yml "$@"; }

  old_revision=$(git rev-parse HEAD)
  git pull --ff-only
  grep -Eq '^[[:space:]]+POSTGRES_DB: kanbrix[[:space:]]*$' docker-compose.production.yml || {
    echo "The database rename is missing from this checkout."
    exit 1
  }
  kb build --pull --no-cache

  old_oid=$(kb exec -T postgres psql -X -U postgres -d postgres -Atc \
    "SELECT oid FROM pg_database WHERE datname = 'rusttrack'")
  test -n "$old_oid"
  mkdir -p "$PWD/backups"
  backup=$(mktemp -d "$PWD/backups/pre-db-rename-XXXXXX")
  cp .env.production "$backup/.env.production"
  printf '%s\n' "$old_revision" > "$backup/revision"

  kb stop api
  renamed=no
  trap 'if [ "$renamed" = no ]; then kb start api; fi' EXIT
  kb exec -T postgres pg_dump -U postgres -Fc rusttrack > "$backup/database.dump"
  kb run --rm -T --no-deps --entrypoint tar api -C /app/uploads -czf - . > "$backup/uploads.tar.gz"
  kb exec -T postgres pg_restore --file=/dev/null < "$backup/database.dump"
  tar -tzf "$backup/uploads.tar.gz" >/dev/null
  printf 'Backup verified at %s\n' "$backup"

  kb exec -T postgres psql -X -v ON_ERROR_STOP=1 -U postgres -d postgres \
    -c 'ALTER DATABASE rusttrack RENAME TO kanbrix;'
  renamed=yes
  new_oid=$(kb exec -T postgres psql -X -U postgres -d postgres -Atc \
    "SELECT oid FROM pg_database WHERE datname = 'kanbrix'")
  test "$old_oid" = "$new_oid"

  kb up -d --wait --wait-timeout 120
  kb exec -T api wget -qO- http://127.0.0.1:8080/ready
)
```

PostgreSQL refuses the rename if `kanbrix` already exists or another client is connected to `rusttrack`. If this happens, keep both databases and investigate before retrying. Update any external database connection string or backup job that names `rusttrack`. After startup, confirm that an existing issue and an attachment still open, then keep a protected off-server copy of the backup.

For an existing local Docker stack, stop the API with `docker compose stop api` and use the same PostgreSQL rename command with `docker compose` in place of `kb` after backing up. Run it before starting the updated local stack against that volume.

## 5. Deploy the optional MCP connector

**Native SaaS HTTPS OAuth 2.1 + DCR (Recommended — ChatGPT, Claude, Cursor, and remote MCP clients):** Kanbrix includes a built-in OAuth 2.1 authorization server (no Auth0 or static bindings file required). Copy [`.env.mcp.example`](../.env.mcp.example) to `.env.mcp`, run `docker compose --env-file .env.mcp -f docker-compose.mcp.yml up -d --build --wait`, and route `/mcp*` and `/.well-known/oauth-protected-resource*` on your public board host to `127.0.0.1:8081`. Follow [MCP-OAUTH-HTTPS.md](MCP-OAUTH-HTTPS.md) and [deploy/caddy-board-with-mcp.caddyfile.example](../deploy/caddy-board-with-mcp.caddyfile.example).

**Alternative external OAuth (Auth0 or Keycloak):** Use [`.env.mcp-oauth.example`](../.env.mcp-oauth.example), `docker-compose.mcp-oauth.yml`, and `./deploy/install-mcp-oauth.sh` if you prefer an external IdP with static subject-to-PAT bindings. For Keycloak SSO (including local `docker-compose.keycloak.yml`, Single Logout, role sync, and MCP OAuth), see [KEYCLOAK.md](KEYCLOAK.md).

**Cursor / Copilot / Claude Code (stdio):** build the [MCP connector image](MCP.md#deploy-the-connector-with-docker) on a Docker host that can reach your Kanbrix site. MCP clients can start it over SSH using standard input and output, without opening another MCP port on the Kanbrix server.

## Troubleshooting

| Symptom | What to check |
|---|---|
| Docker reports permission denied or cannot connect | Confirm Docker Desktop or Engine is running and `docker version` shows a Server section in the terminal performing the build. |
| Port already allocated | Check for another local or production stack using port 5173. Both Compose files publish the web service on that host port. |
| Web UI opens but configuration, preferences or workflow returns 404 | Inspect the failing request in the browser's Network panel. An empty 404 across several endpoints can indicate an older API image. Rebuild from the same checkout as the frontend using `docker compose up -d --build api` locally or `kb up -d --build` on the server. Inspect API startup logs. |
| Board loads but live updates fail | Verify the public origin exactly matches `SITE_URL` and that the proxy forwards WebSocket upgrades. For local Vite on port 5174, set `$env:CLIENT_ORIGIN = "http://localhost:5174"` in PowerShell before running `docker compose up -d --build api`. |
| HTTPS fails or proxy returns 502 | Check DNS, inbound ports, proxy logs and `curl -I http://127.0.0.1:5173/` on the server. The production proxy target is the web container's loopback port. |
| Login does not persist | Access production through its configured HTTPS domain. The production API sets secure session cookies. |
| Database authentication fails after a configuration change | Compare the deployed secret with the credential used to initialize the existing volume. Recover the original secret or coordinate a database password rotation. |
