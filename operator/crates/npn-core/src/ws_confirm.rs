use anyhow::{anyhow, bail, Context, Result};
use async_trait::async_trait;
use futures_util::{SinkExt, StreamExt};
use kora_lib::{error::KoraError, transaction::TransactionConfirmer};
use serde_json::{json, Value};
use solana_commitment_config::CommitmentConfig;
use solana_rpc_client::{
    api::config::RpcSendTransactionConfig, nonblocking::rpc_client::RpcClient,
};
use solana_sdk::{signature::Signature, transaction::VersionedTransaction};
use std::{
    collections::HashMap,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::{mpsc, oneshot, Mutex as AsyncMutex};
use tokio_tungstenite::{
    connect_async_with_config,
    tungstenite::{
        client::IntoClientRequest,
        http::{HeaderName, HeaderValue},
        Message,
    },
};

const IDLE_CLOSE_SECS: u64 = 180;
const WS_CONNECT_TIMEOUT_SECS: u64 = 5;
const WS_ACK_TIMEOUT_SECS: u64 = 4;

#[derive(Clone)]
pub enum WsTarget {
    Custom { ws_url: String },
}

/// Derive a Solana WebSocket URL from an HTTP(S) RPC endpoint.
pub fn derive_ws_url(http_url: &str) -> Result<String> {
    let parsed = reqwest::Url::parse(http_url)?;
    let scheme = match parsed.scheme() {
        "https" => "wss",
        "http" => "ws",
        "wss" | "ws" => return Ok(http_url.to_string()),
        other => bail!("Unsupported RPC scheme for WebSocket: {other}"),
    };
    let mut ws = parsed;
    ws.set_scheme(scheme)
        .map_err(|_| anyhow!("Failed to derive WebSocket URL"))?;
    Ok(ws.to_string())
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum SignatureOutcome {
    Landed,
    Failed(String),
}

struct Subscriber {
    ack: oneshot::Sender<()>,
    notification: oneshot::Sender<SignatureOutcome>,
}
enum WsCmd {
    Subscribe {
        id: u64,
        sig: Signature,
        commitment: CommitmentConfig,
        subscriber: Subscriber,
    },
    Cancel(u64),
    Shutdown,
}

pub(crate) struct SignatureWatch {
    sender: mpsc::UnboundedSender<WsCmd>,
    request: u64,
    receiver: Option<oneshot::Receiver<SignatureOutcome>>,
    acknowledged: Instant,
}
impl SignatureWatch {
    pub(crate) async fn wait(mut self, timeout: Duration) -> Option<SignatureOutcome> {
        tokio::time::timeout(timeout, self.receiver.take()?)
            .await
            .ok()?
            .ok()
    }
    pub(crate) async fn wait_for(&mut self, timeout: Duration) -> Option<SignatureOutcome> {
        let rx = self.receiver.as_mut()?;
        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(outcome)) => {
                self.receiver.take();
                Some(outcome)
            }
            Ok(Err(_)) => {
                self.receiver.take();
                None
            }
            Err(_) => None,
        }
    }
    pub(crate) fn ready(&mut self) -> Option<SignatureOutcome> {
        let result = self.receiver.as_mut()?.try_recv();
        if matches!(result, Err(oneshot::error::TryRecvError::Empty)) {
            return None;
        }
        self.receiver.take();
        result.ok()
    }
    pub(crate) fn acknowledged_after(&self, time: Instant) -> bool {
        self.acknowledged > time
    }
}
impl Drop for SignatureWatch {
    fn drop(&mut self) {
        let _ = self.sender.send(WsCmd::Cancel(self.request));
    }
}

struct Hub {
    target: WsTarget,
    http_url: Option<String>,
    sender: Option<mpsc::UnboundedSender<WsCmd>>,
}

