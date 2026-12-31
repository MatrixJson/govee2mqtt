use anyhow::Context;
use chrono::{DateTime, Utc};
use data_encoding::BASE32_NOPAD;
use once_cell::sync::Lazy;
use parking_lot::Mutex;
use rusqlite::{Connection, OptionalExtension};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

pub(crate) static CACHE: Lazy<Mutex<Cache>> = Lazy::new(|| {
    open_cache()
        // Only reachable if SQLite cannot even create an in-memory database
        .expect("failed to create an in-memory cache")
});

/// Fallback tier for entries the on-disk cache refused to accept.
///
/// If the filesystem holding the cache becomes unwritable (a failing SD card
/// remounting read-only, or a full disk) every write fails. With SQLite as the
/// only tier the value would be recomputed on every request. For `account-info`
/// that means a fresh Govee login each time, which can get the account locked
/// out for 24 hours.
///
/// An entry exists here only while it is newer than what is on disk: a
/// successful write removes it.
struct MemoryEntry {
    data: Vec<u8>,
    expires: DateTime<Utc>,
}

pub(crate) struct Cache {
    memory: HashMap<(String, String), MemoryEntry>,
    connection: Connection,
    /// Goes up with every invalidation and purge
    revision: u64,
    /// The revision of the last purge
    purged_at: u64,
    /// The revision at which a key was last invalidated, since that purge
    invalidated_at: HashMap<(String, String), u64>,
    next_gc: Instant,
}

impl Cache {
    fn new(connection: Connection) -> anyhow::Result<Self> {
        connection.execute_batch("PRAGMA journal_mode = WAL;")?;
        Ok(Self {
            connection,
            memory: HashMap::new(),
            revision: 0,
            purged_at: 0,
            invalidated_at: HashMap::new(),
            next_gc: Instant::now() + Duration::from_secs(900 * 1024),
        })
    }

    fn table(&self, topic: &str) -> anyhow::Result<String> {
        let table = format!("topic_{}", BASE32_NOPAD.encode(topic.as_bytes()));
        self.connection.execute_batch(&format!(
            "CREATE TABLE IF NOT EXISTS {table} (
                k TEXT PRIMARY KEY NOT NULL,
                v BLOB NOT NULL,
                created_at INTEGER NOT NULL DEFAULT (CAST(strftime('%s', 'now') AS INTEGER)),
                expiry INTEGER NOT NULL,
                ttl INTEGER NOT NULL
            );
            CREATE INDEX IF NOT EXISTS {table}_by_expiry ON {table} (expiry);"
        ))?;
        Ok(table)
    }

    pub(crate) fn read(&mut self, topic: &str, key: &str) -> anyhow::Result<Option<Vec<u8>>> {
        if let Some(data) = self.memory_get(topic, key) {
            return Ok(Some(data));
        }
        let now = Utc::now().timestamp();
        if Instant::now() >= self.next_gc {
            if let Err(err) = self.collect_expired(now) {
                log::warn!("Could not remove expired cache entries: {err:#}");
            }
            self.next_gc = Instant::now() + Duration::from_secs(900 * 1024);
        }
        let table = self.table(topic)?;
        let value: Option<(Vec<u8>, i64, i64)> = self
            .connection
            .query_row(
                &format!("SELECT v, ttl, expiry FROM {table} WHERE k = ?1"),
                [key],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?;
        if let Some((data, ttl, expiry)) = value {
            // An entry in use is kept, but reads are frequent (several at each
            // state change of a device without scenes) and each write wears the
            // SD card that many bridges run from. So it is only written once
            // half of its time has gone.
            let is_due = expiry.saturating_sub(now) < ttl / 2;
            if is_due {
                // A read-only disk must not make a saved login unusable.
                if let Err(err) = self.connection.execute(
                    &format!("UPDATE {table} SET expiry = ?1 WHERE k = ?2"),
                    rusqlite::params![now.saturating_add(ttl), key],
                ) {
                    log::debug!("Could not extend cache retention: {err:#}");
                }
            }
            Ok(Some(data))
        } else {
            Ok(None)
        }
    }

    pub(crate) fn set(
        &self,
        topic: &str,
        key: &str,
        data: &[u8],
        ttl: Duration,
    ) -> anyhow::Result<()> {
        let table = self.table(topic)?;
        let ttl = ttl.as_secs().min(i64::MAX as u64) as i64;
        let expiry = Utc::now().timestamp().saturating_add(ttl);
        self.connection.execute(
            &format!("REPLACE INTO {table} (k, v, expiry, ttl) VALUES (?1, ?2, ?3, ?4)"),
            rusqlite::params![key, data, expiry, ttl],
        )?;
        Ok(())
    }

    pub(crate) fn invalidate(&mut self, topic: &str, key: &str) -> anyhow::Result<()> {
        let table = self.table(topic)?;
        self.connection
            .execute(&format!("DELETE FROM {table} WHERE k = ?1"), [key])?;
        let map_key = (topic.to_string(), key.to_string());
        self.memory.remove(&map_key);
        self.revision += 1;
        self.invalidated_at.insert(map_key, self.revision);
        Ok(())
    }

    /// Whether this key was dropped after `revision`, so that a value asked for
    /// before that must not be stored. Dropping another key does not count.
    fn is_dropped_since(&self, revision: u64, topic: &str, key: &str) -> bool {
        self.purged_at > revision
            || self
                .invalidated_at
                .get(&(topic.to_string(), key.to_string()))
                .is_some_and(|at| *at > revision)
    }

    fn purge(&mut self, keep: &[(&str, &str)]) -> anyhow::Result<()> {
        let kept = snapshot_entries(self, keep)?;
        let transaction = self.connection.unchecked_transaction()?;
        self.clear_rows(None)?;
        for entry in kept {
            self.set(&entry.topic, &entry.key, &entry.data, entry.ttl)?;
        }
        transaction.commit()?;
        self.memory.clear();
        self.next_gc = Instant::now() + Duration::from_secs(900 * 1024);
        self.revision += 1;
        self.purged_at = self.revision;
        self.invalidated_at.clear();
        Ok(())
    }

    fn collect_expired(&self, now: i64) -> anyhow::Result<()> {
        let transaction = self.connection.unchecked_transaction()?;
        self.clear_rows(Some(now))?;
        transaction.commit()?;
        Ok(())
    }

    fn clear_rows(&self, expiry_before: Option<i64>) -> anyhow::Result<()> {
        let tables = {
            let mut statement = self.connection.prepare(
                "SELECT name FROM sqlite_master WHERE type = 'table' AND name GLOB 'topic_*'",
            )?;
            let rows = statement.query_map([], |row| row.get::<_, String>(0))?;
            rows.collect::<Result<Vec<_>, _>>()?
        };
        for table in tables {
            let table = table.replace('"', r#""""#);
            self.connection.execute(
                &format!(r#"DELETE FROM "{table}" WHERE (?1 IS NULL OR expiry < ?1)"#),
                [expiry_before],
            )?;
        }
        Ok(())
    }

    fn memory_get(&mut self, topic: &str, key: &str) -> Option<Vec<u8>> {
        let map_key = (topic.to_string(), key.to_string());
        let entry = self.memory.get(&map_key)?;
        if Utc::now() < entry.expires {
            return Some(entry.data.clone());
        }
        self.memory.remove(&map_key);
        None
    }

    fn memory_put(&mut self, topic: &str, key: &str, data: Vec<u8>, hard_ttl: Duration) {
        self.memory.insert(
            (topic.to_string(), key.to_string()),
            MemoryEntry {
                data,
                expires: chrono::Duration::from_std(hard_ttl)
                    .ok()
                    .and_then(|ttl| Utc::now().checked_add_signed(ttl))
                    .unwrap_or(DateTime::<Utc>::MAX_UTC),
            },
        );
    }
}

/// Persist a cache entry. A failed write must not discard a successful result,
/// so it is logged and the value is kept in memory instead.
fn persist(cache: &Mutex<Cache>, revision: u64, data: &[u8], options: &CacheGetOptions<'_>) {
    let mut cache = cache.lock();
    // Purge and invalidation also discard outstanding refreshes.
    if cache.is_dropped_since(revision, options.topic, options.key) {
        return;
    }
    match cache.set(options.topic, options.key, data, options.hard_ttl) {
        Ok(()) => {
            cache
                .memory
                .remove(&(options.topic.to_string(), options.key.to_string()));
        }
        Err(err) => {
            log::warn!(
                "cache write failed for {}/{}: {err:#}. Keeping the value in memory; \
                 the on-disk cache is not persisting (read-only filesystem, or out \
                 of space?)",
                options.topic,
                options.key
            );
            cache.memory_put(options.topic, options.key, data.to_vec(), options.hard_ttl);
        }
    }
}

fn cache_file_name() -> anyhow::Result<PathBuf> {
    let cache_dir = std::env::var("GOVEE_CACHE_DIR")
        .ok()
        .map(PathBuf::from)
        .or_else(dirs_next::cache_dir)
        .context("failed to resolve a cache directory; set GOVEE_CACHE_DIR")?;

    Ok(cache_dir.join("govee2mqtt-cache.sqlite"))
}

pub(crate) fn new_cache(conn: Connection) -> anyhow::Result<Mutex<Cache>> {
    Ok(Mutex::new(Cache::new(conn)?))
}

fn open_cache_file(cache_file: &Path) -> anyhow::Result<Mutex<Cache>> {
    if let Some(dir) = cache_file.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("creating {dir:?}"))?;
    }
    let conn = Connection::open(cache_file).with_context(|| format!("opening {cache_file:?}"))?;
    new_cache(conn).with_context(|| format!("initializing {cache_file:?}"))
}

