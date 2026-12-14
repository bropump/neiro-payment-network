use deadpool_redis::{Pool, Runtime};
use redis::AsyncCommands;
use serde::{Deserialize, Serialize};
use solana_client::nonblocking::rpc_client::RpcClient;
use solana_commitment_config::CommitmentConfig;
use solana_sdk::{account::Account, hash::Hash, pubkey::Pubkey};
use std::{
    collections::HashMap,
    str::FromStr,
    sync::{Arc, RwLock as StdRwLock},
    time::{Duration, Instant},
};
use tokio::sync::{Mutex, OnceCell};

use crate::{
    config::Config,
    error::KoraError,
    oracle::{PriceSource, RetryingPriceOracle, TokenPrice},
    sanitize_error,
};

#[cfg(not(test))]
use crate::oracle::get_price_oracle;
#[cfg(not(test))]
use crate::state::get_config;

#[cfg(test)]
use crate::tests::config_mock::mock_state::get_config;
#[cfg(test)]
use crate::tests::oracle_mock::get_price_oracle;

const ACCOUNT_CACHE_KEY: &str = "account";
const BLOCKHASH_CACHE_KEY: &str = "kora:blockhash";
const PRICE_CACHE_KEY_PREFIX: &str = "kora:price";
/// TTL for cached blockhash in seconds. Blockhashes are valid for ~60s,
/// but we use a short TTL to keep the hash fresh.
const BLOCKHASH_TTL: u64 = 5;
/// Number of retries for the underlying price oracle on cache misses.
const PRICE_ORACLE_MAX_RETRIES: u32 = 3;
/// Base delay for the price oracle retry loop.
const PRICE_ORACLE_BASE_DELAY: Duration = Duration::from_secs(1);

/// Maximum number of entries retained in the bounded in-process TTL cache.
const MEMORY_CACHE_MAX_ENTRIES: usize = 8192;

struct MemoryEntry {
    value: String,
    expires_at: Instant,
}

struct MemoryCache {
    entries: StdRwLock<HashMap<String, MemoryEntry>>,
    max_entries: usize,
}

impl MemoryCache {
    fn new(max_entries: usize) -> Self {
        Self { entries: StdRwLock::new(HashMap::new()), max_entries: max_entries.max(1) }
    }

    fn get(&self, key: &str) -> Option<String> {
        let now = Instant::now();
        let guard = self.entries.read().unwrap_or_else(|e| e.into_inner());
        guard.get(key).filter(|entry| now < entry.expires_at).map(|entry| entry.value.clone())
    }

    fn mget(&self, keys: &[String]) -> Vec<Option<String>> {
        let now = Instant::now();
        let guard = self.entries.read().unwrap_or_else(|e| e.into_inner());
        keys.iter()
            .map(|key| {
                guard
                    .get(key)
                    .filter(|entry| now < entry.expires_at)
                    .map(|entry| entry.value.clone())
            })
            .collect()
    }

    fn insert_locked(
        map: &mut HashMap<String, MemoryEntry>,
        max_entries: usize,
        now: Instant,
        key: String,
        value: String,
        ttl_seconds: u64,
    ) {
        if ttl_seconds == 0 {
            map.remove(&key);
            return;
        }
        if map.len() >= max_entries && !map.contains_key(&key) {
            map.retain(|_, entry| now < entry.expires_at);
            while map.len() >= max_entries {
                if let Some(oldest_key) =
                    map.iter().min_by_key(|(_, entry)| entry.expires_at).map(|(k, _)| k.clone())
                {
                    map.remove(&oldest_key);
                } else {
                    break;
                }
            }
        }
        map.insert(key, MemoryEntry { value, expires_at: now + Duration::from_secs(ttl_seconds) });
    }

    fn set_ex(&self, key: String, value: String, ttl_seconds: u64) {
        let now = Instant::now();
        let mut guard = self.entries.write().unwrap_or_else(|e| e.into_inner());
        Self::insert_locked(&mut guard, self.max_entries, now, key, value, ttl_seconds);
    }

    fn set_many(&self, items: Vec<(String, String, u64)>) {
        if items.is_empty() {
            return;
        }
        let now = Instant::now();
        let mut guard = self.entries.write().unwrap_or_else(|e| e.into_inner());
        for (key, value, ttl_seconds) in items {
            Self::insert_locked(&mut guard, self.max_entries, now, key, value, ttl_seconds);
        }
    }
}

enum CacheBackend {
    Redis(Pool),
    Memory(MemoryCache),
}

impl CacheBackend {
    async fn get(&self, key: &str) -> Result<Option<String>, KoraError> {
        match self {
            Self::Memory(mem) => Ok(mem.get(key)),
            Self::Redis(pool) => {
                let mut conn = CacheUtil::get_connection(pool).await?;
                conn.get(key).await.map_err(|e| {
                    KoraError::InternalServerError(format!(
                        "Failed to get from cache: {}",
                        sanitize_error!(e)
                    ))
                })
            }
        }
    }

    async fn mget(&self, keys: &[String]) -> Result<Vec<Option<String>>, KoraError> {
        match self {
            Self::Memory(mem) => Ok(mem.mget(keys)),
            Self::Redis(pool) => {
                let mut conn = CacheUtil::get_connection(pool).await?;
                conn.mget(keys).await.map_err(|e| {
                    KoraError::InternalServerError(format!(
                        "Failed to get batch from cache: {}",
                        sanitize_error!(e)
                    ))
                })
            }
        }
    }

    async fn set_ex(&self, key: &str, value: String, ttl_seconds: u64) -> Result<(), KoraError> {
        match self {
            Self::Memory(mem) => {
                mem.set_ex(key.to_owned(), value, ttl_seconds);
                Ok(())
            }
            Self::Redis(pool) => {
                let mut conn = CacheUtil::get_connection(pool).await?;
                conn.set_ex::<_, _, ()>(key, value, ttl_seconds).await.map_err(|e| {
                    KoraError::InternalServerError(format!(
                        "Failed to set cache data: {}",
                        sanitize_error!(e)
                    ))
                })
            }
        }
    }

    async fn set_many(&self, items: Vec<(String, String, u64)>) -> Result<(), KoraError> {
        if items.is_empty() {
            return Ok(());
        }
        match self {
            Self::Memory(mem) => {
                mem.set_many(items);
                Ok(())
            }
            Self::Redis(pool) => {
                let mut conn = CacheUtil::get_connection(pool).await?;
                let mut pipe = redis::pipe();
                for (key, value, ttl_seconds) in &items {
                    pipe.set_ex(key, value, *ttl_seconds);
                }
                pipe.query_async::<()>(&mut conn).await.map_err(|e| {
                    KoraError::InternalServerError(format!(
                        "Failed to set cache batch: {}",
                        sanitize_error!(e)
                    ))
                })
            }
        }
    }
}

/// Returns true when the resolved cache URL selects the built-in bounded in-process TTL cache.
pub fn is_memory_cache_url(url: Option<&str>) -> bool {
    match url.map(str::trim) {
        None | Some("") => true,
        Some(u) => u.eq_ignore_ascii_case("memory://"),
    }
}

static CACHE_BACKEND: OnceCell<Option<CacheBackend>> = OnceCell::const_new();
static CLUSTER_NAMESPACE: OnceCell<String> = OnceCell::const_new();