/// One lazy, multiplexed socket shared by live transaction confirmations. Dropping
/// the last subscription closes the connection after a short reuse window.
/// Optionally blasts wire transactions directly to leaders via QUIC (`tpu-client-next`)
/// with an automatic 2.5s RPC `sendTransaction` fallback.
pub struct WsTransactionConfirmer {
    hub: AsyncMutex<Hub>,
    tpu: Arc<crate::tpu_sender::DirectTpuSender>,
    next_id: std::sync::atomic::AtomicU64,
}
impl WsTransactionConfirmer {
    pub fn new(target: WsTarget) -> Self {
        Self::with_direct_tpu(target, None, false)
    }
    pub fn with_direct_tpu(target: WsTarget, http_url: Option<String>, direct_tpu: bool) -> Self {
        Self {
            hub: AsyncMutex::new(Hub {
                target,
                http_url,
                sender: None,
            }),
            tpu: Arc::new(crate::tpu_sender::DirectTpuSender::new(direct_tpu)),
            next_id: 1.into(),
        }
    }
    pub async fn warm_up_tpu(&self) -> bool {
        let (http, ws) = {
            let hub = self.hub.lock().await;
            let WsTarget::Custom { ws_url } = &hub.target;
            (hub.http_url.clone(), ws_url.clone())
        };
        if let Some(http_url) = http {
            self.tpu.warm_up(&http_url, &ws).await
        } else {
            false
        }
    }
    /// Pre-open the multiplexed confirmation WebSocket so the very first transaction
    /// skips the TLS + WebSocket handshake latency.
    pub async fn warm_up_ws(&self) {
        let mut hub = self.hub.lock().await;
        if !hub.sender.as_ref().is_some_and(|s| !s.is_closed()) {
            let (tx, rx) = mpsc::unbounded_channel();
            tokio::spawn(run_ws_actor(hub.target.clone(), rx));
            hub.sender = Some(tx);
        }
    }
    pub async fn tpu_stats(&self) -> crate::tpu_sender::TpuStatsSnapshot {
        self.tpu.stats().await
    }
    pub fn tpu_stats_now(&self) -> crate::tpu_sender::TpuStatsSnapshot {
        self.tpu.stats_now()
    }
    pub async fn shutdown_tpu(&self) {
        self.tpu.shutdown().await;
    }
    pub async fn update_target(&self, target: WsTarget) {
        self.update_rpc(None, target).await;
    }
    pub async fn update_rpc(&self, http_url: Option<String>, target: WsTarget) {
        let mut hub = self.hub.lock().await;
        if let Some(sender) = hub.sender.take() {
            let _ = sender.send(WsCmd::Shutdown);
        }
        hub.target = target;
        if http_url.is_some() {
            hub.http_url = http_url;
        }
        drop(hub);
        self.tpu.shutdown().await;
    }
    pub(crate) async fn watch(
        &self,
        sig: Signature,
        commitment: CommitmentConfig,
    ) -> Option<SignatureWatch> {
        let mut hub = self.hub.lock().await;
        if !hub.sender.as_ref().is_some_and(|s| !s.is_closed()) {
            let (tx, rx) = mpsc::unbounded_channel();
            tokio::spawn(run_ws_actor(hub.target.clone(), rx));
            hub.sender = Some(tx);
        }
        let sender = hub.sender.as_ref()?.clone();
        drop(hub);
        let id = self
            .next_id
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let (ack, ack_rx) = oneshot::channel();
        let (notification, receiver) = oneshot::channel();
        sender
            .send(WsCmd::Subscribe {
                id,
                sig,
                commitment,
                subscriber: Subscriber { ack, notification },
            })
            .ok()?;
        let mut watch = SignatureWatch {
            sender,
            request: id,
            receiver: Some(receiver),
            acknowledged: Instant::now(),
        };
        tokio::time::timeout(
            Duration::from_secs(WS_CONNECT_TIMEOUT_SECS + WS_ACK_TIMEOUT_SECS),
            ack_rx,
        )
        .await
        .ok()?
        .ok()?;
        watch.acknowledged = Instant::now();
        Some(watch)
    }
}

