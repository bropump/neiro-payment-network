mod payment_receipts;
use payment_receipts::PaymentReceipts;
use crate::account_feed::{Event as AccountEvent, Feed as AccountFeed, TrackedAccounts};
use crate::{
    activity::{ActivityItem, ActivityKind, ActivityStore},
    config::{
        data_dir, OperatorConfig, PricingConfig,
    },
    rpc::CachingRpcSender,
    register::{fetch_on_chain_state, listing_quote, publish_listing, ListingQuote, spl_record_address, test_rpc_endpoint, RpcProbeResult},
    hosting::OperatorTransport,
    relay::{RelayRuntime, RelaySignal},
    wallet::OperatorWallet,
    ws_confirm::{derive_ws_url, WsTarget, WsTransactionConfirmer},
};
use anyhow::{anyhow, Context, Result};
use async_trait::async_trait;
use kora_lib::{
    rpc_server::{run_rpc_server, KoraRpc},
    state::{init_config, init_signer_pool},
    transaction::set_transaction_confirmer,
    CacheUtil,
};
use serde::{Deserialize, Serialize};
#[cfg(test)]
use serde_json::json;
#[cfg(test)]
use crate::config::NEIRO_MINT;
use solana_commitment_config::CommitmentConfig;
use solana_keychain::{SignerError, SolanaSigner};
use solana_rpc_client::api::client_error::reqwest as rpc_http;
use solana_rpc_client::{
    http_sender::HttpSender, nonblocking::rpc_client::RpcClient, rpc_client::RpcClientConfig,
};
use solana_sdk::{
    pubkey::Pubkey,
    signature::{Keypair, Signature, Signer},
};
use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex, Once,
    },
    time::{Duration, Instant},
};
use tokio::sync::{broadcast, mpsc};

static RUSTLS_INIT: Once = Once::new();