// The single-process NPN terminal can opt into just the upstream price cache.
// Wallet and validation reads never consult this pool.
static OPERATOR_PRICE_POOL: OnceCell<CacheBackend> = OnceCell::const_new();
const OPERATOR_REDIS_IO_TIMEOUT: Duration = Duration::from_millis(500);

pub(crate) fn operator_has_shared_prices() -> bool {
    OPERATOR_PRICE_POOL.get().is_some()
}

/// A nonzero Kora price TTL must not extend an in-process snapshot's lifetime.
pub(crate) fn redis_owns_prices() -> bool {
    operator_has_shared_prices()
        || (CACHE_BACKEND.get().is_some_and(Option::is_some)
            && get_config().is_ok_and(|config| config.kora.cache.price_ttl > 0))
}

async fn price_io<T>(operation: impl std::future::Future<Output = Result<T, KoraError>>) -> Result<T, KoraError> {
    if operator_has_shared_prices() {
        tokio::time::timeout(OPERATOR_REDIS_IO_TIMEOUT, operation).await
            .map_err(|_| KoraError::InternalServerError("Price cache timed out".into()))?
    } else {
        operation.await
    }
}

#[derive(Serialize, Deserialize)]
struct SharedOperatorPrice {
    fetched_ms: i64,
    price: TokenPrice,
}

impl SharedOperatorPrice {
    fn fresh(self, now_ms: i64, source: &PriceSource) -> Option<TokenPrice> {
        let age_ms = now_ms.checked_sub(self.fetched_ms)?;
        let ttl_ms = crate::oracle::jupiter::OPERATOR_PRICE_TTL.as_millis() as i64;
        let price = self.price;
        ((0..ttl_ms).contains(&age_ms) && price.source == *source
            && price.price > rust_decimal::Decimal::ZERO
            && (source != &PriceSource::Jupiter || price.block_id.is_some()))
            .then_some(price)
    }
}

/// Process-wide price oracle. Held as an `Arc` so the inner `reqwest::Client`
/// (and its connection pool) is reused across all cache misses instead of
/// being rebuilt per request.
static PRICE_ORACLE: OnceCell<(PriceSource, Arc<RetryingPriceOracle>)> = OnceCell::const_new();

/// Per-mint locks used to coalesce concurrent oracle fetches for the same
/// price key (singleflight). Without this, a TTL expiry under load triggers
/// N parallel Jupiter requests for the same mint instead of one.
///
/// The map grows by one entry per distinct mint ever queried. In practice the
/// set is bounded by `allowed_tokens` / `allowed_spl_paid_tokens`, so we
/// don't bother evicting entries.
static PRICE_FETCH_LOCKS: OnceCell<Mutex<HashMap<String, Arc<Mutex<()>>>>> = OnceCell::const_new();

/// Cached account data with metadata
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CachedAccount {
    pub account: Account,
    pub cached_at: i64, // Unix timestamp
}

/// Cache utility for Solana RPC calls
pub struct CacheUtil;

impl CacheUtil {
    /// Initialize the cache backend (in-process bounded TTL memory cache or external Redis)
    /// based on configuration.
    pub async fn init(rpc_client: &RpcClient) -> Result<(), KoraError> {
        let config = get_config()?;

        #[allow(clippy::needless_borrow)]
        let backend = if CacheUtil::is_cache_enabled(&config) {
            let resolved_url = config.kora.cache.resolved_url();
            let backend = if is_memory_cache_url(resolved_url.as_deref()) {
                log::info!("In-process bounded TTL cache initialized (max {MEMORY_CACHE_MAX_ENTRIES} entries)");
                CacheBackend::Memory(MemoryCache::new(MEMORY_CACHE_MAX_ENTRIES))
            } else {
                let redis_url = resolved_url.expect("non-memory URL must be present");
                let pool = Self::open_pool(&redis_url).await?;
                log::info!("Redis cache initialized successfully");
                CacheBackend::Redis(pool)
            };

            let genesis_hash = rpc_client.get_genesis_hash().await.map_err(|e| {
                KoraError::RpcError(format!(
                    "Failed to fetch genesis hash for cache namespace: {}",
                    sanitize_error!(e)
                ))
            })?;
            CLUSTER_NAMESPACE.set(genesis_hash.to_string()).map_err(|_| {
                KoraError::InternalServerError("Cache namespace already initialized".to_string())
            })?;

            Some(backend)
        } else {
            log::info!("Cache disabled");
            None
        };

        CACHE_BACKEND.set(backend).map_err(|_| {
            KoraError::InternalServerError("Cache backend already initialized".to_string())
        })?;

        Ok(())
    }

    async fn open_pool(redis_url: &str) -> Result<Pool, KoraError> {
        let cfg = deadpool_redis::Config::from_url(redis_url);
        let pool = cfg.create_pool(Some(Runtime::Tokio1)).map_err(|e| {
            KoraError::InternalServerError(format!(
                "Failed to create cache pool: {}",
                sanitize_error!(e)
            ))
        })?;

        let mut conn = pool.get().await.map_err(|e| {
            KoraError::InternalServerError(format!(
                "Failed to connect to cache: {}",
                sanitize_error!(e)
            ))
        })?;

        let _: Option<String> = conn.get("__connection_test__").await.map_err(|e| {
            KoraError::InternalServerError(format!(
                "Cache connection test failed: {}",
                sanitize_error!(e)
            ))
        })?;

        Ok(pool)
    }

    /// The terminal uses its own RPC and RAM oracle by default. A local Redis can share
    /// validated prices between processes. The connection secret stays in the environment.
    pub async fn init_operator_prices(rpc_client: &RpcClient) -> Result<(), KoraError> {
        let url = match std::env::var("KORA_REDIS_URL") {
            Ok(raw) if !raw.is_empty() => Self::operator_redis_url(&raw)?,
            Ok(_) | Err(std::env::VarError::NotPresent) => return Ok(()),
            Err(_) => return Err(KoraError::ConfigError("KORA_REDIS_URL must be a loopback Redis URL".into())),
        };
        let open = async {
            let pool = Self::open_pool(url.as_str()).await?;
            let genesis = rpc_client.get_genesis_hash().await
                .map_err(|_| KoraError::RpcError("Could not verify price cache cluster".into()))?;
            Ok::<_, KoraError>((pool, genesis))
        };
        // If Redis or the configured RPC is down at startup, keep the local oracle available.
        let Ok(Ok((pool, genesis))) = tokio::time::timeout(Duration::from_secs(2), open).await else {
            log::warn!("Shared price cache unavailable at startup; using in-process prices");
            return Ok(());
        };
        CLUSTER_NAMESPACE.set(format!("{genesis}:npn-prices-v1")).map_err(|_| {
            KoraError::InternalServerError("Price cache namespace already initialized".into())
        })?;
        OPERATOR_PRICE_POOL.set(CacheBackend::Redis(pool)).map_err(|_| {
            KoraError::InternalServerError("Price cache already initialized".into())
        })?;
        log::info!("Shared operator price cache enabled");
        Ok(())
    }