pub(crate) async fn open_ws_connection(
    target: &WsTarget,
) -> Result<
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>,
> {
    let mut req = match target {
        WsTarget::Custom { ws_url } => ws_url.as_str().into_client_request()?,
    };
    req.headers_mut().insert(
        HeaderName::from_static("user-agent"),
        HeaderValue::from_static("npn-operator/1"),
    );
    let (stream, _) = tokio::time::timeout(
        Duration::from_secs(WS_CONNECT_TIMEOUT_SECS),
        connect_async_with_config(req, None, true),
    )
    .await
    .context("WS connect timed out")??;
    Ok(stream)
}

async fn run_ws_actor(target: WsTarget, mut commands: mpsc::UnboundedReceiver<WsCmd>) {
    let Ok(stream) = open_ws_connection(&target).await else {
        return;
    };
    let (mut sink, mut source) = stream.split();
    let mut pending = HashMap::<u64, Subscriber>::new();
    // Providers may return the same subscription id to simultaneous listeners for one signature.
    let mut active = HashMap::<u64, Vec<(u64, oneshot::Sender<SignatureOutcome>)>>::new();
    let mut idle_deadline = None;
    loop {
        let idle = pending.is_empty() && active.is_empty();
        let now = tokio::time::Instant::now();
        if idle {
            idle_deadline.get_or_insert(now + Duration::from_secs(IDLE_CLOSE_SECS));
        } else {
            idle_deadline = None;
        }
        tokio::select! {
            cmd = commands.recv() => match cmd {
                Some(WsCmd::Subscribe {
                    id,
                    sig,
                    commitment,
                    subscriber,
                }) => {
                    if subscriber.ack.is_closed() {
                        continue;
                    }
                    let req = json!({"jsonrpc":"2.0","id":id,"method":"signatureSubscribe","params":[sig.to_string(),{"commitment":commitment.commitment}]});
                    if sink
                        .send(Message::Text(req.to_string().into()))
                        .await
                        .is_err()
                    {
                        break;
                    }
                    pending.insert(id, subscriber);
                }
                Some(WsCmd::Cancel(id)) => {
                    pending.remove(&id);
                    let sub = active.iter_mut().find_map(|(&sub, items)| {
                        let position = items.iter().position(|(request, _)| *request == id)?;
                        let _ = items.swap_remove(position);
                        items.is_empty().then_some(sub)
                    });
                    if let Some(sub) = sub {
                        active.remove(&sub);
                        let req = json!({"jsonrpc":"2.0","id":format!("cancel-{id}"),"method":"signatureUnsubscribe","params":[sub]});
                        if sink
                            .send(Message::Text(req.to_string().into()))
                            .await
                            .is_err()
                        {
                            break;
                        }
                    }
                }
                Some(WsCmd::Shutdown) | None => break,
            },
            message = source.next() => {
                match message {
                    Some(Ok(Message::Ping(payload))) => {
                        if sink.send(Message::Pong(payload)).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(Message::Text(text))) => {
                        let Ok(v) = serde_json::from_str::<Value>(&text) else {
                            continue;
                        };
                        if let Some(id) = v["id"].as_u64() {
                            let subscriber = pending.remove(&id);
                            if let Some(sub) = v["result"].as_u64() {
                                if let Some(Subscriber { ack, notification }) = subscriber {
                                    if ack.send(()).is_ok() {
                                        active.entry(sub).or_default().push((id, notification));
                                        continue;
                                    }
                                }
                                if !active.contains_key(&sub) && pending.is_empty() {
                                    let req = json!({"jsonrpc":"2.0","id":format!("cancel-{id}"),"method":"signatureUnsubscribe","params":[sub]});
                                    if sink
                                        .send(Message::Text(req.to_string().into()))
                                        .await
                                        .is_err()
                                    {
                                        break;
                                    }
                                }
                            }
                        } else if v["method"] == "signatureNotification" {
                            let Some(sub) = v["params"]["subscription"].as_u64() else {
                                continue;
                            };
                            // receivedSignature and malformed/missing err fields do not indicate commitment.
                            let Some(err) = v["params"]["result"]["value"].get("err") else {
                                continue;
                            };
                            if v["params"]["result"]["context"]["slot"].as_u64().is_none() {
                                continue;
                            }
                            if !err.is_null() && serde_json::from_value::<solana_sdk::transaction::TransactionError>(err.clone()).is_err() {continue;}
                            if let Some(listeners) = active.remove(&sub) {
                                for (_, tx) in listeners {
                                    let _ = tx.send(if err.is_null() {
                                        SignatureOutcome::Landed
                                    } else {
                                        SignatureOutcome::Failed(err.to_string())
                                    });
                                }
                            }
                        }
                    }
                    Some(Ok(Message::Close(_))) | Some(Err(_)) | None => break,
                    _ => {}
                }
            }
            _ = tokio::time::sleep_until(idle_deadline.unwrap_or(now)), if idle => break,
        }
    }
}