pub fn ensure_rustls_crypto_provider() {
    RUSTLS_INIT.call_once(|| {
        #[allow(deprecated)]
        let _ = rustls::crypto::ring::default_provider().install_default();
    });
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EngineStatus {
    Starting,
    NeedsSol,
    ReadyToList,
    Connecting,
    Running,
    Reconnecting,
    Stopped,
    Error,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EngineSnapshot {
    #[serde(default)]
    pub privy_wallet: bool,
    #[serde(default)]
    pub gcp_wallet: bool,
    pub status: EngineStatus,
    pub pubkey: String,
    pub relay_url: String,
    pub node_id: String,
    pub rpc_url: String,
    pub price_feed: crate::PriceFeed,
    pub balances_known: bool,
    #[serde(default)]
    pub wallet_feed_offline: bool,
    pub listed_on_chain: bool,
    #[serde(default)]
    pub listing_exists: bool,
    #[serde(default)]
    pub listing_quote: Option<ListingQuote>,
    #[serde(default)]
    pub leave_quote: Option<crate::register::LeaveQuote>,
    pub sol_balance: f64,
    pub sol_lamports: u64,
    pub neiro_balance: f64,
    pub neiro_raw: u64,
    pub tips_served: u64,
    pub neiro_earned: f64,
    pub neiro_earned_raw: u64,
    #[serde(default)]
    pub fee_history: crate::activity::FeeHistoryStatus,
    pub median_latency_ms: u64,
    pub latency_history: Vec<u64>,
    pub recent_activity: Vec<ActivityItem>,
    pub uptime_secs: u64,
    pub has_backup: bool,
    #[serde(default)]
    pub direct_tpu: bool,
    #[serde(default)]
    pub tpu_stats: Option<crate::tpu_sender::TpuStatsSnapshot>,
    pub last_error: Option<String>,
}

#[derive(Debug, Clone)]
pub enum EngineEvent {
    Snapshot(EngineSnapshot),
    Activity(ActivityItem),
    RpcTested(RpcProbeResult),
    PriceResult {id:u64, changed:bool, result:Result<String,String>},
    HostingChanged(crate::HostingMode, String),
    HostingFailed(String),
    PolicySaved,
    WalletReceiptsChanged,
    RpcChanged(Box<OperatorConfig>),
    NetworkJoined { signature: String },
    Notice(String),
    Error(String),
    Stopped,
}

#[derive(Clone)]
pub enum EngineCommand {
    RefreshBalances,
    PublishReviewedListing(ListingQuote),
    LeaveNetwork(crate::register::LeaveQuote),
    UpdateRpc(String),
    Prices {id:u64, action:crate::prices::PriceRequest},
    UpdateHosting(crate::HostingMode, String),
    UseCustomRelay(crate::custom_relay::CheckedRelay),
    ReloadPolicy,
    UpdateSponsorship(crate::policy::SponsorshipPolicy),
    UpdatePolicy { pricing: PricingConfig, cap: u64, rate: u64 },
    TestRpc(String),
    SetHasBackup(bool),
    Shutdown,
}

/// Handle to a running cross-platform NPN operator engine.
#[derive(Clone)]
pub struct EngineHandle {
    pub confirmer: Arc<WsTransactionConfirmer>,
    pub swap: crate::swap::SwapService,
    pub withdrawal: crate::withdrawal::WithdrawalService,
    node_key: Arc<Keypair>,
    state: Arc<Mutex<EngineSnapshot>>,
    started_at: Instant,
    events: broadcast::Sender<EngineEvent>,
    cmd_tx: mpsc::UnboundedSender<EngineCommand>,
    worker: Arc<tokio::sync::Mutex<Option<tokio::task::JoinHandle<()>>>>,
}

impl EngineHandle {
    /// Start the cross-platform NPN Kora operator engine (Kora HTTP + WebSocket confirmation +
    /// Relay / Direct HTTPS hosting + event-driven balance checks with 0 idle RPC polling).
    pub async fn start(config: OperatorConfig, wallet: OperatorWallet, node_key: Arc<Keypair>) -> Result<Self> {
        Self::start_with_signer(config, wallet.keypair().into(), node_key).await
    }

    pub async fn start_with_signer(mut config: OperatorConfig, wallet: crate::operator_signer::OperatorSigner, node_key: Arc<Keypair>) -> Result<Self> {
        ensure_rustls_crypto_provider();
        let node = node_key.pubkey();
        anyhow::ensure!(node != wallet.pubkey(), "Installation identity must be independent of the payment wallet");
        config.node_id = Some(node);
        let app_dir = match &config.data_dir_override {
            Some(dir) => dir.clone(),
            None => data_dir()?,
        };
        let policy_path = crate::policy::path()?;
        crate::policy::ensure_file(&policy_path, &config)?;
        let record = spl_record_address(&wallet.pubkey())?;
        let device_record = crate::register::node_record_address(&wallet.pubkey(), &node)?;
        let (mut kora_cfg, running_policy_version) = crate::policy::read_version(&policy_path, record)?;
        for address in [record, device_record] {
            let protected = &mut kora_cfg.validation.disallowed_accounts;
            if !protected.contains(&address.to_string()) {
                protected.push(address.to_string());
            }
        }
        crate::policy::sync_controls(&mut config, &kora_cfg)?;
        config.validate()?;
        let probe = test_rpc_endpoint(&config.effective_rpc_url()?).await;
        anyhow::ensure!(probe.ok, "Cannot start with this RPC. {} Run npn rpc to change it.", probe.detail);

        config.operator_price_oracle(&node_key)
            .context("Price feed unavailable. Use npn prices npn or npn prices jupiter to reconfigure.")?.use_for_operator();
        let payer = wallet.pubkey();
        #[cfg(target_os="macos")]
        let mac_lock=crate::mac_operator::same_wallet_dir(payer)?.map(|dir|crate::mac_operator::lock(&dir)).transpose()?;
        let operator_signer = wallet;
        let (activity_store, old_history) = ActivityStore::open_for_wallet(&app_dir, &payer)?;
        let relay_origin = config.normalized_relay_origin()?;
        let public_url = config.public_operator_url()?;

        let (rpc_client, ws_target) = build_rpc_stack(&config)?;
        let effective_rpc_url = config.effective_rpc_url()?;
        let direct_tpu_enabled = config.effective_direct_tpu();

        let confirmer = Arc::new(WsTransactionConfirmer::with_direct_tpu(
            ws_target.clone(),
            Some(effective_rpc_url),
            direct_tpu_enabled,
        ));
        set_transaction_confirmer(confirmer.clone());
        if direct_tpu_enabled {
            let warm_confirmer = confirmer.clone();
            tokio::spawn(async move {
                let _ = tokio::join!(warm_confirmer.warm_up_tpu(), warm_confirmer.warm_up_ws());
            });
        }

        // Discover every on-chain SPL Record account owned by this signer so shared-signer
        // sibling listings are always protected in `disallowed_accounts`.
        // When SPL Record is allowlisted, fail startup closed if enumeration fails after retries
        // so sibling listings can never be left unprotected.
        let mut signer_records = None;
        let mut last_scan_err = None;
        for attempt in 0..3 {
            match tokio::time::timeout(
                Duration::from_secs(5),
                crate::register::fetch_signer_record_accounts(&rpc_client, &payer),
            )
            .await
            {
                Ok(Ok(records)) => {
                    signer_records = Some(records);
                    break;
                }
                Ok(Err(e)) => last_scan_err = Some(e.to_string()),
                Err(_) => last_scan_err = Some("timed out".into()),
            }
            if attempt < 2 {
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
        }
        let spl_record_allowlisted = kora_cfg
            .validation
            .allowed_programs
            .as_slice()
            .iter()
            .any(|p| p == crate::config::SPL_RECORD_PROGRAM);
        match signer_records {
            Some(records) => {
                let protected = &mut kora_cfg.validation.disallowed_accounts;
                for address in records {
                    let addr = address.to_string();
                    if !protected.contains(&addr) {
                        protected.push(addr);
                    }
                }
            }
            None if spl_record_allowlisted => {
                anyhow::bail!(
                    "Could not enumerate SPL Record listings for this signer ({}) — refusing to start with SPL Record allowlisted without full listing protection",
                    last_scan_err.unwrap_or_else(|| "RPC error".into())
                );
            }
            None => {}
        }

        // Keep Kora's unauthenticated metrics HTTP port disabled unless explicitly opted in via env.
        if std::env::var_os("NPN_ENABLE_METRICS").as_deref() != Some(std::ffi::OsStr::new("1")) {
            kora_cfg.metrics.enabled = false;
            kora_cfg.metrics.fee_payer_balance.enabled = false;
        }

        let api_key = format!("{:032x}", rand::random::<u128>());
        kora_cfg.kora.auth.api_keys.get_or_insert_with(Vec::new).push(api_key.clone());
        let use_kora_cache = kora_cfg.kora.cache.enabled;
        init_config(kora_cfg)?;
        init_signer_pool(operator_signer.pool())?;
        (if use_kora_cache { CacheUtil::init(&rpc_client).await }
         else { CacheUtil::init_operator_prices(&rpc_client).await })
            .map_err(|e| anyhow!("Kora cache init failed: {e}"))?;
        let route=crate::rpc::OperatorRpcRoute(Arc::new(std::sync::RwLock::new(rpc_client.clone())));
        let withdrawal = crate::withdrawal::WithdrawalService::new(operator_signer.clone(), route.clone(), &app_dir);
        let swap = crate::swap::SwapService::new(operator_signer.clone(), route.clone(), &app_dir)?;
        let kora_client=RpcClient::new_sender(route.clone(),RpcClientConfig::with_commitment(CommitmentConfig::confirmed()));
        let kora_handles = run_rpc_server(KoraRpc::new(Arc::new(kora_client)), 0)
            .await
            .map_err(|e| anyhow!("Failed to bind local Kora server: {e}"))?;
        let local_kora_url = format!("http://127.0.0.1:{}", kora_handles.bound_port);

        let started_at = Instant::now();
        let initial_snapshot = EngineSnapshot {
            gcp_wallet: matches!(operator_signer,crate::operator_signer::OperatorSigner::GoogleCloud(_)),
            privy_wallet: matches!(operator_signer,crate::operator_signer::OperatorSigner::Privy(_)),
            status: EngineStatus::Starting,
            pubkey: payer.to_string(),
            relay_url: public_url.clone(),
            node_id: node.to_string(),
            rpc_url: config.rpc_display_url(),
            price_feed: config.price_feed,
            balances_known: false,
            wallet_feed_offline: false,
            listed_on_chain: false,
            listing_exists: false,
            listing_quote: None,
            leave_quote: None,
            sol_balance: 0.0,
            sol_lamports: 0,
            neiro_balance: 0.0,
            neiro_raw: 0,
            tips_served: activity_store.tips_served(),
            neiro_earned: activity_store.neiro_earned_raw() as f64 / 1e6,
            neiro_earned_raw: activity_store.neiro_earned_raw(),
            fee_history: if old_history.is_empty() {crate::activity::FeeHistoryStatus::Ready} else {crate::activity::FeeHistoryStatus::Checking},
            median_latency_ms: activity_store.median_latency_ms(),
            latency_history: activity_store.latency_history(),
            recent_activity: activity_store.recent(),
            uptime_secs: 0,
            has_backup: crate::wallet_directory::backup_status(&app_dir, payer, config.has_backup)?,
            direct_tpu: direct_tpu_enabled,
            tpu_stats: Some(confirmer.tpu_stats_now()),
            last_error: None,
        };

        let state = Arc::new(Mutex::new(initial_snapshot));
        let (events, _) = broadcast::channel(256);
        let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel::<EngineCommand>();
        let (signal_tx, mut signal_rx) = mpsc::unbounded_channel::<RelaySignal>();

        let kora_http = reqwest::Client::builder()
            .tcp_nodelay(true)
            .pool_max_idle_per_host(16)
            .pool_idle_timeout(Duration::from_secs(120))
            .timeout(Duration::from_secs(60))
            .build()?;

        let relay_rt = Arc::new(RelayRuntime {
            wallet: operator_signer.clone(),
            membership: Arc::downgrade(&state),
            node_key: node_key.clone(),
            relay_origin: tokio::sync::RwLock::new(relay_origin),
            registry_rpc: Arc::new(RpcClient::new_sender(route.clone(),RpcClientConfig::with_commitment(CommitmentConfig::finalized()))),
            direct_endpoint: tokio::sync::RwLock::new(None),
            local_kora_url,
            kora_api_key: api_key,
            kora_http,
            connected: AtomicBool::new(false),
            wake: tokio::sync::Notify::new(),
            shutdown: AtomicBool::new(false),
            signal_tx,
            sign_breaker: Default::default(),
            listing_cache: Default::default(),
        });

        let mut transport = OperatorTransport::default();
        transport.switch(&relay_rt, &config).await?;

        let state_bg = state.clone();
        let events_bg = events.clone();
        let confirmer_bg = confirmer.clone();
        let relay_bg = relay_rt.clone();

        let startup_swap = swap.clone();
        let startup_withdrawal = withdrawal.clone();
        let worker = tokio::spawn(async move {
            #[cfg(target_os="macos")]
            let _mac_lock=mac_lock;
            let mut active_config = config;
            let mut active_rpc = rpc_client;
            let mut store = activity_store;
            let mut history_jobs = tokio::task::JoinSet::new();
            if !old_history.is_empty() {
                let routed_rpc = relay_bg.registry_rpc.clone();
                history_jobs.spawn(old_history.run(payer, move |sig| {
                    let rpc = routed_rpc.clone();
                    async move { crate::register::payment_receipt(&rpc, &sig).await }
                }));
            }
            let mut relay_connected = false;
            let mut last_listed = false;
            let mut last_sol = 0u64;

            let keys = [payer, crate::register::neiro_ata(&payer), record, device_record];
            let mut accounts = TrackedAccounts::new(keys);
            let mut feed = AccountFeed::start(ws_target, keys);

            // Resume interrupted wallet transfers from their journals, including in headless mode.
            let mut wallet_recovery=tokio::task::JoinSet::new();
            if startup_swap.last_receipt().ok().flatten().is_some_and(|r| r.status == crate::swap::SwapStatus::Pending) {
                let confirmer=confirmer_bg.clone();
                wallet_recovery.spawn(async move {startup_swap.wait_receipt(&confirmer,true).await.is_ok_and(|r| r.is_some_and(|r| r.status != crate::swap::SwapStatus::Pending))});
            }
            if startup_withdrawal.last_receipt().ok().flatten().is_some_and(|r| r.status == crate::swap::SwapStatus::Pending) {
                let confirmer=confirmer_bg.clone();
                wallet_recovery.spawn(async move {startup_withdrawal.wait_receipt(&confirmer,true).await.is_ok_and(|r| r.is_some_and(|r| r.status != crate::swap::SwapStatus::Pending))});
            }
            let mut payment_receipts=PaymentReceipts::default();
            for item in store.pending() { payment_receipts.enqueue(item,true); }
            let mut heartbeat_tick = tokio::time::interval(Duration::from_secs(300));
            heartbeat_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            let heartbeat_http = reqwest::Client::builder()
                .timeout(Duration::from_secs(5))
                .build()
                .ok();
            // Opt-in signed node heartbeats (disabled by default so home operators never leak IP to external routers).
            let heartbeat_urls: Vec<String> = std::env::var("NPN_HEARTBEAT_URLS")
                .ok()
                .map(|raw| {
                    raw.split(',')
                        .map(str::trim)
                        .filter(|u| u.starts_with("https://"))
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default();
            loop {
                payment_receipts.start(&active_rpc,payer,&confirmer_bg);
                tokio::select! {
                    _ = heartbeat_tick.tick() => {
                        let should_ping = {
                            let g = state_bg.lock().unwrap();
                            g.listed_on_chain && g.status == EngineStatus::Running
                        };
                        if should_ping {
                            if let Some(http) = heartbeat_http.clone() {
                                let urls = heartbeat_urls.clone();
                                let node_key = relay_bg.node_key.clone();
                                tokio::spawn(async move {
                                    use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
                                    let ts = std::time::SystemTime::now()
                                        .duration_since(std::time::UNIX_EPOCH)
                                        .map(|d| d.as_millis() as u64)
                                        .unwrap_or(0);
                                    let payer_s = payer.to_string();
                                    let node_s = node_key.pubkey().to_string();
                                    let msg = format!("npn-heartbeat-v1:{payer_s}:{node_s}:{ts}");
                                    let sig = B64.encode(node_key.sign_message(msg.as_bytes()).as_ref());
                                    let payload = serde_json::json!({
                                        "payer": payer_s,
                                        "nodeId": node_s,
                                        "ts": ts,
                                        "sig": sig,
                                    });
                                    for url in urls {
                                        let _ = http.post(&url).json(&payload).send().await;
                                    }
                                });
                            }
                        }
                    }
                    Some(completion) = history_jobs.join_next(), if !history_jobs.is_empty() => {
                        match completion {
                            Ok(Ok(report)) => {
                                for item in report.payments { store.apply_in_memory(item); }
                                let mut g = state_bg.lock().unwrap();
                                g.fee_history = if report.unresolved_confirmed > 0 { crate::activity::FeeHistoryStatus::Partial } else { crate::activity::FeeHistoryStatus::Ready };
                                g.tips_served = store.tips_served();
                                g.neiro_earned_raw = store.neiro_earned_raw();
                                g.neiro_earned = g.neiro_earned_raw as f64 / 1e6;
                                g.recent_activity = store.recent();
                                g.median_latency_ms = store.median_latency_ms();
                                g.latency_history = store.latency_history();
                                let _ = events_bg.send(EngineEvent::Snapshot(g.clone()));
                                if report.unresolved_confirmed > 0 {
                                    let _ = events_bg.send(EngineEvent::Notice(format!("{} older recorded payment(s) await finalized RPC history. Original records are saved.", report.unresolved_confirmed)));
                                }
                            }
                            _ => {
                                let mut g = state_bg.lock().unwrap();
                                g.fee_history = crate::activity::FeeHistoryStatus::Partial;
                                let _ = events_bg.send(EngineEvent::Snapshot(g.clone()));
                                let _ = events_bg.send(EngineEvent::Notice("Could not reconcile older activity. Original records are saved.".into()));
                            }
                        }
                    }
                    _ = tokio::time::sleep_until(accounts.retry_at.unwrap_or_else(tokio::time::Instant::now)), if accounts.retry_at.is_some() => {
                        refresh_and_publish(&mut accounts, AccountEvent::Reconcile, &active_rpc, &payer, &active_config,
                            &state_bg, &events_bg, started_at, relay_connected, &mut last_listed, &mut last_sol).await;
                    }
                    Some(change) = feed.events.recv() => {
                        refresh_and_publish(&mut accounts, change, &active_rpc, &payer, &active_config,
                            &state_bg, &events_bg, started_at, relay_connected, &mut last_listed, &mut last_sol).await;
                    }
                    done=wallet_recovery.join_next(), if !wallet_recovery.is_empty()=>{
                        if matches!(done,Some(Ok(true))) {let _=events_bg.send(EngineEvent::WalletReceiptsChanged);}
                    }
                    resolved=payment_receipts.next(), if payment_receipts.running()=>{
                        if let Some(item)=resolved {
                            if store.record(item).is_ok() {
                                let mut g=state_bg.lock().unwrap();
                                g.tips_served=store.tips_served();
                                g.neiro_earned_raw=store.neiro_earned_raw();
                                g.neiro_earned=g.neiro_earned_raw as f64/1e6;
                                g.recent_activity=store.recent();
                                let _=events_bg.send(EngineEvent::Snapshot(g.clone()));
                            }
                        }
                    }
                    maybe_sig = signal_rx.recv() => {
                        let Some(sig) = maybe_sig else { break; };
                        match sig {
                            RelaySignal::Connected => {
                                relay_connected = true;
                                update_status(&state_bg, &events_bg, started_at, relay_connected, last_listed, last_sol, None);
                            }
                            RelaySignal::Reconnecting(detail) => {
                                relay_connected = false;
                                update_status(&state_bg, &events_bg, started_at, relay_connected, last_listed, last_sol, Some(detail));
                            }
                            RelaySignal::Activity(item) => {
                                if store.record(item.clone()).is_ok() && item.kind == ActivityKind::Payment {
                                    if let Some(pending) = store.pending().find(|row| row.signature == item.signature) {
                                        payment_receipts.enqueue(pending, false);
                                    }
                                }
                                let snap = {
                                    let mut guard = state_bg.lock().unwrap();
                                    guard.tips_served = store.tips_served();
                                    guard.neiro_earned_raw = store.neiro_earned_raw();
                                    guard.neiro_earned = store.neiro_earned_raw() as f64 / 1e6;
                                    guard.median_latency_ms = store.median_latency_ms();
                                    guard.latency_history = store.latency_history();
                                    guard.recent_activity = store.recent();
                                    guard.uptime_secs = started_at.elapsed().as_secs();
                                    guard.clone()
                                };
                                let _ = events_bg.send(EngineEvent::Activity(item));
                                let _ = events_bg.send(EngineEvent::Snapshot(snap));
                            }
                        }
                    }
                    maybe_cmd = cmd_rx.recv() => {
                        let Some(cmd) = maybe_cmd else { break; };
                        match cmd {
                            EngineCommand::RefreshBalances => {
                                refresh_and_publish(&mut accounts, AccountEvent::Reconcile,
                                    &active_rpc,
                                    &payer,
                                    &active_config,
                                    &state_bg,
                                    &events_bg,
                                    started_at,
                                    relay_connected,
                                    &mut last_listed,
                                    &mut last_sol,
                                )
                                .await;
                            }
                            EngineCommand::PublishReviewedListing(q) => {
                                match publish_listing(&active_rpc, &operator_signer, &active_config, Some(q), &confirmer_bg).await {
                                    Ok(sig) => {
                                        if let Err(error) = transport.switch(&relay_bg, &active_config).await {
                                            let _ = events_bg.send(EngineEvent::Error(format!("Listed on mainnet. Could not start hosting: {error}")));
                                        }
                                        let _ = events_bg.send(EngineEvent::NetworkJoined { signature: sig });
                                        refresh_and_publish(&mut accounts, AccountEvent::Reconcile,
                                            &active_rpc,
                                            &payer,
                                            &active_config,
                                            &state_bg,
                                            &events_bg,
                                            started_at,
                                            relay_connected,
                                            &mut last_listed,
                                            &mut last_sol,
                                        )
                                        .await;
                                    }
                                    Err(e) => {
                                        let msg = e.to_string();
                                        set_error(&state_bg, &events_bg, started_at, msg.clone());
                                        let _ = events_bg.send(EngineEvent::Error(msg));
                                    }
                                }
                            }
                            EngineCommand::LeaveNetwork(quote) => {
                                match crate::register::remove_listing(&active_rpc, &operator_signer, &active_config, quote, &app_dir, &confirmer_bg).await {
                                    Ok(signature) => {
                                        transport.disconnect(&relay_bg).await;
                                        relay_connected = false;
                                        let _ = events_bg.send(EngineEvent::Notice(format!("Left the network. Rent returned to your wallet. Receipt {signature}")));
                                    }
                                    Err(error) => {
                                        let _ = events_bg.send(EngineEvent::Error(format!("Leave network: {error}")));
                                    }
                                }
                                refresh_and_publish(&mut accounts, AccountEvent::Reconcile, &active_rpc, &payer, &active_config, &state_bg,
                                    &events_bg, started_at, relay_connected, &mut last_listed, &mut last_sol).await;
                            }
                            EngineCommand::ReloadPolicy | EngineCommand::UpdatePolicy { .. } | EngineCommand::UpdateSponsorship(_) => {
                                let change = match cmd {
                                    EngineCommand::ReloadPolicy => match crate::policy::read_version(&policy_path, record) {
                                        Ok((_, version)) if version == running_policy_version => {
                                            let _=events_bg.send(EngineEvent::Notice("The saved Kora policy is already active.".into()));
                                            continue;
                                        }
                                        other => other.map(|_| ()),
                                    },
                                    EngineCommand::UpdateSponsorship(sponsorship) => {
                                        let mut next = active_config.clone();
                                        next.sponsorship = sponsorship;
                                        crate::policy::update(&policy_path, &active_config, &next, record)
                                    }
                                    EngineCommand::UpdatePolicy {pricing,cap,rate} => {
                                        let mut next = active_config.clone();
                                        next.pricing = pricing;
                                        next.max_allowed_lamports = cap;
                                        next.rate_limit = rate;
                                        crate::policy::update(&policy_path,&active_config,&next,record)
                                    }
                                    _ => unreachable!(),
                                };
                                match change {
                                    Ok(()) => { let _ = events_bg.send(EngineEvent::PolicySaved); break; }
                                    Err(e) => { let _ = events_bg.send(EngineEvent::Error(format!("{e:#}"))); }
                                }
                            }
                            EngineCommand::Prices {id,action} => {
                                let change=action.prepare(&active_config,Some(&relay_bg.node_key)).await.and_then(|change|{
                                    if let Some(next)=&change.next {next.save()?;}
                                    Ok(change)
                                });
                                match change {
                                    Ok(change)=>{
                                        let changed=change.next.is_some();
                                        if let Some(next)=change.next {active_config=next;}
                                        let _=events_bg.send(EngineEvent::PriceResult{id,changed,result:Ok(change.message)});
                                        if change.restart {
                                            let _=events_bg.send(EngineEvent::PolicySaved);
                                            break;
                                        }
                                    },
                                    Err(err)=>{let _=events_bg.send(EngineEvent::PriceResult{id,changed:false,result:Err(err.to_string())});}
                                }
                            }
                            EngineCommand::UpdateRpc(new_custom) => {
                                let probe = test_rpc_endpoint(&new_custom).await;
                                if !probe.ok {
                                    let _ = events_bg.send(EngineEvent::Error(format!("RPC unchanged. {}", probe.detail)));
                                    continue;
                                }
                                let mut next=active_config.clone();
                                if let Err(e) = next.set_rpc(&new_custom, Some(relay_bg.node_key.as_ref())) {
                                    let _ = events_bg.send(EngineEvent::Error(e.to_string()));
                                    continue;
                                }
                                match build_rpc_stack(&next) {
                                    Ok((rpc, ws_target)) => {
                                        if let Err(e)=next.save() {
                                            let _=events_bg.send(EngineEvent::Error(e.to_string()));continue;
                                        }
                                        active_config=next;
                                        let _ = events_bg.send(EngineEvent::RpcChanged(Box::new(active_config.clone())));
                                        *route.0.write().unwrap()=rpc.clone();
                                        active_rpc = rpc;
                                        accounts = TrackedAccounts::new(keys);
                                        feed = AccountFeed::start(ws_target.clone(), keys);
                                        let next_http = active_config.effective_rpc_url().ok();
                                        confirmer_bg.update_rpc(next_http, ws_target).await;
                                        if active_config.effective_direct_tpu() {
                                            let warm = confirmer_bg.clone();
                                            tokio::spawn(async move {
                                                let _ = warm.warm_up_tpu().await;
                                            });
                                        }
                                        payment_receipts=PaymentReceipts::default();
                                        for item in store.pending() { payment_receipts.enqueue(item,true); }
                                        {
                                            let mut guard = state_bg.lock().unwrap();
                                            guard.rpc_url = active_config.rpc_display_url();
                                            guard.last_error = None;
                                        }
                                        let _ = events_bg.send(EngineEvent::Notice(format!(
                                            "RPC updated to {}",
                                            active_config.rpc_display_url()
                                        )));
                                        refresh_and_publish(&mut accounts, AccountEvent::Reconcile,
                                            &active_rpc,
                                            &payer,
                                            &active_config,
                                            &state_bg,
                                            &events_bg,
                                            started_at,
                                            relay_connected,
                                            &mut last_listed,
                                            &mut last_sol,
                                        )
                                        .await;
                                    }
                                    Err(e) => {
                                        let _ = events_bg.send(EngineEvent::Error(e.to_string()));
                                    }
                                }
                            }
                            EngineCommand::UpdateHosting(_, _) | EngineCommand::UseCustomRelay(_) => {
                                let mut next = active_config.clone();
                                let (mode, origin) = match cmd {
                                    EngineCommand::UseCustomRelay(checked) if checked.payer() == payer && checked.node() == node => (crate::HostingMode::CustomRelay, checked.origin().to_owned()),
                                    EngineCommand::UseCustomRelay(_) | EngineCommand::UpdateHosting(crate::HostingMode::CustomRelay, _) => {
                                        let _ = events_bg.send(EngineEvent::HostingFailed("Check this relay for the current operator wallet first.".to_owned()));
                                        continue;
                                    }
                                    EngineCommand::UpdateHosting(crate::HostingMode::Npn, origin) => {
                                        let current_legacy=active_config.hosting_mode()==crate::HostingMode::Npn && active_config.normalized_relay_origin().ok().as_deref()==Some(crate::config::LEGACY_MAC_RELAY_URL);
                                        (crate::HostingMode::Npn, if current_legacy && origin==crate::config::LEGACY_MAC_RELAY_URL {origin} else {crate::DEFAULT_RELAY_URL.to_owned()})
                                    },
                                    EngineCommand::UpdateHosting(mode, origin) => (mode, origin),
                                    _ => unreachable!(),
                                };
                                if active_config.hosting_mode() == mode && active_config.normalized_relay_origin().ok().as_deref() == Some(origin.as_str()) {
                                    let _ = events_bg.send(EngineEvent::HostingChanged(mode, origin));
                                    let _ = events_bg.send(EngineEvent::Notice("This route is already selected.".to_owned()));
                                    continue;
                                }
                                next.set_hosting(mode, origin);
                                let update: Result<String> = async {
                                    let origin = next.normalized_relay_origin()?;
                                    next.relay_url = origin.clone();
                                    next.validate()?;
                                    transport.switch(&relay_bg, &next).await?;
                                    if let Err(save_error) = next.save() {
                                        transport.switch(&relay_bg, &active_config).await.context("Restoring previous transport after config save failed")?;
                                        return Err(save_error);
                                    }
                                    Ok(origin)
                                }.await;
                                match update {
                                    Ok(origin) => {
                                        active_config = next;
                                        relay_connected = relay_bg.connected.load(Ordering::Acquire);
                                        {
                                            let mut guard = state_bg.lock().unwrap();
                                            guard.relay_url = format!("{origin}/n/{node}");
                                            guard.listed_on_chain = false;
                                            guard.listing_quote = None;
                                            guard.status = EngineStatus::Starting;
                                        }
                                        last_listed = false;
                                        let _ = events_bg.send(EngineEvent::HostingChanged(active_config.hosting_mode(), origin));
                                        refresh_and_publish(&mut accounts, AccountEvent::Reconcile, &active_rpc, &payer, &active_config, &state_bg,
                                            &events_bg, started_at, relay_connected, &mut last_listed, &mut last_sol).await;
                                    }
                                    Err(e) => { let _ = events_bg.send(EngineEvent::HostingFailed(e.to_string())); }
                                }
                            }
                            EngineCommand::TestRpc(url) => {
                                let probe = test_rpc_endpoint(&url).await;
                                let _ = events_bg.send(EngineEvent::RpcTested(probe));
                            }
                            EngineCommand::SetHasBackup(has_backup) => {
                                if let Err(e) = crate::wallet_directory::record_backup(&app_dir, payer, has_backup) {
                                    let _ = events_bg.send(EngineEvent::Error(format!("Could not record backup status: {e}")));
                                    continue;
                                }
                                let snap = {
                                    let mut guard = state_bg.lock().unwrap();
                                    guard.has_backup = has_backup;
                                    guard.uptime_secs = started_at.elapsed().as_secs();
                                    guard.clone()
                                };
                                let _ = events_bg.send(EngineEvent::Snapshot(snap));
                            }
                            EngineCommand::Shutdown => {
                                break;
                            }
                        }
                    }
                }
            }

            relay_bg.shutdown.store(true, Ordering::Relaxed);
            relay_bg.wake.notify_waiters();
            drop(transport);
            confirmer_bg.shutdown_tpu().await;
            kora_handles.shutdown().await;
            {
                let mut guard = state_bg.lock().unwrap();
                guard.status = EngineStatus::Stopped;
                guard.uptime_secs = started_at.elapsed().as_secs();
            }
            let _ = events_bg.send(EngineEvent::Stopped);
        });

        Ok(Self {
            confirmer,
            swap,
            withdrawal,
            node_key,
            state,
            started_at,
            events,
            cmd_tx,
            worker: Arc::new(tokio::sync::Mutex::new(Some(worker))),
        })
    }

    pub fn node_key(&self) -> Arc<Keypair> {
        self.node_key.clone()
    }

    pub fn snapshot(&self) -> EngineSnapshot {
        let mut snap = self.state.lock().unwrap().clone();
        snap.uptime_secs = self.started_at.elapsed().as_secs();
        snap.tpu_stats = Some(self.confirmer.tpu_stats_now());
        snap
    }

    pub fn wallet_receipt_changed(&self) {
        let _ = self.events.send(EngineEvent::WalletReceiptsChanged);
        if self.state.lock().unwrap().wallet_feed_offline {
            let _ = self.send(EngineCommand::RefreshBalances);
        }
    }

    pub fn subscribe(&self) -> broadcast::Receiver<EngineEvent> {
        self.events.subscribe()
    }

    pub fn send(&self, cmd: EngineCommand) -> Result<()> {
        self.cmd_tx
            .send(cmd)
            .map_err(|_| anyhow!("Operator engine is stopped"))
    }

    pub async fn shutdown(&self) -> Result<()> {
        let _ = self.cmd_tx.send(EngineCommand::Shutdown);
        if let Some(worker) = self.worker.lock().await.take() { worker.await?; }
        Ok(())
    }
}

/// A read-only balance command can run alongside either operator UI; it
/// authenticates to the RPC without requesting the wallet's spending key.
pub async fn read_balances(config:&OperatorConfig,payer:Pubkey)->Result<crate::OnChainState>{
    ensure_rustls_crypto_provider();
    let url = config.effective_rpc_url()?;
    let probe = test_rpc_endpoint(&url).await;
    anyhow::ensure!(probe.ok, "RPC unavailable. {}", probe.detail);
    let (rpc,_) = build_rpc_stack(config)?;
    // A balance lookup never creates or unlocks an installation key.
    let expected = if config.node_id.is_some() { config.public_operator_url()? } else { String::new() };
    fetch_on_chain_state(&rpc,&payer,&expected).await
}

fn build_rpc_stack(config: &OperatorConfig) -> Result<(Arc<RpcClient>, WsTarget)> {
    let endpoint = config.effective_rpc_url()?;
    let ws_target = WsTarget::Custom { ws_url: derive_ws_url(&endpoint)? };
    let rpc_cfg = RpcClientConfig::with_commitment(CommitmentConfig::confirmed());
    let http_sender = HttpSender::new_with_client(endpoint, rpc_http::Client::builder().timeout(Duration::from_secs(20)).redirect(rpc_http::redirect::Policy::none()).build()?);
    let caching_sender = CachingRpcSender::with_cache(http_sender, Arc::default());
    let rpc_client = Arc::new(RpcClient::new_sender(caching_sender, rpc_cfg));
    Ok((rpc_client, ws_target))
}

#[allow(clippy::too_many_arguments)]
async fn refresh_and_publish(
    accounts: &mut TrackedAccounts,
    event: AccountEvent,
    rpc: &RpcClient,
    payer: &Pubkey,
    config: &OperatorConfig,
    state: &Arc<Mutex<EngineSnapshot>>,
    events: &broadcast::Sender<EngineEvent>,
    started_at: Instant,
    relay_connected: bool,
    last_listed: &mut bool,
    last_sol: &mut u64,
) {
    let expected_url = config
        .public_operator_url()
        .unwrap_or_default();
    let mut reuse_quote = false;
    let read = match event {
        AccountEvent::Offline => {
            let mut guard = state.lock().unwrap();
            if !guard.wallet_feed_offline {
                guard.wallet_feed_offline = true;
                let _ = events.send(EngineEvent::Snapshot(guard.clone()));
            }
            return;
        }
        AccountEvent::Subscribed => {
            state.lock().unwrap().wallet_feed_offline = false;
            accounts.reconcile(rpc).await
        }
        AccountEvent::Reconcile => accounts.reconcile(rpc).await,
        AccountEvent::Changed {index, slot, account} => {
            let had_account = accounts.values[index].is_some();
            if !accounts.apply(index, slot, account) || !accounts.ready() { return; }
            reuse_quote = index == 0 || (index == 1 && had_account == accounts.values[index].is_some());
            Ok(())
        }
    };
    match read.and_then(|_| crate::register::decode_on_chain_state(payer, &expected_url, &accounts.values)) {
        Ok(onchain) => {
            *last_listed = onchain.listing_current(config, payer).unwrap_or(false);
            // Publish the wallet update immediately. A slow relay or rent estimate
            // must never make a newly funded wallet appear empty.
            let quote = state.lock().unwrap().listing_quote.filter(|_| reuse_quote && !*last_listed);
            *last_sol = onchain.sol_lamports;
            let status = derive_status(relay_connected, *last_listed, onchain.sol_lamports, quote);
            let snap = {
                let mut guard = state.lock().unwrap();
                guard.status = status;
                guard.balances_known = true;
                guard.listed_on_chain = *last_listed;
                guard.listing_exists = onchain.listed_on_chain;
                guard.listing_quote = quote;
                guard.leave_quote = crate::register::LeaveQuote::from_state(*payer, &onchain);
                guard.sol_lamports = onchain.sol_lamports;
                guard.sol_balance = onchain.sol_lamports as f64 / 1e9;
                guard.neiro_raw = onchain.neiro_raw;
                guard.neiro_balance = onchain.neiro_raw as f64 / 1e6;
                guard.uptime_secs = started_at.elapsed().as_secs();
                guard.last_error = None;
                guard.clone()
            };
            let _ = events.send(EngineEvent::Snapshot(snap));
            if !*last_listed && quote.is_none() {
                let result = listing_quote(rpc, *payer, config, &onchain).await;
                let mut guard = state.lock().unwrap();
                match result {
                    Ok(quote) => {
                        guard.status = derive_status(relay_connected, false, *last_sol, Some(quote));
                        guard.listing_quote = Some(quote);
                    }
                    Err(e) => {
                        guard.status = EngineStatus::Error;
                        guard.last_error = Some(e.to_string());
                    }
                }
                let _ = events.send(EngineEvent::Snapshot(guard.clone()));
            }
        }
        Err(e) => {
            state.lock().unwrap().balances_known=false;
            let msg = format!("Balance check failed. Check your mainnet RPC in Settings. {e}");
            set_error(state, events, started_at, msg);
        }
    }
}

fn derive_status(relay_connected: bool, listed: bool, sol_lamports: u64, quote: Option<ListingQuote>) -> EngineStatus {
    if listed && relay_connected {
        EngineStatus::Running
    } else if listed {
        EngineStatus::Connecting
    } else if quote.is_none() {
        EngineStatus::Starting
    } else if quote.is_some_and(|q| q.shortfall(sol_lamports) == 0) {
        EngineStatus::ReadyToList
    } else {
        EngineStatus::NeedsSol
    }
}

fn update_status(
    state: &Arc<Mutex<EngineSnapshot>>,
    events: &broadcast::Sender<EngineEvent>,
    started_at: Instant,
    relay_connected: bool,
    listed: bool,
    sol_lamports: u64,
    err_detail: Option<String>,
) {
    let snap = {
        let mut guard = state.lock().unwrap();
        if !guard.balances_known { return; }
        guard.status = if listed && err_detail.is_some() && !relay_connected {
            EngineStatus::Reconnecting
        } else if !listed && guard.listing_quote.is_none() && guard.last_error.is_some() {
            EngineStatus::Error
        } else {
            derive_status(relay_connected, listed, sol_lamports, guard.listing_quote)
        };
        if listed {
            guard.last_error = err_detail;
        }
        guard.uptime_secs = started_at.elapsed().as_secs();
        guard.clone()
    };
    let _ = events.send(EngineEvent::Snapshot(snap));
}

fn set_error(
    state: &Arc<Mutex<EngineSnapshot>>,
    events: &broadcast::Sender<EngineEvent>,
    started_at: Instant,
    msg: String,
) {
    let snap = {
        let mut guard = state.lock().unwrap();
        if !guard.balances_known {guard.status=EngineStatus::Error;}
        guard.last_error = Some(msg);
        guard.uptime_secs = started_at.elapsed().as_secs();
        guard.clone()
    };
    let _ = events.send(EngineEvent::Snapshot(snap));
}

pub(crate) struct CoreWalletSigner {
    pub(crate) key: Arc<Keypair>,
}

#[async_trait]
impl SolanaSigner for CoreWalletSigner {
    fn pubkey(&self) -> Pubkey {
        self.key.pubkey()
    }

    async fn is_available(&self) -> bool {
        true
    }

    async fn sign_message(&self, bytes: &[u8]) -> std::result::Result<Signature, SignerError> {
        Ok(self.key.sign_message(bytes))
    }
}

#[cfg(test)]
mod policy_tests {
    use super::*;
    #[tokio::test]
    async fn pushed_wallet_balances_reach_the_dashboard_independently_of_earned_fees() {
        use solana_sdk::account::Account;
        let payer = Pubkey::new_unique();
        let config = OperatorConfig {node_id: Some(Pubkey::new_unique()), ..Default::default()};
        let mut accounts = TrackedAccounts::new([payer,crate::register::neiro_ata(&payer),spl_record_address(&payer).unwrap(),crate::register::node_record_address(&payer,&config.node_id.unwrap()).unwrap()]);
        let mut token = Account {lamports:2_039_280,owner:spl_token_interface::id(),data:vec![0;165],..Default::default()};
        token.data[..32].copy_from_slice(NEIRO_MINT.parse::<Pubkey>().unwrap().as_ref());
        token.data[32..64].copy_from_slice(payer.as_ref());
        token.data[64..72].copy_from_slice(&3_100_241u64.to_le_bytes());
        token.data[108] = 1;
        accounts.apply(0, 10, Some(Account {lamports:4_122_680,..Default::default()}));
        accounts.apply(1, 10, Some(token.clone()));
        accounts.apply(2, 10, None);
        accounts.apply(3, 10, None);
        let snap: EngineSnapshot = serde_json::from_value(json!({
            "status":"starting","pubkey":payer.to_string(),"relay_url":"","node_id":"","rpc_url":"",
            "price_feed":"npn","balances_known":true,"listed_on_chain":false,"listing_quote":ListingQuote::default(),
            "sol_balance":0.00412268,"sol_lamports":4122680,"neiro_balance":3.100241,"neiro_raw":3100241,
            "tips_served":2,"neiro_earned":6.18569,"neiro_earned_raw":6185690,
            "median_latency_ms":0,"latency_history":[],"recent_activity":[],"uptime_secs":0,
            "has_backup":false,"last_error":null
        })).unwrap();
        let state = Arc::new(Mutex::new(snap));
        let (events,mut receiver) = broadcast::channel(8);
        let rpc = RpcClient::new_mock("fails".into());
        let mut listed = false;
        let mut sol = 4_122_680;
        token.data[64..72].copy_from_slice(&6_185_690u64.to_le_bytes());
        for (index,account) in [(0,Account{lamports:4_112_680,..Default::default()}),(1,token)] {
            let event = AccountEvent::Changed {index,slot:11,account:Some(account)};
            refresh_and_publish(&mut accounts,event,&rpc,&payer,&config,&state,&events,Instant::now(),
                false,&mut listed,&mut sol).await;
        }
        let _first = receiver.recv().await.unwrap();
        let EngineEvent::Snapshot(view) = receiver.recv().await.unwrap() else { panic!("missing wallet update") };
        assert_eq!((view.sol_lamports,view.neiro_raw),(4_112_680,6_185_690));
        assert_eq!((view.tips_served,view.neiro_earned_raw),(2,6_185_690));
        assert!(view.last_error.is_none() && view.balances_known);
        assert_eq!(view.listing_quote,Some(ListingQuote::default()));
    }

    #[test]
    fn loaded_policy_drives_kora_fee_limits_and_signed_listing_terms() {
        let payer = Pubkey::new_unique();
        let record = spl_record_address(&payer).unwrap();
        for pricing in [
            PricingConfig::Margin { markup_bps: 1250 },
            PricingConfig::Fixed { amount_raw: 1_250_000, strict: true },
            PricingConfig::Free,
        ] {
            let config = OperatorConfig {
                node_id: Some(Pubkey::new_unique()),
                pricing,
                max_allowed_lamports: 250_000_000,
                rate_limit: 37,
                ..Default::default()
            };
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("kora.toml");
            crate::policy::ensure_file(&path,&config).unwrap();
            let kora=crate::policy::read(&path,record).unwrap();
            let terms: serde_json::Value = serde_json::from_slice(
                &crate::register::listing_terms_bytes(&config, &payer).unwrap()
            ).unwrap();
            assert_eq!(serde_json::to_value(kora.validation.price).unwrap(), terms["price"]);
            assert_eq!(kora.validation.max_allowed_lamports, 250_000_000);
            assert_eq!(kora.kora.rate_limit, 37);
            assert_eq!(kora.kora.global_rate_limit, Some(37));
            assert!(kora.validation.disallowed_accounts.contains(&record.to_string()));
        }
    }
}
