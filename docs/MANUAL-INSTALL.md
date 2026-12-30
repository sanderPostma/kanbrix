# Manual Installation Guide (No Docker, Podman, or Kubernetes)

This guide covers installing and compiling **Kanbrix** completely from source on bare metal, Linux VMs, LXC containers, chroots, or custom security jails—with **zero Docker, zero Podman, and zero Kubernetes**.

It provides complete, step-by-step dependency and build instructions for:
1. **Arch Linux** (`pacman`)
2. **Debian (12/13) & Ubuntu (24.04 LTS)** (`apt`)
3. **Minimal Security Jails / Chroots** (non-systemd checklist)

> **Optional zero-npm / zero-Redis / MariaDB paths:**
> - **Cache:** Kanbrix defaults to its built-in native Rust `RwLock<HashMap>` in-memory cache (`CACHE_BACKEND=memory`), so **Redis/Valkey is completely optional**. See [docs/CACHING.md](CACHING.md).
> - **Frontend:** Choose **Option A** (zero-npm pure Rust WebAssembly frontend in `apps/web-wasm`—no Node.js/npm required!) or **Option B** (full React + TypeScript frontend in `apps/web`). See [docs/WASM-FRONTEND.md](WASM-FRONTEND.md).
> - **Database:** Choose **PostgreSQL** (recommended native backend) or **MariaDB 10.11+ / 11.x** via `kanbrix-mariadb-bridge`. See [docs/MARIADB.md](MARIADB.md).

---

## Hardware & Build Requirements

| Phase | Minimum | Recommended |
| --- | --- | --- |
| **Runtime (API + DB + WASM UI)** | 1 vCPU · 512 MB RAM · 5 GB disk | 2 vCPU · 2 GB RAM · 20 GB SSD |
| **Compiling Rust from source** | 2 vCPU · 4 GB RAM (or 2 GB + 2 GB swap) · 10 GB free disk | 4 vCPU · 8 GB RAM |

---

## Directory Layout (FHS Standard)

Both distribution guides below use this clean, jail-friendly layout:

- `/opt/kanbrix/bin/kanbrix-api` — compiled Rust API binary
- `/opt/kanbrix/bin/kanbrix-mariadb-bridge` — optional MariaDB compatibility bridge
- `/opt/kanbrix/migrations` — SQL migrations bundled from `apps/api/migrations`
- `/opt/kanbrix/web` — compiled static frontend (`apps/web-wasm/dist` or `apps/web/dist`)
- `/etc/kanbrix/kanbrix.env` — root/kanbrix-readable secrets file (`chmod 600`)
- `/var/lib/kanbrix/uploads` — issue attachments & avatars
- `/var/lib/kanbrix/repos` — bare Git repositories (`GIT_REPOS_PATH`)
- `/var/lib/kanbrix/backups` — automated instance backups

---

## Part 1: Arch Linux (`pacman`) Step-by-Step

### 1.1 Install System Dependencies

Update the system and install all build and runtime prerequisites:

```sh
# Core build tools, OpenSSL, pkg-config, Git, and PostgreSQL (native backend)
sudo pacman -Syu --needed \
  base-devel \
  pkgconf \
  openssl \
  git \
  curl \
  tar \
  ca-certificates \
  rustup \
  postgresql

# OPTIONAL: Reverse proxy (pick one, or serve the WASM UI directly from kanbrix-api)
sudo pacman -S --needed nginx
# OR: sudo pacman -S --needed caddy

# OPTIONAL: Valkey / Redis only if you want L2 distributed caching across multiple API nodes
# (Kanbrix's native Rust in-memory HashMap cache is active automatically without Redis)
# sudo pacman -S --needed valkey

# OPTIONAL: MariaDB instead of PostgreSQL (see Step 1.5B)
# sudo pacman -S --needed mariadb

# OPTIONAL: Node.js + npm ONLY if you want the React/TypeScript frontend (apps/web)
# Skip this completely if using the zero-npm Rust/WASM frontend (apps/web-wasm)!
# sudo pacman -S --needed nodejs npm
```

### 1.2 Configure the Rust Toolchain

Install Rust `1.94.0` (matching the workspace lockfile and CI):

