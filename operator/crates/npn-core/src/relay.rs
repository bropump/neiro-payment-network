use crate::operator_signer::{OperatorSigner, OperatorSigning};
use crate::activity::ActivityItem;
use anyhow::{anyhow, bail, ensure, Context, Result};
use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use solana_sdk::signature::{Keypair, Signer};
use std::{
    collections::VecDeque,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex as StdMutex,
    },
    time::{Duration, Instant},
};
use tokio::sync::{mpsc, Notify, Semaphore};
use tokio_tungstenite::{
    connect_async_with_config,
    tungstenite::{protocol::WebSocketConfig, Message},
};

#[derive(Debug, Clone)]
pub enum RelaySignal {
    Connected,
    Reconnecting(String),
    Activity(ActivityItem),
}

const SIGN_BREAKER_WINDOW: Duration = Duration::from_secs(60);
const SIGN_BREAKER_PAUSE: Duration = Duration::from_secs(60);
const DEFAULT_MAX_SIGN_FAILS_PER_MIN: usize = 15;
const LISTING_READ_CACHE_TTL: Duration = Duration::from_secs(5);

struct SignBreakerState {
    failures: VecDeque<Instant>,
    paused_until: Option<Instant>,
}

/// Global failed-signing circuit breaker across both Direct HTTPS and NPN Relay paths.
/// Pauses signing briefly if elevated failures indicate a fee-bleed or divergence attack,
/// while keeping read-only methods (`getConfig`, `estimateTransactionFee`, `liveness`, etc.) online.
pub(crate) struct SignCircuitBreaker {
    threshold: usize,
    state: StdMutex<SignBreakerState>,
}

impl Default for SignCircuitBreaker {
    fn default() -> Self {
        let threshold = std::env::var("NPN_MAX_SIGN_FAILS_PER_MIN")
            .ok()
            .and_then(|v| v.trim().parse::<usize>().ok())
            .map(|n| n.max(3))
            .unwrap_or(DEFAULT_MAX_SIGN_FAILS_PER_MIN);
        Self::with_threshold(threshold)
    }
}

impl SignCircuitBreaker {
    pub(crate) fn with_threshold(threshold: usize) -> Self {
        Self {
            threshold: threshold.max(1),
            state: StdMutex::new(SignBreakerState {
                failures: VecDeque::new(),
                paused_until: None,
            }),
        }
    }

    pub(crate) fn is_open(&self, now: Instant) -> bool {
        let mut st = self.state.lock().unwrap();
        if let Some(until) = st.paused_until {
            if now < until {
                return true;
            }
            st.paused_until = None;
        }
        false
    }

    pub(crate) fn record_failure(&self, now: Instant) -> bool {
        let mut st = self.state.lock().unwrap();
        while st
            .failures
            .front()
            .is_some_and(|t| now.saturating_duration_since(*t) > SIGN_BREAKER_WINDOW)
        {
            st.failures.pop_front();
        }
        st.failures.push_back(now);
        if st.failures.len() >= self.threshold {
            st.paused_until = Some(now + SIGN_BREAKER_PAUSE);
            st.failures.clear();
            return true;
        }
        false
    }
}

#[derive(Default)]
pub(crate) struct ListingReadCache {
    cached: StdMutex<Option<(Instant, Value)>>,
}

impl ListingReadCache {
    fn get(&self, now: Instant) -> Option<Value> {
        let guard = self.cached.lock().unwrap();
        guard
            .as_ref()
            .filter(|(at, _)| now.saturating_duration_since(*at) < LISTING_READ_CACHE_TTL)
            .map(|(_, val)| val.clone())
    }

    fn set(&self, now: Instant, val: Value) {
        *self.cached.lock().unwrap() = Some((now, val));
    }
}

pub struct RelayRuntime {
    pub wallet: OperatorSigner,
    pub(crate) membership: std::sync::Weak<std::sync::Mutex<crate::engine::EngineSnapshot>>,
    pub node_key: Arc<Keypair>,
    pub relay_origin: tokio::sync::RwLock<String>,
    pub(crate) direct_endpoint: tokio::sync::RwLock<Option<Arc<crate::hosting::Endpoint>>>,
    pub registry_rpc: Arc<solana_rpc_client::nonblocking::rpc_client::RpcClient>,
    pub local_kora_url: String,
    pub kora_api_key: String,
    pub kora_http: reqwest::Client,
    pub connected: AtomicBool,
    pub wake: Notify,
    pub shutdown: AtomicBool,
    pub signal_tx: mpsc::UnboundedSender<RelaySignal>,
    pub(crate) sign_breaker: SignCircuitBreaker,
    pub(crate) listing_cache: ListingReadCache,
}