pub(crate) async fn known_outcome(
    rpc: &RpcClient,
    sig: Signature,
    commitment: CommitmentConfig,
) -> Option<SignatureOutcome> {
    let signatures = [sig];
    let status = tokio::time::timeout(
        Duration::from_secs(4),
        rpc.get_signature_statuses_with_history(&signatures),
    )
    .await
    .ok()?
    .ok()?
    .value
    .into_iter()
    .next()??;
    if !status.satisfies_commitment(commitment)
        || (commitment.is_finalized()
            && status.confirmation_status()
                != solana_rpc_client::api::response::TransactionConfirmationStatus::Finalized)
    {
        return None;
    }
    Some(match status.err {
        None => SignatureOutcome::Landed,
        Some(error) => SignatureOutcome::Failed(error.to_string()),
    })
}

fn kora_outcome(
    sig: Signature,
    outcome: SignatureOutcome,
) -> std::result::Result<String, KoraError> {
    match outcome {
        SignatureOutcome::Landed => Ok(sig.to_string()),
        SignatureOutcome::Failed(cause) => Err(KoraError::RpcError(format!(
            "Transaction {sig} failed on-chain: {cause}"
        ))),
    }
}

async fn recv_rpc_err(rx: &mut Option<oneshot::Receiver<String>>) -> String {
    match rx.as_mut() {
        Some(r) => match r.await {
            Ok(msg) => {
                *rx = None;
                msg
            }
            Err(_) => {
                *rx = None;
                std::future::pending().await
            }
        },
        None => std::future::pending().await,
    }
}

