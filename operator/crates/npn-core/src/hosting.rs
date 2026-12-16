use crate::{
    config::{HostingMode, OperatorConfig},
    register::fetch_on_chain_state,
    relay::{dispatch_to_kora, maintain_relay, RelayRuntime, RelaySignal},
};
use anyhow::{Context, Result};
use bytes::Bytes;
use http_body_util::{BodyExt, Full, Limited};
use hyper::{
    body::Incoming, header, server::conn::http1, service::service_fn, Method, Request, Response,
    StatusCode,
};
use hyper_util::rt::{TokioIo, TokioTimer};
use serde_json::{json, Value};
use solana_sdk::signer::Signer;
use std::{
    collections::{HashMap, VecDeque},
    convert::Infallible,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex as StdMutex,
    },
    time::{Duration, Instant},
};
use tokio::{net::TcpListener, sync::Mutex, task::JoinSet};

/// Owns the sole inbound listener or outbound relay for this operator process.
#[derive(Default)]
pub(crate) struct OperatorTransport {
    mode: Option<HostingMode>,
    tasks: JoinSet<()>,
}

impl OperatorTransport {
    pub async fn disconnect(&mut self, rt: &RelayRuntime) {
        self.tasks.shutdown().await;
        self.mode = None;
        rt.connected.store(false, Ordering::Release);
        *rt.direct_endpoint.write().await = None;
    }

    pub async fn switch(&mut self, rt: &Arc<RelayRuntime>, config: &OperatorConfig) -> Result<()> {
        let mode = config.hosting_mode();
        let origin = config.normalized_relay_origin()?;
        if self.mode.as_ref()==Some(&mode) && *rt.relay_origin.read().await==origin {
            return Ok(());
        }
        let direct = mode == HostingMode::PublicServer;
        let endpoint = if direct {
            Some(Endpoint::new(config)?)
        } else {
            None
        };
        let listener = if direct && self.mode.as_ref() != Some(&HostingMode::PublicServer) {
            let port_env = std::env::var("PORT").ok();
            let effective_port = port_env.as_deref().or_else(|| {
                (std::env::var_os("NPN_CONTAINER").as_deref() == Some(std::ffi::OsStr::new("1")))
                    .then_some("8080")
            });
            let addr = listen_address(effective_port)?;
            Some(bind_listener(addr).await?)
        } else {
            None
        };
        // A host rename uses the same listener. Future requests immediately use the new host and policy.
        if direct && listener.is_none() {
            *rt.direct_endpoint.write().await = endpoint;
            *rt.relay_origin.write().await = origin;
            return Ok(());
        }
        self.tasks.shutdown().await;
        rt.connected.store(false, Ordering::Release);
        *rt.relay_origin.write().await = origin;
        *rt.direct_endpoint.write().await = endpoint.clone();
        if let Some(ep) = endpoint {
            let rt_warm = rt.clone();
            tokio::spawn(async move {
                let _ = ep.listing_current(&rt_warm).await;
            });
        }
        if let Some(listener) = listener {
            rt.connected.store(true, Ordering::Release);
            let _ = rt.signal_tx.send(RelaySignal::Connected);
            self.tasks.spawn(serve(listener, rt.clone()));
        } else {
            self.tasks.spawn(maintain_relay(rt.clone()));
        }
        self.mode = Some(mode);
        Ok(())
    }
}

async fn bind_listener(addr: SocketAddr) -> Result<TcpListener> {
    if addr.ip().is_unspecified() {
        let v6 = SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), addr.port());
        if let Ok(listener) = TcpListener::bind(v6).await {
            return Ok(listener);
        }
    }
    TcpListener::bind(addr)
        .await
        .with_context(|| format!("Cannot listen for public HTTPS ingress on {addr}"))
}

fn listen_address(port: Option<&str>) -> Result<SocketAddr> {
    match port {
        Some(s) => {
            let port = s
                .parse::<u16>()
                .ok()
                .filter(|p| *p > 0)
                .context("PORT must be 1–65535")?;
            Ok(SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), port))
        }
        None => Ok(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 8080)),
    }
}

pub(crate) struct Endpoint {
    authority: String,
    path: String,
    config: OperatorConfig,
    listing: Mutex<Option<(Instant, bool)>>,
    genesis_verified: AtomicBool,
    refreshing: AtomicBool,
}

