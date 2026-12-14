use async_trait::async_trait;
#[cfg(test)]
use serde_json::json;
use serde_json::Value;
use solana_rpc_client::{
    api::{client_error::Result as RpcResult, request::RpcRequest},
    rpc_sender::{RpcSender, RpcTransportStats},
};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::Mutex;

/// Lifetime of a successful, well-formed response from the current RPC route.
pub fn method_cache_ttl(method: &str, params: &Value) -> Option<Duration> {
    if !(params.is_null() || params.as_array().is_some_and(Vec::is_empty)) {
        return None;
    }
    match method {
        "getGenesisHash" => Some(Duration::from_secs(3600)),
        "getVersion" => Some(Duration::from_secs(60)),
        _ => None,
    }
}

struct CacheEntry {
    value: Value,
    expires_at: Instant,
}

/// Per-provider RPC metadata. Every account read and transaction-related call reaches the provider.
#[derive(Default)]
pub struct RpcReadCache {
    genesis: Mutex<Option<CacheEntry>>,
    version: Mutex<Option<CacheEntry>>,
}

impl RpcReadCache {
    pub fn new() -> Self {
        Self::default()
    }

    pub async fn get_or_fetch<E, F, Fut>(
        &self,
        method: &str,
        params: &Value,
        fetch: F,
    ) -> std::result::Result<Value, E>
    where
        F: FnOnce() -> Fut,
        Fut: std::future::Future<Output = std::result::Result<Value, E>>,
    {
        let Some(ttl) = method_cache_ttl(method, params) else {
            return fetch().await;
        };
        let entry = if method == "getGenesisHash" {
            &self.genesis
        } else {
            &self.version
        };

        // Hold the lock for this one method while fetching so waiters share a successful read.
        // Cancellation releases the lock and the next caller can retry.
        let mut cached = entry.lock().await;
        if let Some(hit) = cached
            .as_ref()
            .filter(|hit| hit.expires_at > Instant::now())
        {
            return Ok(hit.value.clone());
        }
        let value = fetch().await?;
        let cacheable = match method {
            "getGenesisHash" => value
                .as_str()
                .is_some_and(|s| s.parse::<solana_sdk::hash::Hash>().is_ok()),
            _ => value.get("solana-core").is_some_and(Value::is_string),
        };
        if cacheable {
            *cached = Some(CacheEntry {
                value: value.clone(),
                expires_at: Instant::now() + ttl,
            });
        }
        Ok(value)
    }
}

/// Kora keeps one RpcClient for the process lifetime. Its requests follow the
/// same active upstream as owner actions after a Settings change.
#[derive(Clone)]
pub(crate) struct OperatorRpcRoute(
    pub Arc<std::sync::RwLock<Arc<solana_rpc_client::nonblocking::rpc_client::RpcClient>>>,
);
#[async_trait]
impl RpcSender for OperatorRpcRoute {
    async fn send(&self, request: RpcRequest, params: Value) -> RpcResult<Value> {
        let client = self.0.read().unwrap().clone();
        client.send(request, params).await
    }
    fn get_transport_stats(&self) -> RpcTransportStats {
        self.0.read().unwrap().get_transport_stats()
    }
    fn url(&self) -> String {
        self.0.read().unwrap().url()
    }
}

pub struct CachingRpcSender<S: RpcSender + Send + Sync> {
    inner: S,
    cache: Arc<RpcReadCache>,
}

impl<S: RpcSender + Send + Sync> CachingRpcSender<S> {
    pub fn with_cache(inner: S, cache: Arc<RpcReadCache>) -> Self {
        Self { inner, cache }
    }
}