    pub(crate) fn operator_redis_url(raw: &str) -> Result<url::Url, KoraError> {
        let invalid = || KoraError::ConfigError(
            "Use redis://127.0.0.1:6379 or an IPv6 loopback Redis URL in KORA_REDIS_URL".into()
        );
        let mut url = url::Url::parse(raw).map_err(|_| invalid())?;
        if url.host_str() == Some("localhost") {
            url.set_host(Some("127.0.0.1")).map_err(|_| invalid())?;
        }
        let loopback = url.host_str()
            .and_then(|host| host.trim_start_matches('[').trim_end_matches(']').parse::<std::net::IpAddr>().ok())
            .is_some_and(|ip| ip.is_loopback());
        if url.scheme() != "redis" || !loopback || url.fragment().is_some() || url.query().is_some()
            || !url.path().trim_start_matches('/').bytes().all(|b| b.is_ascii_digit())
            || url.path().starts_with("//")
        {
            return Err(invalid());
        }
        Ok(url)
    }

    async fn get_connection(pool: &Pool) -> Result<deadpool_redis::Connection, KoraError> {
        pool.get().await.map_err(|e| {
            KoraError::InternalServerError(format!(
                "Failed to get cache connection: {}",
                sanitize_error!(e)
            ))
        })
    }

    fn cluster_key(cluster: Option<&str>, key: String) -> String {
        match cluster {
            Some(cluster) => format!("{cluster}:{key}"),
            None => key,
        }
    }

    fn namespaced(key: String) -> String {
        Self::cluster_key(CLUSTER_NAMESPACE.get().map(String::as_str), key)
    }

    fn get_account_key(pubkey: &Pubkey) -> String {
        Self::namespaced(format!("{ACCOUNT_CACHE_KEY}:{pubkey}"))
    }

    /// Get account directly from RPC (bypassing cache)
    async fn get_account_from_rpc(
        rpc_client: &RpcClient,
        pubkey: &Pubkey,
    ) -> Result<Account, KoraError> {
        rpc_client.get_account(pubkey).await.map_err(|e| match KoraError::from(e) {
            KoraError::AccountNotFound(_) => KoraError::AccountNotFound(pubkey.to_string()),
            other_error => other_error,
        })
    }

    async fn get_from_cache(
        backend: &CacheBackend,
        key: &str,
    ) -> Result<Option<CachedAccount>, KoraError> {
        let cached_data = backend.get(key).await?;

        match cached_data {
            Some(data) => {
                let cached_account: CachedAccount = serde_json::from_str(&data).map_err(|e| {
                    KoraError::InternalServerError(format!(
                        "Failed to deserialize cached data: {e}"
                    ))
                })?;
                Ok(Some(cached_account))
            }
            None => Ok(None),
        }
    }

    async fn get_account_from_rpc_and_cache(
        rpc_client: &RpcClient,
        pubkey: &Pubkey,
        backend: &CacheBackend,
        ttl: u64,
    ) -> Result<Account, KoraError> {
        let account = Self::get_account_from_rpc(rpc_client, pubkey).await?;

        let cache_key = Self::get_account_key(pubkey);
        let cached_account =
            CachedAccount { account: account.clone(), cached_at: chrono::Utc::now().timestamp() };

        if let Err(e) = Self::set_in_cache(backend, &cache_key, &cached_account, ttl).await {
            log::warn!("Failed to cache account {pubkey}: {e}");
            // Don't fail the request if caching fails
        }

        Ok(account)
    }

    async fn set_in_cache(
        backend: &CacheBackend,
        key: &str,
        data: &CachedAccount,
        ttl_seconds: u64,
    ) -> Result<(), KoraError> {
        let serialized = serde_json::to_string(data).map_err(|e| {
            KoraError::InternalServerError(format!(
                "Failed to serialize cache data: {}",
                sanitize_error!(e)
            ))
        })?;

        backend.set_ex(key, serialized, ttl_seconds).await
    }

    fn is_cache_enabled(config: &Config) -> bool {
        config.kora.cache.enabled
    }