impl Endpoint {
    fn new(config: &OperatorConfig) -> Result<Arc<Self>> {
        let url = reqwest::Url::parse(&config.normalized_relay_origin()?)?;
        Ok(Arc::new(Self {
            authority: url.authority().to_owned(),
            path: reqwest::Url::parse(&config.public_operator_url()?)?.path().to_owned(),
            config: config.clone(),
            listing: Mutex::new(None),
            genesis_verified: AtomicBool::new(false),
            refreshing: AtomicBool::new(false),
        }))
    }

    async fn fetch_listing_fresh(&self, rt: &RelayRuntime) -> Result<bool> {
        let payer = rt.wallet.pubkey();
        if !self.genesis_verified.load(Ordering::Acquire) {
            anyhow::ensure!(
                rt.registry_rpc.get_genesis_hash().await?.to_string() == crate::MAINNET_GENESIS,
                "Expected mainnet"
            );
            self.genesis_verified.store(true, Ordering::Release);
        }
        let account = fetch_on_chain_state(
            &rt.registry_rpc,
            &payer,
            &self.config.public_operator_url()?,
        )
        .await?;
        let current = account.listing_current(&self.config, &payer)?;
        *self.listing.lock().await = Some((Instant::now(), current));
        Ok(current)
    }

    async fn listing_current(self: &Arc<Self>, rt: &Arc<RelayRuntime>) -> Result<bool> {
        {
            let cache = self.listing.lock().await;
            if let Some((verified_at, current)) = *cache {
                let age = verified_at.elapsed();
                if current {
                    if age < Duration::from_secs(15) {
                        return Ok(true);
                    }
                    // Stale-while-revalidate window (15s..30s): never block live user quotes/payments
                    // on an on-chain listing re-check; refresh asynchronously in the background.
                    if age < Duration::from_secs(30) {
                        if self
                            .refreshing
                            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                            .is_ok()
                        {
                            let ep = Arc::clone(self);
                            let rt_bg = Arc::clone(rt);
                            tokio::spawn(async move {
                                let _ = ep.fetch_listing_fresh(&rt_bg).await;
                                ep.refreshing.store(false, Ordering::Release);
                            });
                        }
                        return Ok(true);
                    }
                } else if age < Duration::from_secs(2) {
                    return Ok(false);
                }
            }
        }
        self.fetch_listing_fresh(rt).await
    }
}

const HEADER_READ_TIMEOUT: Duration = Duration::from_secs(10);
const IP_BUCKET_CAPACITY: f64 = 20.0;
const IP_BUCKET_REFILL_PER_SEC: f64 = 5.0;
const IP_BUCKET_MAX_ENTRIES: usize = 4096;
const IP_FAIL_WINDOW: Duration = Duration::from_secs(60);
const IP_FAIL_THRESHOLD: usize = 5;
const IP_BAN_DURATION: Duration = Duration::from_secs(300);

struct IpBucket {
    tokens: f64,
    last: Instant,
    sign_failures: VecDeque<Instant>,
    banned_until: Option<Instant>,
}

struct IpRateLimiter {
    capacity: f64,
    refill_per_sec: f64,
    buckets: StdMutex<HashMap<IpAddr, IpBucket>>,
}

impl IpRateLimiter {
    fn new(capacity: f64, refill_per_sec: f64) -> Self {
        Self {
            capacity,
            refill_per_sec,
            buckets: StdMutex::new(HashMap::new()),
        }
    }

    fn allow(&self, ip: IpAddr, now: Instant) -> bool {
        let mut map = self.buckets.lock().unwrap();
        if map.len() >= IP_BUCKET_MAX_ENTRIES && !map.contains_key(&ip) {
            map.retain(|_, b| {
                b.banned_until.is_some_and(|u| now < u)
                    || now.saturating_duration_since(b.last) < Duration::from_secs(60)
            });
            if map.len() >= IP_BUCKET_MAX_ENTRIES {
                return false;
            }
        }
        let bucket = map.entry(ip).or_insert(IpBucket {
            tokens: self.capacity,
            last: now,
            sign_failures: VecDeque::new(),
            banned_until: None,
        });
        if let Some(until) = bucket.banned_until {
            if now < until {
                return false;
            }
            bucket.banned_until = None;
        }
        let elapsed = now.saturating_duration_since(bucket.last).as_secs_f64();
        bucket.tokens = (bucket.tokens + elapsed * self.refill_per_sec).min(self.capacity);
        bucket.last = now;
        if bucket.tokens >= 1.0 {
            bucket.tokens -= 1.0;
            true
        } else {
            false
        }
    }