/// Open the cache file, or fall back to memory if that is not possible.
/// Running without a persistent cache costs a fresh Govee login and discovery
/// on each restart, which is far better than not running at all.
fn open_cache_or_memory(cache_file: anyhow::Result<PathBuf>) -> anyhow::Result<Mutex<Cache>> {
    match cache_file.and_then(|file| open_cache_file(&file)) {
        Ok(cache) => Ok(cache),
        Err(err) => {
            log::error!(
                "Cannot use the on-disk cache: {err:#}. Continuing with an in-memory \
                 cache, which is lost on restart. Check that the directory is writable \
                 by the user running the bridge."
            );
            new_cache(Connection::open_in_memory()?)
        }
    }
}

fn open_cache() -> anyhow::Result<Mutex<Cache>> {
    // Production-path tests seed synthetic scene metadata through the same
    // global cache API. Never open or modify a developer's persistent cache.
    if cfg!(test) {
        new_cache(Connection::open_in_memory()?)
    } else {
        open_cache_or_memory(cache_file_name())
    }
}

/// A cache entry carried across a purge.
struct KeptEntry {
    topic: String,
    key: String,
    data: Vec<u8>,
    ttl: Duration,
}

/// The parts of a stored [`CacheEntry`] that do not depend on its value type.
#[derive(Deserialize)]
struct EntryHeader {
    expires: DateTime<Utc>,
    result: serde_json::Value,
}

/// How much longer a stored entry is valid, if it is a successful result that
/// has not expired. Cached failures and expired entries are not worth keeping.
fn remaining_ttl_of_success(data: &[u8], now: DateTime<Utc>) -> Option<Duration> {
    let header: EntryHeader = serde_json::from_slice(data).ok()?;
    header.result.get("Ok")?;
    (header.expires - now)
        .to_std()
        .ok()
        .filter(|ttl| !ttl.is_zero())
}

fn snapshot_entries(cache: &mut Cache, keep: &[(&str, &str)]) -> anyhow::Result<Vec<KeptEntry>> {
    let now = Utc::now();
    let mut kept = Vec::new();
    for &(topic, key) in keep {
        let Some(data) = cache.read(topic, key)? else {
            continue;
        };
        if let Some(ttl) = remaining_ttl_of_success(&data, now) {
            kept.push(KeptEntry {
                topic: topic.to_string(),
                key: key.to_string(),
                data,
                ttl,
            });
        }
    }
    Ok(kept)
}