/// Maintain the persistent WebSocket connection to `https://relay.neiropay.com/connect/n/<node>`.
/// Zero Solana RPC calls while idle — only a 30s RFC 6455 Ping/Pong keepalive.
pub async fn maintain_relay(rt: Arc<RelayRuntime>) {
    let mut delay_secs = 2u64;
    while !rt.shutdown.load(Ordering::Relaxed) {
        let origin = rt.relay_origin.read().await.clone();
        let host = reqwest::Url::parse(&origin)
            .ok()
            .and_then(|u| u.host_str().map(ToOwned::to_owned))
            .unwrap_or_else(|| "relay".to_string());

        let mut was_connected = false;
        let outcome = run_session(&rt, &origin, &mut was_connected).await;
        rt.connected.store(false, Ordering::Relaxed);
        if rt.shutdown.load(Ordering::Relaxed) {
            break;
        }
        if was_connected {
            delay_secs = 2;
        }

        let detail = match outcome {
            Ok(()) => format!("{host} disconnected · retrying"),
            Err(err) => {
                let msg = err.to_string().to_ascii_lowercase();
                if msg.contains("dns") || msg.contains("nodename") || msg.contains("lookup") {
                    format!("{host} unreachable (no DNS)")
                } else if msg.contains("403") || msg.contains("404") || msg.contains("http") {
                    format!("{host} unavailable · retrying")
                } else if msg.contains("timed out") || msg.contains("elapsed") {
                    format!("{host} timed out · retrying")
                } else {
                    format!("{host} reconnecting")
                }
            }
        };
        let _ = rt.signal_tx.send(RelaySignal::Reconnecting(detail));

        tokio::select! {
            _ = tokio::time::sleep(Duration::from_secs(delay_secs)) => {
                delay_secs = (delay_secs * 2).min(30);
            }
            _ = rt.wake.notified() => {
                delay_secs = 2;
            }
        }
    }
}