    fn backend(config: &Config) -> Option<&'static CacheBackend> {
        if !Self::is_cache_enabled(config) {
            return None;
        }
        CACHE_BACKEND.get()?.as_ref()
    }

    pub async fn get_account(
        config: &Config,
        rpc_client: &RpcClient,
        pubkey: &Pubkey,
        force_refresh: bool,
    ) -> Result<Account, KoraError> {
        let Some(backend) = Self::backend(config) else {
            return Self::get_account_from_rpc(rpc_client, pubkey).await;
        };

        if force_refresh {
            return Self::get_account_from_rpc_and_cache(
                rpc_client,
                pubkey,
                backend,
                config.kora.cache.account_ttl,
            )
            .await;
        }

        let cache_key = Self::get_account_key(pubkey);

        if let Ok(Some(cached_account)) = Self::get_from_cache(backend, &cache_key).await {
            let current_time = chrono::Utc::now().timestamp();
            let cache_age = current_time - cached_account.cached_at;

            if cache_age < config.kora.cache.account_ttl as i64 {
                return Ok(cached_account.account);
            }
        }

        let account = Self::get_account_from_rpc_and_cache(
            rpc_client,
            pubkey,
            backend,
            config.kora.cache.account_ttl,
        )
        .await?;

        Ok(account)
    }

    /// Get the latest blockhash, using the configured cache (in-process memory or Redis) when available.
    ///
    /// Reduces RPC load by caching the blockhash with a short TTL (5s).
    /// If the cache is unavailable or errors occur, falls back to a direct RPC call.
    pub async fn get_or_fetch_latest_blockhash(
        config: &Config,
        rpc_client: &RpcClient,
    ) -> Result<Hash, KoraError> {
        let Some(backend) = Self::backend(config) else {
            return Self::fetch_blockhash_from_rpc(rpc_client).await;
        };

        match Self::get_blockhash_from_cache(backend).await {
            Ok(Some(hash)) => return Ok(hash),
            Ok(None) => {}
            Err(e) => {
                log::warn!("Failed to get blockhash from cache, falling back to RPC: {e}");
            }
        }

        let hash = Self::fetch_blockhash_from_rpc(rpc_client).await?;

        if let Err(e) = Self::set_blockhash_in_cache(backend, &hash).await {
            log::warn!("Failed to cache blockhash: {e}");
            // Don't fail the request if caching fails
        }

        Ok(hash)
    }

    async fn fetch_blockhash_from_rpc(rpc_client: &RpcClient) -> Result<Hash, KoraError> {
        let (blockhash, _) = rpc_client
            .get_latest_blockhash_with_commitment(CommitmentConfig::confirmed())
            .await
            .map_err(|e| KoraError::RpcError(sanitize_error!(e)))?;
        Ok(blockhash)
    }

    async fn get_blockhash_from_cache(backend: &CacheBackend) -> Result<Option<Hash>, KoraError> {
        let cached = backend.get(&Self::namespaced(BLOCKHASH_CACHE_KEY.to_string())).await?;

        match cached {
            Some(s) => {
                let hash = Hash::from_str(&s).map_err(|e| {
                    KoraError::InternalServerError(format!("Failed to parse cached blockhash: {e}"))
                })?;
                Ok(Some(hash))
            }
            None => Ok(None),
        }
    }

    async fn set_blockhash_in_cache(backend: &CacheBackend, hash: &Hash) -> Result<(), KoraError> {
        backend
            .set_ex(&Self::namespaced(BLOCKHASH_CACHE_KEY.to_string()), hash.to_string(), BLOCKHASH_TTL)
            .await
    }

    /// Cache key for a token price. Includes the `PriceSource` so entries
    /// written by one oracle (e.g. Mock) are not served when the node is
    /// reconfigured to a different source (e.g. Jupiter) against the same
    /// Redis instance.
    fn get_price_key(mint_address: &str, source: &PriceSource) -> String {
        Self::namespaced(format!(
            "{PRICE_CACHE_KEY_PREFIX}:{}:{mint_address}",
            source.as_cache_key()
        ))
    }

    /// Return the process-wide `RetryingPriceOracle`, building it on first use.
    ///
    /// Initialization is fallible (Jupiter requires `JUPITER_API_KEY`); on
    /// failure the cell is left empty so a later call can retry.
    async fn get_price_oracle_singleton(
        config: &Config,
    ) -> Result<Arc<RetryingPriceOracle>, KoraError> {
        let requested = &config.validation.price_source;
        let (initialized, oracle) = PRICE_ORACLE
            .get_or_try_init(|| async {
                let source = config.validation.price_source.clone();
                let inner = get_price_oracle(source.clone())?;
                Ok::<_, KoraError>((
                    source,
                    Arc::new(RetryingPriceOracle::new(
                        PRICE_ORACLE_MAX_RETRIES,
                        PRICE_ORACLE_BASE_DELAY,
                        inner,
                    )),
                ))
            })
            .await?;
        if initialized != requested {
            log::warn!(
                "Price oracle already initialized with {:?}; ignoring request for {:?}. \
                 The price_source is fixed for the lifetime of the process.",
                initialized,
                requested
            );
        }
        Ok(oracle.clone())
    }

    /// Get (or insert) the lock that serializes oracle fetches for `mint`.
    async fn get_price_fetch_lock(mint: &str) -> Arc<Mutex<()>> {
        let map_cell = PRICE_FETCH_LOCKS.get_or_init(|| async { Mutex::new(HashMap::new()) }).await;
        let mut map = map_cell.lock().await;
        map.entry(mint.to_string()).or_insert_with(|| Arc::new(Mutex::new(()))).clone()
    }

    /// Read cached prices for the given mints from Redis. Mints with no entry
    /// (or whose entry fails to deserialize) are returned in `misses`.
    ///
    /// When `min_fresh_block_id` is `Some`, any cached price with a `block_id`
    /// at or below that slot is treated as a miss so the caller refetches a
    /// fresh price instead of letting downstream staleness validation reject
    /// the request.
    async fn get_prices_from_cache(
        backend: &CacheBackend,
        source: &PriceSource,
        mint_addresses: &[String],
        min_fresh_block_id: Option<u64>,
    ) -> Result<(HashMap<String, TokenPrice>, Vec<String>), KoraError> {
        let keys: Vec<String> =
            mint_addresses.iter().map(|m| Self::get_price_key(m, source)).collect();

        let raw: Vec<Option<String>> = backend.mget(&keys).await?;

        let mut hits = HashMap::new();
        let mut misses = Vec::new();

        let now_ms = chrono::Utc::now().timestamp_millis();
        for (mint, value) in mint_addresses.iter().zip(raw) {
            let price = value.as_deref().and_then(|json| {
                if operator_has_shared_prices() {
                    serde_json::from_str::<SharedOperatorPrice>(json).ok()?.fresh(now_ms, source)
                } else {
                    serde_json::from_str::<TokenPrice>(json).ok()
                }
            });
            match price {
                Some(price) if !Self::is_cached_price_stale(&price, min_fresh_block_id) => {
                    hits.insert(mint.clone(), price);
                }
                _ => misses.push(mint.clone()),
            }
        }

        Ok((hits, misses))
    }

    async fn set_prices_in_cache(
        backend: &CacheBackend,
        source: &PriceSource,
        prices: &HashMap<String, TokenPrice>,
        ttl: u64,
    ) -> Result<(), KoraError> {
        if prices.is_empty() {
            return Ok(());
        }

        let fetched_ms = chrono::Utc::now().timestamp_millis();
        let mut items = Vec::with_capacity(prices.len());
        for (mint, price) in prices {
            let encoded = if operator_has_shared_prices() {
                serde_json::to_string(&SharedOperatorPrice { fetched_ms, price: price.clone() })
            } else {
                serde_json::to_string(price)
            };
            let serialized = match encoded {
                Ok(s) => s,
                Err(e) => {
                    log::warn!("Failed to serialize price for {mint}: {}", sanitize_error!(e));
                    continue;
                }
            };
            items.push((Self::get_price_key(mint, source), serialized, ttl));
        }

        if let Err(e) = backend.set_many(items).await {
            log::warn!("Failed to cache prices in batch: {}", sanitize_error!(e));
        }

        Ok(())
    }

    /// Returns `true` if a cached price's `block_id` is at or below the
    /// minimum-fresh slot, meaning the cached value would fail downstream
    /// staleness validation and should be refetched. Cached prices missing a
    /// `block_id` are treated as fresh here; the validation layer enforces
    /// the missing-block_id case.
    fn is_cached_price_stale(price: &TokenPrice, min_fresh_block_id: Option<u64>) -> bool {
        match (min_fresh_block_id, price.block_id) {
            (Some(threshold), Some(block_id)) => block_id <= threshold,
            _ => false,
        }
    }

    /// Compute the minimum `block_id` a cached price must have to be considered
    /// fresh. Returns `None` when staleness validation is disabled
    /// (`max_price_staleness_slots == 0`), so the cache layer doesn't pay for
    /// an extra `get_slot` RPC.
    async fn min_fresh_price_block_id(
        rpc_client: &RpcClient,
        config: &Config,
    ) -> Result<Option<u64>, KoraError> {
        let max_staleness = config.validation.max_price_staleness_slots;
        if max_staleness == 0 {
            return Ok(None);
        }
        let current_slot = rpc_client.get_slot().await.map_err(|e| {
            KoraError::RpcError(format!("Failed to get current slot: {}", sanitize_error!(e)))
        })?;
        Ok(Some(current_slot.saturating_sub(max_staleness)))
    }

    /// Get token prices for the given mints, using Redis cache when available.
    ///
    /// On cache miss, fetches only the missing mints from the configured price
    /// oracle (Jupiter or Mock) and writes the results back with `price_ttl`.
    /// Falls back to a direct oracle call when caching is disabled or unreachable.
    /// Setting `price_ttl = 0` disables price caching independently of the
    /// global cache switch (so account caching can stay on).
    ///
    /// When `validation.max_price_staleness_slots > 0`, cached prices whose
    /// `block_id` is older than the threshold are treated as misses and
    /// refetched, so a stale-but-cached price is replaced transparently
    /// instead of being served to the staleness validator only to be rejected.
    pub async fn get_or_fetch_token_prices(
        rpc_client: &RpcClient,
        config: &Config,
        mint_addresses: &[String],
    ) -> Result<HashMap<String, TokenPrice>, KoraError> {
        if mint_addresses.is_empty() {
            return Ok(HashMap::new());
        }

        // If cache is disabled globally, backend not initialized, or price caching
        // is opted out via `price_ttl = 0`, go straight to the oracle.
        let shared_prices = OPERATOR_PRICE_POOL.get();
        let ttl = if shared_prices.is_some() {
            crate::oracle::jupiter::OPERATOR_PRICE_TTL.as_secs()
        } else {
            config.kora.cache.price_ttl
        };
        let backend = shared_prices.or_else(|| Self::backend(config));
        let cacheable = shared_prices.is_none() || crate::oracle::jupiter::operator_price_mints(mint_addresses);
        let Some(backend) = backend.filter(|_| ttl != 0 && cacheable) else {
            return Self::get_price_oracle_singleton(config)
                .await?
                .get_token_prices(mint_addresses)
                .await;
        };

        let min_fresh_block_id = Self::min_fresh_price_block_id(rpc_client, config).await?;
        let source = &config.validation.price_source;

        // Try cache first; on errors, fall through to a full live fetch.
        let (mut hits, misses) =
            match price_io(Self::get_prices_from_cache(backend, source, mint_addresses, min_fresh_block_id))
                .await
            {
                Ok(result) => result,
                Err(e) => {
                    log::warn!("Failed to read prices from cache, falling back to oracle: {e}");
                    return Self::get_price_oracle_singleton(config)
                        .await?
                        .get_token_prices(mint_addresses)
                        .await;
                }
            };

        if misses.is_empty() {
            return Ok(hits);
        }

        let fetched =
            Self::fetch_misses_with_singleflight(config, backend, misses, min_fresh_block_id, ttl).await?;
        hits.extend(fetched);
        Ok(hits)
    }

    /// Fetch the given mints from the oracle while coalescing concurrent
    /// requests for the same key.
    ///
    /// Per-mint locks are acquired in sorted order so concurrent batch
    /// requests with overlapping mint sets queue deterministically rather
    /// than deadlocking. After the locks are held, the cache is re-read so
    /// requests that lost the race read whatever the leader just wrote.
    async fn fetch_misses_with_singleflight(
        config: &Config,
        backend: &CacheBackend,
        misses: Vec<String>,
        min_fresh_block_id: Option<u64>,
        ttl: u64,
    ) -> Result<HashMap<String, TokenPrice>, KoraError> {
        let mut sorted_misses = misses;
        sorted_misses.sort();
        sorted_misses.dedup();

        let mut guards = Vec::with_capacity(sorted_misses.len());
        for mint in &sorted_misses {
            let lock = Self::get_price_fetch_lock(mint).await;
            guards.push(lock.lock_owned().await);
        }

        let source = &config.validation.price_source;

        // Re-read the cache while holding the locks: prior leaders may have
        // populated some keys while we waited.
        let (mut hits, still_missing) =
            match price_io(Self::get_prices_from_cache(backend, source, &sorted_misses, min_fresh_block_id))
                .await
            {
                Ok(result) => result,
                Err(e) => {
                    log::warn!("Failed to re-read prices from cache after lock acquisition: {e}");
                    (HashMap::new(), sorted_misses)
                }
            };

        if !still_missing.is_empty() {
            let oracle = Self::get_price_oracle_singleton(config).await?;
            let fetched = oracle.get_token_prices(&still_missing).await?;
            if let Err(e) =
                price_io(Self::set_prices_in_cache(backend, source, &fetched, ttl)).await
            {
                log::warn!("Failed to cache fetched prices: {e}");
            }
            hits.extend(fetched);
        }

        drop(guards);
        Ok(hits)
    }

    /// Get a single token price, using Redis cache when available.
    pub async fn get_or_fetch_token_price(
        rpc_client: &RpcClient,
        config: &Config,
        mint_address: &str,
    ) -> Result<TokenPrice, KoraError> {
        let prices =
            Self::get_or_fetch_token_prices(rpc_client, config, &[mint_address.to_string()])
                .await?;

        prices.get(mint_address).cloned().ok_or_else(|| {
            KoraError::InternalServerError(format!(
                "Failed to fetch token price for {mint_address}"
            ))
        })
    }

    /// Get multiple accounts directly from RPC (bypassing cache)
    async fn get_multiple_accounts_from_rpc(
        rpc_client: &RpcClient,
        pubkeys: &[Pubkey],
    ) -> Result<Vec<Account>, KoraError> {
        let accounts_opt = rpc_client.get_multiple_accounts(pubkeys).await?;
        accounts_opt
            .into_iter()
            .zip(pubkeys)
            .map(|(acc_opt, pubkey)| {
                acc_opt.ok_or_else(|| KoraError::AccountNotFound(pubkey.to_string()))
            })
            .collect()
    }

    /// Get multiple accounts, using the configured cache (in-process memory or Redis) when available.
    pub async fn get_multiple_accounts(
        config: &Config,
        rpc_client: &RpcClient,
        pubkeys: &[Pubkey],
    ) -> Result<Vec<Account>, KoraError> {
        if pubkeys.is_empty() {
            return Ok(vec![]);
        }

        let Some(backend) = Self::backend(config) else {
            return Self::get_multiple_accounts_from_rpc(rpc_client, pubkeys).await;
        };

        let keys: Vec<String> = pubkeys.iter().map(Self::get_account_key).collect();
        let raw: Vec<Option<String>> = match backend.mget(&keys).await {
            Ok(r) => r,
            Err(e) => {
                log::warn!("Failed to get multiple accounts from cache: {}", sanitize_error!(e));
                vec![None; pubkeys.len()]
            }
        };

        let current_time = chrono::Utc::now().timestamp();
        let mut results: Vec<Option<Account>> = vec![None; pubkeys.len()];
        let mut misses: Vec<(usize, Pubkey)> = Vec::new();

        for (i, (pubkey, cached_str_opt)) in pubkeys.iter().zip(raw).enumerate() {
            let mut hit = false;
            if let Some(cached_str) = cached_str_opt {
                match serde_json::from_str::<CachedAccount>(&cached_str) {
                    Ok(cached_account) => {
                        let cache_age = current_time - cached_account.cached_at;
                        if cache_age < config.kora.cache.account_ttl as i64 {
                            results[i] = Some(cached_account.account);
                            hit = true;
                        }
                    }
                    Err(e) => {
                        log::warn!(
                            "Failed to deserialize cached account for {}: {}",
                            pubkey,
                            sanitize_error!(e)
                        );
                    }
                }
            }
            if !hit {
                misses.push((i, *pubkey));
            }
        }

        if !misses.is_empty() {
            let miss_pubkeys: Vec<Pubkey> = misses.iter().map(|(_, pk)| *pk).collect();
            let accounts_opt = rpc_client.get_multiple_accounts(&miss_pubkeys).await?;

            let mut to_store = Vec::with_capacity(misses.len());
            let mut pending_error = None;

            for (miss_idx, acc_opt) in accounts_opt.into_iter().enumerate() {
                let (orig_idx, pubkey) = misses[miss_idx];
                match acc_opt {
                    Some(acc) => {
                        results[orig_idx] = Some(acc.clone());
                        let cached_account =
                            CachedAccount { account: acc, cached_at: current_time };
                        match serde_json::to_string(&cached_account) {
                            Ok(serialized) => {
                                to_store.push((
                                    keys[orig_idx].clone(),
                                    serialized,
                                    config.kora.cache.account_ttl,
                                ));
                            }
                            Err(e) => {
                                log::warn!(
                                    "Failed to serialize cache data for {}: {}",
                                    pubkey,
                                    sanitize_error!(e)
                                );
                            }
                        }
                    }
                    None => {
                        if pending_error.is_none() {
                            pending_error = Some(KoraError::AccountNotFound(pubkey.to_string()));
                        }
                    }
                }
            }

            if !to_store.is_empty() {
                if let Err(e) = backend.set_many(to_store).await {
                    log::warn!("Failed to cache accounts in batch: {}", sanitize_error!(e));
                }
            }

            if let Some(err) = pending_error {
                return Err(err);
            }
        }

        results
            .into_iter()
            .enumerate()
            .map(|(i, opt)| opt.ok_or_else(|| KoraError::AccountNotFound(pubkeys[i].to_string())))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{
        common::{create_mock_token_account, RpcMockBuilder},
        config_mock::ConfigMockBuilder,
    };
    use chrono::Utc;
    use redis::cmd;
    use serde_json::json;
    use solana_client::rpc_request::RpcRequest;
    use std::env;

    #[test]
    fn operator_price_cache_requires_a_loopback_url_and_redacts_invalid_input() {
        for url in ["redis://127.0.0.1:6379/0", "redis://[::1]:6379", "redis://localhost:6379"] {
            assert!(CacheUtil::operator_redis_url(url).is_ok());
        }
        for url in ["redis://fixture:secret@remote.invalid:6379", "rediss://remote.invalid",
                    "https://127.0.0.1", "redis://127.0.0.1/secret", "redis://127.0.0.1/#secret"] {
            let error = CacheUtil::operator_redis_url(url).unwrap_err().to_string();
            assert!(!error.contains("secret") && !error.contains("remote.invalid"));
        }
    }

    /// Run in a separate test process with the port of a disposable, loopback-only Redis 7.
    #[tokio::test]
    #[ignore = "requires NPN_TEST_REDIS_PORT for a disposable Redis"]
    async fn operator_shared_redis_caches_only_prices() {
        let port: u16 = env::var("NPN_TEST_REDIS_PORT").unwrap().parse().unwrap();
        let _m = ConfigMockBuilder::new().with_cache_enabled(false).build_and_setup();
        let config = get_config().unwrap();
        let genesis = Hash::new_unique();
        let mint = "CTg3ZgYx79zrE1MteDVkmkcGniiFrK1hJ6yiabropump".to_string();
        let account_key = Pubkey::new_unique();
        let account = create_mock_token_account(&account_key, &Pubkey::new_unique());
        let rpc = RpcMockBuilder::new().with_account_info(&account).with_blockhash()
            .with_custom_mock(RpcRequest::GetGenesisHash, json!(genesis.to_string())).build();
        let never_answers = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        env::set_var("KORA_REDIS_URL", format!("redis://{}", never_answers.local_addr().unwrap()));
        CacheUtil::init_operator_prices(&rpc).await.unwrap();
        assert!(!operator_has_shared_prices(), "startup must survive unavailable Redis");
        drop(never_answers);
        env::set_var("KORA_REDIS_URL", format!("redis://127.0.0.1:{port}"));
        CacheUtil::init_operator_prices(&rpc).await.unwrap();
        let CacheBackend::Redis(pool) = OPERATOR_PRICE_POOL.get().expect("Redis must be reachable for this test") else {
            panic!("Expected Redis backend for operator price pool");
        };
        assert!(CacheUtil::backend(&config).is_none());
        let mut connection = CacheUtil::get_connection(pool).await.unwrap();
        let price_key = CacheUtil::get_price_key(&mint, &config.validation.price_source);
        assert!(price_key.starts_with(&format!("{genesis}:npn-prices-v1:")));
        let mut price = CacheUtil::get_or_fetch_token_price(&rpc, &config, &mint).await.unwrap();
        let ttl: i64 = connection.pttl(&price_key).await.unwrap();
        assert!((1..=5000).contains(&ttl));
        // A second process can provide a fresh price in this same cluster/feed namespace.
        price.price += rust_decimal::Decimal::ONE;
        let mut entry = SharedOperatorPrice { fetched_ms: Utc::now().timestamp_millis(), price: price.clone() };
        connection.set_ex::<_, _, ()>(&price_key, serde_json::to_string(&entry).unwrap(), 1).await.unwrap();
        let hit = CacheUtil::get_or_fetch_token_price(&rpc, &config, &mint).await.unwrap();
        assert_eq!(hit.price, price.price);
        tokio::time::sleep(Duration::from_millis(1150)).await;
        let fresh = CacheUtil::get_or_fetch_token_price(&rpc, &config, &mint).await.unwrap();
        assert_ne!(fresh.price, price.price);
        // An expired/restored entry is rejected even if the Redis server retained it.
        entry.fetched_ms -= 10_000;
        connection.set::<_, _, ()>(&price_key, serde_json::to_string(&entry).unwrap()).await.unwrap();
        assert_ne!(CacheUtil::get_or_fetch_token_price(&rpc, &config, &mint).await.unwrap().price, price.price);
        assert!(price_io::<()>(std::future::pending()).await.is_err(), "stalled Redis reads must time out");

        CacheUtil::get_account(&config, &rpc, &account_key, false).await.unwrap();
        CacheUtil::get_or_fetch_latest_blockhash(&config, &rpc).await.unwrap();
        let count: i64 = redis::cmd("EXISTS").arg(CacheUtil::get_account_key(&account_key))
            .arg(CacheUtil::namespaced(BLOCKHASH_CACHE_KEY.to_owned())).query_async(&mut connection).await.unwrap();
        assert_eq!(count, 0);
    }

    #[cfg(not(feature = "unsafe-debug"))]
    #[tokio::test]
    async fn test_fetch_blockhash_from_rpc_redacts_provider_url_credentials() {
        let rpc_client =
            RpcClient::new("http://127.0.0.1:1/PATHSECRET?api-key=QUERYSECRET".to_string());

        let err = CacheUtil::fetch_blockhash_from_rpc(&rpc_client).await.unwrap_err().to_string();

        assert!(err.contains("127.0.0.1:1"), "transport error should name the host: {err}");
        assert!(!err.contains("PATHSECRET"));
        assert!(!err.contains("QUERYSECRET"));
    }

    #[tokio::test]
    async fn test_is_cache_enabled_disabled() {
        let _m = ConfigMockBuilder::new().with_cache_enabled(false).build_and_setup();

        let config = get_config().unwrap();
        assert!(!CacheUtil::is_cache_enabled(&config));
    }

    #[tokio::test]
    async fn test_is_cache_enabled_no_url_uses_in_process_memory_cache() {
        let _m = ConfigMockBuilder::new()
            .with_cache_enabled(true)
            .with_cache_url(None)
            .build_and_setup();

        let config = get_config().unwrap();
        assert!(CacheUtil::is_cache_enabled(&config));
        assert!(is_memory_cache_url(config.kora.cache.resolved_url().as_deref()));
    }

    #[test]
    fn memory_cache_respects_ttl_and_max_entry_bound() {
        let cache = MemoryCache::new(2);
        cache.set_ex("k1".into(), "v1".into(), 60);
        cache.set_ex("k2".into(), "v2".into(), 120);
        assert_eq!(cache.get("k1").as_deref(), Some("v1"));
        assert_eq!(cache.mget(&["k1".into(), "k2".into(), "k3".into()]), vec![
            Some("v1".into()),
            Some("v2".into()),
            None,
        ]);
        // Adding a third key evicts the earliest-expiring entry (k1) to enforce max_entries=2.
        cache.set_ex("k3".into(), "v3".into(), 120);
        assert_eq!(cache.get("k1"), None);
        assert_eq!(cache.get("k2").as_deref(), Some("v2"));
        assert_eq!(cache.get("k3").as_deref(), Some("v3"));
        // TTL of 0 removes the entry immediately.
        cache.set_ex("k2".into(), "v2".into(), 0);
        assert_eq!(cache.get("k2"), None);
    }

    #[tokio::test]
    async fn test_is_cache_enabled_with_url() {
        let _m = ConfigMockBuilder::new()
            .with_cache_enabled(true)
            .with_cache_url(Some("redis://localhost:6379".to_string()))
            .build_and_setup();

        let config = get_config().unwrap();
        assert!(CacheUtil::is_cache_enabled(&config));
    }

    #[tokio::test]
    async fn test_get_account_key_format() {
        let pubkey = Pubkey::new_unique();
        let key = CacheUtil::get_account_key(&pubkey);
        assert_eq!(key, format!("account:{pubkey}"));
    }

    #[test]
    fn test_cluster_key_separates_clusters() {
        let key = format!("{ACCOUNT_CACHE_KEY}:{}", Pubkey::new_unique());
        let mainnet = CacheUtil::cluster_key(Some("mainnet-genesis"), key.clone());
        let devnet = CacheUtil::cluster_key(Some("devnet-genesis"), key.clone());
        assert_ne!(mainnet, devnet);
        assert_eq!(mainnet, format!("mainnet-genesis:{key}"));
        assert_eq!(CacheUtil::cluster_key(None, key.clone()), key);
    }

    #[tokio::test]
    async fn test_get_price_key_format() {
        let mint = Pubkey::new_unique().to_string();
        let jupiter_key = CacheUtil::get_price_key(&mint, &PriceSource::Jupiter);
        let mock_key = CacheUtil::get_price_key(&mint, &PriceSource::Mock);
        assert_eq!(jupiter_key, format!("kora:price:jupiter:{mint}"));
        assert_eq!(mock_key, format!("kora:price:mock:{mint}"));
        assert_ne!(jupiter_key, mock_key);
    }

    #[tokio::test]
    async fn test_get_or_fetch_token_prices_empty_returns_empty() {
        let _m = ConfigMockBuilder::new().with_cache_enabled(false).build_and_setup();
        let config = get_config().unwrap();
        let rpc_client = RpcMockBuilder::new().build();

        let prices = CacheUtil::get_or_fetch_token_prices(&rpc_client, &config, &[]).await.unwrap();
        assert!(prices.is_empty());
    }

    #[tokio::test]
    async fn test_get_or_fetch_token_prices_cache_disabled_falls_back_to_oracle() {
        let _m = ConfigMockBuilder::new().with_cache_enabled(false).build_and_setup();
        let config = get_config().unwrap();
        let rpc_client = RpcMockBuilder::new().build();

        let mint = Pubkey::new_unique().to_string();
        let prices =
            CacheUtil::get_or_fetch_token_prices(&rpc_client, &config, std::slice::from_ref(&mint))
                .await
                .unwrap();

        // Mock oracle (default in ConfigMockBuilder) always returns a price for any mint.
        assert!(prices.contains_key(&mint));
    }

    #[tokio::test]
    async fn test_get_or_fetch_token_prices_zero_ttl_bypasses_cache() {
        // Cache enabled globally (so account caching would still run), but
        // price_ttl = 0 should opt price lookups out of Redis entirely.
        let _m = ConfigMockBuilder::new()
            .with_cache_enabled(true)
            .with_cache_url(Some("redis://localhost:6379".to_string()))
            .build_and_setup();

        let mut config = get_config().unwrap();
        config.kora.cache.price_ttl = 0;
        let rpc_client = RpcMockBuilder::new().build();

        let mint = Pubkey::new_unique().to_string();
        // No real Redis is needed: the zero-ttl branch must short-circuit before any pool access.
        let prices =
            CacheUtil::get_or_fetch_token_prices(&rpc_client, &config, std::slice::from_ref(&mint))
                .await
                .unwrap();

        assert!(prices.contains_key(&mint));
    }

    #[tokio::test]
    async fn test_get_account_from_rpc_success() {
        let pubkey = Pubkey::new_unique();
        let expected_account = create_mock_token_account(&pubkey, &Pubkey::new_unique());

        let rpc_client = RpcMockBuilder::new().with_account_info(&expected_account).build();

        let result = CacheUtil::get_account_from_rpc(&rpc_client, &pubkey).await;

        assert!(result.is_ok());
        let account = result.unwrap();
        assert_eq!(account.lamports, expected_account.lamports);
        assert_eq!(account.owner, expected_account.owner);
    }

    #[tokio::test]
    async fn test_get_account_from_rpc_error() {
        let pubkey = Pubkey::new_unique();
        let rpc_client = RpcMockBuilder::new().with_account_not_found().build();

        let result = CacheUtil::get_account_from_rpc(&rpc_client, &pubkey).await;

        assert!(result.is_err());
        match result.unwrap_err() {
            KoraError::AccountNotFound(account_key) => {
                assert_eq!(account_key, pubkey.to_string());
            }
            _ => panic!("Expected AccountNotFound for account not found error"),
        }
    }

    #[tokio::test]
    async fn test_get_account_cache_disabled_fallback_to_rpc() {
        let _m = ConfigMockBuilder::new().with_cache_enabled(false).build_and_setup();

        let pubkey = Pubkey::new_unique();
        let expected_account = create_mock_token_account(&pubkey, &Pubkey::new_unique());

        let rpc_client = RpcMockBuilder::new().with_account_info(&expected_account).build();

        let config = get_config().unwrap();
        let result = CacheUtil::get_account(&config, &rpc_client, &pubkey, false).await;

        assert!(result.is_ok());
        let account = result.unwrap();
        assert_eq!(account.lamports, expected_account.lamports);
    }

    #[tokio::test]
    async fn test_get_account_force_refresh_bypasses_cache() {
        let _m = ConfigMockBuilder::new()
            .with_cache_enabled(false) // Force RPC fallback for simplicity
            .build_and_setup();
        let config = get_config().unwrap();

        let pubkey = Pubkey::new_unique();
        let expected_account = create_mock_token_account(&pubkey, &Pubkey::new_unique());

        let rpc_client = RpcMockBuilder::new().with_account_info(&expected_account).build();

        let result = CacheUtil::get_account(&config, &rpc_client, &pubkey, true).await;

        assert!(result.is_ok());
        let account = result.unwrap();
        assert_eq!(account.lamports, expected_account.lamports);
    }

    #[tokio::test]
    async fn test_get_multiple_accounts_cache_disabled() {
        let _m = ConfigMockBuilder::new().with_cache_enabled(false).build_and_setup();
        let config = get_config().unwrap();

        let pubkey1 = Pubkey::new_unique();
        let pubkey2 = Pubkey::new_unique();
        let pubkeys = vec![pubkey1, pubkey2];

        let acc1 = create_mock_token_account(&pubkey1, &Pubkey::new_unique());
        let acc2 = create_mock_token_account(&pubkey2, &Pubkey::new_unique());

        let rpc_client = RpcMockBuilder::new()
            .with_multiple_accounts_info(vec![Some(acc1.clone()), Some(acc2.clone())])
            .build();

        let result =
            CacheUtil::get_multiple_accounts(&config, &rpc_client, &pubkeys).await.unwrap();

        assert_eq!(result.len(), 2);
        assert_eq!(result[0].lamports, acc1.lamports);
        assert_eq!(result[1].lamports, acc2.lamports);
    }

    #[tokio::test]
    async fn test_get_multiple_accounts_rpc_returns_none() {
        let _m = ConfigMockBuilder::new().with_cache_enabled(false).build_and_setup();
        let config = get_config().unwrap();

        let pubkey1 = Pubkey::new_unique();
        let pubkeys = vec![pubkey1];

        let rpc_client = RpcMockBuilder::new().with_multiple_accounts_info(vec![None]).build();

        let result = CacheUtil::get_multiple_accounts(&config, &rpc_client, &pubkeys).await;

        assert!(result.is_err());
        match result.unwrap_err() {
            KoraError::AccountNotFound(pk) => assert_eq!(pk, pubkey1.to_string()),
            _ => panic!("Expected AccountNotFound error"),
        }
    }

    #[tokio::test]
    async fn test_get_or_fetch_blockhash_cache_disabled() {
        let _m = ConfigMockBuilder::new().with_cache_enabled(false).build_and_setup();

        let rpc_client = RpcMockBuilder::new().with_blockhash().build();

        let config = get_config().unwrap();
        let result = CacheUtil::get_or_fetch_latest_blockhash(&config, &rpc_client).await;

        assert!(result.is_ok(), "Should successfully get blockhash with cache disabled");
        let hash = result.unwrap();
        assert_ne!(hash, Hash::default(), "Blockhash should not be the default hash");
    }

    #[tokio::test]
    async fn test_fetch_blockhash_from_rpc_success() {
        let rpc_client = RpcMockBuilder::new().with_blockhash().build();

        let result = CacheUtil::fetch_blockhash_from_rpc(&rpc_client).await;

        assert!(result.is_ok(), "Should successfully fetch blockhash from RPC");
        let hash = result.unwrap();
        assert_ne!(hash, Hash::default(), "Blockhash should not be the default hash");
    }

    // Run with: KORA_REDIS_URL="redis://127.0.0.1:6379" cargo test -p kora-lib test_redis -- --include-ignored
    #[tokio::test]
    #[ignore]
    async fn test_redis_get_multiple_accounts_all_cache_hits() {
        let redis_url = env::var("KORA_REDIS_URL")
            .expect("KORA_REDIS_URL must be set to run Redis integration tests");
        let _m = ConfigMockBuilder::new()
            .with_cache_enabled(true)
            .with_cache_url(Some(redis_url))
            .build_and_setup();

        let rpc_client = RpcMockBuilder::new()
            .with_custom_mock(RpcRequest::GetGenesisHash, json!(Hash::new_unique().to_string()))
            .build();
        let _ = CacheUtil::init(&rpc_client).await;
        let config = get_config().unwrap();

        let backend = CACHE_BACKEND.get().unwrap().as_ref().unwrap();
        let CacheBackend::Redis(pool) = backend else {
            panic!("Expected Redis backend for ignored Redis test");
        };
        let pubkey1 = Pubkey::new_unique();
        let pubkey2 = Pubkey::new_unique();

        let acc1 = create_mock_token_account(&pubkey1, &Pubkey::new_unique());
        let acc2 = create_mock_token_account(&pubkey2, &Pubkey::new_unique());

        let cached1 = CachedAccount { account: acc1.clone(), cached_at: Utc::now().timestamp() };
        let cached2 = CachedAccount { account: acc2.clone(), cached_at: Utc::now().timestamp() };

        CacheUtil::set_in_cache(backend, &CacheUtil::get_account_key(&pubkey1), &cached1, 60)
            .await
            .unwrap();
        CacheUtil::set_in_cache(backend, &CacheUtil::get_account_key(&pubkey2), &cached2, 60)
            .await
            .unwrap();

        // NO GetMultipleAccounts mock registered, so if it hits RPC it will panic/fail
        let rpc_client = RpcMockBuilder::new().build();

        let result = CacheUtil::get_multiple_accounts(&config, &rpc_client, &[pubkey1, pubkey2])
            .await
            .unwrap();

        assert_eq!(result.len(), 2);
        assert_eq!(result[0].lamports, acc1.lamports);
        assert_eq!(result[1].lamports, acc2.lamports);

        let mut conn = CacheUtil::get_connection(pool).await.unwrap();
        let _: () = cmd("DEL")
            .arg(CacheUtil::get_account_key(&pubkey1))
            .query_async(&mut conn)
            .await
            .unwrap();
        let _: () = cmd("DEL")
            .arg(CacheUtil::get_account_key(&pubkey2))
            .query_async(&mut conn)
            .await
            .unwrap();
    }

    // Run with: KORA_REDIS_URL="redis://127.0.0.1:6379" cargo test -p kora-lib test_redis -- --include-ignored
    #[tokio::test]
    #[ignore]
    async fn test_redis_get_multiple_accounts_partial_cache_miss() {
        let redis_url = env::var("KORA_REDIS_URL")
            .expect("KORA_REDIS_URL must be set to run Redis integration tests");
        let _m = ConfigMockBuilder::new()
            .with_cache_enabled(true)
            .with_cache_url(Some(redis_url))
            .build_and_setup();

        let rpc_client = RpcMockBuilder::new()
            .with_custom_mock(RpcRequest::GetGenesisHash, json!(Hash::new_unique().to_string()))
            .build();
        let _ = CacheUtil::init(&rpc_client).await;
        let config = get_config().unwrap();

        let backend = CACHE_BACKEND.get().unwrap().as_ref().unwrap();
        let CacheBackend::Redis(pool) = backend else {
            panic!("Expected Redis backend for ignored Redis test");
        };
        let pubkey1 = Pubkey::new_unique(); // cached
        let pubkey2 = Pubkey::new_unique(); // miss

        let acc1 = create_mock_token_account(&pubkey1, &Pubkey::new_unique());
        let acc2 = create_mock_token_account(&pubkey2, &Pubkey::new_unique());

        let cached1 = CachedAccount { account: acc1.clone(), cached_at: Utc::now().timestamp() };

        CacheUtil::set_in_cache(backend, &CacheUtil::get_account_key(&pubkey1), &cached1, 60)
            .await
            .unwrap();

        let mut conn = CacheUtil::get_connection(pool).await.unwrap();
        let _: () = cmd("DEL")
            .arg(CacheUtil::get_account_key(&pubkey2))
            .query_async(&mut conn)
            .await
            .unwrap();

        let rpc_client =
            RpcMockBuilder::new().with_multiple_accounts_info(vec![Some(acc2.clone())]).build();

        let result = CacheUtil::get_multiple_accounts(&config, &rpc_client, &[pubkey1, pubkey2])
            .await
            .unwrap();

        assert_eq!(result.len(), 2);
        assert_eq!(result[0].lamports, acc1.lamports);
        assert_eq!(result[1].lamports, acc2.lamports);

        let mut conn = CacheUtil::get_connection(pool).await.unwrap();
        let _: () = cmd("DEL")
            .arg(CacheUtil::get_account_key(&pubkey1))
            .query_async(&mut conn)
            .await
            .unwrap();
        let _: () = cmd("DEL")
            .arg(CacheUtil::get_account_key(&pubkey2))
            .query_async(&mut conn)
            .await
            .unwrap();
    }
}
