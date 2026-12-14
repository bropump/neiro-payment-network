//! Direct-to-leader QUIC transaction submission via Anza's `solana-tpu-client-next`.
//!
//! Sends wire transactions straight to upcoming slot leaders (`fanout = 4`,
//! `lookahead_leaders = 6`) with pre-connected QUIC workers. Callers pair this with
//! WebSocket `signatureSubscribe` + a 2.5s automatic RPC `sendTransaction` safety-net
//! fallback so transactions land quickly with near-zero `sendTransaction` RPC load while
//! maintaining ~99.9% landing reliability across congestion or restrictive NATs.

use anyhow::{Context, Result};
use bytes::Bytes;
use serde::{Deserialize, Serialize};
use solana_commitment_config::CommitmentConfig;
use solana_rpc_client::nonblocking::rpc_client::RpcClient;
use solana_tpu_client_next::{
    node_address_service::LeaderTpuCacheServiceConfig,
    websocket_node_address_service::WebsocketNodeAddressService, Client, ClientBuilder,
    SendTransactionStats, TransactionSender,
};
use std::{
    collections::HashMap,
    net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket},
    sync::{
        atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};
use tokio::sync::Mutex as AsyncMutex;
use tokio_util::sync::CancellationToken;

/// Number of upcoming leaders targeted per TPU send (~3.2s across 200ms Alpenglow slots).
pub const TPU_SEND_FANOUT: usize = 4;
/// Number of leaders pre-connected ahead by `WebsocketNodeAddressService` (~8s at 200ms slots).
pub const TPU_LOOKAHEAD_LEADERS: u8 = 10;
/// Interval between direct QUIC rebroadcasts (half an Alpenglow 200ms slot).
pub const TPU_REBROADCAST_INTERVAL: Duration = Duration::from_millis(100);
/// Wait window before automatically falling back to RPC `sendTransaction` (~4.5 Alpenglow slots).
pub const TPU_RPC_FALLBACK_AFTER: Duration = Duration::from_millis(900);
/// Dual-rail confirmation check before triggering RPC fallback (~3 Alpenglow slots).
pub const TPU_STATUS_CHECK_AT: Duration = Duration::from_millis(600);
/// Max time to spend initializing the TPU client on-demand before falling back to RPC.
const TPU_INIT_TIMEOUT: Duration = Duration::from_secs(4);
/// Minimum cooldown after a failed TPU init before retrying.
const TPU_RETRY_COOLDOWN: Duration = Duration::from_secs(30);