pub(crate) fn challenge_nonce(message: &Value) -> Result<&str> {
    ensure!(message["type"].as_str() == Some("challenge"), "Expected an operator challenge");
    message["nonce"].as_str().filter(|n| n.len() == 43 && n.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-')).context("Invalid relay challenge")
}

async fn auth_frame(node: &Keypair, wallet: &OperatorSigner, origin: &str, nonce: &str) -> Result<Value> {
    let (node_id, payer) = (node.pubkey(), wallet.pubkey());
    let mut challenge = vec![0xff];
    challenge.extend_from_slice(format!("NPN-Relay/2\n{origin}\n{node_id}\n{payer}\n{nonce}").as_bytes());
    Ok(json!({"type":"auth", "node":node_id.to_string(), "payer":payer.to_string(),
           "nodeSignature":B64.encode(node.sign_message(&challenge).as_ref()),
           "walletSignature":B64.encode(wallet.proof(&challenge).await?.as_ref()),
           "operatorProof":true, "payments":true}))
}

async fn run_session(rt: &Arc<RelayRuntime>, origin: &str, connected: &mut bool) -> Result<()> {
    let ws_cfg = WebSocketConfig::default()
        .max_message_size(Some(65_536))
        .max_frame_size(Some(65_536));
    let node = rt.node_key.pubkey();
    let public_url = format!("{origin}/n/{node}");
    let parsed = reqwest::Url::parse(origin)?;
    let mut socket_url = parsed.join(&format!("/connect/n/{node}"))?;
    let ws_scheme = if parsed.scheme() == "http" { "ws" } else { "wss" };
    socket_url
        .set_scheme(ws_scheme)
        .map_err(|_| anyhow!("Invalid relay URL scheme"))?;

    let (ws, _) = tokio::time::timeout(
        Duration::from_secs(9),
        connect_async_with_config(socket_url.as_str(), Some(ws_cfg), true),
    )
    .await??;

    let (mut ws_tx, mut ws_rx) = ws.split();
    let (out_tx, mut out_rx) = mpsc::channel::<Message>(64);
    let mut tasks = tokio::task::JoinSet::new();
    tasks.spawn(async move {
        while let Some(msg) = out_rx.recv().await {
            if ws_tx.send(msg).await.is_err() {
                break;
            }
        }
    });

    let mut stage = 0u8;
    let mut ping = tokio::time::interval(Duration::from_secs(30));
    ping.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    ping.tick().await;
    let mut seen = Instant::now();
    let inflight_slots = Arc::new(Semaphore::new(16));

    let res: Result<()> = async {
        loop {
            let frame = tokio::select! {
                f = ws_rx.next() => f.context("Relay closed")??,
                _ = ping.tick() => {
                    ensure!(seen.elapsed() < Duration::from_secs(90), "Relay timed out");
                    out_tx.send(Message::Ping(Vec::new().into())).await.map_err(|_| anyhow!("Relay writer closed"))?;
                    continue;
                }
                _ = rt.wake.notified() => {
                    break;
                }
            };
            seen = Instant::now();
            let Message::Text(text) = frame else {
                if frame.is_close() {
                    break;
                }
                continue;
            };
            let m: Value = serde_json::from_str(text.as_str())?;
            match (stage, m["type"].as_str()) {
                (0, Some("challenge")) => {
                    let nonce = challenge_nonce(&m)?;
                    let auth = auth_frame(&rt.node_key, &rt.wallet, origin, nonce).await?;
                    stage = 1;
                    out_tx
                        .send(Message::Text(auth.to_string().into()))
                        .await
                        .map_err(|_| anyhow!("Relay writer closed"))?;
                }
                (1, Some("ready")) => {
                    stage = 2;
                    *connected = true;
                    rt.connected.store(true, Ordering::Relaxed);
                    let _ = rt.signal_tx.send(RelaySignal::Connected);
                }
                (2, Some("request")) => {
                    let ticket = m["ticket"]
                        .as_str()
                        .filter(|t| {
                            t.len() == 36
                                && t.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-')
                        })
                        .context("Invalid relay ticket")?
                        .to_string();
                    let body = m["body"].clone();
                    let Ok(permit) = inflight_slots.clone().try_acquire_owned() else {
                        let busy = json!({
                            "jsonrpc": "2.0",
                            "id": body["id"],
                            "error": { "code": -32000, "message": "Operator busy" }
                        });
                        let _ = out_tx
                            .send(Message::Text(
                                json!({"type":"reply","ticket":ticket,"body":busy})
                                    .to_string()
                                    .into(),
                            ))
                            .await;
                        continue;
                    };
                    // A relay is a transport. A self-hosted relay can skip its own
                    // registry checks, so enforce this terminal's signed terms too.
                    let requires_listing = matches!(body["method"].as_str(),
                        Some("estimateTransactionFee" | "signTransaction" | "signAndSendTransaction"));
                    if requires_listing && !rt.membership.upgrade().is_some_and(|state| {
                        state.lock().is_ok_and(|s| {
                            s.balances_known && s.listed_on_chain && s.relay_url == public_url
                        })
                    }) {
                        let error = json!({"jsonrpc":"2.0", "id":body["id"],
                            "error":{"code":-32000,"message":"No verified listing for this installation"}});
                        out_tx.send(Message::Text(json!({
                            "type":"reply","ticket":ticket,"body":error
                        }).to_string().into())).await?;
                        continue;
                    }
                    let rt_clone = rt.clone();
                    let tx = out_tx.clone();
                    while tasks.try_join_next().is_some() {}
                    tasks.spawn(async move {
                        let _permit = permit;
                        let (reply, activity) = dispatch_to_kora(&rt_clone, &body).await;
                        let _ = tx
                            .send(Message::Text(
                                json!({"type":"reply","ticket":ticket,"body":reply})
                                    .to_string()
                                    .into(),
                            ))
                            .await;
                        // Emit activity AFTER replying -> 0ms hot-path latency overhead!
                        if let Some(item) = activity {
                            let _ = rt_clone.signal_tx.send(RelaySignal::Activity(item));
                        }
                    });
                }
                _ => bail!("Unexpected relay message"),
            }
        }
        Ok(())
    }
    .await;

    tasks.shutdown().await;
    res
}

pub(crate) async fn dispatch_to_kora(rt: &RelayRuntime, body: &Value) -> (Value, Option<ActivityItem>) {
    let method = body
        .get("method")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let id = body.get("id").cloned().unwrap_or(Value::Null);
    if method == "npnReadListing" {
        let now = Instant::now();
        if let Some(account) = rt.listing_cache.get(now) {
            return (json!({"jsonrpc":"2.0","id":id,"result":account}), None);
        }
        let result = async {
            let rpc = &rt.registry_rpc;
            let payer = rt.wallet.pubkey();
            let node = rt.node_key.pubkey();
            let url = format!("{}/n/{node}", rt.relay_origin.read().await.as_str());
            let keys = [
                crate::register::spl_record_address(&payer)?,
                crate::register::node_record_address(&payer, &node)?,
            ];
            ensure!(rpc.get_genesis_hash().await?.to_string() == crate::MAINNET_GENESIS, "Expected mainnet");
            let records = rpc.get_multiple_accounts_with_commitment(
                &keys, solana_commitment_config::CommitmentConfig::finalized(),
            ).await?.value;
            ensure!(records.len() == keys.len(), "Incomplete listing snapshot");
            let account = crate::register::select_listing(&payer, &url, &records)?
                .map(|(_, account)| account);
            Ok::<_, anyhow::Error>(account.map(|a| json!({"owner":a.owner.to_string(),"executable":a.executable,
                "lamports":a.lamports,"data":[B64.encode(&a.data),"base64"]})))
        }.await;
        return (match result {
            Ok(account) => {
                let val = serde_json::to_value(&account).unwrap_or(Value::Null);
                rt.listing_cache.set(Instant::now(), val.clone());
                json!({"jsonrpc":"2.0","id":id,"result":val})
            }
            Err(_) => json!({"jsonrpc":"2.0","id":id,"error":{"code":-32000,"message":"Listing read unavailable"}}),
        },None);
    }
    if !matches!(method.as_str(), "getConfig" | "getVersion" | "getPayerSigner" | "getBlockhash" |
        "getSupportedTokens" | "liveness" | "estimateTransactionFee" |
        "signTransaction" | "signAndSendTransaction") {
        return (json!({"jsonrpc":"2.0","id":id,"error":{"code":-32601,"message":"Unsupported Kora method"}}),None);
    }
    let is_signing = matches!(method.as_str(), "signTransaction" | "signAndSendTransaction");
    if is_signing && rt.sign_breaker.is_open(Instant::now()) {
        return (
            json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": {
                    "code": -32029,
                    "message": "Signing temporarily paused due to elevated failure rate"
                }
            }),
            None,
        );
    }
    let started = Instant::now();

    let resp = rt
        .kora_http
        .post(&rt.local_kora_url)
        .header("content-type", "application/json")
        .header("x-api-key", &rt.kora_api_key)
        .json(body)
        .send()
        .await;

    let latency_ms = started.elapsed().as_millis() as u64;
    let reply = match resp {
        Ok(r) if r.status() == reqwest::StatusCode::TOO_MANY_REQUESTS => json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": { "code": -32029, "message": "Too many requests" }
        }),
        Ok(r) => match r.json::<Value>().await {
            Ok(mut v) => {
                if let Some(error) = v.get_mut("error") {
                    let code = error["code"].as_i64().unwrap_or(-32000);
                    if code == -32093 || error.to_string().contains("://") {
                        *error = json!({"code":code,"message":"Operator RPC request failed"});
                    }
                }
                v
            },
            Err(_) => json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": { "code": -32000, "message": "Operator unavailable" }
            }),
        },
        Err(_) => json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": { "code": -32000, "message": "Operator unavailable" }
        }),
    };

    if is_signing {
        if let Some(err) = reply.get("error") {
            let code = err.get("code").and_then(Value::as_i64).unwrap_or(-32000);
            // Pre-sign InvalidTransaction rejections cost the operator 0 SOL; only count
            // post-sign / RPC / on-chain failures toward the global breaker so attackers
            // cannot DoS-pause legitimate users by spamming malformed transactions across IPs.
            let is_pre_sign_reject = err
                .get("data")
                .and_then(|d| d.get("error_type"))
                .and_then(Value::as_str)
                == Some("InvalidTransaction");
            if code != -32029 && !is_pre_sign_reject {
                rt.sign_breaker.record_failure(Instant::now());
            }
        }
    }

    let event=crate::activity::client_event(body,&reply,latency_ms,&rt.wallet.pubkey());
    (reply,event)
}

