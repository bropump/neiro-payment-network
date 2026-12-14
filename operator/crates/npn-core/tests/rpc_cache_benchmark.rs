//! Benchmarks Solana JSON-RPC call counts and latency across realistic Kora
//! operator operations (`getBlockhash`, `getAccount`/`getMint`, `getMultipleAccounts`,
//! and `estimateTransactionFee`) with `kora.cache.enabled = false` vs the built-in
//! bounded in-process `memory://` TTL cache (`kora.cache.enabled = true`).

use base64::{engine::general_purpose::STANDARD as BASE64, Engine};
use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::{
    body::Incoming, header, server::conn::http1, service::service_fn, Request, Response, StatusCode,
};
use hyper_util::rt::TokioIo;
use kora_lib::{
    fee::fee::{FeeConfigUtil, TransactionFeeUtil},
    oracle::PriceSource,
    rpc_server::method::estimate_transaction_fee::{
        estimate_transaction_fee, EstimateTransactionFeeRequest,
    },
    signer::SignerPool,
    state::{init_config, init_signer_pool},
    token::token::{TokenUtil, TransferHookValidationFlow},
    transaction::{VersionedTransactionOps, VersionedTransactionResolved},
    CacheUtil,
};
use npn_core::{config::OperatorConfig, policy, register::neiro_ata, MAINNET_GENESIS, NEIRO_MINT};
use serde_json::{json, Value};
use solana_commitment_config::CommitmentConfig;
use solana_rpc_client::nonblocking::rpc_client::RpcClient;
use solana_sdk::{
    hash::Hash,
    message::{Message, VersionedMessage},
    pubkey::Pubkey,
    signature::{Keypair, Signer},
    transaction::VersionedTransaction,
};
use std::{
    collections::BTreeMap,
    convert::Infallible,
    str::FromStr,
    sync::{Arc, Mutex},
    time::Instant,
};
use tokio::net::TcpListener;

#[derive(Default)]
struct RpcCounter {
    by_method: Mutex<BTreeMap<String, usize>>,
}

impl RpcCounter {
    fn record(&self, method: &str) {
        let mut guard = self.by_method.lock().unwrap();
        *guard.entry(method.to_string()).or_insert(0) += 1;
    }

    fn reset(&self) {
        self.by_method.lock().unwrap().clear();
    }

    fn snapshot(&self) -> (usize, BTreeMap<String, usize>) {
        let guard = self.by_method.lock().unwrap();
        let total = guard.values().sum();
        (total, guard.clone())
    }
}

fn mock_spl_mint_bytes(decimals: u8) -> Vec<u8> {
    let mut data = vec![0u8; 82];
    data[36..44].copy_from_slice(&1_000_000_000_000u64.to_le_bytes());
    data[44] = decimals;
    data[45] = 1;
    data
}

fn mock_spl_token_account_bytes(mint: &Pubkey, owner: &Pubkey, amount: u64) -> Vec<u8> {
    let mut data = vec![0u8; 165];
    data[0..32].copy_from_slice(mint.as_ref());
    data[32..64].copy_from_slice(owner.as_ref());
    data[64..72].copy_from_slice(&amount.to_le_bytes());
    data[108] = 1;
    data
}

fn account_json(owner: &Pubkey, lamports: u64, data: &[u8]) -> Value {
    json!({
        "lamports": lamports,
        "owner": owner.to_string(),
        "data": [BASE64.encode(data), "base64"],
        "executable": false,
        "rentEpoch": 0,
        "space": data.len(),
    })
}

