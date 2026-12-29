# MariaDB Compatibility Bridge & Connector

Kanbrix uses PostgreSQL natively for its 55 migrations and 745 SQLx queries. For administrators whose infrastructure and backup toolchains are standardized on **MariaDB 10.11+ / 11.x**, Kanbrix provides:

1. **Complete MariaDB Schema** ([`deploy/mariadb/schema.sql`](../deploy/mariadb/schema.sql)) — all **79 tables**, InnoDB indexes, foreign keys, the native MariaDB `workflow_category_bucket()` stored function (using `JSON_TABLE`), and a pre-seeded `_sqlx_migrations` table, auto-generated from `apps/api/migrations/*.sql` via [`scripts/generate-mariadb-schema.mjs`](../scripts/generate-mariadb-schema.mjs).
2. **Native Rust MariaDB Compatibility Bridge** ([`apps/mariadb-bridge/`](../apps/mariadb-bridge/)) — speaks PostgreSQL v3 wire protocol on loopback (`127.0.0.1:5433`), translates PostgreSQL SQL dialect (`$N` positional parameters with reordering, `ILIKE`, `::type` casts, `ON CONFLICT DO NOTHING` / `DO UPDATE`, `NOW()`, `FOR KEY SHARE`, `pg_timezone_names`, and transactional `UPDATE ... RETURNING`) to MariaDB SQL, and executes queries over a pooled `sqlx::MySqlPool`.
3. **First-class Backend Detection in `kanbrix-api`** ([`apps/api/src/common/db.rs`](../apps/api/src/common/db.rs)) — detects `DB_BACKEND=mariadb` or `mariadb://` / `mysql://` URLs, routes `PgPool` through `MARIADB_BRIDGE_URL`, switches live board updates to in-process WebSocket broadcast (skipping PostgreSQL-only `LISTEN/NOTIFY`), and reports `"mariadb-bridge"` in `/api/v1/system/status`.

```mermaid
flowchart LR
  API["kanbrix-api (Rust / Axum)"] -->|"PostgreSQL v3 wire (127.0.0.1:5433)"| Bridge["kanbrix-mariadb-bridge (Rust)"]
  Bridge -->|"Translated SQL over MySQL/MariaDB wire"| MariaDB["MariaDB 10.11+ / 11.x"]
```

## Bare-Metal Setup (No Docker)

### 1. Create the MariaDB Database & Load the Schema

```sh
sudo mariadb <<'SQL'
CREATE DATABASE kanbrix CHARACTER SET utf8mb4 COLLATE utf8mb4_unicode_ci;
CREATE USER 'kanbrix'@'127.0.0.1' IDENTIFIED BY 'CHANGE_ME_STRONG_PASSWORD';
GRANT ALL PRIVILEGES ON kanbrix.* TO 'kanbrix'@'127.0.0.1';
FLUSH PRIVILEGES;
SQL

mariadb -u kanbrix -p kanbrix < deploy/mariadb/schema.sql
```

### 2. Build & Start `kanbrix-mariadb-bridge`

```sh
cd apps/mariadb-bridge
cargo build --release

BRIDGE_LISTEN_ADDR="127.0.0.1:5433" \
MARIADB_URL="mysql://kanbrix:CHANGE_ME_STRONG_PASSWORD@127.0.0.1:3306/kanbrix" \
  ./target/release/kanbrix-mariadb-bridge
```

### 3. Start `kanbrix-api` in MariaDB Mode

```sh
DB_BACKEND=mariadb \
DATABASE_URL="mariadb://kanbrix:CHANGE_ME_STRONG_PASSWORD@127.0.0.1:3306/kanbrix" \
MARIADB_BRIDGE_URL="postgres://kanbrix:kanbrix@127.0.0.1:5433/kanbrix" \
SKIP_MIGRATIONS=true \
  ./kanbrix-api
```

## Optional Docker Compose Overlay

If you prefer Docker Compose, use the included [`docker-compose.mariadb.yml`](../docker-compose.mariadb.yml) overlay:

```sh
docker compose -f docker-compose.yml -f docker-compose.mariadb.yml up -d --build mariadb mariadb-bridge api web
```

## Regenerating & Testing the MariaDB Schema

Whenever new migrations are added to `apps/api/migrations/`, regenerate and verify the MariaDB schema:

```sh
node scripts/generate-mariadb-schema.mjs
node scripts/test-mariadb-schema.mjs
```

## Compatibility Notes

- **Minimum MariaDB version:** **10.11 LTS or 11.4 LTS** (required for `INSERT/DELETE ... RETURNING`, `FOR UPDATE SKIP LOCKED`, `JSON_TABLE`, expression `DEFAULT (UUID())`, and `ADD COLUMN IF NOT EXISTS`).
- **Real-time board updates:** PostgreSQL `LISTEN/NOTIFY` is automatically skipped in MariaDB mode; single-node WebSocket updates work via Kanbrix's in-process broadcast channel.
- **Database backups:** Use `mariadb-dump --single-transaction kanbrix` (Kanbrix's built-in `pg_dump` backup worker targets native PostgreSQL).
- **Advanced PostgreSQL queries:** Complex PostgreSQL-only analytical queries (such as `LATERAL` JSONB array expansions or `unnest($2::uuid[])` bulk array binds) remain best supported on native PostgreSQL; core CRUD, auth, projects, issues, comments, sprints, and docs work through the bridge.