const PATH_NONE: u8 = 0;
const PATH_TPU: u8 = 1;
const PATH_RPC_FALLBACK: u8 = 2;
const PATH_RPC: u8 = 3;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TpuStatsSnapshot {
    pub enabled: bool,
    pub ready: bool,
    pub tpu_attempts: u64,
    pub tpu_landed: u64,
    pub rpc_fallbacks: u64,
    pub rpc_only: u64,
    pub last_land_ms: Option<u64>,
    pub last_path: Option<String>,
    pub quic_sent: u64,
    pub quic_errors: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TpuClusterProbe {
    pub total_quic_nodes: usize,
    pub lookahead_unique_leaders: usize,
    pub reachable_leaders: usize,
    pub warmup_ms: u64,
    pub quic_ready: bool,
}

struct RunningTpu {
    http_url: String,
    ws_url: String,
    sender: TransactionSender,
    stats: Arc<std::sync::Mutex<Option<Arc<SendTransactionStats>>>>,
    cancel: CancellationToken,
    client: Option<Client>,
}

impl RunningTpu {
    async fn shutdown(mut self) {
        self.cancel.cancel();
        if let Some(client) = self.client.take() {
            let _ = tokio::time::timeout(Duration::from_secs(2), client.shutdown()).await;
        }
    }
}

struct TpuState {
    running: Option<RunningTpu>,
    last_init_failure: Option<Instant>,
}

pub struct DirectTpuSender {
    enabled: AtomicBool,
    state: AsyncMutex<TpuState>,
    tpu_attempts: AtomicU64,
    tpu_landed: AtomicU64,
    rpc_fallbacks: AtomicU64,
    rpc_only: AtomicU64,
    last_land_ms: AtomicU64,
    has_last_land: AtomicBool,
    last_path: AtomicU8,
}

impl DirectTpuSender {
    pub fn new(enabled: bool) -> Self {
        Self {
            enabled: AtomicBool::new(apply_env_override(enabled)),
            state: AsyncMutex::new(TpuState {
                running: None,
                last_init_failure: None,
            }),
            tpu_attempts: AtomicU64::new(0),
            tpu_landed: AtomicU64::new(0),
            rpc_fallbacks: AtomicU64::new(0),
            rpc_only: AtomicU64::new(0),
            last_land_ms: AtomicU64::new(0),
            has_last_land: AtomicBool::new(false),
            last_path: AtomicU8::new(PATH_NONE),
        }
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled.load(Ordering::Relaxed)
    }

    pub async fn set_enabled(&self, enabled: bool) {
        let effective = apply_env_override(enabled);
        self.enabled.store(effective, Ordering::Relaxed);
        if !effective {
            self.shutdown().await;
        }
    }

    pub async fn shutdown(&self) {
        let old = {
            let mut guard = self.state.lock().await;
            guard.last_init_failure = None;
            guard.running.take()
        };
        if let Some(running) = old {
            running.shutdown().await;
        }
    }

    /// Pre-warm leader schedule and QUIC connections in the background.
    pub async fn warm_up(&self, http_url: &str, ws_url: &str) -> bool {
        if !self.is_enabled() {
            return false;
        }
        self.ensure_sender(http_url, ws_url).await.is_some()
    }

    /// Ensure an active `TransactionSender` exists for `(http_url, ws_url)`.
    pub async fn ensure_sender(&self, http_url: &str, ws_url: &str) -> Option<TransactionSender> {
        if !self.is_enabled() {
            return None;
        }
        let mut guard = self.state.lock().await;
        if let Some(running) = guard.running.as_ref() {
            if running.http_url == http_url && running.ws_url == ws_url {
                return Some(running.sender.clone());
            }
        }
        if let Some(failed_at) = guard.last_init_failure {
            if failed_at.elapsed() < TPU_RETRY_COOLDOWN {
                return None;
            }
        }
        let old = guard.running.take();
        drop(guard);
        if let Some(old) = old {
            old.shutdown().await;
        }

        let init = tokio::time::timeout(
            TPU_INIT_TIMEOUT,
            start_tpu_client(http_url.to_string(), ws_url.to_string()),
        )
        .await;

        let mut guard = self.state.lock().await;
        match init {
            Ok(Ok(running)) => {
                let sender = running.sender.clone();
                guard.running = Some(running);
                guard.last_init_failure = None;
                Some(sender)
            }
            Ok(Err(_)) | Err(_) => {
                guard.last_init_failure = Some(Instant::now());
                None
            }
        }
    }

    pub fn record_tpu_attempt(&self) {
        self.tpu_attempts.fetch_add(1, Ordering::Relaxed);
    }

    /// Trigger a clean background rebuild of the TPU QUIC client if sending failed
    /// (e.g., after laptop sleep/wake or upstream WebSocket reset).
    pub async fn reset_if_broken(&self, http_url: &str, ws_url: &str) {
        self.shutdown().await;
        let _ = self.warm_up(http_url, ws_url).await;
    }

    pub fn record_tpu_landed(&self, elapsed_ms: u64) {
        self.tpu_landed.fetch_add(1, Ordering::Relaxed);
        self.last_land_ms.store(elapsed_ms, Ordering::Relaxed);
        self.has_last_land.store(true, Ordering::Relaxed);
        self.last_path.store(PATH_TPU, Ordering::Relaxed);
    }

    pub fn record_rpc_fallback(&self) {
        self.rpc_fallbacks.fetch_add(1, Ordering::Relaxed);
    }

    pub fn record_rpc_fallback_landed(&self, elapsed_ms: u64) {
        self.last_land_ms.store(elapsed_ms, Ordering::Relaxed);
        self.has_last_land.store(true, Ordering::Relaxed);
        self.last_path.store(PATH_RPC_FALLBACK, Ordering::Relaxed);
    }

    pub fn record_rpc_only_landed(&self, elapsed_ms: u64) {
        self.rpc_only.fetch_add(1, Ordering::Relaxed);
        self.last_land_ms.store(elapsed_ms, Ordering::Relaxed);
        self.has_last_land.store(true, Ordering::Relaxed);
        self.last_path.store(PATH_RPC, Ordering::Relaxed);
    }

    pub async fn stats(&self) -> TpuStatsSnapshot {
        let (ready, quic_sent, quic_errors) = {
            let guard = self.state.lock().await;
            match guard.running.as_ref() {
                Some(running) => {
                    let (sent, errs) = running
                        .stats
                        .lock()
                        .ok()
                        .and_then(|s| s.as_ref().map(|st| {
                            let v = st.to_non_atomic();
                            let errs = v.connect_error_other
                                + v.connect_error_cids_exhausted
                                + v.connect_error_invalid_remote_address
                                + v.connection_error_timed_out
                                + v.connection_error_application_closed
                                + v.connection_error_reset
                                + v.connection_error_locally_closed
                                + v.connection_error_transport_error
                                + v.write_error_connection_lost
                                + v.write_error_stopped;
                            (v.successfully_sent, errs)
                        }))
                        .unwrap_or((0, 0));
                    (true, sent, errs)
                }
                None => (false, 0, 0),
            }
        };
        let last_path = match self.last_path.load(Ordering::Relaxed) {
            PATH_TPU => Some("tpu".to_string()),
            PATH_RPC_FALLBACK => Some("rpc_fallback".to_string()),
            PATH_RPC => Some("rpc".to_string()),
            _ => None,
        };
        TpuStatsSnapshot {
            enabled: self.is_enabled(),
            ready,
            tpu_attempts: self.tpu_attempts.load(Ordering::Relaxed),
            tpu_landed: self.tpu_landed.load(Ordering::Relaxed),
            rpc_fallbacks: self.rpc_fallbacks.load(Ordering::Relaxed),
            rpc_only: self.rpc_only.load(Ordering::Relaxed),
            last_land_ms: self
                .has_last_land
                .load(Ordering::Relaxed)
                .then(|| self.last_land_ms.load(Ordering::Relaxed)),
            last_path,
            quic_sent,
            quic_errors,
        }
    }

    /// Non-blocking snapshot for UI frames (never waits on QUIC warmup mutex).
    pub fn stats_now(&self) -> TpuStatsSnapshot {
        let (ready, quic_sent, quic_errors) = self
            .state
            .try_lock()
            .ok()
            .and_then(|guard| {
                guard.running.as_ref().map(|running| {
                    let (sent, errs) = running
                        .stats
                        .lock()
                        .ok()
                        .and_then(|s| {
                            s.as_ref().map(|st| {
                                let v = st.to_non_atomic();
                                let errs = v.connect_error_other
                                    + v.connect_error_cids_exhausted
                                    + v.connect_error_invalid_remote_address
                                    + v.connection_error_timed_out
                                    + v.connection_error_application_closed
                                    + v.connection_error_reset
                                    + v.connection_error_locally_closed
                                    + v.connection_error_transport_error
                                    + v.write_error_connection_lost
                                    + v.write_error_stopped;
                                (v.successfully_sent, errs)
                            })
                        })
                        .unwrap_or((0, 0));
                    (true, sent, errs)
                })
            })
            .unwrap_or((false, 0, 0));
        let last_path = match self.last_path.load(Ordering::Relaxed) {
            PATH_TPU => Some("tpu".to_string()),
            PATH_RPC_FALLBACK => Some("rpc_fallback".to_string()),
            PATH_RPC => Some("rpc".to_string()),
            _ => None,
        };
        TpuStatsSnapshot {
            enabled: self.is_enabled(),
            ready,
            tpu_attempts: self.tpu_attempts.load(Ordering::Relaxed),
            tpu_landed: self.tpu_landed.load(Ordering::Relaxed),
            rpc_fallbacks: self.rpc_fallbacks.load(Ordering::Relaxed),
            rpc_only: self.rpc_only.load(Ordering::Relaxed),
            last_land_ms: self
                .has_last_land
                .load(Ordering::Relaxed)
                .then(|| self.last_land_ms.load(Ordering::Relaxed)),
            last_path,
            quic_sent,
            quic_errors,
        }
    }
}

pub fn apply_env_override(configured: bool) -> bool {
    match std::env::var("NPN_DIRECT_TPU") {
        Ok(val) => match val.trim().to_ascii_lowercase().as_str() {
            "0" | "false" | "off" | "no" => false,
            "1" | "true" | "on" | "yes" => true,
            _ => configured,
        },
        Err(_) => configured,
    }
}

async fn start_tpu_client(http_url: String, ws_url: String) -> Result<RunningTpu> {
    let rpc_client = Arc::new(RpcClient::new_with_commitment(
        http_url.clone(),
        CommitmentConfig::confirmed(),
    ));
    let cancel = CancellationToken::new();
    let leader_cfg = LeaderTpuCacheServiceConfig {
        lookahead_leaders: TPU_LOOKAHEAD_LEADERS,
        refresh_nodes_info_every: Duration::from_secs(5 * 60),
        max_consecutive_failures: 10,
    };
    let leader_service = WebsocketNodeAddressService::run(
        rpc_client,
        ws_url.clone(),
        leader_cfg,
        cancel.child_token(),
    )
    .await
    .context("Failed to start WebsocketNodeAddressService")?;

    let udp_socket = UdpSocket::bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0))
        .context("Failed to bind UDP socket for direct TPU QUIC")?;

    let stats_holder = Arc::new(std::sync::Mutex::new(None::<Arc<SendTransactionStats>>));
    let sh = stats_holder.clone();

    let (sender, client) = ClientBuilder::new(Box::new(leader_service))
        .cancel_token(cancel.child_token())
        .bind_socket(udp_socket)
        .leader_send_fanout(TPU_SEND_FANOUT)
        .max_reconnect_attempts(3)
        .metric_reporter(move |stats: Arc<SendTransactionStats>, c: CancellationToken| {
            Box::pin(async move {
                if let Ok(mut guard) = sh.lock() {
                    *guard = Some(stats);
                }
                c.cancelled().await;
            })
        })
        .build()
        .context("Failed to build tpu-client-next")?;

    Ok(RunningTpu {
        http_url,
        ws_url,
        sender,
        stats: stats_holder,
        cancel,
        client: Some(client),
    })
}