/// Discard everything in the cache except the `(topic, key)` entries in `keep`.
///
/// The purge exists to re-fetch device, scene and Tap-to-Run data. The account
/// login is not that kind of data: on an account with two-step verification a
/// new login needs a code from the user's inbox, so dropping it turns the next
/// restart into a failed startup until a fresh code is configured.
pub fn purge_cache(keep: &[(&str, &str)]) -> anyhow::Result<()> {
    CACHE.lock().purge(keep)
}

#[derive(Deserialize, Serialize, Debug)]
struct CacheEntry<T> {
    expires: DateTime<Utc>,
    result: CacheResult<T>,
}

#[derive(Deserialize, Serialize, Debug)]
enum CacheResult<T> {
    Ok(T),
    Err(String),
}

const CACHED_ERROR_MESSAGE: &str =
    "request failure is temporarily cached; retry after the negative-cache window";

impl<T> CacheResult<T> {
    fn into_result(self) -> anyhow::Result<T> {
        match self {
            Self::Ok(v) => Ok(v),
            // Older cache entries may contain the original error text. Never
            // replay that serialized value: it predates the cache-safe error
            // boundary and may contain credentials or response tokens.
            Self::Err(_) => anyhow::bail!(CACHED_ERROR_MESSAGE),
        }
    }
}

#[derive(Copy, Clone, Debug)]
pub struct CacheGetOptions<'a> {
    pub key: &'a str,
    pub topic: &'a str,
    pub soft_ttl: Duration,
    pub hard_ttl: Duration,
    pub negative_ttl: Duration,
    pub allow_stale: bool,
}

pub enum CacheComputeResult<T> {
    Value(T),
    WithTtl(T, Duration),
}

impl<T> CacheComputeResult<T> {
    #[allow(dead_code)]
    pub fn into_inner(self) -> T {
        match self {
            Self::Value(v) | Self::WithTtl(v, _) => v,
        }
    }
}

pub fn invalidate_key(topic: &str, key: &str) -> anyhow::Result<()> {
    CACHE.lock().invalidate(topic, key)
}

/// Notes that something holds for `key`, for the next runs of the bridge too.
/// It lasts until the caches are purged, or a year goes by without anyone
/// asking for it.
pub fn remember(topic: &str, key: &str) {
    const KEPT: Duration = Duration::from_secs(365 * 24 * 60 * 60);
    if let Err(err) = CACHE.lock().set(topic, key, b"true", KEPT) {
        log::warn!("Could not store {topic} for {key}: {err:#}");
    }
}

/// Whether `remember` was called with this topic and key
pub fn is_remembered(topic: &str, key: &str) -> bool {
    match CACHE.lock().read(topic, key) {
        Ok(data) => data.is_some(),
        Err(err) => {
            log::warn!("Could not read {topic} for {key}: {err:#}");
            false
        }
    }
}

/// Marker error: when a cached future returns `Err(anyhow::Error::from(NoCacheError(_)))`,
/// `cache_get` skips the negative-cache write entirely. Use for transient errors where
/// the caller must be able to retry sooner than `negative_ttl` (e.g. 2FA verification
/// codes that expire in ~15 minutes — caching the failure for 15 min would trap the user
/// in a loop matching the code's own validity window).
#[derive(Debug)]
pub struct NoCacheError(pub anyhow::Error);

impl std::fmt::Display for NoCacheError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

impl std::error::Error for NoCacheError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.0.source()
    }
}