    fn record_sign_failure(&self, ip: IpAddr, now: Instant) -> bool {
        let mut map = self.buckets.lock().unwrap();
        let bucket = map.entry(ip).or_insert(IpBucket {
            tokens: self.capacity,
            last: now,
            sign_failures: VecDeque::new(),
            banned_until: None,
        });
        while bucket
            .sign_failures
            .front()
            .is_some_and(|t| now.saturating_duration_since(*t) > IP_FAIL_WINDOW)
        {
            bucket.sign_failures.pop_front();
        }
        bucket.sign_failures.push_back(now);
        if bucket.sign_failures.len() >= IP_FAIL_THRESHOLD {
            bucket.banned_until = Some(now + IP_BAN_DURATION);
            bucket.sign_failures.clear();
            return true;
        }
        false
    }
}

fn is_trusted_proxy_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let [a, b, ..] = v4.octets();
            v4.is_loopback()
                || v4.is_private()
                || v4.is_link_local()
                || (a == 100 && (64..=127).contains(&b)) // RFC 6598 CGNAT (Railway/Bunny/Tailscale)
        }
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return is_trusted_proxy_ip(IpAddr::V4(v4));
            }
            let seg0 = v6.segments()[0];
            v6.is_loopback()
                || (seg0 & 0xfe00) == 0xfc00 // fc00::/7 ULA (Railway Metal internal IPv6)
                || (seg0 & 0xffc0) == 0xfe80 // fe80::/10 link-local
        }
    }
}

fn effective_client_ip(peer_ip: IpAddr, headers: &hyper::HeaderMap) -> IpAddr {
    let trust_cloudflare =
        std::env::var_os("NPN_TRUST_CLOUDFLARE").as_deref() == Some(std::ffi::OsStr::new("1"));
    effective_client_ip_with(peer_ip, headers, trust_cloudflare)
}

fn effective_client_ip_with(
    peer_ip: IpAddr,
    headers: &hyper::HeaderMap,
    trust_cloudflare: bool,
) -> IpAddr {
    if !is_trusted_proxy_ip(peer_ip) {
        return peer_ip;
    }
    if trust_cloudflare {
        if let Some(cf) = headers
            .get("cf-connecting-ip")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.trim().parse::<IpAddr>().ok())
        {
            return cf;
        }
    }
    if let Some(xff) = headers.get("x-forwarded-for").and_then(|v| v.to_str().ok()) {
        // Walk right-to-left skipping internal proxy hops so a spoofed left-hand header
        // cannot forge an arbitrary IP behind Railway/Bunny/Cloudflare.
        let mut fallback = None;
        for part in xff.rsplit(',') {
            if let Ok(ip) = part.trim().parse::<IpAddr>() {
                fallback = Some(ip);
                if !is_trusted_proxy_ip(ip) {
                    return ip;
                }
            }
        }
        if let Some(ip) = fallback {
            return ip;
        }
    }
    peer_ip
}

async fn serve(listener: TcpListener, rt: Arc<RelayRuntime>) {
    serve_with_limiter(
        listener,
        rt,
        Arc::new(IpRateLimiter::new(
            IP_BUCKET_CAPACITY,
            IP_BUCKET_REFILL_PER_SEC,
        )),
    )
    .await;
}

async fn serve_with_limiter(
    listener: TcpListener,
    rt: Arc<RelayRuntime>,
    limiter: Arc<IpRateLimiter>,
) {
    let mut connections = JoinSet::new();
    loop {
        while connections.try_join_next().is_some() {}
        if connections.len() >= 32 {
            connections.join_next().await;
            continue;
        }
        let (stream, peer) = match listener.accept().await {
            Ok(socket) => socket,
            Err(_) => {
                tokio::time::sleep(Duration::from_millis(150)).await;
                continue;
            }
        };
        let rt = rt.clone();
        let limiter = limiter.clone();
        let peer_ip = peer.ip();
        let _ = stream.set_nodelay(true);
        connections.spawn(async move {
            let service = service_fn(move |req| {
                let rt = rt.clone();
                let limiter = limiter.clone();
                async move {
                    let client_ip = effective_client_ip(peer_ip, req.headers());
                    if !limiter.allow(client_ip, Instant::now()) {
                        return Ok(reply(
                            StatusCode::TOO_MANY_REQUESTS,
                            json!({"error":"Too many requests"}),
                        ));
                    }
                    handle(req, rt, client_ip, limiter).await
                }
            });
            let mut http = http1::Builder::new();
            http.keep_alive(true)
                .max_buf_size(16384)
                .timer(TokioTimer::new())
                .header_read_timeout(HEADER_READ_TIMEOUT);
            let _ = tokio::time::timeout(
                Duration::from_secs(90),
                http.serve_connection(TokioIo::new(stream), service),
            )
            .await;
        });
    }
}

