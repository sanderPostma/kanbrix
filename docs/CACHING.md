# Caching Architecture (Native Rust In-Memory Cache + Redis)

Kanbrix provides a **zero-overhead native Rust in-memory cache** (`std::sync::RwLock<HashMap>`) paired with an **optional Redis / Valkey L2 backend**, implemented in [`apps/api/src/common/cache.rs`](../apps/api/src/common/cache.rs).

## Cache Backends (`CACHE_BACKEND`)

| Mode | Configuration | Behavior | Best For |
| --- | --- | --- | --- |
| **`memory`** *(default when `REDIS_URL` is unset)* | `CACHE_BACKEND=memory` | Pure in-process Rust `RwLock<HashMap>` + zero-copy `Bytes` file cache. **Zero network/IPC overhead, zero external services.** | Single-node servers, bare-metal jails, low-RAM VPS |
| **`tiered`** *(default when `REDIS_URL` is set)* | `CACHE_BACKEND=tiered` + `REDIS_URL=...` | **L1** in-memory Rust `HashMap` (nanosecond reads) + **L2** Redis (write-through + read-through promotion to L1). | Multi-replica deployments wanting sub-microsecond hot reads + shared Redis state |
| **`redis`** | `CACHE_BACKEND=redis` + `REDIS_URL=...` | Direct Redis-only cache (multiplexed async connection with 150 ms timeout). | Stateless API nodes requiring strict shared TTLs |
| **`disabled`** | `CACHE_BACKEND=disabled` | No-op cache; every request hits the database/storage directly. | Debugging or strict uncached benchmarking |

## Environment Variables

```sh
CACHE_BACKEND=memory              # memory | redis | tiered | disabled
CACHE_MAX_ENTRIES=4096            # Max metadata entries in L1 HashMap (oldest evicted on cap)
CACHE_TTL_SECONDS=300             # TTL in seconds for both L1 and L2 entries
CACHE_FILE_MAX_BYTES=1048576      # Max single attachment/avatar size cached (default 1 MiB)
CACHE_FILE_MAX_TOTAL_BYTES=33554432 # Max aggregate file cache memory budget (default 32 MiB)
# REDIS_URL=redis://127.0.0.1:6379/ # Optional L2 Redis/Valkey endpoint
```

## What Is Cached (With Strong Consistency)

Every cached endpoint enforces authentication and workspace/project authorization **before** consulting the cache:

1. **Project metadata & statuses** (`GET /api/v1/projects/{id}`): versioned by `(updated_at, workflow_revision, issue_counter)` + prefix invalidation on update/delete.
2. **Workspace configuration** (`GET /api/v1/workspaces/{id}/configuration`): versioned by configuration `revision`.
3. **Project documentation pages** (`GET /api/v1/projects/{id}/docs`): versioned by `(COUNT(*), MAX(updated_at))` so large doc bodies skip PostgreSQL serialization/transfer on repeat reads while remaining immediately consistent after edits or imports.
4. **Frequently read issue attachments** (`GET /api/v1/issues/{issue}/attachments/{id}`): metadata + zero-copy `bytes::Bytes` payload caching for files up to `CACHE_FILE_MAX_BYTES` (supports full `GET`, `HEAD`, and `Range` `206` slices straight from RAM without touching disk/S3), invalidated on attachment deletion.
5. **User avatars** (`GET /api/v1/auth/avatars/{user_id}`): cached in the zero-copy file cache and invalidated on upload/removal.

## Observability

- **API Status (`GET /api/v1/system/status`)**: reports `cache.status`, `cache.backend`, `cache.memory_entries`, `cache.file_entries`, `cache.hits`, `cache.misses`, and `cache.estimated_memory_bytes`.
- **Prometheus (`GET /metrics`)**: exports `kanbrix_cache_entries`, `kanbrix_cache_file_entries`, `kanbrix_cache_hits_total`, `kanbrix_cache_misses_total`, and `kanbrix_cache_memory_bytes`.

## Native `InMemoryCache` API

`kanbrix_api::common::cache::InMemoryCache` exposes the lightweight dependency-free API directly:

- `InMemoryCache::new()` / `InMemoryCache::with_config(max_entries, default_ttl)`
- `get(&self, key: &str) -> Option<String>` (shared read lock only — no write lock on reads)
- `set(&self, key: String, value: String)` / `set_with_ttl(...)`
- `remove(&self, key: &str) -> Option<String>` / `remove_prefix(&self, prefix: &str) -> usize`
- `contains(&self, key: &str) -> bool`
- `clear(&self)` / `len(&self) -> usize` / `is_empty(&self) -> bool`
- `estimated_memory_bytes(&self) -> usize` / `stats(&self) -> CacheStats`

## Running Benchmarks & Tests

```sh
# Unit tests (basic ops, TTL, eviction, prefix removal, 8-thread concurrency, bytes cache, modes)
cargo test --manifest-path apps/api/Cargo.toml common::cache

# Latency, lock contention (1/2/4/8 threads across 95/5, 50/50, 10/90), and memory benchmark
SQLX_OFFLINE=true cargo run --release --manifest-path apps/api/Cargo.toml --example cache_benchmark
```

## Architecture & Lock-Contention Evaluation

| Solution | Dependencies | Typical Read Latency | Lock Contention Profile | Memory Overhead |
| --- | --- | --- | --- | --- |
| **Kanbrix `InMemoryCache` (`RwLock<HashMap>`)** | **0 (Rust `std` only)** | ~30–120 ns | Minimal under read-heavy workloads (95%+ reads share the lock); write-heavy bursts contend on the single write lock | Lowest (~64 B per entry + key/value capacity) |
| **DashMap** | External crate (`dashmap`) | ~40–150 ns | Sharded locks reduce write contention across many CPU cores | Higher (shard table + per-shard RwLocks) |
| **Moka** | External crate (`moka`) | ~80–250 ns | Lock-free read buffers + TinyLFU admission/eviction | Highest (frequency sketch + concurrent queues) |
| **Pogocache / Redis (loopback TCP)** | External daemon + IPC/TCP | ~30–200 µs (100–1000× slower than L1 RAM) | Zero in-process Rust lock contention; shared across processes/nodes | Separate process memory budget |

Because Kanbrix's cached endpoints (projects, workspace config, docs, attachments, avatars) are overwhelmingly **read-heavy (>95% reads)**, the dependency-free `std::sync::RwLock<HashMap>` L1 cache delivers sub-microsecond read latency with minimal RAM footprint, while optional `CACHE_BACKEND=tiered` adds Redis/Valkey L2 sharing when running multiple API replicas.