async fn start_counting_rpc(
    neiro_mint: Pubkey,
    operator_pubkey: Pubkey,
    customer_pubkey: Pubkey,
    alt_keys: [Pubkey; 2],
) -> (String, Arc<RpcCounter>, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let counter = Arc::new(RpcCounter::default());
    let blockhash = Hash::new_unique().to_string();

    let token_program = spl_token_interface::id();
    let mint_val = account_json(&token_program, 1_461_600, &mock_spl_mint_bytes(6));
    let operator_ata = neiro_ata(&operator_pubkey);
    let operator_ata_val = account_json(
        &token_program,
        2_039_280,
        &mock_spl_token_account_bytes(&neiro_mint, &operator_pubkey, 50_000_000),
    );
    let customer_ata = neiro_ata(&customer_pubkey);
    let customer_ata_val = account_json(
        &token_program,
        2_039_280,
        &mock_spl_token_account_bytes(&neiro_mint, &customer_pubkey, 100_000_000),
    );
    let alt_val = account_json(&Pubkey::new_unique(), 1_000_000, &[0u8; 56]);

    let mut accounts: BTreeMap<String, Value> = BTreeMap::new();
    accounts.insert(neiro_mint.to_string(), mint_val);
    accounts.insert(operator_ata.to_string(), operator_ata_val);
    accounts.insert(customer_ata.to_string(), customer_ata_val);
    for alt in alt_keys {
        accounts.insert(alt.to_string(), alt_val.clone());
    }
    let accounts = Arc::new(accounts);

    let counter_bg = counter.clone();
    let handle = tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                break;
            };
            let counter = counter_bg.clone();
            let accounts = accounts.clone();
            let blockhash = blockhash.clone();
            tokio::spawn(async move {
                let svc = service_fn(move |req: Request<Incoming>| {
                    let counter = counter.clone();
                    let accounts = accounts.clone();
                    let blockhash = blockhash.clone();
                    async move {
                        let bytes = req.into_body().collect().await.unwrap().to_bytes();
                        let body: Value = serde_json::from_slice(&bytes).unwrap();
                        let id = body["id"].clone();
                        let method = body["method"].as_str().unwrap_or("");
                        counter.record(method);

                        let result = match method {
                            "getGenesisHash" => json!(MAINNET_GENESIS),
                            "getSlot" => json!(300_000_000u64),
                            "getLatestBlockhash" => json!({
                                "context": { "slot": 300_000_000u64 },
                                "value": {
                                    "blockhash": blockhash,
                                    "lastValidBlockHeight": 290_000_000u64
                                }
                            }),
                            "getAccountInfo" => {
                                let key = body["params"][0].as_str().unwrap_or("");
                                let val = accounts.get(key).cloned().unwrap_or(Value::Null);
                                json!({
                                    "context": { "slot": 300_000_000u64 },
                                    "value": val
                                })
                            }
                            "getMultipleAccounts" => {
                                let keys = body["params"][0]
                                    .as_array()
                                    .cloned()
                                    .unwrap_or_default();
                                let values: Vec<Value> = keys
                                    .iter()
                                    .map(|k| {
                                        k.as_str()
                                            .and_then(|s| accounts.get(s))
                                            .cloned()
                                            .unwrap_or(Value::Null)
                                    })
                                    .collect();
                                json!({
                                    "context": { "slot": 300_000_000u64 },
                                    "value": values
                                })
                            }
                            "getFeeForMessage" => json!({
                                "context": { "slot": 300_000_000u64 },
                                "value": 5000u64
                            }),
                            "simulateTransaction" => json!({
                                "context": { "slot": 300_000_000u64 },
                                "value": {
                                    "err": null,
                                    "logs": [],
                                    "unitsConsumed": 12_000u64
                                }
                            }),
                            other => panic!("Unexpected RPC method in benchmark: {other}"),
                        };

                        let resp_body = json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": result,
                        })
                        .to_string();
                        let mut res = Response::new(Full::new(Bytes::from(resp_body)));
                        *res.status_mut() = StatusCode::OK;
                        res.headers_mut().insert(
                            header::CONTENT_TYPE,
                            "application/json".parse().unwrap(),
                        );
                        Ok::<_, Infallible>(res)
                    }
                });
                let _ = http1::Builder::new()
                    .serve_connection(TokioIo::new(stream), svc)
                    .await;
            });
        }
    });

    (url, counter, handle)
}

fn build_sample_tx(payer: &Keypair, customer: &Keypair, recipient: &Pubkey) -> VersionedTransaction {
    let ix = solana_system_interface::instruction::transfer(&customer.pubkey(), recipient, 10_000);
    let msg = Message::new_with_blockhash(&[ix], Some(&payer.pubkey()), &Hash::new_unique());
    VersionedTransaction {
        signatures: vec![Default::default(); usize::from(msg.header.num_required_signatures)],
        message: VersionedMessage::Legacy(msg),
    }
}

