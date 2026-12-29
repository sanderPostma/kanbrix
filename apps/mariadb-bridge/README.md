# Kanbrix MariaDB Compatibility Bridge

`kanbrix-mariadb-bridge` is a native Rust PostgreSQL v3 wire-protocol compatibility bridge that lets `kanbrix-api` run against **MariaDB 10.11+ / 11.x** without rewriting the core backend.

## Architecture

```
kanbrix-api (sqlx::PgPool)
   │  PostgreSQL v3 wire protocol (127.0.0.1:5433)
   ▼
kanbrix-mariadb-bridge (Rust)
   │  SQL dialect translation ($N -> ?, ILIKE, ::casts, ON CONFLICT,
   │  UPDATE ... RETURNING transactional rewrite, pg_timezone_names)
   ▼
MariaDB 10.11+ / 11.x (deploy/mariadb/schema.sql)
```

## Quick Start (Bare Metal / No Docker)

1. Load the generated MariaDB schema (all 79 tables + `workflow_category_bucket` function + `_sqlx_migrations`):

```sh
mariadb -u kanbrix -p kanbrix < deploy/mariadb/schema.sql
```

2. Build and run the bridge:

```sh
cd apps/mariadb-bridge
cargo build --release
MARIADB_URL="mysql://kanbrix:secret@127.0.0.1:3306/kanbrix" \
BRIDGE_LISTEN_ADDR="127.0.0.1:5433" \
  ./target/release/kanbrix-mariadb-bridge
```

3. Start `kanbrix-api` pointing at the bridge:

```sh
DB_BACKEND=mariadb \
DATABASE_URL="mariadb://kanbrix:secret@127.0.0.1:3306/kanbrix" \
MARIADB_BRIDGE_URL="postgres://kanbrix:kanbrix@127.0.0.1:5433/kanbrix" \
SKIP_MIGRATIONS=true \
  ./kanbrix-api
```

See [docs/MARIADB.md](../../docs/MARIADB.md) for full details, systemd units, and known compatibility notes.