```sh
rustup toolchain install 1.94.0
rustup default 1.94.0
rustc --version
cargo --version

# Required if building the zero-npm WebAssembly frontend (apps/web-wasm):
rustup target add wasm32-unknown-unknown
# Optional: wasm-opt for smaller .wasm binary size:
# sudo pacman -S --needed binaryen
```

### 1.3 Clone & Compile `kanbrix-api`

Kanbrix ships its pre-computed SQLx offline cache in `.sqlx/`, so you can compile **before** configuring the database:

```sh
git clone https://github.com/toozuuu/kanbrix.git /tmp/kanbrix-src
cd /tmp/kanbrix-src

# Copy workspace .sqlx cache where sqlx macros look (CARGO_MANIFEST_DIR/.sqlx)
cp -a .sqlx apps/api/.sqlx

# Build the release binary (fully locked to Cargo.lock)
SQLX_OFFLINE=true SQLX_OFFLINE_DIR="$(pwd)/apps/api/.sqlx" \
  cargo build --locked --release -p kanbrix-api

# Optional: verify native in-memory cache benchmark
# SQLX_OFFLINE=true cargo run --release --manifest-path apps/api/Cargo.toml --example cache_benchmark
```

The compiled binary is at `target/release/kanbrix-api`.

### 1.4 Build the Frontend

#### Option A: Zero-npm Pure Rust WebAssembly Frontend (Recommended for Security-Focused Admins)

Zero Node.js, zero `npm`, zero `node_modules`, zero external crates:

```sh
cd /tmp/kanbrix-src
./scripts/build-wasm-web.sh /tmp/kanbrix-web-dist
```

#### Option B: Full React + TypeScript Frontend (Requires `nodejs` + `npm`)

```sh
cd /tmp/kanbrix-src/apps/web
npm ci
VITE_API_URL=/api/v1 npm run build
cp -a dist /tmp/kanbrix-web-dist
```

### 1.5 Configure the Database

#### Option A: PostgreSQL (Native — Recommended)

```sh
# Initialize the PostgreSQL data cluster (Arch does not run initdb automatically)
sudo -iu postgres initdb -D /var/lib/postgres/data --locale=C.UTF-8 --encoding=UTF8
sudo systemctl enable --now postgresql

# Generate a strong password and create the Kanbrix role + database
DB_PASS="$(openssl rand -hex 24)"
echo "Save this DB password: $DB_PASS"

sudo -iu postgres psql <<SQL
CREATE ROLE kanbrix WITH LOGIN PASSWORD '${DB_PASS}';
CREATE DATABASE kanbrix OWNER kanbrix ENCODING 'UTF8';
\c kanbrix
CREATE EXTENSION IF NOT EXISTS "uuid-ossp";
SQL
```

`kanbrix-api` runs all 55 SQL migrations automatically on first startup.

#### Option B: MariaDB 10.11+ / 11.x (via `kanbrix-mariadb-bridge`)

```sh
sudo mariadb-install-db --user=mysql --basedir=/usr --datadir=/var/lib/mysql
sudo systemctl enable --now mariadb

DB_PASS="$(openssl rand -hex 24)"
echo "Save this MariaDB password: $DB_PASS"

sudo mariadb <<SQL
CREATE DATABASE kanbrix CHARACTER SET utf8mb4 COLLATE utf8mb4_unicode_ci;
CREATE USER 'kanbrix'@'127.0.0.1' IDENTIFIED BY '${DB_PASS}';
GRANT ALL PRIVILEGES ON kanbrix.* TO 'kanbrix'@'127.0.0.1';
FLUSH PRIVILEGES;
SQL

# Load complete MariaDB schema (all 79 tables + stored function + migrations ledger)
sudo mariadb kanbrix < /tmp/kanbrix-src/deploy/mariadb/schema.sql

# Compile the native Rust MariaDB compatibility bridge
cargo build --release --manifest-path /tmp/kanbrix-src/apps/mariadb-bridge/Cargo.toml
```

### 1.6 Install Files, User, and Environment