#[async_trait]
impl<S: RpcSender + Send + Sync> RpcSender for CachingRpcSender<S> {
    async fn send(&self, request: RpcRequest, params: Value) -> RpcResult<Value> {
        let method = request.as_str();
        let cacheable = method_cache_ttl(method, &params).is_some();
        let fetch = || async move {
            self.inner.send(request, params).await.map_err(|mut error| {
                use solana_rpc_client::api::client_error::ErrorKind;
                error.kind = Box::new(match *error.kind {
                    ErrorKind::Reqwest(transport) => ErrorKind::Reqwest(transport.without_url()),
                    ErrorKind::Middleware(_) => ErrorKind::Custom("Provider connection failed".to_owned()),
                    other => other,
                });
                error
            })
        };
        // Forward transactions by ownership. Only parameterless metadata can be cached.
        if cacheable {
            self.cache.get_or_fetch(method, &Value::Null, fetch).await
        } else {
            fetch().await
        }
    }

    fn get_transport_stats(&self) -> RpcTransportStats {
        self.inner.get_transport_stats()
    }

    fn url(&self) -> String {
        crate::redact_rpc_url(&self.inner.url())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct CountingSender {
        calls: Arc<AtomicUsize>,
    }

    #[async_trait]
    impl RpcSender for CountingSender {
        async fn send(&self, request: RpcRequest, _params: Value) -> RpcResult<Value> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Ok(match request {
                RpcRequest::GetGenesisHash => json!(solana_sdk::hash::Hash::default().to_string()),
                RpcRequest::GetVersion => json!({"solana-core":"fixture"}),
                _ => json!(self.calls.load(Ordering::SeqCst)),
            })
        }
        fn get_transport_stats(&self) -> RpcTransportStats {
            RpcTransportStats::default()
        }
        fn url(&self) -> String {
            "http://127.0.0.1:0".to_string()
        }
    }

    #[tokio::test]
    async fn rpc_metadata_is_shared_but_validation_and_wallet_reads_are_live() {
        let calls = Arc::new(AtomicUsize::new(0));
        let sender = CachingRpcSender::with_cache(
            CountingSender {
                calls: calls.clone(),
            },
            Arc::new(RpcReadCache::new()),
        );

        for method in [RpcRequest::GetGenesisHash, RpcRequest::GetVersion] {
            let before = calls.load(Ordering::SeqCst);
            let (a, b) = tokio::join!(
                sender.send(method, Value::Null),
                sender.send(method, json!([]))
            );
            assert_eq!(a.unwrap(), b.unwrap());
            assert_eq!(calls.load(Ordering::SeqCst), before + 1);
        }

        let mint = crate::config::NEIRO_MINT;
        for (request, params) in [
            (RpcRequest::GetAccountInfo, json!([mint])),
            (RpcRequest::GetMultipleAccounts, json!([[mint]])),
            (RpcRequest::GetTokenSupply, json!([mint])),
            (RpcRequest::GetSlot, json!([])),
            (RpcRequest::GetBalance, json!([mint])),
            (RpcRequest::GetLatestBlockhash, json!([])),
            (RpcRequest::GetMinimumBalanceForRentExemption, json!([165])),
            (RpcRequest::GetFeeForMessage, json!(["tx"])),
            (RpcRequest::GetSignatureStatuses, json!([["sig"]])),
            (RpcRequest::SimulateTransaction, json!(["tx"])),
            (RpcRequest::SendTransaction, json!(["tx"])),
        ] {
            let first = sender.send(request, params.clone()).await.unwrap();
            let second = sender.send(request, params).await.unwrap();
            assert_ne!(
                first, second,
                "{request} must reach the upstream on every call"
            );
        }
    }

    #[tokio::test]
    async fn rpc_metadata_recovers_after_failure_and_never_retains_malformed_results() {
        let cache = RpcReadCache::new();
        let method = "getGenesisHash";
        assert!(cache
            .get_or_fetch(method, &Value::Null, || async { Err("offline") })
            .await
            .is_err());
        let hash = json!(solana_sdk::hash::Hash::new_unique().to_string());
        for value in [Value::Null, json!("invalid"), hash.clone()] {
            let result = cache
                .get_or_fetch(method, &Value::Null, || async {
                    Ok::<_, ()>(value.clone())
                })
                .await;
            assert_eq!(result.unwrap(), value);
        }
        let hit = cache
            .get_or_fetch(method, &Value::Null, || async { Err(()) })
            .await
            .unwrap();
        assert_eq!(hit, hash);
    }
}