#[async_trait]
impl TransactionConfirmer for WsTransactionConfirmer {
    async fn send_and_confirm(
        &self,
        rpc: &Arc<RpcClient>,
        transaction: &VersionedTransaction,
    ) -> std::result::Result<String, KoraError> {
        let sig = *transaction.signatures.first().ok_or_else(|| {
            KoraError::InvalidTransaction("Signed transaction has no signature".into())
        })?;
        let commitment = CommitmentConfig::confirmed();
        let cfg = RpcSendTransactionConfig {
            skip_preflight: true,
            max_retries: Some(3),
            ..Default::default()
        };

        // Fast path: Direct-to-TPU (QUIC, fanout=4, 400ms rebroadcast) with automatic
        // 2.5s RPC sendTransaction fallback so we get ~99.9% landing with near-zero sendTransaction RPCs.
        let tpu_endpoints = if self.tpu.is_enabled() {
            let hub = self.hub.lock().await;
            let WsTarget::Custom { ws_url } = &hub.target;
            hub.http_url.clone().map(|h| (h, ws_url.clone()))
        } else {
            None
        };

        if let Some((http_url, ws_url)) = tpu_endpoints {
            if let Ok(wire_vec) = bincode::serialize(transaction) {
                let wire = bytes::Bytes::from(wire_vec);
                // Grab pre-warmed TPU sender first (instant RAM hit when warmed) and fire the
                // QUIC packet to leaders IMMEDIATELY in parallel with WS signatureSubscribe —
                // never delay sending to the leader waiting for a WebSocket ACK!
                if let Some(sender) = self.tpu.ensure_sender(&http_url, &ws_url).await {
                    let send_time = Instant::now();
                    self.tpu.record_tpu_attempt();

                    struct AbortOnDrop(Option<tokio::task::JoinHandle<()>>);
                    impl Drop for AbortOnDrop {
                        fn drop(&mut self) {
                            if let Some(h) = self.0.take() {
                                h.abort();
                            }
                        }
                    }

                    // Triple-rail race at t=0ms:
                    // 1) Direct-to-TPU QUIC blast (fanout=6)
                    // 2) Parallel staked SWQoS RPC sendTransaction(skip_preflight=true, max_retries=0)
                    // 3) WebSocket signatureSubscribe armed in parallel (zero serial WS wait!)
                    let rpc_parallel = rpc.clone();
                    let tx_parallel = transaction.clone();
                    let (rpc_err_tx, rpc_err_rx) = oneshot::channel::<String>();
                    let mut rpc_err_rx = Some(rpc_err_rx);
                    let rpc_race_handle = tokio::spawn(async move {
                        let fast_cfg = RpcSendTransactionConfig {
                            skip_preflight: true,
                            max_retries: Some(0),
                            ..Default::default()
                        };
                        if let Err(e) = rpc_parallel
                            .send_transaction_with_config(&tx_parallel, fast_cfg)
                            .await
                        {
                            if let Some(cause) = e.get_transaction_error() {
                                if cause != solana_sdk::transaction::TransactionError::AlreadyProcessed {
                                    let _ = rpc_err_tx.send(format!("Transaction {sig} rejected: {cause}"));
                                }
                            }
                        }
                    });
                    let _rpc_race = AbortOnDrop(Some(rpc_race_handle));

                    let (initial_ok, watch) = tokio::join!(
                        crate::tpu_sender::send_wire(&sender, wire.clone()),
                        self.watch(sig, commitment),
                    );

                    let _rebroadcast = if initial_ok {
                        let s = sender.clone();
                        let w = wire.clone();
                        let handle = tokio::spawn(async move {
                            let mut iv = tokio::time::interval(crate::tpu_sender::TPU_REBROADCAST_INTERVAL);
                            iv.tick().await;
                            // Rebroadcast up to 60 times until aborted on confirmation.
                            for _ in 0..60 {
                                iv.tick().await;
                                if !crate::tpu_sender::send_wire(&s, w.clone()).await {
                                    break;
                                }
                            }
                        });
                        AbortOnDrop(Some(handle))
                    } else {
                        AbortOnDrop(None)
                    };

                    if let Some(mut watch) = watch {
                        if let Some(outcome) = watch.ready() {
                            self.tpu.record_tpu_landed(send_time.elapsed().as_millis() as u64);
                            return kora_outcome(sig, outcome);
                        }
                        if initial_ok {
                            // Alpenglow-paced confirmation checks at 200ms and 380ms in case WS
                            // signatureNotification lags a slot behind HTTP state.
                            for checkpoint_ms in [200u64, 380u64] {
                                let target = Duration::from_millis(checkpoint_ms)
                                    .saturating_sub(send_time.elapsed());
                                if !target.is_zero() {
                                    tokio::select! {
                                        outcome = watch.wait_for(target) => {
                                            if let Some(outcome) = outcome {
                                                self.tpu.record_tpu_landed(send_time.elapsed().as_millis() as u64);
                                                return kora_outcome(sig, outcome);
                                            }
                                        }
                                        err_msg = recv_rpc_err(&mut rpc_err_rx) => {
                                            return Err(KoraError::RpcError(err_msg));
                                        }
                                    }
                                }
                                if let Some(outcome) = known_outcome(rpc, sig, commitment).await {
                                    self.tpu.record_tpu_landed(send_time.elapsed().as_millis() as u64);
                                    return kora_outcome(sig, outcome);
                                }
                            }
                            let remaining = crate::tpu_sender::TPU_RPC_FALLBACK_AFTER
                                .saturating_sub(send_time.elapsed());
                            if !remaining.is_zero() {
                                tokio::select! {
                                    outcome = watch.wait_for(remaining) => {
                                        if let Some(outcome) = outcome {
                                            self.tpu.record_tpu_landed(send_time.elapsed().as_millis() as u64);
                                            return kora_outcome(sig, outcome);
                                        }
                                    }
                                    err_msg = recv_rpc_err(&mut rpc_err_rx) => {
                                        return Err(KoraError::RpcError(err_msg));
                                    }
                                }
                            }
                        } else {
                            let tpu_heal = self.tpu.clone();
                            let h = http_url.clone();
                            let w = ws_url.clone();
                            tokio::spawn(async move {
                                tpu_heal.reset_if_broken(&h, &w).await;
                            });
                        }
                        // 2.5s safety-net fallback to RPC sendTransaction if not confirmed yet.
                        self.tpu.record_rpc_fallback();
                        let sent = rpc.send_transaction_with_config(transaction, cfg).await;
                        if let Err(e) = &sent {
                            if let Some(cause) = e.get_transaction_error() {
                                if cause != solana_sdk::transaction::TransactionError::AlreadyProcessed {
                                    return Err(KoraError::RpcError(format!(
                                        "Transaction {sig} rejected: {cause}"
                                    )));
                                }
                            }
                        }
                        if let Some(outcome) = known_outcome(rpc, sig, commitment).await {
                            self.tpu.record_rpc_fallback_landed(send_time.elapsed().as_millis() as u64);
                            return kora_outcome(sig, outcome);
                        }
                        if let Some(outcome) = watch.wait_for(Duration::from_secs(22)).await {
                            self.tpu.record_rpc_fallback_landed(send_time.elapsed().as_millis() as u64);
                            return kora_outcome(sig, outcome);
                        }
                    } else {
                        // WS watch unavailable: wait briefly for TPU then fire RPC fallback and poll.
                        if initial_ok {
                            tokio::time::sleep(crate::tpu_sender::TPU_RPC_FALLBACK_AFTER).await;
                            if let Some(outcome) = known_outcome(rpc, sig, commitment).await {
                                self.tpu.record_tpu_landed(send_time.elapsed().as_millis() as u64);
                                return kora_outcome(sig, outcome);
                            }
                        }
                        self.tpu.record_rpc_fallback();
                        let _ = rpc.send_transaction_with_config(transaction, cfg).await;
                    }
                    for delay in [0, 1, 2, 4, 8] {
                        tokio::time::sleep(Duration::from_secs(delay)).await;
                        if let Some(outcome) = known_outcome(rpc, sig, commitment).await {
                            self.tpu.record_rpc_fallback_landed(send_time.elapsed().as_millis() as u64);
                            return kora_outcome(sig, outcome);
                        }
                    }
                    let expired = tokio::time::timeout(
                        Duration::from_secs(3),
                        rpc.is_blockhash_valid(transaction.message.recent_blockhash(), commitment),
                    )
                    .await
                    .ok()
                    .and_then(|r| r.ok())
                    == Some(false);
                    return Err(KoraError::RpcError(if expired {
                        format!("Transaction {sig} expired before confirmation")
                    } else {
                        format!("Transaction {sig} confirmation timed out")
                    }));
                }
            }
        }

        let (watch, (sent, send_time)) = tokio::join!(self.watch(sig, commitment), async {
            (
                rpc.send_transaction_with_config(transaction, cfg).await,
                Instant::now(),
            )
        });
        if let Err(e) = &sent {
            if let Some(cause) = e.get_transaction_error() {
                if cause != solana_sdk::transaction::TransactionError::AlreadyProcessed {
                    return Err(KoraError::RpcError(format!(
                        "Transaction {sig} rejected: {cause}"
                    )));
                }
            }
        }
        if let Some(mut watch) = watch {
            if let Some(outcome) = watch.ready() {
                self.tpu.record_rpc_only_landed(send_time.elapsed().as_millis() as u64);
                return kora_outcome(sig, outcome);
            }
            if watch.acknowledged_after(send_time) || sent.is_err() {
                if let Some(outcome) = known_outcome(rpc, sig, commitment).await {
                    self.tpu.record_rpc_only_landed(send_time.elapsed().as_millis() as u64);
                    return kora_outcome(sig, outcome);
                }
            }
            if let Some(outcome) = watch.wait(Duration::from_secs(25)).await {
                self.tpu.record_rpc_only_landed(send_time.elapsed().as_millis() as u64);
                return kora_outcome(sig, outcome);
            }
        }
        // Only a missing/disconnected push reaches the bounded read-only recovery path.
        for delay in [0, 1, 2, 4, 8] {
            tokio::time::sleep(Duration::from_secs(delay)).await;
            if let Some(outcome) = known_outcome(rpc, sig, commitment).await {
                self.tpu.record_rpc_only_landed(send_time.elapsed().as_millis() as u64);
                return kora_outcome(sig, outcome);
            }
        }
        let expired = tokio::time::timeout(
            Duration::from_secs(3),
            rpc.is_blockhash_valid(
                transaction.message.recent_blockhash(),
                CommitmentConfig::finalized(),
            ),
        )
        .await;
        if matches!(expired, Ok(Ok(false))) {
            let signatures = [sig];
            if let Ok(Ok(history)) = tokio::time::timeout(
                Duration::from_secs(3),
                rpc.get_signature_statuses_with_history(&signatures),
            )
            .await
            {
                match history.value.as_slice() {
                    [None] => {
                        return Err(KoraError::RpcError(format!(
                            "Transaction {sig} expired without confirmation"
                        )))
                    }
                    [Some(status)] if status.satisfies_commitment(commitment) => {
                        return kora_outcome(
                            sig,
                            match &status.err {
                                Some(cause) => SignatureOutcome::Failed(cause.to_string()),
                                None => SignatureOutcome::Landed,
                            },
                        );
                    }
                    _ => {}
                }
            }
        }
        Err(KoraError::RpcError(format!(
            "Confirmation unavailable for transaction {sig}; check its receipt."
        )))
    }
}