```sh
sudo useradd --system --home-dir /var/lib/kanbrix --shell /usr/bin/nologin kanbrix
sudo install -d -o root -g root -m 755 /opt/kanbrix/bin /opt/kanbrix/web /opt/kanbrix/migrations
sudo install -d -o kanbrix -g kanbrix -m 750 /var/lib/kanbrix/uploads /var/lib/kanbrix/repos /var/lib/kanbrix/backups
sudo install -d -o root -g kanbrix -m 750 /etc/kanbrix

sudo install -m 755 /tmp/kanbrix-src/target/release/kanbrix-api /opt/kanbrix/bin/kanbrix-api
sudo cp -a /tmp/kanbrix-src/apps/api/migrations/. /opt/kanbrix/migrations/
sudo cp -a /tmp/kanbrix-web-dist/. /opt/kanbrix/web/

# If using MariaDB:
# sudo install -m 755 /tmp/kanbrix-src/apps/mariadb-bridge/target/release/kanbrix-mariadb-bridge /opt/kanbrix/bin/
```

Create `/etc/kanbrix/kanbrix.env` (`chmod 640`, owned by `root:kanbrix`):

```sh
sudo tee /etc/kanbrix/kanbrix.env >/dev/null <<'EOF'
APP_ENV=production
SERVER_HOST=127.0.0.1
SERVER_PORT=8080
CLIENT_ORIGIN=https://board.example.com

# PostgreSQL (native):
DATABASE_URL=postgres://kanbrix:REPLACE_WITH_DB_PASS@127.0.0.1:5432/kanbrix
DATABASE_MAX_CONNECTIONS=20
DATABASE_MIN_CONNECTIONS=2

# --- OR MariaDB via kanbrix-mariadb-bridge (comment out PostgreSQL lines above) ---
# DB_BACKEND=mariadb
# DATABASE_URL=mariadb://kanbrix:REPLACE_WITH_DB_PASS@127.0.0.1:3306/kanbrix
# MARIADB_BRIDGE_URL=postgres://kanbrix:kanbrix@127.0.0.1:5433/kanbrix
# SKIP_MIGRATIONS=true

# Caching: native Rust RwLock<HashMap> in-memory cache (zero Redis required)
# Set CACHE_BACKEND=tiered and REDIS_URL=redis://127.0.0.1:6379/ to add L2 Redis/Valkey.
CACHE_BACKEND=memory
CACHE_MAX_ENTRIES=4096
CACHE_TTL_SECONDS=300
CACHE_FILE_MAX_BYTES=1048576
CACHE_FILE_MAX_TOTAL_BYTES=33554432

# Storage & Git
STORAGE_BACKEND=local
STORAGE_LOCAL_PATH=/var/lib/kanbrix/uploads
BACKUP_LOCAL_PATH=/var/lib/kanbrix/backups
GIT_REPOS_PATH=/var/lib/kanbrix/repos

# Security & Cookies
COOKIE_SECURE=true
COOKIE_SAME_SITE=lax
TRUST_PROXY=true
# Key that encrypts secrets stored in the database (optional), such as the access tokens and
# webhook secrets of GitHub: base64 of 32 bytes, made with `openssl rand -base64 32`. Secrets
# stored with a key cannot be read without it.
# SECRETS_ENCRYPTION_KEY=

# Uncomment to serve the zero-npm WASM UI directly from kanbrix-api (port 8080):
# FRONTEND_STATIC_DIR=/opt/kanbrix/web
EOF

sudo chown root:kanbrix /etc/kanbrix/kanbrix.env
sudo chmod 640 /etc/kanbrix/kanbrix.env
```

---

## Part 2: Debian (12 Bookworm / 13 Trixie) & Ubuntu (24.04 LTS) (`apt`) Step-by-Step

### 2.1 Install System Dependencies

```sh
sudo apt-get update
sudo apt-get install -y --no-install-recommends \
  build-essential \
  pkg-config \
  libssl-dev \
  git \
  curl \
  tar \
  ca-certificates \
  openssl \
  postgresql \
  postgresql-client

# OPTIONAL: Reverse proxy (pick one, or serve WASM UI directly via FRONTEND_STATIC_DIR)
sudo apt-get install -y nginx
# OR Caddy (from official Debian/Ubuntu repo):
# sudo apt-get install -y caddy

# OPTIONAL: Redis only for L2 multi-node cache (in-memory Rust HashMap works without Redis)
# sudo apt-get install -y redis-server

# OPTIONAL: MariaDB instead of PostgreSQL
# sudo apt-get install -y mariadb-server mariadb-client

# OPTIONAL: Node.js 24 ONLY if building the React/TypeScript frontend (apps/web)
# Skip completely if using the zero-npm Rust/WASM frontend (apps/web-wasm)!
# curl -fsSL https://deb.nodesource.com/setup_24.x | sudo -E bash -
# sudo apt-get install -y nodejs
```