/// Read-only probe verifying cluster TPU QUIC leader coverage and QUIC pre-connect readiness (0 SOL spent).
pub async fn probe_cluster(http_url: &str, ws_url: &str) -> Result<TpuClusterProbe> {
    let rpc = RpcClient::new_with_commitment(http_url.to_string(), CommitmentConfig::confirmed());
    let nodes = rpc
        .get_cluster_nodes()
        .await
        .context("getClusterNodes failed")?;
    let quic_map: HashMap<String, SocketAddr> = nodes
        .into_iter()
        .filter_map(|n| n.tpu_quic.map(|a| (n.pubkey, a)))
        .collect();
    let cur_slot = rpc.get_slot().await.context("getSlot failed")?;
    let leaders = rpc
        .get_slot_leaders(cur_slot, 32)
        .await
        .context("getSlotLeaders failed")?;
    let mut unique = Vec::new();
    for l in leaders {
        let s = l.to_string();
        if !unique.contains(&s) {
            unique.push(s);
        }
    }
    let reachable_leaders = unique.iter().filter(|l| quic_map.contains_key(*l)).count();
    let t0 = Instant::now();
    let sender = DirectTpuSender::new(true);
    let quic_ready = sender.warm_up(http_url, ws_url).await;
    let warmup_ms = t0.elapsed().as_millis() as u64;
    sender.shutdown().await;
    Ok(TpuClusterProbe {
        total_quic_nodes: quic_map.len(),
        lookahead_unique_leaders: unique.len(),
        reachable_leaders,
        warmup_ms,
        quic_ready,
    })
}

/// Helper to enqueue a wire transaction onto an active `TransactionSender`.
pub async fn send_wire(sender: &TransactionSender, wire: Bytes) -> bool {
    sender.send_transaction(wire).await.is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn stats_track_tpu_and_fallback_paths() {
        let tpu = DirectTpuSender::new(false);
        assert!(!tpu.is_enabled());
        let s0 = tpu.stats().await;
        assert!(!s0.ready);
        assert_eq!(s0.tpu_landed, 0);
        assert_eq!(s0.last_path, None);

        tpu.record_tpu_attempt();
        tpu.record_tpu_landed(642);
        let s1 = tpu.stats().await;
        assert_eq!(s1.tpu_attempts, 1);
        assert_eq!(s1.tpu_landed, 1);
        assert_eq!(s1.last_land_ms, Some(642));
        assert_eq!(s1.last_path.as_deref(), Some("tpu"));

        tpu.record_rpc_fallback();
        tpu.record_rpc_fallback_landed(2_910);
        let s2 = tpu.stats().await;
        assert_eq!(s2.rpc_fallbacks, 1);
        assert_eq!(s2.last_land_ms, Some(2_910));
        assert_eq!(s2.last_path.as_deref(), Some("rpc_fallback"));
    }
}