#[cfg(test)]
pub(crate) fn offline_fixture() -> WsTransactionConfirmer {
    WsTransactionConfirmer::new(WsTarget::Custom {
        ws_url: "ws://127.0.0.1:0/".into(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use solana_rpc_client::{
        api::{client_error::Result as RpcResult, request::RpcRequest},
        rpc_sender::{RpcSender, RpcTransportStats},
    };
    use solana_sdk::{
        hash::Hash,
        message::{Message as SolMessage, VersionedMessage},
        signature::Keypair,
        signer::Signer,
    };
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct CountingSender {
        send_calls: Arc<AtomicUsize>,
        status_calls: Arc<AtomicUsize>,
        blockhash_calls: Arc<AtomicUsize>,
        sig: String,
    }

    #[async_trait]
    impl RpcSender for CountingSender {
        async fn send(&self, request: RpcRequest, _params: Value) -> RpcResult<Value> {
            match request {
                RpcRequest::SendTransaction => {
                    self.send_calls.fetch_add(1, Ordering::SeqCst);
                    tokio::time::sleep(Duration::from_millis(30)).await;
                    Ok(json!(self.sig))
                }
                RpcRequest::GetSignatureStatuses => {
                    self.status_calls.fetch_add(1, Ordering::SeqCst);
                    Ok(json!({
                        "context": { "slot": 1 },
                        "value": [{
                            "slot": 1,
                            "confirmations": null,
                            "status": { "Ok": null },
                            "err": null,
                            "confirmationStatus": "confirmed"
                        }]
                    }))
                }
                RpcRequest::IsBlockhashValid => {
                    self.blockhash_calls.fetch_add(1, Ordering::SeqCst);
                    Ok(json!({ "context": { "slot": 1 }, "value": true }))
                }
                _ => Ok(Value::Null),
            }
        }
        fn get_transport_stats(&self) -> RpcTransportStats {
            RpcTransportStats::default()
        }
        fn url(&self) -> String {
            "http://127.0.0.1:0".to_string()
        }
    }

    #[test]
    fn derive_ws_url_converts_schemes() {
        assert_eq!(
            derive_ws_url("https://rpc.example.com/v1").unwrap(),
            "wss://rpc.example.com/v1"
        );
        assert_eq!(
            derive_ws_url("http://127.0.0.1:8899").unwrap(),
            "ws://127.0.0.1:8899/"
        );
    }

    #[tokio::test]
    async fn ws_confirmer_confirms_via_push_with_zero_polling_and_reuses_socket() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let connections = Arc::new(AtomicUsize::new(0));
        let conn_clone = connections.clone();

        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                conn_clone.fetch_add(1, Ordering::SeqCst);
                tokio::spawn(async move {
                    let ws = tokio_tungstenite::accept_async(stream).await.unwrap();
                    let (mut sink, mut src) = ws.split();
                    let mut next_sub = 100u64;
                    while let Some(Ok(Message::Text(text))) = src.next().await {
                        let req: Value = serde_json::from_str(&text).unwrap();
                        if req["method"] == "signatureSubscribe" {
                            let id = req["id"].as_u64().unwrap();
                            let sub_id = next_sub;
                            next_sub += 1;
                            let ack = json!({"jsonrpc":"2.0","result":sub_id,"id":id}).to_string();
                            sink.send(Message::Text(ack.into())).await.unwrap();
                            tokio::time::sleep(Duration::from_millis(40)).await;
                            let notif = json!({
                                "jsonrpc": "2.0",
                                "method": "signatureNotification",
                                "params": {
                                    "result": { "context": { "slot": 42 }, "value": { "err": null } },
                                    "subscription": sub_id
                                }
                            })
                            .to_string();
                            sink.send(Message::Text(notif.into())).await.unwrap();
                        }
                    }
                });
            }
        });

        let confirmer = WsTransactionConfirmer::new(WsTarget::Custom {
            ws_url: format!("ws://{addr}"),
        });

        for _ in 0..2 {
            let kp = Keypair::new();
            let msg = SolMessage::new_with_blockhash(&[], Some(&kp.pubkey()), &Hash::new_unique());
            let tx = VersionedTransaction::try_new(VersionedMessage::Legacy(msg), &[&kp]).unwrap();
            let sig = tx.signatures[0].to_string();
            let send_calls = Arc::new(AtomicUsize::new(0));
            let status_calls = Arc::new(AtomicUsize::new(0));
            let bh_calls = Arc::new(AtomicUsize::new(0));
            let rpc = Arc::new(RpcClient::new_sender(
                CountingSender {
                    send_calls: send_calls.clone(),
                    status_calls: status_calls.clone(),
                    blockhash_calls: bh_calls.clone(),
                    sig: sig.clone(),
                },
                solana_rpc_client::rpc_client::RpcClientConfig::with_commitment(
                    CommitmentConfig::confirmed(),
                ),
            ));

            let confirmed = confirmer.send_and_confirm(&rpc, &tx).await.unwrap();
            assert_eq!(confirmed, sig);
            assert_eq!(send_calls.load(Ordering::SeqCst), 1);
            assert_eq!(status_calls.load(Ordering::SeqCst), 0);
            assert_eq!(bh_calls.load(Ordering::SeqCst), 0);
        }
        assert_eq!(connections.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn recv_rpc_err_survives_multiple_selects_after_clean_sender_drop() {
        let (tx, rx) = oneshot::channel::<String>();
        let mut opt_rx = Some(rx);
        drop(tx);
        // Polling across multiple select rounds must never panic with "called after complete".
        for _ in 0..3 {
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_millis(5)) => {}
                msg = recv_rpc_err(&mut opt_rx) => panic!("unexpected error: {msg}"),
            }
        }
        assert!(opt_rx.is_none());

        let (tx2, rx2) = oneshot::channel::<String>();
        let mut opt_rx2 = Some(rx2);
        tx2.send("Transaction rejected".into()).unwrap();
        assert_eq!(recv_rpc_err(&mut opt_rx2).await, "Transaction rejected");
        assert!(opt_rx2.is_none());
    }
}

#[cfg(test)]
pub(crate) mod receipt_tests;
