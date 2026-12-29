use bytes::Bytes;
use redis::AsyncCommands;
use serde::{de::DeserializeOwned, Serialize};
use std::collections::{HashMap, VecDeque};
use std::sync::{
    atomic::{AtomicU64, Ordering},
    Arc, RwLock as StdRwLock,
};
use std::time::{Duration, Instant};
use tokio::sync::RwLock as AsyncRwLock;
use tokio::time::timeout;

const DEFAULT_MAX_ENTRIES: usize = 4_096;
const DEFAULT_TTL_SECONDS: u64 = 300;
const DEFAULT_FILE_MAX_BYTES: usize = 1024 * 1024;
const DEFAULT_FILE_MAX_TOTAL_BYTES: usize = 32 * 1024 * 1024;
const REDIS_OP_TIMEOUT: Duration = Duration::from_millis(150);
const REDIS_PREFIX_SCAN_LIMIT: usize = 25;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CacheBackend {
    Memory,
    Redis,
    Tiered,
    Disabled,
}

impl CacheBackend {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "memory" | "in-memory" | "in_memory" | "hashmap" => Some(Self::Memory),
            "redis" => Some(Self::Redis),
            "tiered" | "hybrid" | "both" => Some(Self::Tiered),
            "disabled" | "none" | "off" => Some(Self::Disabled),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Memory => "memory",
            Self::Redis => "redis",
            Self::Tiered => "tiered",
            Self::Disabled => "disabled",
        }
    }

    fn uses_memory(self) -> bool {
        matches!(self, Self::Memory | Self::Tiered)
    }

    fn uses_redis(self) -> bool {
        matches!(self, Self::Redis | Self::Tiered)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CacheStats {
    pub entries: usize,
    pub file_entries: usize,
    pub hits: u64,
    pub misses: u64,
    pub sets: u64,
    pub removals: u64,
    pub evictions: u64,
    pub estimated_memory_bytes: usize,
}

struct CacheEntry {
    value: String,
    expires_at: Option<Instant>,
    generation: u64,
}

impl CacheEntry {
    fn is_expired(&self, now: Instant) -> bool {
        self.expires_at.is_some_and(|deadline| now >= deadline)
    }
}

struct MemoryStore {
    entries: HashMap<String, CacheEntry>,
    order: VecDeque<(String, u64)>,
    next_gen: u64,
}

/// Lightweight, dependency-free, thread-safe in-memory cache backed by
/// `std::collections::HashMap` and `std::sync::RwLock`.
///
/// Optimized for read-heavy workloads: `get`, `contains`, and `len` acquire only
/// a shared read lock without network or IPC overhead, while eviction runs in
/// O(1) amortized time via a generational FIFO index.
pub struct InMemoryCache {
    store: StdRwLock<MemoryStore>,
    max_entries: usize,
    default_ttl: Option<Duration>,
    hits: AtomicU64,
    misses: AtomicU64,
    sets: AtomicU64,
    removals: AtomicU64,
    evictions: AtomicU64,
}

impl InMemoryCache {
    pub fn new() -> Self {
        Self::with_config(DEFAULT_MAX_ENTRIES, None)
    }

    pub fn with_config(max_entries: usize, default_ttl: Option<Duration>) -> Self {
        Self {
            store: StdRwLock::new(MemoryStore {
                entries: HashMap::with_capacity(max_entries.min(256)),
                order: VecDeque::with_capacity(max_entries.min(256)),
                next_gen: 0,
            }),
            max_entries,
            default_ttl,
            hits: AtomicU64::new(0),
            misses: AtomicU64::new(0),
            sets: AtomicU64::new(0),
            removals: AtomicU64::new(0),
            evictions: AtomicU64::new(0),
        }
    }

    pub fn get(&self, key: &str) -> Option<String> {
        let now = Instant::now();
        let guard = self.store.read().unwrap_or_else(|e| e.into_inner());
        match guard.entries.get(key) {
            Some(entry) if !entry.is_expired(now) => {
                self.hits.fetch_add(1, Ordering::Relaxed);
                Some(entry.value.clone())
            }
            _ => {
                self.misses.fetch_add(1, Ordering::Relaxed);
                None
            }
        }
    }

    pub fn set(&self, key: String, value: String) {
        self.set_with_ttl(key, value, self.default_ttl);
    }

    pub fn set_with_ttl(&self, key: String, value: String, ttl: Option<Duration>) {
        if self.max_entries == 0 {
            return;
        }
        let now = Instant::now();
        let expires_at = ttl.map(|d| now + d);
        let mut guard = self.store.write().unwrap_or_else(|e| e.into_inner());
        if !guard.entries.contains_key(&key) && guard.entries.len() >= self.max_entries {
            // Drain expired/live oldest entries in O(1) amortized time.
            while guard.entries.len() >= self.max_entries {
                let Some((candidate, generation)) = guard.order.pop_front() else {
                    break;
                };
                let is_current = guard
                    .entries
                    .get(&candidate)
                    .is_some_and(|e| e.generation == generation);
                if is_current {
                    guard.entries.remove(&candidate);
                    self.evictions.fetch_add(1, Ordering::Relaxed);
                }
            }
            if guard.entries.len() >= self.max_entries {
                let before = guard.entries.len();
                guard.entries.retain(|_, entry| !entry.is_expired(now));
                let expired_count = before.saturating_sub(guard.entries.len()) as u64;
                if expired_count > 0 {
                    self.evictions.fetch_add(expired_count, Ordering::Relaxed);
                }
            }
        }
        guard.next_gen = guard.next_gen.wrapping_add(1);
        let generation = guard.next_gen;
        guard.order.push_back((key.clone(), generation));
        guard.entries.insert(
            key,
            CacheEntry {
                value,
                expires_at,
                generation,
            },
        );
        let max_order = self.max_entries.saturating_mul(4).max(256);
        if guard.order.len() > max_order {
            let store = &mut *guard;
            let entries = &store.entries;
            store
                .order
                .retain(|(k, g)| entries.get(k).is_some_and(|e| e.generation == *g));
        }
        self.sets.fetch_add(1, Ordering::Relaxed);
    }

    pub fn remove(&self, key: &str) -> Option<String> {
        let mut guard = self.store.write().unwrap_or_else(|e| e.into_inner());
        let removed = guard.entries.remove(key).map(|entry| entry.value);
        if removed.is_some() {
            self.removals.fetch_add(1, Ordering::Relaxed);
        }
        removed
    }

    pub fn remove_prefix(&self, prefix: &str) -> usize {
        let mut guard = self.store.write().unwrap_or_else(|e| e.into_inner());
        let before = guard.entries.len();
        guard.entries.retain(|key, _| !key.starts_with(prefix));
        let removed = before.saturating_sub(guard.entries.len());
        if removed > 0 {
            guard.order.retain(|(k, _)| !k.starts_with(prefix));
            self.removals.fetch_add(removed as u64, Ordering::Relaxed);
        }
        removed
    }

    pub fn contains(&self, key: &str) -> bool {
        let now = Instant::now();
        let guard = self.store.read().unwrap_or_else(|e| e.into_inner());
        guard
            .entries
            .get(key)
            .is_some_and(|entry| !entry.is_expired(now))
    }

    pub fn clear(&self) {
        let mut guard = self.store.write().unwrap_or_else(|e| e.into_inner());
        guard.entries.clear();
        guard.order.clear();
    }

    pub fn len(&self) -> usize {
        let now = Instant::now();
        let guard = self.store.read().unwrap_or_else(|e| e.into_inner());
        let mut count = 0usize;
        for entry in guard.entries.values() {
            if !entry.is_expired(now) {
                count += 1;
            }
        }
        count
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn purge_expired(&self) -> usize {
        let now = Instant::now();
        let mut guard = self.store.write().unwrap_or_else(|e| e.into_inner());
        let before = guard.entries.len();
        guard.entries.retain(|_, entry| !entry.is_expired(now));
        let removed = before.saturating_sub(guard.entries.len());
        if removed > 0 {
            let store = &mut *guard;
            let entries = &store.entries;
            store
                .order
                .retain(|(k, g)| entries.get(k).is_some_and(|e| e.generation == *g));
            self.evictions.fetch_add(removed as u64, Ordering::Relaxed);
        }
        removed
    }

    pub fn estimated_memory_bytes(&self) -> usize {
        let guard = self.store.read().unwrap_or_else(|e| e.into_inner());
        let entry_overhead = std::mem::size_of::<(String, CacheEntry)>();
        let payload_bytes: usize = guard
            .entries
            .iter()
            .map(|(k, v)| k.capacity() + v.value.capacity() + entry_overhead)
            .sum();
        payload_bytes
            + guard.entries.capacity().saturating_sub(guard.entries.len()) * entry_overhead
    }

    pub fn stats(&self) -> CacheStats {
        let now = Instant::now();
        let guard = self.store.read().unwrap_or_else(|e| e.into_inner());
        let entry_overhead = std::mem::size_of::<(String, CacheEntry)>();
        let mut entries = 0usize;
        let mut payload_bytes = 0usize;
        for (k, v) in guard.entries.iter() {
            if !v.is_expired(now) {
                entries += 1;
            }
            payload_bytes += k.capacity() + v.value.capacity() + entry_overhead;
        }
        let estimated_memory_bytes = payload_bytes
            + guard.entries.capacity().saturating_sub(guard.entries.len()) * entry_overhead;
        CacheStats {
            entries,
            file_entries: 0,
            hits: self.hits.load(Ordering::Relaxed),
            misses: self.misses.load(Ordering::Relaxed),
            sets: self.sets.load(Ordering::Relaxed),
            removals: self.removals.load(Ordering::Relaxed),
            evictions: self.evictions.load(Ordering::Relaxed),
            estimated_memory_bytes,
        }
    }
}

impl Default for InMemoryCache {
    fn default() -> Self {
        Self::new()
    }
}

struct BytesEntry {
    value: Bytes,
    expires_at: Option<Instant>,
    generation: u64,
}

impl BytesEntry {
    fn is_expired(&self, now: Instant) -> bool {
        self.expires_at.is_some_and(|deadline| now >= deadline)
    }
}

struct BytesStore {
    entries: HashMap<String, BytesEntry>,
    order: VecDeque<(String, u64)>,
    next_gen: u64,
    total_bytes: usize,
}

/// Zero-copy (`bytes::Bytes`) bounded in-memory cache for frequently read files
/// such as small issue attachments and avatars.
pub struct InMemoryBytesCache {
    store: StdRwLock<BytesStore>,
    max_file_bytes: usize,
    max_total_bytes: usize,
    default_ttl: Option<Duration>,
    hits: AtomicU64,
    misses: AtomicU64,
    sets: AtomicU64,
    removals: AtomicU64,
    evictions: AtomicU64,
}

impl InMemoryBytesCache {
    pub fn new(
        max_file_bytes: usize,
        max_total_bytes: usize,
        default_ttl: Option<Duration>,
    ) -> Self {
        Self {
            store: StdRwLock::new(BytesStore {
                entries: HashMap::new(),
                order: VecDeque::new(),
                next_gen: 0,
                total_bytes: 0,
            }),
            max_file_bytes,
            max_total_bytes,
            default_ttl,
            hits: AtomicU64::new(0),
            misses: AtomicU64::new(0),
            sets: AtomicU64::new(0),
            removals: AtomicU64::new(0),
            evictions: AtomicU64::new(0),
        }
    }

    pub fn max_file_bytes(&self) -> usize {
        self.max_file_bytes
    }

    pub fn get(&self, key: &str) -> Option<Bytes> {
        let now = Instant::now();
        let guard = self.store.read().unwrap_or_else(|e| e.into_inner());
        match guard.entries.get(key) {
            Some(entry) if !entry.is_expired(now) => {
                self.hits.fetch_add(1, Ordering::Relaxed);
                Some(entry.value.clone())
            }
            _ => {
                self.misses.fetch_add(1, Ordering::Relaxed);
                None
            }
        }
    }

    pub fn set(&self, key: String, value: Bytes) -> bool {
        let len = value.len();
        if len > self.max_file_bytes || self.max_total_bytes == 0 || len > self.max_total_bytes {
            return false;
        }
        let now = Instant::now();
        let expires_at = self.default_ttl.map(|d| now + d);
        let mut guard = self.store.write().unwrap_or_else(|e| e.into_inner());
        if let Some(previous) = guard.entries.remove(&key) {
            guard.total_bytes = guard.total_bytes.saturating_sub(previous.value.len());
        }
        if guard.total_bytes.saturating_add(len) > self.max_total_bytes {
            let expired_keys: Vec<String> = guard
                .entries
                .iter()
                .filter(|(_, entry)| entry.is_expired(now))
                .map(|(k, _)| k.clone())
                .collect();
            for expired_key in expired_keys {
                if let Some(removed) = guard.entries.remove(&expired_key) {
                    guard.total_bytes = guard.total_bytes.saturating_sub(removed.value.len());
                    self.evictions.fetch_add(1, Ordering::Relaxed);
                }
            }
            while guard.total_bytes.saturating_add(len) > self.max_total_bytes {
                let Some((evicted_key, generation)) = guard.order.pop_front() else {
                    break;
                };
                let is_current = guard
                    .entries
                    .get(&evicted_key)
                    .is_some_and(|e| e.generation == generation);
                if is_current {
                    if let Some(removed) = guard.entries.remove(&evicted_key) {
                        guard.total_bytes = guard.total_bytes.saturating_sub(removed.value.len());
                        self.evictions.fetch_add(1, Ordering::Relaxed);
                    }
                }
            }
        }
        guard.next_gen = guard.next_gen.wrapping_add(1);
        let generation = guard.next_gen;
        guard.total_bytes = guard.total_bytes.saturating_add(len);
        guard.order.push_back((key.clone(), generation));
        guard.entries.insert(
            key,
            BytesEntry {
                value,
                expires_at,
                generation,
            },
        );
        let max_order = guard.entries.len().saturating_mul(4).max(256);
        if guard.order.len() > max_order {
            let store = &mut *guard;
            let entries = &store.entries;
            store
                .order
                .retain(|(k, g)| entries.get(k).is_some_and(|e| e.generation == *g));
        }
        self.sets.fetch_add(1, Ordering::Relaxed);
        true
    }

    pub fn remove(&self, key: &str) -> Option<Bytes> {
        let mut guard = self.store.write().unwrap_or_else(|e| e.into_inner());
        let removed = guard.entries.remove(key).map(|entry| {
            guard.total_bytes = guard.total_bytes.saturating_sub(entry.value.len());
            entry.value
        });
        if removed.is_some() {
            self.removals.fetch_add(1, Ordering::Relaxed);
        }
        removed
    }

    pub fn remove_prefix(&self, prefix: &str) -> usize {
        let mut guard = self.store.write().unwrap_or_else(|e| e.into_inner());
        let keys: Vec<String> = guard
            .entries
            .keys()
            .filter(|k| k.starts_with(prefix))
            .cloned()
            .collect();
        let mut removed = 0usize;
        for key in keys {
            if let Some(entry) = guard.entries.remove(&key) {
                guard.total_bytes = guard.total_bytes.saturating_sub(entry.value.len());
                removed += 1;
            }
        }
        if removed > 0 {
            guard.order.retain(|(k, _)| !k.starts_with(prefix));
            self.removals.fetch_add(removed as u64, Ordering::Relaxed);
        }
        removed
    }

    pub fn purge_expired(&self) -> usize {
        let now = Instant::now();
        let mut guard = self.store.write().unwrap_or_else(|e| e.into_inner());
        let expired: Vec<String> = guard
            .entries
            .iter()
            .filter(|(_, entry)| entry.is_expired(now))
            .map(|(k, _)| k.clone())
            .collect();
        let mut removed = 0usize;
        for key in expired {
            if let Some(entry) = guard.entries.remove(&key) {
                guard.total_bytes = guard.total_bytes.saturating_sub(entry.value.len());
                removed += 1;
            }
        }
        if removed > 0 {
            let store = &mut *guard;
            let entries = &store.entries;
            store
                .order
                .retain(|(k, g)| entries.get(k).is_some_and(|e| e.generation == *g));
            self.evictions.fetch_add(removed as u64, Ordering::Relaxed);
        }
        removed
    }

    pub fn clear(&self) {
        let mut guard = self.store.write().unwrap_or_else(|e| e.into_inner());
        guard.entries.clear();
        guard.order.clear();
        guard.total_bytes = 0;
    }

    pub fn len(&self) -> usize {
        let now = Instant::now();
        let guard = self.store.read().unwrap_or_else(|e| e.into_inner());
        guard
            .entries
            .values()
            .filter(|entry| !entry.is_expired(now))
            .count()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn total_bytes(&self) -> usize {
        self.store
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .total_bytes
    }

    fn stats(&self) -> CacheStats {
        let now = Instant::now();
        let guard = self.store.read().unwrap_or_else(|e| e.into_inner());
        let file_entries = guard
            .entries
            .values()
            .filter(|entry| !entry.is_expired(now))
            .count();
        let overhead: usize = guard
            .entries
            .keys()
            .map(|k| k.capacity() + std::mem::size_of::<(String, BytesEntry)>())
            .sum();
        CacheStats {
            entries: 0,
            file_entries,
            hits: self.hits.load(Ordering::Relaxed),
            misses: self.misses.load(Ordering::Relaxed),
            sets: self.sets.load(Ordering::Relaxed),
            removals: self.removals.load(Ordering::Relaxed),
            evictions: self.evictions.load(Ordering::Relaxed),
            estimated_memory_bytes: guard.total_bytes.saturating_add(overhead),
        }
    }
}

fn env_usize(name: &str, default: usize) -> usize {
    std::env::var(name)
        .ok()
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(default)
}

fn env_u64(name: &str, default: u64) -> u64 {
    std::env::var(name)
        .ok()
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(default)
}

#[derive(Clone)]
pub struct Cache {
    backend: CacheBackend,
    memory: Arc<InMemoryCache>,
    files: Arc<InMemoryBytesCache>,
    ttl_seconds: u64,
    client: Option<redis::Client>,
    conn: Arc<AsyncRwLock<Option<redis::aio::MultiplexedConnection>>>,
}

impl Cache {
    pub fn from_env() -> Self {
        let client = std::env::var("REDIS_URL")
            .ok()
            .map(|url| url.trim().to_string())
            .filter(|url| !url.is_empty())
            .and_then(|url| redis::Client::open(url).ok());
        let backend = std::env::var("CACHE_BACKEND")
            .ok()
            .and_then(|raw| CacheBackend::parse(&raw))
            .unwrap_or_else(|| {
                if client.is_some() {
                    CacheBackend::Tiered
                } else {
                    CacheBackend::Memory
                }
            });
        let max_entries = env_usize("CACHE_MAX_ENTRIES", DEFAULT_MAX_ENTRIES);
        let ttl_seconds = env_u64("CACHE_TTL_SECONDS", DEFAULT_TTL_SECONDS).max(1);
        let file_max_bytes = env_usize("CACHE_FILE_MAX_BYTES", DEFAULT_FILE_MAX_BYTES);
        let file_max_total_bytes =
            env_usize("CACHE_FILE_MAX_TOTAL_BYTES", DEFAULT_FILE_MAX_TOTAL_BYTES);
        let ttl = Some(Duration::from_secs(ttl_seconds));

        Self {
            backend,
            memory: Arc::new(InMemoryCache::with_config(max_entries, ttl)),
            files: Arc::new(InMemoryBytesCache::new(
                file_max_bytes,
                file_max_total_bytes,
                ttl,
            )),
            ttl_seconds,
            client,
            conn: Arc::new(AsyncRwLock::new(None)),
        }
    }

    pub fn memory_only(max_entries: usize, ttl_seconds: u64) -> Self {
        let ttl_seconds = ttl_seconds.max(1);
        let ttl = Some(Duration::from_secs(ttl_seconds));
        Self {
            backend: CacheBackend::Memory,
            memory: Arc::new(InMemoryCache::with_config(max_entries, ttl)),
            files: Arc::new(InMemoryBytesCache::new(
                DEFAULT_FILE_MAX_BYTES,
                DEFAULT_FILE_MAX_TOTAL_BYTES,
                ttl,
            )),
            ttl_seconds,
            client: None,
            conn: Arc::new(AsyncRwLock::new(None)),
        }
    }

    pub fn disabled() -> Self {
        Self {
            backend: CacheBackend::Disabled,
            memory: Arc::new(InMemoryCache::with_config(0, None)),
            files: Arc::new(InMemoryBytesCache::new(0, 0, None)),
            ttl_seconds: DEFAULT_TTL_SECONDS,
            client: None,
            conn: Arc::new(AsyncRwLock::new(None)),
        }
    }

    pub fn backend(&self) -> CacheBackend {
        self.backend
    }

    pub fn backend_name(&self) -> &'static str {
        self.backend.as_str()
    }

    pub fn max_file_bytes(&self) -> usize {
        self.files.max_file_bytes()
    }

    pub fn memory(&self) -> &InMemoryCache {
        &self.memory
    }

    pub fn is_configured(&self) -> bool {
        match self.backend {
            CacheBackend::Disabled => false,
            CacheBackend::Memory => true,
            CacheBackend::Redis => self.client.is_some(),
            CacheBackend::Tiered => true,
        }
    }

    pub fn stats(&self) -> CacheStats {
        let meta = self.memory.stats();
        let files = self.files.stats();
        CacheStats {
            entries: meta.entries,
            file_entries: files.file_entries,
            hits: meta.hits.saturating_add(files.hits),
            misses: meta.misses.saturating_add(files.misses),
            sets: meta.sets.saturating_add(files.sets),
            removals: meta.removals.saturating_add(files.removals),
            evictions: meta.evictions.saturating_add(files.evictions),
            estimated_memory_bytes: meta
                .estimated_memory_bytes
                .saturating_add(files.estimated_memory_bytes),
        }
    }

    pub async fn status(&self) -> &'static str {
        match self.backend {
            CacheBackend::Disabled => "disabled",
            CacheBackend::Memory => "connected",
            CacheBackend::Redis => {
                if self.client.is_none() {
                    return "disabled";
                }
                if self.connection().await.is_some() {
                    "connected"
                } else {
                    "degraded"
                }
            }
            CacheBackend::Tiered => {
                if self.client.is_none() {
                    return "connected";
                }
                if self.connection().await.is_some() {
                    "connected"
                } else {
                    "degraded"
                }
            }
        }
    }

    async fn connection(&self) -> Option<redis::aio::MultiplexedConnection> {
        let client = self.client.as_ref()?;
        if let Some(existing) = self.conn.read().await.as_ref() {
            return Some(existing.clone());
        }
        let mut guard = self.conn.write().await;
        if let Some(existing) = guard.as_ref() {
            return Some(existing.clone());
        }
        let fresh = timeout(REDIS_OP_TIMEOUT, client.get_multiplexed_async_connection())
            .await
            .ok()?
            .ok()?;
        *guard = Some(fresh.clone());
        Some(fresh)
    }

    pub fn purge_expired(&self) -> usize {
        self.memory
            .purge_expired()
            .saturating_add(self.files.purge_expired())
    }

    async fn reset_if_disconnected(&self, err: &redis::RedisError) {
        if err.is_connection_dropped() || err.is_io_error() {
            *self.conn.write().await = None;
        }
    }

    async fn redis_get_string(&self, key: &str) -> Option<String> {
        let mut conn = self.connection().await?;
        match timeout(REDIS_OP_TIMEOUT, conn.get::<_, Option<String>>(key)).await {
            Ok(Ok(val)) => val,
            Ok(Err(err)) => {
                self.reset_if_disconnected(&err).await;
                None
            }
            Err(_) => None,
        }
    }

    async fn redis_set_string(&self, key: &str, raw: &str) {
        let Some(mut conn) = self.connection().await else {
            return;
        };
        if let Ok(Err(err)) = timeout(
            REDIS_OP_TIMEOUT,
            conn.set_ex::<_, _, ()>(key, raw, self.ttl_seconds),
        )
        .await
        {
            self.reset_if_disconnected(&err).await;
        }
    }

    async fn redis_get_bytes(&self, key: &str) -> Option<Bytes> {
        let mut conn = self.connection().await?;
        match timeout(REDIS_OP_TIMEOUT, conn.get::<_, Option<Vec<u8>>>(key)).await {
            Ok(Ok(Some(val))) => Some(Bytes::from(val)),
            Ok(Ok(None)) => None,
            Ok(Err(err)) => {
                self.reset_if_disconnected(&err).await;
                None
            }
            Err(_) => None,
        }
    }

    async fn redis_set_bytes(&self, key: &str, data: &[u8]) {
        let Some(mut conn) = self.connection().await else {
            return;
        };
        if let Ok(Err(err)) = timeout(
            REDIS_OP_TIMEOUT,
            conn.set_ex::<_, _, ()>(key, data, self.ttl_seconds),
        )
        .await
        {
            self.reset_if_disconnected(&err).await;
        }
    }

    async fn redis_del(&self, key: &str) {
        let Some(mut conn) = self.connection().await else {
            return;
        };
        if let Ok(Err(err)) = timeout(REDIS_OP_TIMEOUT, conn.del::<_, ()>(key)).await {
            self.reset_if_disconnected(&err).await;
        }
    }

    async fn redis_del_prefix(&self, prefix: &str) {
        let Some(mut conn) = self.connection().await else {
            return;
        };
        let mut pattern = String::with_capacity(prefix.len() + 2);
        for ch in prefix.chars() {
            if matches!(ch, '*' | '?' | '[' | ']' | '\\') {
                pattern.push('\\');
            }
            pattern.push(ch);
        }
        pattern.push('*');

        let mut cursor: u64 = 0;
        for _ in 0..REDIS_PREFIX_SCAN_LIMIT {
            let scan_res: Result<Result<(u64, Vec<String>), redis::RedisError>, _> = timeout(
                REDIS_OP_TIMEOUT,
                redis::cmd("SCAN")
                    .arg(cursor)
                    .arg("MATCH")
                    .arg(&pattern)
                    .arg("COUNT")
                    .arg(200)
                    .query_async(&mut conn),
            )
            .await;
            let (next_cursor, keys) = match scan_res {
                Ok(Ok(pair)) => pair,
                Ok(Err(err)) => {
                    self.reset_if_disconnected(&err).await;
                    break;
                }
                Err(_) => break,
            };
            if !keys.is_empty() {
                if let Ok(Err(err)) = timeout(REDIS_OP_TIMEOUT, conn.del::<_, ()>(keys)).await {
                    self.reset_if_disconnected(&err).await;
                    break;
                }
            }
            cursor = next_cursor;
            if cursor == 0 {
                break;
            }
        }
    }

    pub async fn get<T: DeserializeOwned>(&self, key: &str) -> Option<T> {
        if self.backend == CacheBackend::Disabled {
            return None;
        }
        if self.backend.uses_memory() {
            if let Some(raw) = self.memory.get(key) {
                if let Ok(parsed) = serde_json::from_str(&raw) {
                    return Some(parsed);
                }
            }
        }
        if self.backend.uses_redis() {
            if let Some(raw) = self.redis_get_string(key).await {
                if self.backend.uses_memory() {
                    self.memory.set(key.to_owned(), raw.clone());
                }
                if let Ok(parsed) = serde_json::from_str(&raw) {
                    return Some(parsed);
                }
            }
        }
        None
    }

    pub async fn put<T: Serialize>(&self, key: &str, value: &T) {
        if self.backend == CacheBackend::Disabled {
            return;
        }
        let Ok(raw) = serde_json::to_string(value) else {
            return;
        };
        if self.backend.uses_memory() {
            self.memory.set(key.to_owned(), raw.clone());
        }
        if self.backend.uses_redis() {
            self.redis_set_string(key, &raw).await;
        }
    }

    pub async fn del(&self, key: &str) {
        if self.backend == CacheBackend::Disabled {
            return;
        }
        if self.backend.uses_memory() {
            self.memory.remove(key);
        }
        if self.backend.uses_redis() {
            self.redis_del(key).await;
        }
    }

    pub async fn del_prefix(&self, prefix: &str) {
        if self.backend == CacheBackend::Disabled {
            return;
        }
        if self.backend.uses_memory() {
            self.memory.remove_prefix(prefix);
            self.files.remove_prefix(prefix);
        }
        if self.backend.uses_redis() {
            self.redis_del_prefix(prefix).await;
        }
    }

    pub async fn get_bytes(&self, key: &str) -> Option<Bytes> {
        if self.backend == CacheBackend::Disabled {
            return None;
        }
        if self.backend.uses_memory() {
            if let Some(bytes) = self.files.get(key) {
                return Some(bytes);
            }
        }
        if self.backend.uses_redis() {
            if let Some(bytes) = self.redis_get_bytes(key).await {
                if self.backend.uses_memory() {
                    self.files.set(key.to_owned(), bytes.clone());
                }
                return Some(bytes);
            }
        }
        None
    }

    pub async fn put_bytes(&self, key: &str, value: Bytes) {
        if self.backend == CacheBackend::Disabled || value.len() > self.files.max_file_bytes() {
            return;
        }
        if self.backend.uses_memory() {
            self.files.set(key.to_owned(), value.clone());
        }
        if self.backend.uses_redis() {
            self.redis_set_bytes(key, value.as_ref()).await;
        }
    }

    pub async fn del_bytes(&self, key: &str) {
        if self.backend == CacheBackend::Disabled {
            return;
        }
        if self.backend.uses_memory() {
            self.files.remove(key);
        }
        if self.backend.uses_redis() {
            self.redis_del(key).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread;

    #[test]
    fn in_memory_cache_basic_operations() {
        let cache = InMemoryCache::new();
        assert!(cache.is_empty());
        assert_eq!(cache.len(), 0);
        assert!(!cache.contains("user:123"));
        assert_eq!(cache.get("user:123"), None);

        cache.set("user:123".into(), "Max Mustermann".into());
        assert!(!cache.is_empty());
        assert_eq!(cache.len(), 1);
        assert!(cache.contains("user:123"));
        assert_eq!(cache.get("user:123").as_deref(), Some("Max Mustermann"));

        cache.set("user:456".into(), "Erika Mustermann".into());
        assert_eq!(cache.len(), 2);
        assert_eq!(cache.remove("user:123").as_deref(), Some("Max Mustermann"));
        assert!(!cache.contains("user:123"));
        assert_eq!(cache.len(), 1);

        cache.clear();
        assert!(cache.is_empty());
        assert_eq!(cache.len(), 0);
    }

    #[test]
    fn in_memory_cache_ttl_and_eviction() {
        let cache = InMemoryCache::with_config(2, Some(Duration::from_millis(20)));
        cache.set("a".into(), "1".into());
        cache.set("b".into(), "2".into());
        assert_eq!(cache.len(), 2);

        // Inserting a third key evicts the oldest entry.
        cache.set("c".into(), "3".into());
        assert_eq!(cache.len(), 2);
        assert!(cache.stats().evictions >= 1);

        thread::sleep(Duration::from_millis(35));
        assert_eq!(cache.get("b"), None);
        assert_eq!(cache.get("c"), None);
        assert_eq!(cache.len(), 0);
        assert_eq!(cache.purge_expired(), 2);
    }

    #[test]
    fn in_memory_cache_prefix_removal_and_memory_accounting() {
        let cache = InMemoryCache::new();
        cache.set("project:1:v1".into(), "payload-a".into());
        cache.set("project:1:v2".into(), "payload-b".into());
        cache.set("project:2:v1".into(), "payload-c".into());

        assert!(cache.estimated_memory_bytes() > 0);
        assert_eq!(cache.remove_prefix("project:1:"), 2);
        assert_eq!(cache.len(), 1);
        assert!(cache.contains("project:2:v1"));
    }

    #[test]
    fn in_memory_cache_concurrent_reads_and_writes() {
        let cache = Arc::new(InMemoryCache::with_config(1024, None));
        for i in 0..64 {
            cache.set(format!("k:{i}"), format!("v:{i}"));
        }

        thread::scope(|s| {
            for t in 0..8 {
                let c = Arc::clone(&cache);
                s.spawn(move || {
                    for i in 0..500 {
                        let key = format!("k:{}", (i + t) % 64);
                        if i % 10 == 0 {
                            c.set(key.clone(), format!("updated:{t}:{i}"));
                        } else {
                            let _ = c.get(&key);
                        }
                    }
                });
            }
        });

        assert_eq!(cache.len(), 64);
        let stats = cache.stats();
        assert!(stats.hits > 0);
        assert!(stats.sets >= 64);
    }

    #[test]
    fn in_memory_bytes_cache_enforces_limits() {
        let cache = InMemoryBytesCache::new(16, 24, None);
        assert!(cache.set("f1".into(), Bytes::from_static(b"123456789012")));
        assert!(cache.set("f2".into(), Bytes::from_static(b"abcdefghijkl")));
        assert_eq!(cache.total_bytes(), 24);
        assert_eq!(cache.len(), 2);

        // Oversized single file is rejected.
        assert!(!cache.set("big".into(), Bytes::from(vec![0u8; 32])));
        assert_eq!(cache.len(), 2);

        // Adding another 12-byte file evicts oldest so total stays <= 24.
        assert!(cache.set("f3".into(), Bytes::from_static(b"zzzzzzzzzzzz")));
        assert!(cache.total_bytes() <= 24);
        assert_eq!(cache.get("f3"), Some(Bytes::from_static(b"zzzzzzzzzzzz")));

        assert_eq!(
            cache.remove("f3"),
            Some(Bytes::from_static(b"zzzzzzzzzzzz"))
        );
    }

    #[test]
    fn cache_backend_parsing() {
        assert_eq!(CacheBackend::parse("memory"), Some(CacheBackend::Memory));
        assert_eq!(CacheBackend::parse("hashmap"), Some(CacheBackend::Memory));
        assert_eq!(CacheBackend::parse("REDIS"), Some(CacheBackend::Redis));
        assert_eq!(CacheBackend::parse("tiered"), Some(CacheBackend::Tiered));
        assert_eq!(CacheBackend::parse("off"), Some(CacheBackend::Disabled));
        assert_eq!(CacheBackend::parse("unknown"), None);
    }

    #[tokio::test]
    async fn cache_memory_mode_round_trip() {
        let cache = Cache::memory_only(64, 60);
        assert_eq!(cache.backend(), CacheBackend::Memory);
        assert_eq!(cache.status().await, "connected");

        let expected = vec!["alpha".to_string(), "beta".to_string()];
        cache.put("item:1", &expected).await;
        let fetched: Option<Vec<String>> = cache.get("item:1").await;
        assert_eq!(fetched, Some(expected));

        cache
            .put_bytes("blob:1", Bytes::from_static(b"hello kanbrix"))
            .await;
        assert_eq!(
            cache.get_bytes("blob:1").await,
            Some(Bytes::from_static(b"hello kanbrix"))
        );

        cache.del("item:1").await;
        cache.del_bytes("blob:1").await;
        assert_eq!(cache.get::<Vec<String>>("item:1").await, None);
        assert_eq!(cache.get_bytes("blob:1").await, None);
    }

    #[tokio::test]
    async fn cache_disabled_mode_is_noop() {
        let cache = Cache::disabled();
        assert_eq!(cache.status().await, "disabled");
        cache.put("item:1", &"value").await;
        assert_eq!(cache.get::<String>("item:1").await, None);
    }
}