type Reply = Response<Full<Bytes>>;
fn reply(status: StatusCode, body: Value) -> Reply {
    let mut res = Response::new(Full::new(Bytes::from(body.to_string())));
    *res.status_mut() = status;
    let h = res.headers_mut();
    h.insert(header::CONTENT_TYPE, "application/json".parse().unwrap());
    h.insert(header::CACHE_CONTROL, "no-store".parse().unwrap());
    h.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*".parse().unwrap());
    h.insert(
        header::ACCESS_CONTROL_ALLOW_METHODS,
        "GET, POST, OPTIONS".parse().unwrap(),
    );
    h.insert(
        header::ACCESS_CONTROL_ALLOW_HEADERS,
        "content-type".parse().unwrap(),
    );
    res
}

async fn handle(
    req: Request<Incoming>,
    rt: Arc<RelayRuntime>,
    client_ip: IpAddr,
    limiter: Arc<IpRateLimiter>,
) -> Result<Reply, Infallible> {
    if *req.method() == Method::GET && req.uri().path() == "/health" {
        return Ok(reply(StatusCode::OK, json!({ "ok": true })));
    }
    let endpoint = rt.direct_endpoint.read().await.clone();
    let Some(endpoint) = endpoint else {
        return Ok(reply(
            StatusCode::NOT_FOUND,
            json!({"error":"Operator offline"}),
        ));
    };
    let correct_host = req
        .headers()
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|host| host.eq_ignore_ascii_case(&endpoint.authority));
    if !correct_host
        || req.uri().path().trim_end_matches('/') != endpoint.path
        || req.uri().query().is_some()
    {
        return Ok(reply(
            StatusCode::NOT_FOUND,
            json!({"error":"Unknown operator"}),
        ));
    }
    match *req.method() {
        Method::GET => {
            return Ok(reply(
                StatusCode::OK,
                json!({"protocol":"npn-relay/2","node":rt.node_key.pubkey().to_string(),"listingVersion":7}),
            ))
        }
        Method::OPTIONS => return Ok(reply(StatusCode::OK, json!({}))),
        Method::POST => {}
        _ => {
            return Ok(reply(
                StatusCode::METHOD_NOT_ALLOWED,
                json!({"error":"Use JSON-RPC POST"}),
            ))
        }
    }
    let raw = match tokio::time::timeout(
        Duration::from_secs(5),
        Limited::new(req.into_body(), 65536).collect(),
    )
    .await
    {
        Ok(Ok(b)) => b.to_bytes(),
        Ok(Err(_)) => {
            return Ok(reply(
                StatusCode::PAYLOAD_TOO_LARGE,
                json!({"error":"Invalid or oversized request"}),
            ))
        }
        Err(_) => {
            return Ok(reply(
                StatusCode::REQUEST_TIMEOUT,
                json!({"error":"Request timed out"}),
            ))
        }
    };
    let body: Value = match serde_json::from_slice(&raw) {
        Ok(body) => body,
        Err(_) => {
            return Ok(reply(
                StatusCode::BAD_REQUEST,
                json!({"error":"Invalid JSON"}),
            ))
        }
    };
    let method = body["method"].as_str().unwrap_or("");
    let bootstrap = matches!(
        method,
        "getConfig" | "getVersion" | "getPayerSigner" | "liveness"
    );
    let public = bootstrap
        || matches!(
            method,
            "signTransaction"
                | "signAndSendTransaction"
                | "getBlockhash"
                | "getSupportedTokens"
                | "estimateTransactionFee"
        );
    if body["jsonrpc"] != "2.0" || !(body["id"].is_i64() || body["id"].is_string()) || !public {
        return Ok(reply(
            StatusCode::BAD_REQUEST,
            json!({"error":"Unsupported Kora request"}),
        ));
    }
    if !bootstrap {
        match endpoint.listing_current(&rt).await {
            Ok(true) => {}
            Ok(false) => {
                return Ok(reply(
                    StatusCode::NOT_FOUND,
                    json!({"error":"Publish this operator listing first"}),
                ))
            }
            Err(_) => {
                return Ok(reply(
                    StatusCode::SERVICE_UNAVAILABLE,
                    json!({"error":"Unable to verify listing"}),
                ))
            }
        }
    }
    let (result, activity) = dispatch_to_kora(&rt, &body).await;
    if let Some(item) = activity {
        let _ = rt.signal_tx.send(RelaySignal::Activity(item));
    }
    let err_code = result
        .get("error")
        .and_then(|e| e.get("code"))
        .and_then(Value::as_i64);
    if matches!(method, "signTransaction" | "signAndSendTransaction")
        && err_code.is_some_and(|c| c != -32029)
    {
        limiter.record_sign_failure(client_ip, Instant::now());
    }
    let status = if err_code == Some(-32029) {
        StatusCode::TOO_MANY_REQUESTS
    } else {
        StatusCode::OK
    };
    Ok(reply(status, result))
}

