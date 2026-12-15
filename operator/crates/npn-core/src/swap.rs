//! Wallet-owned exact-input NEIRO → SOL swap through the same pinned Raydium AMM as Android.
use crate::operator_signer::{OperatorSigner, OperatorSigning};
use crate::{
    config::{ensure_secure_dir, write_secure_file, MAINNET_GENESIS, NEIRO_MINT},
    owner_auth::OwnerAuthorizer,
    register::neiro_ata,
    rpc::OperatorRpcRoute,
};
use anyhow::{anyhow, ensure, Context, Result};
use base64::{engine::general_purpose::STANDARD as B64, Engine};
use kora_lib::transaction::TransactionUtil;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use solana_commitment_config::CommitmentConfig;
use solana_rpc_client::{
    api::{config::RpcSendTransactionConfig, request::RpcRequest},
    nonblocking::rpc_client::RpcClient,
};
use solana_sdk::{
    hash::Hash,
    instruction::{AccountMeta, Instruction},
    message::{Message, VersionedMessage},
    pubkey::Pubkey,
    signature::Signature,
    transaction::VersionedTransaction,
};
use std::{
    io::ErrorKind,
    path::{Path, PathBuf},
    str::FromStr,
    sync::Arc,
    time::{Duration, Instant},
};

const RAYDIUM: Pubkey = solana_sdk::pubkey!("675kPX9MHTjS2zt1qfr1NYHuzeLXfQM9H24wFSUt1Mp8");
const POOL: Pubkey = solana_sdk::pubkey!("HvAqakZgurMR2br1eGWPU6EeFcxzmeW8n6Mn7ejEf3DV");
const AUTHORITY: Pubkey = solana_sdk::pubkey!("5Q544fKrFoe6tsEbD7S8EmxGTJYAKtTVhAW5Q5pge4j1");
const VAULT_A: Pubkey = solana_sdk::pubkey!("Aooy1NjoezvhAxrsJGoV35KCfDTxgmQ6TsSb4tUAmjys");
const VAULT_B: Pubkey = solana_sdk::pubkey!("Axv6REXfurAwU1uSN2To5FPW3ZMbFo1wxhebU7aDnkAm");
const WSOL: Pubkey = solana_sdk::pubkey!("So11111111111111111111111111111111111111112");
const QUOTE_LIFETIME: Duration = Duration::from_secs(60);
const NETWORK_DIRECTORY_URL: &str = "https://neiropay.com/api/network";
const FALLBACK_RESCUE_SPONSOR_URL: &str = "https://mc-9shxc35c6x.b-cdn.net/";
const MIN_SPONSOR_LAMPORTS: u64 = 5_000_000;
const MAX_RESCUE_FEE_NEIRO: u64 = 25_000_000;

#[derive(Clone, Debug)]
struct RescueSponsor {
    url: String,
    payer: Pubkey,
    fee_neiro: u64,
}

/// Only a locally built and successfully simulated transaction can become a reviewed quote.
pub struct SwapQuote {
    owner: Pubkey,
    message: Message,
    expires: u64,
    created: Instant,
    amount: u64,
    expected: u64,
    minimum: u64,
    rent: u64,
    fee: u64,
    sponsor: Option<RescueSponsor>,
}
impl SwapQuote {
    pub fn amount(&self) -> u64 {
        self.amount
    }
    pub fn expected(&self) -> u64 {
        self.expected
    }
    pub fn minimum(&self) -> u64 {
        self.minimum
    }
    pub fn rent(&self) -> u64 {
        self.rent
    }
    pub fn fee(&self) -> u64 {
        self.fee
    }
    pub fn sponsor_fee_neiro(&self) -> Option<u64> {
        self.sponsor.as_ref().map(|s| s.fee_neiro)
    }
    pub fn seconds_remaining(&self) -> u64 {
        QUOTE_LIFETIME
            .saturating_sub(self.created.elapsed())
            .as_secs()
    }
    pub fn approve(self, auth: &dyn OwnerAuthorizer) -> Result<ApprovedSwap> {
        ensure!(
            self.seconds_remaining() > 0,
            "Quote expired. Request a fresh quote."
        );
        let reason = if let Some(s) = &self.sponsor {
            format!(
                "Swap {} NEIRO (+ {} NEIRO gasless fee) for at least {} SOL in your NPN operator wallet",
                units(self.amount, 6),
                units(s.fee_neiro, 6),
                units(self.minimum, 9)
            )
        } else {
            format!(
                "Swap {} NEIRO for at least {} SOL in your NPN operator wallet",
                units(self.amount, 6),
                units(self.minimum, 9)
            )
        };
        auth.authorize_swap(&reason)?;
        Ok(ApprovedSwap(self))
    }
}
pub struct ApprovedSwap(SwapQuote);

pub fn units(raw: u64, decimals: u32) -> String {
    let scale = 10u64.pow(decimals);
    let whole = raw / scale;
    let tail = format!("{:0width$}", raw % scale, width = decimals as usize);
    let tail = tail.trim_end_matches('0');
    if tail.is_empty() {
        whole.to_string()
    } else {
        format!("{whole}.{tail}")
    }
}
pub fn parse_neiro(input: &str) -> Result<u64> {
    parse_amount(input, 6, "NEIRO")
}

pub(crate) fn parse_amount(input: &str, decimals: usize, asset: &str) -> Result<u64> {
    let (whole, fraction) = input.trim().split_once('.').unwrap_or((input.trim(), ""));
    ensure!(
        (!whole.is_empty() || !fraction.is_empty())
            && whole.bytes().all(|c| c.is_ascii_digit())
            && fraction.len() <= decimals
            && fraction.bytes().all(|c| c.is_ascii_digit()),
        "Enter a {asset} amount with up to {decimals} decimals."
    );
    let digits = format!("{whole}{fraction:0<decimals$}");
    let raw = digits.parse::<u64>().context("Amount is too large")?;
    ensure!(raw > 0, "Enter an amount above zero.");
    Ok(raw)
}