### 2.2 Install the Rust Toolchain (`rustup`)

Debian/Ubuntu's packaged `rustc` is typically older than 1.94.0, so install via `rustup`:

```sh
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --default-toolchain 1.94.0
# Load Cargo into the current shell:
. "$HOME/.cargo/env"

rustc --version
cargo --version

# Required if building the zero-npm WebAssembly frontend (apps/web-wasm):
rustup target add wasm32-unknown-unknown
# Optional wasm-opt:
# sudo apt-get install -y binaryen
```

### 2.3 Clone & Compile `kanbrix-api`

```sh
git clone https://github.com/toozuuu/kanbrix.git /tmp/kanbrix-src
cd /tmp/kanbrix-src

cp -a .sqlx apps/api/.sqlx

SQLX_OFFLINE=true SQLX_OFFLINE_DIR="$(pwd)/apps/api/.sqlx" \
  cargo build --locked --release -p kanbrix-api
```

### 2.4 Build the Frontend

- **Option A — Zero-npm Pure Rust WebAssembly UI:**
  ```sh
  cd /tmp/kanbrix-src
  ./scripts/build-wasm-web.sh /tmp/kanbrix-web-dist
  ```
- **Option B — Full React + TypeScript UI (requires Node.js 24):**
  ```sh
  cd /tmp/kanbrix-src/apps/web
  npm ci
  VITE_API_URL=/api/v1 npm run build
  cp -a dist /tmp/kanbrix-web-dist
  ```

### 2.5 Configure the Database (Debian / Ubuntu)

#### Option A: PostgreSQL (Native)

Debian/Ubuntu initializes and starts PostgreSQL automatically upon package installation (`pg_lsclusters` shows the active cluster):

```sh
sudo systemctl enable --now postgresql

DB_PASS="$(openssl rand -hex 24)"
echo "Save this DB password: $DB_PASS"

sudo -u postgres psql <<SQL
CREATE ROLE kanbrix WITH LOGIN PASSWORD '${DB_PASS}';
CREATE DATABASE kanbrix OWNER kanbrix ENCODING 'UTF8';
\c kanbrix
CREATE EXTENSION IF NOT EXISTS "uuid-ossp";
SQL
```

#### Option B: MariaDB 10.11+ / 11.x (via `kanbrix-mariadb-bridge`)

```sh
sudo systemctl enable --now mariadb

DB_PASS="$(openssl rand -hex 24)"
echo "Save this MariaDB password: $DB_PASS"

sudo mariadb <<SQL
CREATE DATABASE kanbrix CHARACTER SET utf8mb4 COLLATE utf8mb4_unicode_ci;
CREATE USER 'kanbrix'@'127.0.0.1' IDENTIFIED BY '${DB_PASS}';
GRANT ALL PRIVILEGES ON kanbrix.* TO 'kanbrix'@'127.0.0.1';
FLUSH PRIVILEGES;
SQL

sudo mariadb kanbrix < /tmp/kanbrix-src/deploy/mariadb/schema.sql
cargo build --release --manifest-path /tmp/kanbrix-src/apps/mariadb-bridge/Cargo.toml
```

### 2.6 Install Binaries, System User & Environment

```sh
sudo useradd --system --home-dir /var/lib/kanbrix --shell /usr/sbin/nologin kanbrix
sudo install -d -o root -g root -m 755 /opt/kanbrix/bin /opt/kanbrix/web /opt/kanbrix/migrations
sudo install -d -o kanbrix -g kanbrix -m 750 /var/lib/kanbrix/uploads /var/lib/kanbrix/repos /var/lib/kanbrix/backups
sudo install -d -o root -g kanbrix -m 750 /etc/kanbrix

sudo install -m 755 /tmp/kanbrix-src/target/release/kanbrix-api /opt/kanbrix/bin/kanbrix-api
sudo cp -a /tmp/kanbrix-src/apps/api/migrations/. /opt/kanbrix/migrations/
sudo cp -a /tmp/kanbrix-web-dist/. /opt/kanbrix/web/
```