#[cfg(test)]
mod tests {
    use super::*;
    use solana_rpc_client::nonblocking::rpc_client::RpcClient;
    use solana_sdk::signature::Keypair;
    use std::sync::atomic::AtomicBool;
    use tokio::sync::{mpsc, Notify, RwLock};

    #[test]
    fn public_port_or_private_reverse_proxy() {
        assert_eq!(
            listen_address(Some("5432")).unwrap().to_string(),
            "0.0.0.0:5432"
        );
        assert_eq!(listen_address(None).unwrap().to_string(), "127.0.0.1:8080");
        assert!(listen_address(Some("0")).is_err());
    }

    #[tokio::test]
    async fn platform_ingress_routes_only_public_methods_to_the_operator() {
        crate::ensure_rustls_crypto_provider();
        let kora = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let kora_url = format!("http://{}", kora.local_addr().unwrap());
        let stub = tokio::spawn(async move {
            let (socket, _) = kora.accept().await.unwrap();
            let service = service_fn(|request: Request<Incoming>| async move {
                assert_eq!(request.headers()["x-api-key"], "loopback-test-only");
                let input: Value = serde_json::from_slice(
                    &request.into_body().collect().await.unwrap().to_bytes(),
                )
                .unwrap();
                assert_eq!(input["method"], "getVersion");
                Ok::<_, Infallible>(reply(
                    StatusCode::OK,
                    json!({"jsonrpc":"2.0","id":9,"result":{"version":"fixture"}}),
                ))
            });
            http1::Builder::new()
                .keep_alive(false)
                .serve_connection(TokioIo::new(socket), service)
                .await
                .unwrap();
        });
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let node_key = Arc::new(Keypair::new());
        let node = node_key.pubkey();
        let config = OperatorConfig {
            node_id:Some(node),
            hosting: Some(HostingMode::PublicServer),
            relay_url: origin.clone(),
            ..Default::default()
        };
        let keypair = Arc::new(Keypair::new());
        let (signal_tx, _) = mpsc::unbounded_channel();
        let rt = Arc::new(RelayRuntime {
            membership: Default::default(),
            direct_endpoint: RwLock::new(Some(Endpoint::new(&config).unwrap())),
            wallet: keypair.into(),
            node_key,
            registry_rpc: Arc::new(RpcClient::new_mock("fails".into())),
            relay_origin: RwLock::new(origin.clone()),
            local_kora_url: kora_url,
            kora_api_key: "loopback-test-only".into(),
            kora_http: reqwest::Client::new(),
            connected: AtomicBool::new(true),
            wake: Notify::new(),
            shutdown: AtomicBool::new(false),
            signal_tx,
            sign_breaker: Default::default(),
            listing_cache: Default::default(),
        });
        let server = tokio::spawn(serve(listener, rt));
        let url = config.public_operator_url().unwrap();
        let client = reqwest::Client::new();
        let identity: Value = client.get(&url).send().await.unwrap().json().await.unwrap();
        assert_eq!(identity["node"], node.to_string());
        assert_eq!(identity["listingVersion"], 7);
        for bad in [format!("{origin}/unrelated"), format!("{url}?wallet=other")] {
            assert_eq!(client.get(bad).send().await.unwrap().status(), 404);
        }
        assert_eq!(
            client
                .get(&url)
                .header("host", "wrong.example")
                .send()
                .await
                .unwrap()
                .status(),
            404
        );
        let post = |method: &str| {
            client
                .post(&url)
                .json(&json!({"jsonrpc":"2.0","id":9,"method":method}))
        };
        assert_eq!(post("npnReadListing").send().await.unwrap().status(), 400);
        assert_eq!(post("sendTransaction").send().await.unwrap().status(), 400);
        assert_eq!(post("signTransaction").send().await.unwrap().status(), 503);
        assert_eq!(
            client
                .post(&url)
                .body(vec![b'x'; 65537])
                .send()
                .await
                .unwrap()
                .status(),
            413
        );
        let forwarded: Value = post("getVersion")
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(forwarded["result"]["version"], "fixture");
        assert!(forwarded.get("x-api-key").is_none());
        stub.await.unwrap();
        server.abort();
    }