#[tokio::test]
async fn benchmark_in_process_memory_cache_halves_rpc_calls() {
    let neiro_mint = Pubkey::from_str(NEIRO_MINT).unwrap();
    let operator = Keypair::new();
    let customer = Keypair::new();
    let recipient = Pubkey::new_unique();
    let alt_keys = [Pubkey::new_unique(), Pubkey::new_unique()];

    let (rpc_url, counter, server_handle) =
        start_counting_rpc(neiro_mint, operator.pubkey(), customer.pubkey(), alt_keys).await;
    let rpc_client = Arc::new(RpcClient::new_with_commitment(
        rpc_url,
        CommitmentConfig::confirmed(),
    ));

    // Load the real default NPN policy (which enables memory:// caching by default).
    let dir = tempfile::tempdir().unwrap();
    let policy_path = dir.path().join("kora.toml");
    policy::ensure_file(&policy_path, &OperatorConfig::default()).unwrap();
    let mut cached_cfg = policy::read(&policy_path, Pubkey::new_unique()).unwrap();
    cached_cfg.validation.price_source = PriceSource::Mock;
    cached_cfg.validation.max_price_staleness_slots = 0;

    assert!(cached_cfg.kora.cache.enabled);
    assert_eq!(cached_cfg.kora.cache.url.as_deref(), Some("memory://"));

    let mut uncached_cfg = cached_cfg.clone();
    uncached_cfg.kora.cache.enabled = false;

    // Initialize Kora global state with the built-in memory:// cache backend.
    let signer = Arc::new(
        solana_keychain::Signer::from_memory(&operator.to_base58_string()).unwrap(),
    );
    init_signer_pool(SignerPool::from_wallet(signer)).unwrap();
    init_config(cached_cfg.clone()).unwrap();
    CacheUtil::init(&rpc_client).await.unwrap();

    let operator_pubkey = operator.pubkey();
    let operator_ata = neiro_ata(&operator_pubkey);
    let tx = build_sample_tx(&operator, &customer, &recipient);
    const ITERATIONS: usize = 20;

    let run_workload = |cfg: &kora_lib::Config| {
        let rpc_client = rpc_client.clone();
        let tx = tx.clone();
        let cfg = cfg.clone();
        async move {
            let start = Instant::now();
            for _ in 0..ITERATIONS {
                // 1. getBlockhash (cached 5s)
                let _bh = CacheUtil::get_or_fetch_latest_blockhash(&cfg, &rpc_client)
                    .await
                    .unwrap();
                // 2. getMint (cached 60s)
                let mint = TokenUtil::get_mint(&cfg, &rpc_client, &neiro_mint)
                    .await
                    .unwrap();
                assert_eq!(mint.decimals(), 6);
                // 3. Operator NEIRO ATA lookup (cached 60s)
                let _ata = CacheUtil::get_account(&cfg, &rpc_client, &operator_ata, false)
                    .await
                    .unwrap();
                // 4. Address Lookup Table batch lookup (cached 60s)
                let _alts = CacheUtil::get_multiple_accounts(&cfg, &rpc_client, &alt_keys)
                    .await
                    .unwrap();
                // 5. Full Kora estimateTransactionFee pipeline (simulate + getFeeForMessage + fee_in_token)
                let (resolved_res, base_fee_res) = tokio::join!(
                    VersionedTransactionResolved::from_transaction(
                        &tx,
                        &cfg,
                        &rpc_client,
                        false,
                        None,
                    ),
                    TransactionFeeUtil::get_estimate_fee(&rpc_client, &tx.message),
                );
                let mut resolved = resolved_res.unwrap();
                let fee_calc = FeeConfigUtil::estimate_kora_fee_with_base_fee(
                    &mut resolved,
                    &operator_pubkey,
                    cfg.validation.is_payment_required(),
                    &rpc_client,
                    &cfg,
                    TransferHookValidationFlow::ImmediateSignAndSend,
                    None,
                    cfg.kora.lighthouse.enabled,
                    Some(base_fee_res.unwrap()),
                )
                .await
                .unwrap();
                let token_fee = FeeConfigUtil::calculate_fee_in_token(
                    fee_calc.total_fee_lamports,
                    Some(NEIRO_MINT),
                    &rpc_client,
                    &cfg,
                )
                .await
                .unwrap();
                assert!(fee_calc.total_fee_lamports > 0);
                assert!(token_fee.unwrap_or(0) > 0);
            }
            start.elapsed()
        }
    };

    // Pass 1: cache.enabled = false
    counter.reset();
    let uncached_elapsed = run_workload(&uncached_cfg).await;
    let (uncached_total, uncached_breakdown) = counter.snapshot();

    // Pass 2: cache.enabled = true (in-process memory:// TTL cache)
    counter.reset();
    let cached_elapsed = run_workload(&cached_cfg).await;
    let (cached_total, cached_breakdown) = counter.snapshot();

    // Also verify top-level RPC endpoint `estimate_transaction_fee` end-to-end on the warm cache.
    let tx_b64 = VersionedTransactionResolved::from_transaction(
        &tx,
        &cached_cfg,
        &rpc_client,
        false,
        None,
    )
    .await
    .unwrap()
    .encode_b64_transaction()
    .unwrap();
    let est = estimate_transaction_fee(
        &rpc_client,
        EstimateTransactionFeeRequest {
            transaction: tx_b64,
            fee_token: Some(NEIRO_MINT.to_string()),
            signer_key: None,
            sig_verify: false,
        },
    )
    .await
    .unwrap();
    assert!(est.fee_in_lamports > 0);
    assert!(est.fee_in_token.unwrap_or(0) > 0);

    let saved = uncached_total.saturating_sub(cached_total);
    let reduction_pct = (saved as f64 / uncached_total as f64) * 100.0;

    println!("\n=== Kora In-Process memory:// Cache RPC Benchmark ({ITERATIONS} iterations) ===");
    println!(
        "Uncached (cache.enabled = false): {uncached_total} RPC calls in {:.2} ms | breakdown: {:?}",
        uncached_elapsed.as_secs_f64() * 1000.0,
        uncached_breakdown
    );
    println!(
        "Cached   (memory:// TTL cache):   {cached_total} RPC calls in {:.2} ms | breakdown: {:?}",
        cached_elapsed.as_secs_f64() * 1000.0,
        cached_breakdown
    );
    println!(
        "Reduction: -{saved} RPC calls ({reduction_pct:.1}% fewer RPC calls)\n"
    );

    assert!(
        reduction_pct >= 50.0,
        "Expected >= 50% RPC call reduction, got {reduction_pct:.1}% ({uncached_total} -> {cached_total})"
    );
    assert_eq!(cached_breakdown.get("getLatestBlockhash").copied(), Some(1));
    assert_eq!(cached_breakdown.get("getMultipleAccounts").copied(), Some(1));
    assert_eq!(cached_breakdown.get("getAccountInfo").copied(), Some(2));

    server_handle.abort();
}