Create `/etc/kanbrix/kanbrix.env` using the exact template in **Step 1.6** above and `chmod 640 /etc/kanbrix/kanbrix.env`.

---

## Part 3: Hardened `systemd` Service Units (Arch & Debian/Ubuntu)

### `/etc/systemd/system/kanbrix-api.service`

```ini
[Unit]
Description=Kanbrix API Server
After=network-online.target postgresql.service mariadb.service
Wants=network-online.target

[Service]
Type=simple
User=kanbrix
Group=kanbrix
WorkingDirectory=/opt/kanbrix
EnvironmentFile=/etc/kanbrix/kanbrix.env
ExecStart=/opt/kanbrix/bin/kanbrix-api
Restart=on-failure
RestartSec=3

# Hardening
NoNewPrivileges=true
PrivateTmp=true
ProtectSystem=strict
ProtectHome=true
ProtectKernelTunables=true
ProtectKernelModules=true
ProtectControlGroups=true
RestrictRealtime=true
RestrictSUIDSGID=true
LockPersonality=true
ReadWritePaths=/var/lib/kanbrix
CapabilityBoundingSet=
AmbientCapabilities=

[Install]
WantedBy=multi-user.target
```

*(Optional)* If using MariaDB, also create `/etc/systemd/system/kanbrix-mariadb-bridge.service`:

```ini
[Unit]
Description=Kanbrix MariaDB Compatibility Bridge
After=network-online.target mariadb.service
Before=kanbrix-api.service

[Service]
Type=simple
User=kanbrix
Group=kanbrix
Environment=BRIDGE_LISTEN_ADDR=127.0.0.1:5433
Environment=MARIADB_URL=mysql://kanbrix:REPLACE_WITH_DB_PASS@127.0.0.1:3306/kanbrix
ExecStart=/opt/kanbrix/bin/kanbrix-mariadb-bridge
Restart=on-failure
RestartSec=2
NoNewPrivileges=true
PrivateTmp=true
ProtectSystem=strict
ProtectHome=true

[Install]
WantedBy=multi-user.target
```

Enable and start:

```sh
sudo systemctl daemon-reload
# If using MariaDB: sudo systemctl enable --now kanbrix-mariadb-bridge
sudo systemctl enable --now kanbrix-api
sudo systemctl status kanbrix-api
```

---

## Part 4: Reverse Proxy (Nginx or Caddy)

### Option A: Caddy (Automatic Let's Encrypt HTTPS)

If using `FRONTEND_STATIC_DIR=/opt/kanbrix/web` (WASM UI served directly by `kanbrix-api`), Caddy needs just 3 lines in `/etc/caddy/Caddyfile`:

```caddyfile
board.example.com {
    reverse_proxy 127.0.0.1:8080
}
```

Or if serving static assets from Caddy while proxying API/Git/OCI routes:

```caddyfile
board.example.com {
    handle /api/* { reverse_proxy 127.0.0.1:8080 }
    handle /git/* { reverse_proxy 127.0.0.1:8080 }
    handle /v2/* { reverse_proxy 127.0.0.1:8080 }
    handle /ap/* { reverse_proxy 127.0.0.1:8080 }
    handle /.well-known/* { reverse_proxy 127.0.0.1:8080 }
    handle {
        root * /opt/kanbrix/web
        try_files {path} /index.html
        file_server
    }
}
```

### Option B: Nginx

Create `/etc/nginx/sites-available/kanbrix.conf` (Debian/Ubuntu) or `/etc/nginx/conf.d/kanbrix.conf` (Arch), replacing `api:8080` from [`deploy/nginx.conf`](../deploy/nginx.conf) with `127.0.0.1:8080` and `root /opt/kanbrix/web;`:

```nginx
upstream kanbrix_api {
    server 127.0.0.1:8080;
    keepalive 32;
}

server {
    listen 80;
    server_name board.example.com;
    root /opt/kanbrix/web;

    # Ensure WebAssembly MIME type for apps/web-wasm
    types {
        application/wasm wasm;
        text/html html;
        text/css css;
        application/javascript js;
    }

    location /api/ {
        client_max_body_size 105m;
        proxy_pass http://kanbrix_api;
        proxy_http_version 1.1;
        proxy_set_header Upgrade $http_upgrade;
        proxy_set_header Connection "upgrade";
        proxy_set_header Host $host;
        proxy_set_header X-Real-IP $remote_addr;
        proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
    }

    # Connecting GitHub with a token and refreshing its repositories can take minutes.
    location ~ ^/api/v1/workspaces/[^/]+/integrations/github(/[^/]+/(token|repositories))?$ {
        proxy_read_timeout 600s;
        proxy_pass http://kanbrix_api;
        proxy_set_header Host $host;
        proxy_set_header X-Real-IP $remote_addr;
        proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
    }

    location /git/ {
        client_max_body_size 250m;
        proxy_pass http://kanbrix_api;
        proxy_request_buffering off;
        proxy_set_header Host $host;
    }

    location /v2/ {
        client_max_body_size 105m;
        proxy_pass http://kanbrix_api;
        proxy_set_header Host $host;
    }

    location / {
        try_files $uri $uri/ /index.html;
    }
}
```

Reload Nginx (`sudo nginx -t && sudo systemctl reload nginx`) and add TLS via Certbot or your organization's PKI.

---

## Part 5: Custom Jails, Chroots & Air-Gapped Deployments

For operators running inside minimal jails, `systemd-nspawn`, LXC, or FreeBSD/Linux chroots without `systemd`:

1. **Verify shared libraries** on the build host before copying binaries into the jail:
   ```sh
   ldd /opt/kanbrix/bin/kanbrix-api
   ```
   Runtime requirements inside the jail:
   - `kanbrix-api` binary + `/opt/kanbrix/migrations`
   - `git` (for native Git repository hosting), `tar` (for backups), `ca-certificates`
   - `pg_dump` (from `postgresql-client`) if using built-in PostgreSQL backups
   - Writable `/var/lib/kanbrix/{uploads,repos,backups}`
   - **No Node.js, no npm, no Redis, and no container daemon required** when using `CACHE_BACKEND=memory` + `apps/web-wasm` (`FRONTEND_STATIC_DIR=/opt/kanbrix/web`)!
2. **Start directly under `s6`, `runit`, `supervisord`, or an init script**:
   ```sh
   set -a && . /etc/kanbrix/kanbrix.env && set +a
   exec /opt/kanbrix/bin/kanbrix-api
   ```
3. **Verify health & telemetry**:
   ```sh
   curl -fsS http://127.0.0.1:8080/health
   curl -fsS http://127.0.0.1:8080/ready
   curl -fsS http://127.0.0.1:8080/metrics
   ```

---

## Part 6: Upgrades & Backups

### Upgrading From Source

```sh
cd /tmp/kanbrix-src
git fetch --tags && git checkout v1.4.0
cp -a .sqlx apps/api/.sqlx
SQLX_OFFLINE=true SQLX_OFFLINE_DIR="$(pwd)/apps/api/.sqlx" \
  cargo build --locked --release -p kanbrix-api
./scripts/build-wasm-web.sh /tmp/kanbrix-web-dist   # or rebuild apps/web

sudo systemctl stop kanbrix-api
sudo install -m 755 target/release/kanbrix-api /opt/kanbrix/bin/kanbrix-api
sudo cp -a apps/api/migrations/. /opt/kanbrix/migrations/
sudo cp -a /tmp/kanbrix-web-dist/. /opt/kanbrix/web/
sudo systemctl start kanbrix-api
```

### Backups (Without Docker)

```sh
# PostgreSQL
sudo -u postgres pg_dump -Fc kanbrix > /var/backups/kanbrix-$(date +%F).dump

# MariaDB
sudo mariadb-dump --single-transaction kanbrix | gzip > /var/backups/kanbrix-$(date +%F).sql.gz

# Uploads + Git repositories
sudo tar -czf /var/backups/kanbrix-data-$(date +%F).tar.gz /var/lib/kanbrix/uploads /var/lib/kanbrix/repos
```