fn draft(
    owner: Pubkey,
    block: Hash,
    seed: &str,
    amount: u64,
    minimum: u64,
    rent: u64,
    close: bool,
) -> Result<(Message, Pubkey)> {
    ensure!(
        amount > 0 && minimum > 0 && (1..=4_000_000).contains(&rent),
        "Invalid swap terms or account rent."
    );
    let token = spl_token_interface::id();
    let temp = Pubkey::create_with_seed(&owner, seed, &token)?;
    let source = neiro_ata(&owner);
    let meta = vec![
        AccountMeta::new_readonly(token, false),
        AccountMeta::new(POOL, false),
        AccountMeta::new_readonly(AUTHORITY, false),
        AccountMeta::new(VAULT_A, false),
        AccountMeta::new(VAULT_B, false),
        AccountMeta::new(source, false),
        AccountMeta::new(temp, false),
        AccountMeta::new_readonly(owner, true),
    ];
    let mut data = vec![16]; // Raydium SwapBaseInV2
    data.extend_from_slice(&amount.to_le_bytes());
    data.extend_from_slice(&minimum.to_le_bytes());
    let mut ix = vec![
        solana_system_interface::instruction::create_account_with_seed(
            &owner, &temp, &owner, seed, rent, 165, &token,
        ),
        spl_token_interface::instruction::initialize_account3(&token, &temp, &WSOL, &owner)?,
        Instruction::new_with_bytes(RAYDIUM, &data, meta),
    ];
    if close {
        ix.push(spl_token_interface::instruction::close_account(
            &token,
            &temp,
            &owner,
            &owner,
            &[],
        )?);
    }
    Ok((Message::new_with_blockhash(&ix, Some(&owner), &block), temp))
}

/// Build an atomic 0-SOL peer-sponsored rescue swap where a peer NPN Kora operator
/// fronts the temporary WSOL account rent and gets both exact rent + NEIRO fee back
/// inside the same transaction.
#[allow(clippy::too_many_arguments)]
fn draft_rescue(
    owner: Pubkey,
    sponsor: Pubkey,
    sponsor_payment: Pubkey,
    block: Hash,
    seed: &str,
    amount: u64,
    minimum: u64,
    rent: u64,
    fee_neiro: u64,
    close: bool,
) -> Result<(Message, Pubkey)> {
    ensure!(
        owner != sponsor && amount > 0 && minimum > 0 && (1..=4_000_000).contains(&rent),
        "Invalid gasless swap terms or account rent."
    );
    let token = spl_token_interface::id();
    let neiro_mint = Pubkey::from_str(NEIRO_MINT)?;
    let temp = Pubkey::create_with_seed(&owner, seed, &token)?;
    let source = neiro_ata(&owner);
    let meta = vec![
        AccountMeta::new_readonly(token, false),
        AccountMeta::new(POOL, false),
        AccountMeta::new_readonly(AUTHORITY, false),
        AccountMeta::new(VAULT_A, false),
        AccountMeta::new(VAULT_B, false),
        AccountMeta::new(source, false),
        AccountMeta::new(temp, false),
        AccountMeta::new_readonly(owner, true),
    ];
    let mut data = vec![16]; // Raydium SwapBaseInV2
    data.extend_from_slice(&amount.to_le_bytes());
    data.extend_from_slice(&minimum.to_le_bytes());
    let mut ix = vec![
        solana_system_interface::instruction::create_account_with_seed(
            &sponsor, &temp, &owner, seed, rent, 165, &token,
        ),
        spl_token_interface::instruction::initialize_account3(&token, &temp, &WSOL, &owner)?,
        Instruction::new_with_bytes(RAYDIUM, &data, meta),
    ];
    if close {
        ensure!(
            fee_neiro > 0 && fee_neiro <= MAX_RESCUE_FEE_NEIRO,
            "Gasless rescue fee is outside safety bounds."
        );
        let sponsor_ata = neiro_ata(&sponsor_payment);
        ix.push(spl_token_interface::instruction::close_account(
            &token, &temp, &owner, &owner, &[],
        )?);
        ix.push(solana_system_interface::instruction::transfer(
            &owner, &sponsor, rent,
        ));
        ix.push(spl_token_interface::instruction::transfer_checked(
            &token,
            &source,
            &neiro_mint,
            &sponsor_ata,
            &owner,
            &[],
            fee_neiro,
            6,
        )?);
    }
    Ok((Message::new_with_blockhash(&ix, Some(&sponsor), &block), temp))
}

fn is_public_https_url(url: &str) -> bool {
    if url.len() > 256 || url.trim() != url {
        return false;
    }
    let Ok(parsed) = reqwest::Url::parse(url) else {
        return false;
    };
    if parsed.scheme() != "https"
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.port().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
    {
        return false;
    }
    let Some(host) = parsed.host_str() else {
        return false;
    };
    let h = host.to_ascii_lowercase();
    // Reject raw IP literals (v4/v6) and reserved/local domains to prevent SSRF.
    if h.parse::<std::net::IpAddr>().is_ok()
        || h.starts_with('[')
        || !h.contains('.')
        || h.ends_with('.')
        || !h.bytes().any(|b| b.is_ascii_alphabetic())
        || !h
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
    {
        return false;
    }
    !(h == "localhost"
        || h.ends_with(".localhost")
        || h.ends_with(".local")
        || h.ends_with(".internal")
        || h.ends_with(".test")
        || h.ends_with(".invalid")
        || h.ends_with(".example")
        || h.ends_with(".onion"))
}

const MAX_PEER_RESPONSE_BYTES: usize = 65_536;

async fn read_bounded_json(resp: reqwest::Response, max_bytes: usize) -> Result<Value> {
    let status = resp.status();
    ensure!(
        !status.is_redirection(),
        "Peer operator attempted an HTTP redirect ({status})"
    );
    let bytes = resp
        .bytes()
        .await
        .with_context(|| format!("Failed reading peer operator response ({status})"))?;
    ensure!(
        bytes.len() <= max_bytes,
        "Peer operator response exceeded {max_bytes}-byte safety limit"
    );
    serde_json::from_slice(&bytes)
        .with_context(|| format!("Invalid JSON response from peer operator ({status})"))
}

async fn kora_rpc_call(
    http: &reqwest::Client,
    url: &str,
    method: &str,
    params: Value,
) -> Result<Value> {
    ensure!(is_public_https_url(url), "Refusing non-public peer operator URL");
    let body = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": method,
        "params": params,
    });
    let resp = http
        .post(url)
        .json(&body)
        .send()
        .await
        .with_context(|| format!("Peer operator {url} did not respond"))?;
    let payload = read_bounded_json(resp, MAX_PEER_RESPONSE_BYTES).await?;
    if let Some(err) = payload.get("error") {
        let msg = err
            .get("message")
            .and_then(|v| v.as_str())
            .map(str::to_string)
            .unwrap_or_else(|| err.to_string());
        anyhow::bail!("Peer operator rejected {method}: {msg}");
    }
    payload
        .get("result")
        .cloned()
        .context("Missing result field from peer operator")
}