    #[test]
    fn per_ip_rate_limiter_enforces_burst_refills_and_failure_autoban() {
        let limiter = IpRateLimiter::new(2.0, 1.0);
        let t0 = Instant::now();
        let ip_a = IpAddr::V4(Ipv4Addr::new(198, 51, 100, 1));
        let ip_b = IpAddr::V4(Ipv4Addr::new(198, 51, 100, 2));
        assert!(limiter.allow(ip_a, t0));
        assert!(limiter.allow(ip_a, t0));
        assert!(!limiter.allow(ip_a, t0));
        // Another IP is unaffected.
        assert!(limiter.allow(ip_b, t0));
        // After 1 second, one token refills for ip_a.
        assert!(limiter.allow(ip_a, t0 + Duration::from_secs(1)));
        assert!(!limiter.allow(ip_a, t0 + Duration::from_secs(1)));

        // 5 signing failures within 60s auto-ban ip_a for 5 minutes without affecting ip_b.
        let t1 = t0 + Duration::from_secs(10);
        for i in 0..IP_FAIL_THRESHOLD - 1 {
            assert!(!limiter.record_sign_failure(ip_a, t1 + Duration::from_secs(i as u64)));
        }
        assert!(limiter.record_sign_failure(ip_a, t1 + Duration::from_secs(4)));
        assert!(!limiter.allow(ip_a, t1 + Duration::from_secs(60)));
        assert!(limiter.allow(ip_b, t1 + Duration::from_secs(60)));
        // After the 5-minute ban expires, ip_a is allowed again.
        assert!(limiter.allow(ip_a, t1 + IP_BAN_DURATION + Duration::from_secs(5)));
    }

    #[test]
    fn effective_client_ip_ignores_spoofed_cf_header_unless_opted_in() {
        let mut headers = hyper::HeaderMap::new();
        headers.insert("cf-connecting-ip", "8.8.8.8".parse().unwrap());
        headers.insert(
            "x-forwarded-for",
            "1.1.1.1, 203.0.113.42, 10.0.0.5".parse().unwrap(),
        );
        // Behind Railway/Bunny private IPv4/CGNAT/ULA proxy -> ignores spoofed CF-Connecting-IP
        // and picks rightmost public hop in X-Forwarded-For.
        let railway_cgnat = IpAddr::V4(Ipv4Addr::new(100, 64, 0, 9));
        let railway_ula = IpAddr::V6("fd12::1".parse().unwrap());
        assert_eq!(
            effective_client_ip_with(railway_cgnat, &headers, false),
            IpAddr::V4(Ipv4Addr::new(203, 0, 113, 42))
        );
        assert_eq!(
            effective_client_ip_with(railway_ula, &headers, false),
            IpAddr::V4(Ipv4Addr::new(203, 0, 113, 42))
        );
        // Only when explicitly opted into Cloudflare proxy trust is CF-Connecting-IP honored.
        assert_eq!(
            effective_client_ip_with(railway_cgnat, &headers, true),
            IpAddr::V4(Ipv4Addr::new(8, 8, 8, 8))
        );
        // Direct public peer -> ignores both headers completely.
        let direct_pub = IpAddr::V4(Ipv4Addr::new(198, 51, 100, 7));
        assert_eq!(
            effective_client_ip_with(direct_pub, &headers, true),
            direct_pub
        );
    }
}