#[cfg(test)]
mod tests {
    use super::*;
    use solana_sdk::signature::Signature;
    use tokio_tungstenite::{accept_hdr_async, tungstenite::handshake::server::{Request, Response}};

    #[tokio::test]
    async fn two_separate_wallets_use_one_node_path_and_prove_both_keys_on_the_wire() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let node_key = Arc::new(Keypair::new());
        let node = node_key.pubkey();
        for wallet in [Keypair::new(), Keypair::new()] {
            let payer = wallet.pubkey();
            let origin = origin.clone();
            let verify_origin = origin.clone();
            let verify = async {
                let (stream, _) = listener.accept().await.unwrap();
                let mut ws = accept_hdr_async(stream, |r: &Request, response: Response| {
                    assert_eq!(r.uri().path(), format!("/connect/n/{node}"));
                    Ok(response)
                }).await.unwrap();
                let nonce="a".repeat(43);
                ws.send(Message::Text(json!({"type":"challenge","nonce":nonce}).to_string().into())).await.unwrap();
                let frame = ws.next().await.unwrap().unwrap();
                let auth: Value=serde_json::from_str(frame.to_text().unwrap()).unwrap();
                assert_eq!(auth["node"], node.to_string());
                assert_eq!(auth["payer"], payer.to_string());
                assert_eq!(auth["payments"], true);
                let mut msg=vec![0xff];
                msg.extend_from_slice(format!("NPN-Relay/2\n{verify_origin}\n{node}\n{payer}\n{nonce}").as_bytes());
                for (field,key) in [("nodeSignature",node),("walletSignature",payer)] {
                    let bytes=B64.decode(auth[field].as_str().unwrap()).unwrap();
                    let sig=Signature::try_from(bytes.as_slice()).unwrap();
                    assert!(sig.verify(key.as_ref(), &msg));
                    assert!(!sig.verify(key.as_ref(), &msg[1..]));
                }
                ws.send(Message::Text(r#"{"type":"ready"}"#.into())).await.unwrap();
                for method in ["estimateTransactionFee","signTransaction","signAndSendTransaction"] {
                    let request = json!({"type":"request","ticket":"00000000-0000-0000-0000-000000000001",
                        "body":{"jsonrpc":"2.0","id":9,"method":method}});
                    ws.send(Message::Text(request.to_string().into())).await.unwrap();
                    let frame = ws.next().await.unwrap().unwrap();
                    let response: Value = serde_json::from_str(frame.to_text().unwrap()).unwrap();
                    assert_eq!(response["body"]["error"]["message"], "No verified listing for this installation");
                }
                ws.close(None).await.unwrap();
            };
            let (signal_tx, _) = mpsc::unbounded_channel();
            let rt = Arc::new(RelayRuntime {
                membership: Default::default(),
                wallet:Arc::new(wallet).into(),node_key:node_key.clone(),relay_origin:origin.clone().into(),
                direct_endpoint:None.into(), registry_rpc:Arc::new(solana_rpc_client::nonblocking::rpc_client::RpcClient::new_mock("fails".into())),
                local_kora_url:String::new(), kora_api_key:String::new(), kora_http:reqwest::Client::new(),
                connected:false.into(), wake:Notify::new(), shutdown:false.into(), signal_tx,
                sign_breaker: Default::default(), listing_cache: Default::default(),
            });
            let mut connected=false;
            let (result,())=tokio::join!(run_session(&rt,&origin,&mut connected),verify);
            result.unwrap();
            assert!(connected);
        }
    }

    #[test]
    fn sign_circuit_breaker_trips_on_elevated_failures_and_recovers() {
        let breaker = SignCircuitBreaker::with_threshold(3);
        let t0 = Instant::now();
        assert!(!breaker.is_open(t0));
        assert!(!breaker.record_failure(t0));
        assert!(!breaker.record_failure(t0 + Duration::from_secs(1)));
        assert!(breaker.record_failure(t0 + Duration::from_secs(2)));
        assert!(breaker.is_open(t0 + Duration::from_secs(10)));
        assert!(!breaker.is_open(t0 + SIGN_BREAKER_PAUSE + Duration::from_secs(3)));
    }
}