async fn discover_rescue_sponsor_urls(http: &reqwest::Client, owner: Pubkey) -> Vec<String> {
    let owner_str = owner.to_string();
    let mut urls: Vec<String> = Vec::new();
    if let Ok(resp) = http
        .get(NETWORK_DIRECTORY_URL)
        .timeout(Duration::from_secs(4))
        .send()
        .await
    {
        if let Ok(json) = read_bounded_json(resp, 262_144).await {
            if let Some(ops) = json.get("operators").and_then(|v| v.as_array()) {
                let mut candidates: Vec<(u64, u64, String)> = ops
                    .iter()
                    .filter_map(|op| {
                        let responding = op.get("responding").and_then(|v| v.as_bool())?;
                        if !responding {
                            return None;
                        }
                        let payer = op.get("payer").and_then(|v| v.as_str())?;
                        if payer == owner_str {
                            return None;
                        }
                        let lamports = op.get("lamports").and_then(|v| v.as_u64()).unwrap_or(0);
                        if lamports < MIN_SPONSOR_LAMPORTS {
                            return None;
                        }
                        let url = op.get("url").and_then(|v| v.as_str())?;
                        if !is_public_https_url(url) {
                            return None;
                        }
                        let quote_raw = op
                            .get("quoteRaw")
                            .and_then(|v| v.as_u64())
                            .unwrap_or(u64::MAX);
                        let latency = op
                            .get("quoteLatencyMs")
                            .and_then(|v| v.as_u64())
                            .unwrap_or(u64::MAX);
                        Some((quote_raw, latency, url.to_string()))
                    })
                    .collect();
                candidates.sort_by_key(|(q, l, _)| (*q, *l));
                for (_, _, url) in candidates.into_iter().take(3) {
                    if !urls.iter().any(|u| u == &url) {
                        urls.push(url);
                    }
                }
            }
        }
    }
    if !urls
        .iter()
        .any(|u| u.trim_end_matches('/') == FALLBACK_RESCUE_SPONSOR_URL.trim_end_matches('/'))
    {
        urls.push(FALLBACK_RESCUE_SPONSOR_URL.to_string());
    }
    urls
}