/// Cache an item with a soft TTL; we'll retry the operation
/// if the TTL has expired, but allow stale reads.
///
/// Thin wrapper around [`cache_get_inner`] that uses the global [`CACHE`].
/// Tests use the inner directly with a fresh in-memory cache to stay hermetic.
pub async fn cache_get<T, Fut>(options: CacheGetOptions<'_>, future: Fut) -> anyhow::Result<T>
where
    T: Serialize + DeserializeOwned + std::fmt::Debug + Clone,
    Fut: Future<Output = anyhow::Result<CacheComputeResult<T>>>,
{
    cache_get_inner(&CACHE, options, future).await
}

/// Inner cache_get that takes an explicit cache. Exposed at crate visibility
/// so unit tests can construct hermetic caches and verify the negative-cache
/// bypass without touching the global singleton.
pub(crate) async fn cache_get_inner<T, Fut>(
    cache: &Mutex<Cache>,
    options: CacheGetOptions<'_>,
    future: Fut,
) -> anyhow::Result<T>
where
    T: Serialize + DeserializeOwned + std::fmt::Debug + Clone,
    Fut: Future<Output = anyhow::Result<CacheComputeResult<T>>>,
{
    let mut cache_entry: Option<CacheEntry<T>> = None;
    let revision = {
        let mut cache = cache.lock();
        let cached_bytes = cache.read(options.topic, options.key)?;
        let now = Utc::now();

        if let Some(bytes) = &cached_bytes {
            match serde_json::from_slice::<CacheEntry<T>>(bytes) {
                Ok(entry) => {
                    let is_legacy_error = matches!(
                        &entry.result,
                        CacheResult::Err(message) if message != CACHED_ERROR_MESSAGE
                    );
                    if is_legacy_error {
                        // A pre-fix error may contain credentials or response
                        // tokens and may also have a longer negative TTL. Remove
                        // it before recomputing so neither the bytes nor the old
                        // suppression window survive this cache access.
                        cache.invalidate(options.topic, options.key)?;
                    } else if now < entry.expires {
                        log::trace!("cache hit for {}", options.key);
                        return entry.result.into_result();
                    } else {
                        cache_entry.replace(entry);
                    }
                }
                Err(err) => {
                    log::warn!(
                        "{}",
                        cache_parse_failure_message::<T>(&options, &err, bytes.len())
                    );
                    // The payload is unusable and may predate the cache-safe
                    // error format. Delete it before recomputing so a transient
                    // NoCacheError cannot leave secret-bearing bytes behind.
                    cache.invalidate(options.topic, options.key)?;
                }
            }
        }
        cache.revision
    };

    log::trace!("cache miss for {}", options.key);
    let value: anyhow::Result<CacheComputeResult<T>> = future.await;
    match value {
        Ok(CacheComputeResult::WithTtl(value, ttl)) => {
            let entry = CacheEntry {
                expires: Utc::now() + ttl,
                result: CacheResult::Ok(value.clone()),
            };

            let data = serde_json::to_string_pretty(&entry)?;
            persist(cache, revision, data.as_bytes(), &options);
            Ok(value)
        }
        Ok(CacheComputeResult::Value(value)) => {
            let entry = CacheEntry {
                expires: Utc::now() + options.soft_ttl,
                result: CacheResult::Ok(value.clone()),
            };

            let data = serde_json::to_string_pretty(&entry)?;
            persist(cache, revision, data.as_bytes(), &options);
            Ok(value)
        }
        Err(err) => {
            // Opt-out: callers can return Err(NoCacheError(...).into()) to bypass
            // both the stale-read path and the negative-cache write. The next call
            // will re-execute the future instead of returning the cached failure.
            if err.downcast_ref::<NoCacheError>().is_some() {
                log::trace!(
                    "cache_get: NoCacheError marker, skipping negative cache write for {}",
                    options.key
                );
                return Err(err);
            }
            match cache_entry.take() {
                Some(mut entry)
                    if options.allow_stale && matches!(&entry.result, CacheResult::Ok(_)) =>
                {
                    entry.expires = Utc::now() + options.negative_ttl;

                    log::warn!("{err:#}, will use prior results");

                    let data = serde_json::to_string_pretty(&entry)?;
                    persist(cache, revision, data.as_bytes(), &options);

                    entry.result.into_result()
                }
                _ => {
                    let entry: CacheEntry<T> = CacheEntry {
                        expires: Utc::now() + options.negative_ttl,
                        // Arbitrary errors are not safe cache data. Return the
                        // detailed error to the immediate caller, but persist
                        // only an opaque marker for subsequent cache hits.
                        result: CacheResult::Err(CACHED_ERROR_MESSAGE.to_string()),
                    };

                    let data = serde_json::to_string_pretty(&entry)?;
                    persist(cache, revision, data.as_bytes(), &options);
                    Err(err)
                }
            }
        }
    }
}

fn cache_parse_failure_message<T>(
    options: &CacheGetOptions<'_>,
    error: &serde_json::Error,
    body_len: usize,
) -> String {
    format!(
        "Error parsing cached {} for topic {:?}, key {:?}: JSON {:?} error at line {}, column {}. \
         Cached payload withheld ({} bytes)",
        std::any::type_name::<CacheEntry<T>>(),
        options.topic,
        options.key,
        error.classify(),
        error.line(),
        error.column(),
        body_len
    )
}

#[cfg(test)]
mod test {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// Fresh in-memory SQLite-backed cache for each test. No global state, no
    /// cross-test pollution, no risk of writing to the user's real cache file.
    fn fresh_cache() -> Mutex<Cache> {
        new_cache(Connection::open_in_memory().unwrap()).unwrap()
    }

    fn opts(key: &'static str, negative_ttl: Duration) -> CacheGetOptions<'static> {
        CacheGetOptions {
            topic: "test",
            key,
            soft_ttl: Duration::from_secs(60),
            hard_ttl: Duration::from_secs(60),
            negative_ttl,
            allow_stale: false,
        }
    }

    #[tokio::test]
    async fn purge_keeps_a_live_success() {
        let cache = fresh_cache();
        let kept_options = CacheGetOptions {
            topic: "undoc-api",
            ..opts("purge-kept-login", Duration::from_secs(10))
        };
        cache_get_inner(&cache, kept_options, async {
            Ok::<_, anyhow::Error>(CacheComputeResult::Value("TOKEN".to_string()))
        })
        .await
        .expect("seed the login entry");
        cache_get_inner(
            &cache,
            opts("purge-dropped-scenes", Duration::ZERO),
            async { Ok::<_, anyhow::Error>(CacheComputeResult::Value("SCENES".to_string())) },
        )
        .await
        .expect("seed the device data entry");

        cache
            .lock()
            .purge(&[("undoc-api", "purge-kept-login")])
            .unwrap();

        let calls = AtomicUsize::new(0);
        let login: String = cache_get_inner(&cache, kept_options, async {
            calls.fetch_add(1, Ordering::SeqCst);
            Ok::<_, anyhow::Error>(CacheComputeResult::Value("NEW LOGIN".to_string()))
        })
        .await
        .expect("read the login entry after the purge");

        assert_eq!(login, "TOKEN");
        assert_eq!(
            calls.load(Ordering::SeqCst),
            0,
            "a kept login must not trigger a new login"
        );
        assert!(
            cache
                .lock()
                .read("test", "purge-dropped-scenes")
                .expect("read dropped entry")
                .is_none(),
            "entries outside the keep list must not survive the purge"
        );
    }

    #[test]
    fn purge_does_not_keep_failures_or_expired_entries() {
        let now = Utc::now();
        let live = br#"{"expires": "2999-01-01T00:00:00Z", "result": {"Ok": "TOKEN"}}"#;
        let failure = br#"{"expires": "2999-01-01T00:00:00Z", "result": {"Err": "x"}}"#;
        let expired = br#"{"expires": "2000-01-01T00:00:00Z", "result": {"Ok": "TOKEN"}}"#;

        assert!(remaining_ttl_of_success(live, now).is_some());
        assert!(remaining_ttl_of_success(failure, now).is_none());
        assert!(remaining_ttl_of_success(expired, now).is_none());
        assert!(remaining_ttl_of_success(b"not json", now).is_none());
    }

    #[test]
    fn corrupt_cache_diagnostic_withholds_serialized_value() {
        let body = br#"{
            "expires": "2999-01-01T00:00:00Z",
            "result": {"Ok": "TOKEN_SENTINEL"}
        }"#;
        let error = serde_json::from_slice::<CacheEntry<u64>>(body)
            .expect_err("string cache value must not deserialize as u64");
        let options = opts("account-info", Duration::from_secs(10));
        let rendered = cache_parse_failure_message::<u64>(&options, &error, body.len());

        assert!(!rendered.contains("TOKEN_SENTINEL"), "{rendered}");
        assert!(rendered.contains("topic \"test\""), "{rendered}");
        assert!(rendered.contains("key \"account-info\""), "{rendered}");
        assert!(rendered.contains("JSON Data error"), "{rendered}");
        assert!(rendered.contains("line "), "{rendered}");
        assert!(rendered.contains("column "), "{rendered}");
        assert!(
            rendered.contains(&format!("Cached payload withheld ({} bytes)", body.len())),
            "{rendered}"
        );
    }

    #[tokio::test]
    async fn caches_ok_value_so_future_runs_only_once() {
        let cache = fresh_cache();
        let calls = AtomicUsize::new(0);

        let f1 = async {
            calls.fetch_add(1, Ordering::SeqCst);
            Ok::<_, anyhow::Error>(CacheComputeResult::Value(42_u64))
        };
        let v1 = cache_get_inner(&cache, opts("ok", Duration::from_secs(10)), f1)
            .await
            .unwrap();

        let f2 = async {
            calls.fetch_add(1, Ordering::SeqCst);
            Ok::<_, anyhow::Error>(CacheComputeResult::Value(42_u64))
        };
        let v2 = cache_get_inner(&cache, opts("ok", Duration::from_secs(10)), f2)
            .await
            .unwrap();

        assert_eq!(v1, 42);
        assert_eq!(v2, 42);
        assert_eq!(
            calls.load(Ordering::SeqCst),
            1,
            "second call should hit cache, not re-execute"
        );
    }

    #[tokio::test]
    async fn plain_err_writes_negative_cache_so_future_runs_only_once() {
        let cache = fresh_cache();
        let calls = AtomicUsize::new(0);

        let f1 = async {
            calls.fetch_add(1, Ordering::SeqCst);
            Err::<CacheComputeResult<u64>, _>(anyhow::anyhow!("boom"))
        };
        let r1 = cache_get_inner(&cache, opts("err", Duration::from_secs(60)), f1).await;

        let f2 = async {
            calls.fetch_add(1, Ordering::SeqCst);
            Err::<CacheComputeResult<u64>, _>(anyhow::anyhow!("boom"))
        };
        let r2 = cache_get_inner(&cache, opts("err", Duration::from_secs(60)), f2).await;

        assert!(r1.is_err());
        assert!(r2.is_err());
        assert_eq!(
            calls.load(Ordering::SeqCst),
            1,
            "plain Err must be negative-cached; future must NOT re-execute"
        );
    }

    #[tokio::test]
    async fn negative_cache_never_persists_or_replays_error_details() {
        const SECRET: &str = "OPTED_IN_RESPONSE_SECRET_SENTINEL";

        let cache = fresh_cache();
        let calls = AtomicUsize::new(0);

        let first = cache_get_inner(
            &cache,
            opts("secret-error", Duration::from_secs(60)),
            async {
                calls.fetch_add(1, Ordering::SeqCst);
                Err::<CacheComputeResult<u64>, _>(anyhow::anyhow!(SECRET))
            },
        )
        .await
        .expect_err("the immediate request must return its detailed failure");
        assert!(format!("{first:#}").contains(SECRET), "{first:#}");

        let stored = cache
            .lock()
            .read("test", "secret-error")
            .expect("read cached error")
            .expect("negative-cache entry must exist");
        let stored = String::from_utf8(stored).expect("cache entry must be UTF-8 JSON");
        assert!(
            !stored.contains(SECRET),
            "secret persisted in cache: {stored}"
        );
        assert!(stored.contains(CACHED_ERROR_MESSAGE), "{stored}");

        let second = cache_get_inner(
            &cache,
            opts("secret-error", Duration::from_secs(60)),
            async {
                calls.fetch_add(1, Ordering::SeqCst);
                Err::<CacheComputeResult<u64>, _>(anyhow::anyhow!(
                    "future must not execute during the negative-cache window"
                ))
            },
        )
        .await
        .expect_err("the cached failure must remain an error");
        let rendered = format!("{second:#}");

        assert!(
            !rendered.contains(SECRET),
            "cached error replayed secret: {rendered}"
        );
        assert!(rendered.contains(CACHED_ERROR_MESSAGE), "{rendered}");
        assert_eq!(
            calls.load(Ordering::SeqCst),
            1,
            "negative-cache hit must not execute the second future"
        );
    }

    #[tokio::test]
    async fn failed_refresh_reuses_only_a_stale_success() {
        let cache = fresh_cache();
        let options = CacheGetOptions {
            topic: "test",
            key: "stale-success",
            soft_ttl: Duration::ZERO,
            hard_ttl: Duration::from_secs(60),
            negative_ttl: Duration::from_secs(60),
            allow_stale: true,
        };

        let first = cache_get_inner(&cache, options, async {
            Ok::<_, anyhow::Error>(CacheComputeResult::Value(42_u64))
        })
        .await
        .expect("seed stale successful value");
        let second = cache_get_inner(&cache, options, async {
            Err::<CacheComputeResult<u64>, _>(anyhow::anyhow!("refresh failed"))
        })
        .await
        .expect("failed refresh must return the stale success");

        assert_eq!(first, 42);
        assert_eq!(second, 42);
    }

    #[tokio::test]
    async fn expired_cached_error_returns_the_current_failure() {
        let cache = fresh_cache();
        let options = CacheGetOptions {
            topic: "test",
            key: "expired-error",
            soft_ttl: Duration::ZERO,
            hard_ttl: Duration::from_secs(60),
            negative_ttl: Duration::ZERO,
            allow_stale: true,
        };

        cache_get_inner(&cache, options, async {
            Err::<CacheComputeResult<u64>, _>(anyhow::anyhow!("first failure"))
        })
        .await
        .expect_err("seed expired negative-cache entry");

        let second = cache_get_inner(&cache, options, async {
            Err::<CacheComputeResult<u64>, _>(anyhow::anyhow!("CURRENT_FAILURE_SENTINEL"))
        })
        .await
        .expect_err("expired cached error must execute and return the current failure");
        let rendered = format!("{second:#}");

        assert!(rendered.contains("CURRENT_FAILURE_SENTINEL"), "{rendered}");
        assert!(!rendered.contains("first failure"), "{rendered}");
    }

    #[tokio::test]
    async fn fresh_legacy_cached_error_is_removed_before_recomputation() {
        const SECRET: &str = "LEGACY_SECRET_SENTINEL";

        let cache = fresh_cache();
        let legacy = CacheEntry::<u64> {
            expires: Utc::now() + Duration::from_secs(60),
            result: CacheResult::Err(SECRET.to_string()),
        };
        let legacy = serde_json::to_vec(&legacy).expect("serialize legacy cached error");
        cache
            .lock()
            .set("test", "legacy-error", &legacy, Duration::from_secs(60))
            .expect("seed legacy cached error");

        let calls = AtomicUsize::new(0);
        let error = cache_get_inner(
            &cache,
            opts("legacy-error", Duration::from_secs(60)),
            async {
                calls.fetch_add(1, Ordering::SeqCst);
                Err::<CacheComputeResult<u64>, _>(
                    NoCacheError(anyhow::anyhow!("CURRENT_TRANSIENT_FAILURE")).into(),
                )
            },
        )
        .await
        .expect_err("the recomputed transient failure must be returned");
        let rendered = format!("{error:#}");

        assert!(!rendered.contains(SECRET), "{rendered}");
        assert!(rendered.contains("CURRENT_TRANSIENT_FAILURE"), "{rendered}");
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        assert!(
            cache
                .lock()
                .read("test", "legacy-error")
                .expect("read removed legacy cached error")
                .is_none(),
            "legacy error must be deleted when recomputation is not cacheable"
        );
    }

    #[tokio::test]
    async fn expired_legacy_cached_error_is_removed_before_no_cache_error() {
        const SECRET: &str = "EXPIRED_LEGACY_SECRET_SENTINEL";

        let cache = fresh_cache();
        let calls = AtomicUsize::new(0);
        let legacy = CacheEntry::<u64> {
            expires: Utc::now() - Duration::from_secs(1),
            result: CacheResult::Err(SECRET.to_string()),
        };
        let legacy = serde_json::to_vec(&legacy).expect("serialize expired legacy cached error");
        cache
            .lock()
            .set(
                "test",
                "expired-legacy-error",
                &legacy,
                Duration::from_secs(60),
            )
            .expect("seed expired legacy cached error");

        let error = cache_get_inner(
            &cache,
            opts("expired-legacy-error", Duration::from_secs(60)),
            async {
                calls.fetch_add(1, Ordering::SeqCst);
                Err::<CacheComputeResult<u64>, _>(
                    NoCacheError(anyhow::anyhow!("CURRENT_TRANSIENT_FAILURE")).into(),
                )
            },
        )
        .await
        .expect_err("the current transient failure must be returned");
        let rendered = format!("{error:#}");

        assert!(error.downcast_ref::<NoCacheError>().is_some(), "{rendered}");
        assert!(!rendered.contains(SECRET), "{rendered}");
        assert!(rendered.contains("CURRENT_TRANSIENT_FAILURE"), "{rendered}");
        assert!(
            cache
                .lock()
                .read("test", "expired-legacy-error")
                .expect("read removed expired legacy error")
                .is_none(),
            "expired legacy error must be deleted before returning NoCacheError"
        );

        cache_get_inner(
            &cache,
            opts("expired-legacy-error", Duration::from_secs(60)),
            async {
                calls.fetch_add(1, Ordering::SeqCst);
                Err::<CacheComputeResult<u64>, _>(
                    NoCacheError(anyhow::anyhow!("SECOND_TRANSIENT_FAILURE")).into(),
                )
            },
        )
        .await
        .expect_err("the second transient failure must also be recomputed");
        assert_eq!(
            calls.load(Ordering::SeqCst),
            2,
            "removing a legacy error must preserve the no-cache retry contract"
        );
    }

    #[tokio::test]
    async fn malformed_cached_value_is_removed_before_no_cache_error() {
        const SECRET: &str = "MALFORMED_CACHE_SECRET_SENTINEL";

        let cache = fresh_cache();
        cache
            .lock()
            .set(
                "test",
                "malformed-error",
                format!(r#"{{"result":{{"Err":"{SECRET}"}}}}"#).as_bytes(),
                Duration::from_secs(60),
            )
            .expect("seed malformed cached error");

        cache_get_inner(
            &cache,
            opts("malformed-error", Duration::from_secs(60)),
            async {
                Err::<CacheComputeResult<u64>, _>(
                    NoCacheError(anyhow::anyhow!("CURRENT_TRANSIENT_FAILURE")).into(),
                )
            },
        )
        .await
        .expect_err("the current transient failure must be returned");

        assert!(
            cache
                .lock()
                .read("test", "malformed-error")
                .expect("read removed malformed cached value")
                .is_none(),
            "malformed cache data must be deleted before returning NoCacheError"
        );
    }

    /// The load-bearing test for the bug-fix: a future returning a NoCacheError
    /// MUST cause cache_get to skip the negative-cache write entirely. The next
    /// call must re-execute the future, not return a cached failure. This is
    /// what lets a 2FA verification code retry succeed inside its 15-min
    /// validity window.
    #[tokio::test]
    async fn no_cache_error_skips_negative_cache_so_future_re_executes() {
        let cache = fresh_cache();
        let calls = AtomicUsize::new(0);

        let f1 = async {
            calls.fetch_add(1, Ordering::SeqCst);
            Err::<CacheComputeResult<u64>, _>(NoCacheError(anyhow::anyhow!("transient")).into())
        };
        let r1 = cache_get_inner(&cache, opts("nocache", Duration::from_secs(60)), f1).await;

        let f2 = async {
            calls.fetch_add(1, Ordering::SeqCst);
            Err::<CacheComputeResult<u64>, _>(NoCacheError(anyhow::anyhow!("transient")).into())
        };
        let r2 = cache_get_inner(&cache, opts("nocache", Duration::from_secs(60)), f2).await;

        assert!(r1.is_err());
        assert!(r2.is_err());
        assert_eq!(
            calls.load(Ordering::SeqCst),
            2,
            "NoCacheError must NOT be cached; second call MUST re-execute the future"
        );
    }

    #[tokio::test]
    async fn no_cache_error_message_propagates_and_downcast_survives() {
        let cache = fresh_cache();
        let f = async {
            Err::<CacheComputeResult<u64>, _>(
                NoCacheError(anyhow::anyhow!("specific message")).into(),
            )
        };
        let err = cache_get_inner(&cache, opts("msg", Duration::from_secs(60)), f)
            .await
            .unwrap_err();

        assert!(
            format!("{err:#}").contains("specific message"),
            "error message lost: got {err:#}"
        );
        assert!(
            err.downcast_ref::<NoCacheError>().is_some(),
            "downcast must survive cache_get's pass-through"
        );
    }

    /// Regression guard: existing successful cache entries must still be
    /// served on subsequent calls regardless of whether subsequent futures
    /// would have returned NoCacheError. Just confirms cache_get's read path
    /// is independent of the future type.
    #[tokio::test]
    async fn fresh_ok_entry_is_returned_without_running_future() {
        let cache = fresh_cache();
        let calls = AtomicUsize::new(0);

        let f1 = async {
            calls.fetch_add(1, Ordering::SeqCst);
            Ok::<_, anyhow::Error>(CacheComputeResult::WithTtl(
                "hello".to_string(),
                Duration::from_secs(30),
            ))
        };
        let _ = cache_get_inner(&cache, opts("ttl-ok", Duration::from_secs(60)), f1)
            .await
            .unwrap();

        // Second call: future would NoCacheError, but cache should not run it.
        let f2 = async {
            calls.fetch_add(1, Ordering::SeqCst);
            Err::<CacheComputeResult<String>, _>(
                NoCacheError(anyhow::anyhow!("would bypass")).into(),
            )
        };
        let v2 = cache_get_inner(&cache, opts("ttl-ok", Duration::from_secs(60)), f2)
            .await
            .unwrap();
        assert_eq!(v2, "hello");
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn memory_fallback_honours_ttl_topic_and_key() {
        let mut cache = Cache::new(Connection::open_in_memory().unwrap()).unwrap();
        let ttl = Duration::from_secs(60);
        cache.memory_put("mem-a", "shared", b"a".to_vec(), ttl);
        cache.memory_put("mem-b", "shared", b"b".to_vec(), ttl);
        cache.memory_put("mem-a", "expired", b"x".to_vec(), Duration::ZERO);

        assert_eq!(
            cache.memory_get("mem-a", "shared").as_deref(),
            Some(&b"a"[..])
        );
        assert_eq!(
            cache.memory_get("mem-b", "shared").as_deref(),
            Some(&b"b"[..])
        );
        assert_eq!(cache.memory_get("mem-a", "expired"), None);

        cache.invalidate("mem-a", "shared").unwrap();
        assert_eq!(cache.memory_get("mem-a", "shared"), None);
        assert_eq!(
            cache.memory_get("mem-b", "shared").as_deref(),
            Some(&b"b"[..])
        );
    }

    /// wez/govee2mqtt#702: when the disk cache stops accepting writes while it
    /// still holds an expired entry, the new result must be kept and reused.
    #[tokio::test]
    async fn failed_write_keeps_result_despite_expired_disk_entry() {
        let path =
            std::env::temp_dir().join(format!("govee-cache-test-{}.sqlite", uuid::Uuid::new_v4()));
        let open = || Connection::open(&path).expect("open sqlite");
        let cache = new_cache(open()).unwrap();
        let options = CacheGetOptions {
            topic: "test-unwritable",
            ..opts("account", Duration::from_secs(10))
        };

        // An entry that is already expired but still on disk
        cache_get_inner(&cache, options, async {
            Ok(CacheComputeResult::WithTtl(1_u64, Duration::ZERO))
        })
        .await
        .unwrap();

        // From now on every write fails
        let other = open();
        let table: String = other
            .query_row(
                "select name from sqlite_master where type = 'table' and name like 'topic_%'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        other
            .execute_batch(&format!(
                "create trigger fail_writes before insert on {table} \
                 begin select raise(abort, 'simulated unwritable disk'); end;"
            ))
            .unwrap();

        let calls = AtomicUsize::new(0);
        for _ in 0..3 {
            let value = cache_get_inner(&cache, options, async {
                calls.fetch_add(1, Ordering::SeqCst);
                Ok(CacheComputeResult::Value(2_u64))
            })
            .await
            .unwrap();
            assert_eq!(value, 2);
        }
        assert_eq!(calls.load(Ordering::SeqCst), 1, "must not recompute");

        drop(other);
        drop(cache);
        let _ = std::fs::remove_file(&path);
    }

    /// wez/govee2mqtt#536: a cache file that cannot be opened must not panic.
    #[tokio::test]
    async fn unusable_cache_location_falls_back_to_memory() {
        // A regular file where the cache directory should be
        let blocker =
            std::env::temp_dir().join(format!("govee-cache-blocker-{}", uuid::Uuid::new_v4()));
        std::fs::write(&blocker, b"this is not a database or a directory").unwrap();

        for cache_file in [
            Ok(blocker.join("cache.sqlite")),
            // The path exists but is not a database
            Ok(blocker.clone()),
            Err(anyhow::anyhow!("no cache directory")),
        ] {
            let cache = open_cache_or_memory(cache_file).expect("in-memory fallback");
            let value = cache_get_inner(&cache, opts("fallback", Duration::from_secs(10)), async {
                Ok(CacheComputeResult::Value(3_u64))
            })
            .await
            .unwrap();
            assert_eq!(value, 3);
        }

        let _ = std::fs::remove_file(&blocker);
    }

    #[tokio::test]
    async fn reads_existing_schema_after_reopening() {
        let path =
            std::env::temp_dir().join(format!("govee-cache-{}.sqlite", uuid::Uuid::new_v4()));
        let entry = CacheEntry {
            expires: Utc::now() + Duration::from_secs(300),
            result: CacheResult::Ok(42u32),
        };
        {
            let connection = Connection::open(&path).unwrap();
            connection
                .execute_batch(
                    "CREATE TABLE topic_OVXGI33DFVQXA2I (
                        k TEXT PRIMARY KEY NOT NULL,
                        v BLOB NOT NULL,
                        created_at INTEGER NOT NULL DEFAULT (CAST(strftime('%s', 'now') AS INTEGER)),
                        expiry INTEGER NOT NULL,
                        ttl INTEGER NOT NULL
                    );",
                )
                .unwrap();
            connection
                .execute(
                    "INSERT INTO topic_OVXGI33DFVQXA2I (k, v, expiry, ttl) VALUES (?1, ?2, ?3, ?4)",
                    rusqlite::params![
                        "account-info",
                        serde_json::to_vec_pretty(&entry).unwrap(),
                        Utc::now().timestamp() + 100,
                        3600
                    ],
                )
                .unwrap();
        }
        {
            let cache = open_cache_file(&path).unwrap();
            let options = CacheGetOptions {
                topic: "undoc-api",
                ..opts("account-info", Duration::ZERO)
            };
            let value = cache_get_inner::<u32, _>(&cache, options, async {
                anyhow::bail!("a fresh persisted value must avoid a network fetch")
            })
            .await
            .unwrap();
            assert_eq!(value, 42u32);
            let expiry: i64 = cache
                .lock()
                .connection
                .query_row("SELECT expiry FROM topic_OVXGI33DFVQXA2I", [], |row| {
                    row.get(0)
                })
                .unwrap();
            assert!(expiry >= Utc::now().timestamp() + 3500);
        }
        std::fs::remove_file(path).unwrap();
    }

    /// Each write wears the SD card that many bridges run from
    #[test]
    fn a_read_extends_an_entry_only_once_half_its_time_has_gone() {
        const TTL: i64 = 3600;
        let cache = fresh_cache();
        let mut cache = cache.lock();
        cache
            .set("test", "key", b"value", Duration::from_secs(TTL as u64))
            .unwrap();
        let mut expiry_after_read = |remaining: i64| -> (i64, i64) {
            let before = Utc::now().timestamp() + remaining;
            cache
                .connection
                .execute("UPDATE topic_ORSXG5A SET expiry = ?1", [before])
                .unwrap();
            assert_eq!(cache.read("test", "key").unwrap().unwrap(), b"value");
            let after = cache
                .connection
                .query_row("SELECT expiry FROM topic_ORSXG5A", [], |row| row.get(0))
                .unwrap();
            (before, after)
        };

        let (before, after) = expiry_after_read(TTL - 60);
        assert_eq!(after, before, "nothing to write yet");
        let (before, after) = expiry_after_read(TTL / 2 + 60);
        assert_eq!(after, before, "nothing to write yet");
        let (before, after) = expiry_after_read(TTL / 2 - 60);
        assert!(after >= before + TTL / 2, "kept for its full time again");
        // Expired, but not cleaned up yet
        let (before, after) = expiry_after_read(-60);
        assert!(after >= before + TTL, "kept for its full time again");
    }

    #[tokio::test]
    async fn failed_cleanup_does_not_block_reads_or_repeat_on_every_read() {
        let cache = fresh_cache();
        let options = opts("login", Duration::ZERO);
        cache_get_inner(&cache, options, async {
            Ok(CacheComputeResult::Value(42u32))
        })
        .await
        .unwrap();
        {
            let mut cache = cache.lock();
            cache
                .connection
                .execute_batch(
                    "UPDATE topic_ORSXG5A SET expiry = 0;
                     CREATE TRIGGER fail_cleanup BEFORE DELETE ON topic_ORSXG5A
                     BEGIN SELECT raise(ABORT, 'read-only'); END;",
                )
                .unwrap();
            cache.next_gc = Instant::now();
        }
        let value = cache_get_inner::<u32, _>(&cache, options, async {
            anyhow::bail!("cleanup must not force a refresh")
        })
        .await
        .unwrap();
        assert_eq!(value, 42);
        assert!(cache.lock().next_gc > Instant::now());
    }

    #[tokio::test]
    async fn invalidation_and_purge_discard_in_flight_writes() {
        let cache = fresh_cache();
        let options = opts("key", Duration::ZERO);
        for purge in [false, true] {
            cache_get_inner(&cache, options, async {
                if purge {
                    cache.lock().purge(&[])?;
                } else {
                    cache.lock().invalidate("test", "key")?;
                }
                Ok(CacheComputeResult::Value(1u32))
            })
            .await
            .unwrap();
            assert!(cache.lock().read("test", "key").unwrap().is_none());
        }
    }

    #[tokio::test]
    async fn invalidating_one_key_keeps_another_that_is_being_written() {
        let cache = fresh_cache();
        cache_get_inner(&cache, opts("kept", Duration::ZERO), async {
            cache.lock().invalidate("test", "other")?;
            cache.lock().invalidate("other-topic", "kept")?;
            Ok(CacheComputeResult::Value(1u32))
        })
        .await
        .unwrap();
        assert!(cache.lock().read("test", "kept").unwrap().is_some());
    }

    #[test]
    fn cache_directory_is_created_when_missing() {
        let dir = std::env::temp_dir().join(format!("govee-cache-dir-{}", uuid::Uuid::new_v4()));
        let file = dir.join("nested").join("cache.sqlite");
        let cache = open_cache_file(&file).expect("open");
        assert!(file.is_file());
        drop(cache);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