pub(crate) async fn mainnet(rpc: &RpcClient) -> Result<()> {
    ensure!(
        rpc.get_genesis_hash()
            .await
            .context("Cannot verify Solana mainnet")?
            .to_string()
            == MAINNET_GENESIS,
        "This wallet requires Solana mainnet."
    );
    Ok(())
}
pub(crate) async fn simulate(
    rpc: &RpcClient,
    message: &Message,
    output: Option<Pubkey>,
) -> Result<Value> {
    let blank = TransactionUtil::new_unsigned_versioned_transaction(VersionedMessage::Legacy(
        message.clone(),
    ));
    let wire = TransactionUtil::encode_versioned_transaction(&blank)?;
    let mut options = json!({"encoding":"base64","commitment":"confirmed","sigVerify":false});
    if let Some(output) = output {
        options["accounts"] = json!({"encoding":"base64","addresses":[output.to_string()]});
    }
    let response: Value = rpc
        .send(RpcRequest::SimulateTransaction, json!([wire, options]))
        .await
        .context("Transaction simulation unavailable")?;
    let result = response.get("value").context("Missing simulation result")?;
    if result.get("err") != Some(&Value::Null) {
        let err_detail = result
            .get("err")
            .map(|e| e.to_string())
            .unwrap_or_else(|| "unknown error".into());
        anyhow::bail!(
            "Transaction simulation failed ({err_detail}). Refresh your balance and review again."
        );
    }
    Ok(result.clone())
}
fn output_amount(result: &Value, owner: Pubkey, rent: u64) -> Result<u64> {
    let acct = &result["accounts"][0];
    ensure!(
        acct["owner"] == spl_token_interface::id().to_string() && acct["data"][1] == "base64",
        "Unexpected simulated token account."
    );
    let raw = B64.decode(
        acct["data"][0]
            .as_str()
            .context("Missing simulated token account")?,
    )?;
    ensure!(
        raw.len() == 165
            && &raw[0..32] == WSOL.as_ref()
            && &raw[32..64] == owner.as_ref()
            && raw[108] == 1
            && raw[109..113] == 1u32.to_le_bytes()
            && raw[113..121] == rent.to_le_bytes(),
        "Unexpected wrapped SOL account or owner."
    );
    let amount = u64::from_le_bytes(raw[64..72].try_into()?);
    ensure!(
        amount > 0 && acct["lamports"].as_u64().and_then(|v| v.checked_sub(rent)) == Some(amount),
        "Amount is too small or simulated output is inconsistent."
    );
    Ok(amount)
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub enum SwapStatus {
    Pending,
    Finalized,
    Failed,
    Expired,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SwapReceipt {
    pub signature: Signature,
    pub amount: u64,
    #[serde(default)]
    pub expected: u64,
    pub minimum: u64,
    #[serde(default)]
    pub sponsor_fee_neiro: Option<u64>,
    pub status: SwapStatus,
    expiry: u64,
}

#[derive(Clone)]
pub struct SwapService {
    wallet: OperatorSigner,
    route: OperatorRpcRoute,
    journal: PathBuf,
    lock: Arc<tokio::sync::Mutex<()>>,
}
impl SwapService {
    pub(crate) fn new(wallet: impl Into<OperatorSigner>, route: OperatorRpcRoute, dir: &Path) -> Result<Self> {
        let wallet = wallet.into();
        ensure_secure_dir(dir)?;
        let journal = dir.join(format!("swap-{}.json", wallet.pubkey()));
        Ok(Self {
            wallet,
            route,
            journal,
            lock: Default::default(),
        })
    }
    fn rpc(&self) -> Arc<RpcClient> {
        self.route.0.read().unwrap().clone()
    }
    pub fn last_receipt(&self) -> Result<Option<SwapReceipt>> {
        read_receipt(&self.journal)
    }

    pub async fn quote(&self, amount: u64) -> Result<SwapQuote> {
        ensure!(amount > 0, "Enter an amount above zero.");
        ensure!(
            !self
                .last_receipt()?
                .is_some_and(|r| r.status == SwapStatus::Pending),
            "Check the pending swap before starting another."
        );
        let owner = self.wallet.pubkey();
        let rpc = self.rpc();
        mainnet(&rpc).await?;
        let mint = Pubkey::from_str(NEIRO_MINT)?;
        let source = rpc
            .get_account_with_commitment(&neiro_ata(&owner), CommitmentConfig::confirmed())
            .await
            .context("RPC could not read your NEIRO account. Try again.")?
            .value
            .context("This wallet has no NEIRO account. Receive NEIRO before swapping.")?;
        ensure!(
            source.owner == spl_token_interface::id()
                && source.data.len() == 165
                && source.data[0..32] == mint.to_bytes()
                && source.data[32..64] == owner.to_bytes()
                && source.data[108] == 1,
            "The NEIRO token account is unavailable or frozen."
        );
        let neiro_balance = u64::from_le_bytes(source.data[64..72].try_into()?);
        ensure!(
            neiro_balance >= amount,
            "Amount exceeds your NEIRO balance."
        );
        let (sol_balance, rent, account_rent, (block, expires)) = tokio::try_join!(
            rpc.get_balance_with_commitment(&owner, CommitmentConfig::confirmed()),
            rpc.get_minimum_balance_for_rent_exemption(165),
            rpc.get_minimum_balance_for_rent_exemption(0),
            rpc.get_latest_blockhash_with_commitment(CommitmentConfig::confirmed())
        )
        .context("Cannot get current swap terms")?;
        // Self-paid preview temporarily holds `rent` in the WSOL account while keeping the
        // owner system account at or above its own 0-byte rent-exempt minimum (`account_rent`).
        let min_sol = rent.saturating_add(account_rent).saturating_add(10_000);
        let seed = format!("{:032x}", rand::random::<u128>());
        if sol_balance.value < min_sol {
            return self
                .quote_rescue(&rpc, owner, neiro_balance, amount, rent, block, expires, &seed)
                .await;
        }
        let (preview, temp) = draft(owner, block, &seed, amount, 1, rent, false)?;
        let expected = output_amount(&simulate(&rpc, &preview, Some(temp)).await?, owner, rent)?;
        let minimum = expected - expected / 200;
        let (message, _) = draft(owner, block, &seed, amount, minimum, rent, true)?;
        let (_, fee) = tokio::try_join!(simulate(&rpc, &message, None), async {
            rpc.get_fee_for_message(&message)
                .await
                .context("Cannot estimate swap fee")
        })?;
        ensure!(
            (1..=10_000).contains(&fee),
            "Unexpected transaction fee; request a fresh quote."
        );
        Ok(SwapQuote {
            owner,
            message,
            expires,
            created: Instant::now(),
            amount,
            expected,
            minimum,
            rent,
            fee,
            sponsor: None,
        })
    }

    #[allow(clippy::too_many_arguments)]
    async fn quote_rescue(
        &self,
        rpc: &RpcClient,
        owner: Pubkey,
        neiro_balance: u64,
        requested_amount: u64,
        rent: u64,
        block: Hash,
        expires: u64,
        seed: &str,
    ) -> Result<SwapQuote> {
        let http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(8))
            .build()
            .context("Cannot initialize HTTP client for gasless rescue swap")?;
        let candidates = discover_rescue_sponsor_urls(&http, owner).await;
        let mut last_err = anyhow!(
            "No peer NPN operator is available to sponsor a 0-SOL rescue swap right now."
        );

        for url in candidates {
            let attempt: Result<SwapQuote> = async {
                let signer_info = kora_rpc_call(&http, &url, "getPayerSigner", json!([])).await?;
                let sponsor_payer = Pubkey::from_str(
                    signer_info
                        .get("signer_address")
                        .and_then(|v| v.as_str())
                        .context("Peer operator omitted signer_address")?,
                )?;
                let sponsor_payment = Pubkey::from_str(
                    signer_info
                        .get("payment_address")
                        .and_then(|v| v.as_str())
                        .unwrap_or_else(|| {
                            signer_info
                                .get("signer_address")
                                .and_then(|v| v.as_str())
                                .unwrap_or_default()
                        }),
                )?;
                ensure!(
                    sponsor_payer != owner,
                    "Peer operator resolved to this wallet"
                );

                // First preview using requested_amount to estimate SOL output and build a realistic fee probe.
                let (preview, temp) = draft_rescue(
                    owner,
                    sponsor_payer,
                    sponsor_payment,
                    block,
                    seed,
                    requested_amount,
                    1,
                    rent,
                    0,
                    false,
                )?;
                let mut expected =
                    output_amount(&simulate(rpc, &preview, Some(temp)).await?, owner, rent)?;
                let mut minimum = expected - expected / 200;

                let (probe_msg, _) = draft_rescue(
                    owner,
                    sponsor_payer,
                    sponsor_payment,
                    block,
                    seed,
                    requested_amount,
                    minimum,
                    rent,
                    1_000_000,
                    true,
                )?;
                let probe_tx = TransactionUtil::new_unsigned_versioned_transaction(
                    VersionedMessage::Legacy(probe_msg),
                );
                let probe_wire = TransactionUtil::encode_versioned_transaction(&probe_tx)?;
                let est = kora_rpc_call(
                    &http,
                    &url,
                    "estimateTransactionFee",
                    json!({
                        "transaction": probe_wire,
                        "fee_token": NEIRO_MINT,
                        "signer_key": sponsor_payer.to_string(),
                        "sig_verify": false,
                    }),
                )
                .await?;
                let raw_fee = est
                    .get("fee_in_token")
                    .and_then(|v| v.as_u64())
                    .context("Peer operator did not quote a NEIRO fee")?;
                // Add a 2% safety buffer so minor SOL/NEIRO price ticks between quote and submit never reject.
                let sponsor_fee_neiro = raw_fee
                    .saturating_mul(102)
                    .saturating_add(99)
                    / 100;
                ensure!(
                    sponsor_fee_neiro > 0 && sponsor_fee_neiro <= MAX_RESCUE_FEE_NEIRO,
                    "Peer operator quoted an unusually high fee ({} NEIRO).",
                    units(sponsor_fee_neiro, 6)
                );
                ensure!(
                    neiro_balance > sponsor_fee_neiro,
                    "Need more than {} NEIRO to cover the gasless swap fee.",
                    units(sponsor_fee_neiro, 6)
                );

                // If user requested "All" (or amount + fee > balance), trim swap_amount so total fits.
                let swap_amount = if requested_amount.saturating_add(sponsor_fee_neiro) > neiro_balance {
                    let trimmed = neiro_balance.saturating_sub(sponsor_fee_neiro);
                    ensure!(
                        trimmed > 0,
                        "Need more NEIRO to cover both the swap and {} NEIRO gasless fee.",
                        units(sponsor_fee_neiro, 6)
                    );
                    let (trimmed_preview, trimmed_temp) = draft_rescue(
                        owner,
                        sponsor_payer,
                        sponsor_payment,
                        block,
                        seed,
                        trimmed,
                        1,
                        rent,
                        0,
                        false,
                    )?;
                    expected = output_amount(
                        &simulate(rpc, &trimmed_preview, Some(trimmed_temp)).await?,
                        owner,
                        rent,
                    )?;
                    minimum = expected - expected / 200;
                    trimmed
                } else {
                    requested_amount
                };

                let (message, _) = draft_rescue(
                    owner,
                    sponsor_payer,
                    sponsor_payment,
                    block,
                    seed,
                    swap_amount,
                    minimum,
                    rent,
                    sponsor_fee_neiro,
                    true,
                )?;
                simulate(rpc, &message, None).await?;
                Ok(SwapQuote {
                    owner,
                    message,
                    expires,
                    created: Instant::now(),
                    amount: swap_amount,
                    expected,
                    minimum,
                    rent: 0,
                    fee: 0,
                    sponsor: Some(RescueSponsor {
                        url: url.clone(),
                        payer: sponsor_payer,
                        fee_neiro: sponsor_fee_neiro,
                    }),
                })
            }
            .await;

            match attempt {
                Ok(quote) => return Ok(quote),
                Err(err) => {
                    last_err = err;
                }
            }
        }
        Err(last_err)
    }

    pub async fn submit(&self, approval: ApprovedSwap) -> Result<SwapReceipt> {
        let _guard = self.lock.lock().await;
        let q = approval.0;
        ensure!(
            q.owner == self.wallet.pubkey() && q.seconds_remaining() > 0,
            "Quote expired or wallet changed. Request a fresh quote."
        );
        ensure!(
            !self
                .last_receipt()?
                .is_some_and(|r| r.status == SwapStatus::Pending),
            "A previous swap is pending."
        );
        let rpc = self.rpc();
        mainnet(&rpc).await?;
        simulate(&rpc, &q.message, None).await?;
        let height = rpc
            .get_block_height_with_commitment(CommitmentConfig::confirmed())
            .await
            .context("Cannot verify quote expiry")?;
        ensure!(
            height.saturating_add(5) < q.expires && q.seconds_remaining() > 0,
            "Quote expired. Request a fresh quote."
        );
        if let Some(sponsor) = q.sponsor {
            let expected_msg_bytes = q.message.serialize();
            let partial_tx = self
                .wallet
                .partial(VersionedMessage::Legacy(q.message))
                .await?;
            let wire = TransactionUtil::encode_versioned_transaction(&partial_tx)?;
            let http = reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .timeout(Duration::from_secs(20))
                .build()
                .context("Cannot initialize HTTP client for gasless rescue submit")?;
            let result = kora_rpc_call(
                &http,
                &sponsor.url,
                "signAndSendTransaction",
                json!({
                    "transaction": wire,
                    "signer_key": sponsor.payer.to_string(),
                    "sig_verify": false,
                }),
            )
            .await
            .context("Peer operator failed to cosign and send the gasless rescue swap")?;
            let sig_str = result
                .get("signature")
                .and_then(|v| v.as_str())
                .context("Peer operator did not return a transaction signature")?;
            let signature =
                Signature::from_str(sig_str).context("Invalid signature from peer operator")?;
            ensure!(
                signature.verify(sponsor.payer.as_ref(), &expected_msg_bytes),
                "Peer operator signature does not match our reviewed rescue swap transaction."
            );
            if let Some(signed_b64) = result.get("signed_transaction").and_then(|v| v.as_str()) {
                let signed_tx = TransactionUtil::decode_b64_transaction(signed_b64)
                    .context("Peer operator returned an unreadable signed transaction")?;
                ensure!(
                    signed_tx.message.serialize() == expected_msg_bytes
                        && signed_tx.signatures.first() == Some(&signature),
                    "Peer operator returned an altered transaction."
                );
            }
            let receipt = SwapReceipt {
                signature,
                amount: q.amount,
                expected: q.expected,
                minimum: q.minimum,
                sponsor_fee_neiro: Some(sponsor.fee_neiro),
                status: SwapStatus::Pending,
                expiry: q.expires,
            };
            save_receipt(&self.journal, &receipt)?;
            return Ok(receipt);
        }
        let tx = self.wallet.single(VersionedMessage::Legacy(q.message)).await?;
        let mut receipt = SwapReceipt {
            signature: tx.signatures[0],
            amount: q.amount,
            expected: q.expected,
            minimum: q.minimum,
            sponsor_fee_neiro: None,
            status: SwapStatus::Pending,
            expiry: q.expires,
        };
        save_receipt(&self.journal, &receipt)?;
        let status = send_once(&rpc, &tx).await;
        if status != SwapStatus::Pending {
            receipt.status = status;
            save_receipt(&self.journal, &receipt)?;
        }
        Ok(receipt)
    }
    /// Reconcile the saved signature without submitting or authorizing another transaction.
    pub async fn wait_receipt(
        &self,
        confirmer: &crate::WsTransactionConfirmer,
        previously_submitted: bool,
    ) -> Result<Option<SwapReceipt>> {
        let _guard = self.lock.lock().await;
        let Some(mut receipt) = self.last_receipt()? else {
            return Ok(None);
        };
        if receipt.status == SwapStatus::Pending {
            let rpc = crate::swap::receipt_rpc(&self.route);
            mainnet(&rpc).await?;
            receipt.status = crate::swap::wait_finalized(
                &rpc,
                confirmer,
                receipt.signature,
                receipt.expiry,
                previously_submitted,
            )
            .await?;
            if receipt.status != SwapStatus::Pending {
                save_receipt(&self.journal, &receipt)?;
            }
        }
        Ok(Some(receipt))
    }

    pub async fn check_receipt(&self) -> Result<Option<SwapReceipt>> {
        let _guard = self.lock.lock().await;
        let Some(mut receipt) = self.last_receipt()? else {
            return Ok(None);
        };
        if receipt.status != SwapStatus::Pending {
            return Ok(Some(receipt));
        }
        let rpc = self.rpc();
        mainnet(&rpc).await?;
        receipt.status = receipt_status(&rpc, receipt.signature, receipt.expiry).await?;
        if receipt.status != SwapStatus::Pending {
            save_receipt(&self.journal, &receipt)?;
        }
        Ok(Some(receipt))
    }
}

pub(crate) async fn send_once(rpc: &RpcClient, tx: &VersionedTransaction) -> SwapStatus {
    let config = RpcSendTransactionConfig {
        skip_preflight: false,
        preflight_commitment: Some(CommitmentConfig::confirmed().commitment),
        ..Default::default()
    };
    match rpc.send_transaction_with_config(tx, config).await {
        Err(err) if err.get_transaction_error().is_some_and(|e| e != solana_sdk::transaction::TransactionError::AlreadyProcessed) => SwapStatus::Failed,
        // A timeout or mismatched provider response cannot rule out delivery.
        // Reconcile the locally derived and durably recorded signature.
        _ => SwapStatus::Pending,
    }
}

// A settings change switches both the push channel and any HTTP recovery reads
// for an already-approved transaction.
pub(crate) fn receipt_rpc(route: &OperatorRpcRoute) -> RpcClient {
    RpcClient::new_sender(
        route.clone(),
        solana_rpc_client::rpc_client::RpcClientConfig::with_commitment(
            CommitmentConfig::finalized(),
        ),
    )
}

pub(crate) async fn wait_finalized(
    rpc: &RpcClient,
    confirmer: &crate::WsTransactionConfirmer,
    signature: Signature,
    expiry: u64,
    previously_submitted: bool,
) -> Result<SwapStatus> {
    use crate::ws_confirm::SignatureOutcome;
    use std::time::Duration;
    let watch = confirmer
        .watch(signature, CommitmentConfig::finalized())
        .await;
    if let Some(mut watch) = watch {
        let mut outcome = watch.ready();
        if outcome.is_none() && previously_submitted {
            // The signature may already have finalized before this process or dialog opened.
            if let Ok(status) = receipt_status(rpc, signature, expiry).await {
                if status != SwapStatus::Pending {
                    return Ok(status);
                }
            }
        }
        if outcome.is_none() {
            outcome = watch.wait(Duration::from_secs(40)).await;
        }
        if let Some(outcome) = outcome {
            return Ok(match outcome {
                SignatureOutcome::Landed => SwapStatus::Finalized,
                SignatureOutcome::Failed(_) => SwapStatus::Failed,
            });
        }
    }
    for delay in [0, 3, 7, 15, 30] {
        tokio::time::sleep(Duration::from_secs(delay)).await;
        let status = receipt_status(rpc, signature, expiry).await;
        if let Ok(SwapStatus::Pending) = status {
            continue;
        }
        if status.is_ok() || delay == 30 {
            return status;
        }
    }
    Ok(SwapStatus::Pending)
}

pub(crate) async fn receipt_status(
    rpc: &RpcClient,
    signature: Signature,
    expiry: u64,
) -> Result<SwapStatus> {
    let sigs = [signature];
    let mut status = SwapStatus::Pending;
    let first = rpc
        .get_signature_statuses_with_history(&sigs)
        .await
        .context("Cannot check transaction receipt")?
        .value
        .into_iter()
        .next()
        .context("Missing signature status")?;
    if let Some(s) = first {
        if s.satisfies_commitment(CommitmentConfig::finalized())
            && s.confirmation_status()
                == solana_rpc_client::api::response::TransactionConfirmationStatus::Finalized
        {
            status = if s.err.is_some() {
                SwapStatus::Failed
            } else {
                SwapStatus::Finalized
            };
        }
    } else if rpc
        .get_block_height_with_commitment(CommitmentConfig::finalized())
        .await
        .context("Cannot check transaction expiry")?
        > expiry
    {
        let again = rpc
            .get_signature_statuses_with_history(&sigs)
            .await
            .context("Cannot confirm transaction expiry")?;
        if matches!(again.value.as_slice(), [None]) {
            status = SwapStatus::Expired
        }
    }
    Ok(status)
}

pub(crate) fn read_receipt<T: serde::de::DeserializeOwned>(path: &Path) -> Result<Option<T>> {
    match std::fs::read(path) {
        Ok(bytes) => Ok(Some(serde_json::from_slice(&bytes).context(
            "Wallet receipt is unreadable. Check it before starting another transaction.",
        )?)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(_) => Err(anyhow!("Cannot read wallet receipt.")),
    }
}
pub(crate) fn save_receipt<T: Serialize>(path: &Path, receipt: &T) -> Result<()> {
    write_secure_file(path, &serde_json::to_vec(receipt)?)
        .context("Could not save your wallet receipt")?;
    #[cfg(unix)]
    if let Some(parent) = path.parent() {
        std::fs::File::open(parent)?
            .sync_all()
            .context("Could not persist the wallet receipt directory")?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use solana_sdk::signature::{Keypair, Signer};
    use super::*;
    use crate::owner_auth::OwnerAuthError;
    use solana_rpc_client::{
        api::client_error::Result as RpcResult,
        rpc_client::RpcClientConfig,
        rpc_sender::{RpcSender, RpcTransportStats},
    };
    use std::sync::{Mutex, RwLock};
    const RENT: u64 = 2_039_280;
    const EXPECTED: u64 = 12_345_600;
    const INPUT: u64 = 1_123_456;

    fn token_account(mint: Pubkey, owner: Pubkey, amount: u64, native: bool) -> Value {
        let mut data = [0; 165];
        data[..32].copy_from_slice(mint.as_ref());
        data[32..64].copy_from_slice(owner.as_ref());
        data[64..72].copy_from_slice(&amount.to_le_bytes());
        data[108] = 1;
        if native {
            data[109..113].copy_from_slice(&1u32.to_le_bytes());
            data[113..121].copy_from_slice(&RENT.to_le_bytes());
        }
        json!({"owner":spl_token_interface::id().to_string(), "executable":false,
          "data":[B64.encode(data),"base64"], "rentEpoch":0, "lamports": RENT + if native { amount } else { 0 }})
    }

    #[derive(Default)]
    struct State {
        simulated: Vec<Vec<u8>>,
        sent: usize,
        finalized: bool,
        expired: bool,
    }

    struct Chain {
        owner: Pubkey,
        state: Arc<Mutex<State>>,
    }
    #[async_trait::async_trait]
    impl RpcSender for Chain {
        async fn send(&self, request: RpcRequest, params: Value) -> RpcResult<Value> {
            let context = |value: Value| json!({"context":{"slot":123}, "value":value});
            let mut s = self.state.lock().unwrap();
            let response = match request {
                RpcRequest::GetGenesisHash => json!(MAINNET_GENESIS),
                RpcRequest::GetAccountInfo => {
                    assert_eq!(params[0], neiro_ata(&self.owner).to_string());
                    context(token_account(
                        NEIRO_MINT.parse().unwrap(),
                        self.owner,
                        INPUT,
                        false,
                    ))
                }
                RpcRequest::GetMinimumBalanceForRentExemption => {
                    if params[0] == json!(0) {
                        json!(890_880)
                    } else {
                        json!(RENT)
                    }
                }
                RpcRequest::GetLatestBlockhash => context(
                    json!({"blockhash":Hash::new_unique().to_string(),"lastValidBlockHeight":100}),
                ),
                RpcRequest::GetFeeForMessage => context(json!(5000)),
                RpcRequest::GetBlockHeight => {
                    if s.expired {
                        json!(101)
                    } else {
                        json!(50)
                    }
                }
                RpcRequest::SimulateTransaction => {
                    let wire = B64.decode(params[0].as_str().unwrap()).unwrap();
                    assert_eq!(wire[0], 1);
                    assert_eq!(wire[1..65], [0; 64]);
                    s.simulated.push(wire[65..].to_vec());
                    if params[1].get("accounts").is_some() {
                        context(
                            json!({"err":null,"accounts":[token_account(WSOL, self.owner, EXPECTED, true)]}),
                        )
                    } else {
                        context(json!({"err":null}))
                    }
                }
                RpcRequest::SendTransaction => {
                    let wire = B64.decode(params[0].as_str().unwrap()).unwrap();
                    assert_eq!(params[1]["skipPreflight"], false);
                    assert_eq!(wire[0], 1);
                    let sig = Signature::try_from(&wire[1..65]).unwrap();
                    assert!(sig.verify(self.owner.as_ref(), &wire[65..]));
                    assert_eq!(wire[65..], *s.simulated.last().unwrap());
                    s.sent += 1;
                    // Simulate a lost acknowledgement after a potential submission.
                    return Err(std::io::Error::from(std::io::ErrorKind::ConnectionReset).into());
                }
                RpcRequest::GetSignatureStatuses => {
                    assert_eq!(params[1]["searchTransactionHistory"], true);
                    if s.finalized {
                        context(
                            json!([{"slot":100,"confirmations":null,"status":{"Ok":null},"err":null,"confirmationStatus":"finalized"}]),
                        )
                    } else {
                        context(json!([null]))
                    }
                }
                RpcRequest::GetBalance => context(json!(10_000_000)),
                _ => panic!("Unexpected simulated RPC method {request:?}"),
            };
            Ok(response)
        }
        fn get_transport_stats(&self) -> RpcTransportStats {
            RpcTransportStats::default()
        }
        fn url(&self) -> String {
            "mock://swap".to_owned()
        }
    }

    fn fixture() -> (tempfile::TempDir, SwapService, Arc<Mutex<State>>) {
        let dir = tempfile::tempdir().unwrap();
        let wallet = Arc::new(Keypair::new());
        let state = Arc::new(Mutex::new(State::default()));
        let sender = Chain {
            owner: wallet.pubkey(),
            state: state.clone(),
        };
        let rpc = RpcClient::new_sender(
            sender,
            RpcClientConfig::with_commitment(CommitmentConfig::confirmed()),
        );
        let service = SwapService {
            wallet: wallet.into(),
            route: OperatorRpcRoute(Arc::new(RwLock::new(Arc::new(rpc)))),
            journal: dir.path().join("receipt.json"),
            lock: Default::default(),
        };
        (dir, service, state)
    }

    struct Auth(bool);
    impl OwnerAuthorizer for Auth {
        fn authorize(&self, reason: &str) -> std::result::Result<(), OwnerAuthError> {
            assert!(reason.contains("1.123456 NEIRO"));
            assert!(reason.contains("0.012283872 SOL"));
            if self.0 {
                Ok(())
            } else {
                Err(OwnerAuthError::Cancelled)
            }
        }
    }

    #[tokio::test]
    async fn review_owner_approval_signed_message_and_lost_ack_recovery() {
        let (_dir, service, state) = fixture();
        assert!(service.quote(INPUT + 1).await.is_err());
        assert!(service
            .quote(INPUT)
            .await
            .unwrap()
            .approve(&Auth(false))
            .is_err());
        assert_eq!(state.lock().unwrap().sent, 0);
        assert!(service.last_receipt().unwrap().is_none());

        let quote = service.quote(INPUT).await.unwrap();
        assert_eq!(quote.minimum(), EXPECTED - EXPECTED / 200);
        assert_eq!(quote.expected(), EXPECTED);
        assert_eq!(quote.fee(), 5000);
        assert_eq!(quote.rent(), RENT);

        let reviewed = quote.message.serialize();
        let approved = quote.approve(&Auth(true)).unwrap();
        let receipt = service.submit(approved).await.unwrap();
        assert_eq!(receipt.status, SwapStatus::Pending);
        assert_eq!(state.lock().unwrap().simulated.last().unwrap(), &reviewed);
        assert_eq!(
            service.last_receipt().unwrap().unwrap().signature,
            receipt.signature
        );
        assert!(service.quote(INPUT).await.is_err());
        // A new receiver for the same wallet reads the persisted receipt and only polls it.
        let restored = SwapService {
            lock: Default::default(),
            ..service
        };
        assert_eq!(
            restored.check_receipt().await.unwrap().unwrap().status,
            SwapStatus::Pending
        );
        state.lock().unwrap().finalized = true;
        assert_eq!(
            restored.check_receipt().await.unwrap().unwrap().status,
            SwapStatus::Finalized
        );
        assert_eq!(
            restored.last_receipt().unwrap().unwrap().status,
            SwapStatus::Finalized
        );
        assert_eq!(state.lock().unwrap().sent, 1);
    }

    #[tokio::test]
    async fn refuses_expired_quote_and_reconciles_absent_signature_after_expiry() {
        let (_dir, service, state) = fixture();
        let approval = service
            .quote(INPUT)
            .await
            .unwrap()
            .approve(&Auth(true))
            .unwrap();
        state.lock().unwrap().expired = true;
        assert!(service.submit(approval).await.is_err());
        assert_eq!(state.lock().unwrap().sent, 0);
        assert!(service.last_receipt().unwrap().is_none());
        state.lock().unwrap().expired = false;
        let approval = service
            .quote(INPUT)
            .await
            .unwrap()
            .approve(&Auth(true))
            .unwrap();
        service.submit(approval).await.unwrap();
        state.lock().unwrap().expired = true;
        assert_eq!(
            service.check_receipt().await.unwrap().unwrap().status,
            SwapStatus::Expired
        );
        assert_eq!(state.lock().unwrap().sent, 1);
    }

    #[test]
    fn exact_decimal_inputs_and_owned_wrapped_account() {
        assert_eq!(parse_neiro(".000001").unwrap(), 1);
        assert_eq!(parse_neiro("18446744073709.551615").unwrap(), u64::MAX);
        assert_eq!(units(u64::MAX, 6), "18446744073709.551615");
        for bad in [
            "0",
            "-1",
            "1e9",
            "inf",
            "1.0000001",
            "18446744073709.551616",
        ] {
            assert!(parse_neiro(bad).is_err());
        }
        let owner = Pubkey::new_unique();
        let native = token_account(WSOL, owner, EXPECTED, true);
        assert_eq!(
            output_amount(&json!({"accounts":[native]}), owner, RENT).unwrap(),
            EXPECTED
        );
        assert!(output_amount(&json!({"accounts":[native]}), Pubkey::new_unique(), RENT).is_err());
        let mut bad = native.clone();
        bad["lamports"] = json!(5);
        assert!(output_amount(&json!({"accounts":[bad]}), owner, RENT).is_err());
    }

    #[test]
    fn final_instructions_pin_program_pool_amount_minimum_and_refund_to_payer() {
        let owner = Pubkey::new_unique();
        let (msg, temp) = draft(
            owner,
            Hash::new_unique(),
            "0123456789abcdef0123456789abcdef",
            INPUT,
            123,
            RENT,
            true,
        )
        .unwrap();
        assert_eq!(msg.header.num_required_signatures, 1);
        assert_eq!(msg.account_keys[0], owner);
        assert_eq!(msg.instructions.len(), 4);
        let swap = &msg.instructions[2];
        assert_eq!(
            msg.account_keys[usize::from(swap.program_id_index)],
            RAYDIUM
        );
        let keys = |ix: &solana_sdk::message::compiled_instruction::CompiledInstruction| {
            ix.accounts
                .iter()
                .map(|n| msg.account_keys[usize::from(*n)])
                .collect::<Vec<_>>()
        };
        assert_eq!(
            keys(swap),
            vec![
                spl_token_interface::id(),
                POOL,
                AUTHORITY,
                VAULT_A,
                VAULT_B,
                neiro_ata(&owner),
                temp,
                owner
            ]
        );
        assert_eq!(swap.data[0], 16);
        assert_eq!(&swap.data[1..9], &INPUT.to_le_bytes());
        assert_eq!(&swap.data[9..17], &123u64.to_le_bytes());
        let close = &msg.instructions[3];
        assert_eq!(
            msg.account_keys[usize::from(close.program_id_index)],
            spl_token_interface::id()
        );
        assert_eq!(keys(close), vec![temp, owner, owner]);
        assert_eq!(close.data, vec![9]);
    }

    #[test]
    fn rescue_swap_instructions_front_and_refund_exact_rent_and_fee_to_sponsor() {
        let owner = Pubkey::new_unique();
        let sponsor = Pubkey::new_unique();
        let sponsor_payment = Pubkey::new_unique();
        let fee_neiro = 4_224_191u64;
        let (msg, temp) = draft_rescue(
            owner,
            sponsor,
            sponsor_payment,
            Hash::new_unique(),
            "0123456789abcdef0123456789abcdef",
            INPUT,
            123,
            RENT,
            fee_neiro,
            true,
        )
        .unwrap();
        assert_eq!(msg.header.num_required_signatures, 2);
        assert_eq!(msg.account_keys[0], sponsor);
        assert_eq!(msg.account_keys[1], owner);
        assert_eq!(msg.instructions.len(), 6);
        let keys = |ix: &solana_sdk::message::compiled_instruction::CompiledInstruction| {
            ix.accounts
                .iter()
                .map(|n| msg.account_keys[usize::from(*n)])
                .collect::<Vec<_>>()
        };
        // ix 2: Raydium SwapBaseInV2
        assert_eq!(
            msg.account_keys[usize::from(msg.instructions[2].program_id_index)],
            RAYDIUM
        );
        assert_eq!(msg.instructions[2].data[0], 16);
        // ix 3: close WSOL temp -> owner
        assert_eq!(keys(&msg.instructions[3]), vec![temp, owner, owner]);
        // ix 4: SystemProgram::transfer exact rent from owner -> sponsor
        assert_eq!(
            msg.account_keys[usize::from(msg.instructions[4].program_id_index)],
            solana_system_interface::program::id()
        );
        assert_eq!(keys(&msg.instructions[4]), vec![owner, sponsor]);
        assert_eq!(&msg.instructions[4].data[4..12], &RENT.to_le_bytes());
        // ix 5: SPL transfer_checked exact fee_neiro from owner NEIRO ATA -> sponsor payment NEIRO ATA
        assert_eq!(
            msg.account_keys[usize::from(msg.instructions[5].program_id_index)],
            spl_token_interface::id()
        );
        assert_eq!(
            keys(&msg.instructions[5]),
            vec![
                neiro_ata(&owner),
                Pubkey::from_str(NEIRO_MINT).unwrap(),
                neiro_ata(&sponsor_payment),
                owner,
            ]
        );
        assert_eq!(msg.instructions[5].data[0], 12); // TransferChecked tag
        assert_eq!(&msg.instructions[5].data[1..9], &fee_neiro.to_le_bytes());
        assert_eq!(msg.instructions[5].data[9], 6); // NEIRO decimals
        // Refuse self-sponsorship
        assert!(draft_rescue(
            owner,
            owner,
            sponsor_payment,
            Hash::new_unique(),
            "0123456789abcdef0123456789abcdef",
            INPUT,
            123,
            RENT,
            fee_neiro,
            true,
        )
        .is_err());
        // Refuse abusive fee above cap
        assert!(draft_rescue(
            owner,
            sponsor,
            sponsor_payment,
            Hash::new_unique(),
            "0123456789abcdef0123456789abcdef",
            INPUT,
            123,
            RENT,
            MAX_RESCUE_FEE_NEIRO + 1,
            true,
        )
        .is_err());
        // Strict SSRF URL filter for peer rescue sponsors
        assert!(is_public_https_url("https://mc-9shxc35c6x.b-cdn.net/"));
        assert!(is_public_https_url("https://relay.neiropay.com/n/abc"));
        for bad in [
            "http://mc-9shxc35c6x.b-cdn.net/",
            "https://127.0.0.1/",
            "https://169.254.169.254/latest/meta-data/",
            "https://172.16.0.1/",
            "https://[::1]/",
            "https://localhost/",
            "https://evil.internal/",
            "https://user:pass@mc-9shxc35c6x.b-cdn.net/",
            "https://mc-9shxc35c6x.b-cdn.net:8443/",
            "https://mc-9shxc35c6x.b-cdn.net/?x=1",
        ] {
            assert!(!is_public_https_url(bad), "expected {bad} to be rejected");
        }
    }
}
