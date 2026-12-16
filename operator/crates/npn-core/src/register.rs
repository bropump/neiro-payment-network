mod leave;
pub use leave::LeaveQuote;
pub(crate) use leave::remove_listing;
use crate::{
    config::{
        redact_rpc_url, validate_rpc_url, OperatorConfig, PricingConfig, MAINNET_GENESIS,
        NEIRO_MINT, SPL_RECORD_PROGRAM,
    },
    ws_confirm::WsTransactionConfirmer,
};
use crate::operator_signer::OperatorSigning;
use anyhow::{anyhow, ensure, Context, Result};
#[cfg(test)]
use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use serde_json::{json, Value};
use solana_account_decoder_client_types::{UiAccountEncoding, UiDataSliceConfig};
use solana_commitment_config::CommitmentConfig;
use solana_rpc_client::api::{
    config::{RpcAccountInfoConfig, RpcProgramAccountsConfig, RpcSendTransactionConfig},
    filter::{Memcmp, RpcFilterType},
};
use solana_rpc_client::nonblocking::rpc_client::RpcClient;
use solana_sdk::{
    instruction::{AccountMeta, Instruction},
    message::{Message, VersionedMessage},
    pubkey::Pubkey,
    signature::Keypair,
    transaction::VersionedTransaction,
};
use spl_associated_token_account_interface::{
    address::get_associated_token_address_with_program_id,
    instruction::create_associated_token_account_idempotent,
};
use std::{
    str::FromStr,
    sync::Arc,
    time::{Duration, Instant},
};

const RECORD_SEED: &str = "neiro-kora-fees";
const RECORD_HEADER: &[u8; 8] = b"NEIRO069";
const RECORD_ACCOUNT_SIZE: usize = 733;
const ATA_ACCOUNT_SIZE: usize = 165;

#[derive(Debug, Clone, Default)]
pub struct OnChainState {
    pub sol_lamports: u64,
    pub neiro_raw: u64,
    pub listed_on_chain: bool,
    pub listing_matches_url: bool,
    pub listing_terms: Option<Value>,
    pub has_neiro_ata: bool,
    pub record_rent: u64,
    pub ata_rent: u64,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct RpcProbeResult {
    pub ok: bool,
    pub display_url: String,
    pub latency_ms: u64,
    pub detail: String,
}

pub fn neiro_ata(payer: &Pubkey) -> Pubkey {
    let mint = Pubkey::from_str(NEIRO_MINT).expect("valid NEIRO mint");
    get_associated_token_address_with_program_id(payer, &mint, &spl_token_interface::id())
}

pub fn spl_record_address(payer: &Pubkey) -> Result<Pubkey> {
    let program = Pubkey::from_str(SPL_RECORD_PROGRAM)?;
    Ok(Pubkey::create_with_seed(payer, RECORD_SEED, &program)?)
}

// A create_with_seed string is limited to 32 bytes. Keep the payer as
// the record authority, with a different address for each installation.
fn node_seed(node: &Pubkey) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::new()
        .chain_update(b"npn-node-v7:")
        .chain_update(node.as_ref())
        .finalize();
    format!("{digest:x}")[..32].to_owned()
}

pub(crate) fn node_record_address(payer: &Pubkey, node: &Pubkey) -> Result<Pubkey> {
    ensure!(payer != node, "The installation key must be independent of its wallet");
    Ok(Pubkey::create_with_seed(payer, &node_seed(node), &SPL_RECORD_PROGRAM.parse()?)?)
}

/// Discover every on-chain SPL Record account whose authority (bytes 1..33) is `payer`.
/// Uses a zero-length `data_slice` so only account pubkeys are transferred.
/// Guarantees every listing sharing `payer` (legacy v5/v6 + all v7 node records) is
/// added to `disallowed_accounts` on startup even when multiple nodes share a signer.
pub async fn fetch_signer_record_accounts(
    rpc: &RpcClient,
    payer: &Pubkey,
) -> Result<Vec<Pubkey>> {
    let program = Pubkey::from_str(SPL_RECORD_PROGRAM)?;
    let config = RpcProgramAccountsConfig {
        filters: Some(vec![RpcFilterType::Memcmp(Memcmp::new_raw_bytes(
            1,
            payer.to_bytes().to_vec(),
        ))]),
        account_config: RpcAccountInfoConfig {
            encoding: Some(UiAccountEncoding::Base64),
            data_slice: Some(UiDataSliceConfig {
                offset: 0,
                length: 0,
            }),
            commitment: Some(CommitmentConfig::confirmed()),
            ..Default::default()
        },
        ..Default::default()
    };
    let accounts = rpc
        .get_program_ui_accounts_with_config(&program, config)
        .await
        .context("Failed to enumerate SPL Record accounts for operator signer")?;
    Ok(accounts.into_iter().map(|(pubkey, _)| pubkey).collect())
}

fn node_from_url(url: &str) -> Option<Pubkey> {
    let parsed = reqwest::Url::parse(url).ok()?;
    parsed.path().strip_prefix("/n/")?.parse().ok()
}

pub fn listing_terms_bytes(config: &OperatorConfig, payer: &Pubkey) -> Result<Vec<u8>> {
    listing_bytes(config, payer, false)
}

fn listing_bytes(config: &OperatorConfig, payer: &Pubkey, legacy: bool) -> Result<Vec<u8>> {
    let url = config.public_operator_url()?;
    let mut price = match &config.pricing {
        PricingConfig::Margin { markup_bps } => json!({
            "type": "margin",
            "margin": *markup_bps as f64 / 10_000.0
        }),
        PricingConfig::Fixed { amount_raw, strict } => json!({
            "type": "fixed",
            "amount": amount_raw,
            "token": NEIRO_MINT,
            "strict": strict
        }),
        PricingConfig::Free => json!({ "type": "free" }),
    };
    let mut oracle = json!("Jupiter");
    let mut payment = payer.to_string();
    if let Some((exact, source, destination)) = &config.policy_terms {
        price = exact.clone();
        oracle = source.clone();
        if let Some(address) = destination { payment = address.clone(); }
    }
    if price["type"] == "margin" {
        if let Some(n) = price["margin"].as_f64() {
            if n.fract() == 0.0 {
                price["margin"] = json!(n as u64);
            }
        }
    }
    let mut terms = json!({
        "v": 6,
        "operator": payer.to_string(),
        "payment": payment,
        "url": url,
        "mint": NEIRO_MINT,
        "genesis": MAINNET_GENESIS,
        "oracle": oracle,
        "price": price,
    });
    if !legacy {
        terms["v"] = json!(7);
        terms["node"] = json!(config.node_id.context("Missing installation identity")?.to_string());
    }
    // Android's JSONObject canonicalizer sorts the keys at every level.
    terms.sort_all_objects();
    Ok(serde_json::to_vec(&terms)?)
}

/// Canonical domain-separated proof message signed into SPL Record (`NEIRO069-MSG1\0`).
pub fn listing_proof_message(record: &Pubkey, terms: &[u8]) -> Result<Vec<u8>> {
    let genesis_bytes = bs58::decode(MAINNET_GENESIS)
        .into_vec()
        .context("Invalid genesis hash")?;
    Ok([
        b"NEIRO069-MSG1\0".as_slice(),
        record.as_ref(),
        genesis_bytes.as_slice(),
        terms,
    ]
    .concat())
}

impl OnChainState {
    fn legacy(&self) -> bool {
        self.listing_terms.as_ref().is_some_and(|terms| terms["v"] == 6)
    }

    fn target(&self, config: &OperatorConfig, payer: &Pubkey) -> Result<(Pubkey, Vec<u8>)> {
        let legacy = self.legacy();
        let node = config.node_id.context("Missing installation identity")?;
        let record = if legacy {
            ensure!(self.listing_terms.as_ref().and_then(|terms| terms["url"].as_str())
                    == Some(config.public_operator_url()?.as_str()),
                    "This wallet listing belongs to a different URL");
            spl_record_address(payer)?
        } else {
            node_record_address(payer, &node)?
        };
        Ok((record, listing_bytes(config, payer, legacy)?))
    }

    pub fn listing_current(&self, config: &OperatorConfig, payer: &Pubkey) -> Result<bool> {
        let expected: Value = serde_json::from_slice(&listing_bytes(config, payer, self.legacy())?)?;
        Ok(self.has_neiro_ata && self.listing_terms.as_ref() == Some(&expected))
    }
}

fn verified_terms(data: &[u8], record: &Pubkey, payer: &Pubkey) -> Option<Value> {
    let payload = data.get(33..)?;
    if payload.get(..8)? != RECORD_HEADER {
        return None;
    }
    let len = u16::from_le_bytes(payload.get(8..10)?.try_into().ok()?) as usize;
    let terms = payload.get(10..10 + len)?;
    let bytes: [u8; 64] = payload.get(10 + len..74 + len)?.try_into().ok()?;
    if payload.get(74 + len..)?.iter().any(|byte| *byte != 0) {
        return None;
    }
    let proof = listing_proof_message(record, terms).ok()?;
    if !solana_sdk::signature::Signature::from(bytes).verify(payer.as_ref(), &proof) {
        return None;
    }
    let mut v: Value = serde_json::from_slice(terms).ok()?;
    // Older operators serialized an integral margin as 0.0 or 1.0.
    if v["price"]["type"] == "margin" {
        if let Some(n) = v["price"]["margin"]
            .as_f64()
            .filter(|n| n.fract() == 0.0 && *n >= 0.0)
        {
            v["price"]["margin"] = json!(n as u64);
        }
    }
    match v["v"].as_u64()? {
        5 | 6 => {
            if *record != spl_record_address(payer).ok()? || v.get("node").is_some() {
                return None;
            }
            if v["v"] == 5 {
                v["anchor_slot"].as_u64()?;
                v["anchor_blockhash"].as_str()?.parse::<Pubkey>().ok()?;
                let obj = v.as_object_mut()?;
                obj.remove("anchor_slot");
                obj.remove("anchor_blockhash");
                obj.insert("v".into(), json!(6));
            }
        }
        7 => {
            let node: Pubkey = v["node"].as_str()?.parse().ok()?;
            if *record != node_record_address(payer, &node).ok()?
                || node_from_url(v["url"].as_str()?)? != node
            {
                return None;
            }
        }
        _ => return None,
    }
    if v["operator"] != payer.to_string()
        || v["genesis"] != MAINNET_GENESIS
        || v["mint"] != NEIRO_MINT
    {
        return None;
    }
    Some(v)
}

/// Read balances and both record formats in one round trip.
/// Used ONLY on startup, after a client payment/tx, or on explicit RefreshBalances.
pub async fn fetch_on_chain_state(
    rpc: &RpcClient,
    payer: &Pubkey,
    expected_url: &str,
) -> Result<OnChainState> {
    let ata = neiro_ata(payer);
    let record = spl_record_address(payer)?;
    let mut keys = vec![*payer, ata, record];
    if let Some(node) = node_from_url(expected_url) {
        keys.push(node_record_address(payer, &node)?);
    }
    let accounts = rpc
        .get_multiple_accounts_with_commitment(
            &keys,
            CommitmentConfig::confirmed(),
        )
        .await
        .context("Failed to fetch operator balances and listing")?
        .value;

    ensure!(accounts.len() == keys.len(), "Incomplete operator account snapshot");
    decode_on_chain_state(payer, expected_url, &accounts)
}

pub(crate) fn decode_on_chain_state(
    payer: &Pubkey, expected_url: &str, accounts: &[Option<solana_sdk::account::Account>],
) -> Result<OnChainState> {
    ensure!(accounts.len() >= 3, "Incomplete operator account snapshot");
    let sol_lamports = accounts
        .first()
        .and_then(|a| a.as_ref())
        .map(|a| a.lamports)
        .unwrap_or(0);

    let (neiro_raw, has_neiro_ata, ata_rent) = match accounts.get(1).and_then(|a| a.as_ref()) {
        Some(acc) => {
            let mint = Pubkey::from_str(NEIRO_MINT)?;
            ensure!(
                !acc.executable
                    && acc.owner == spl_token_interface::id()
                    && acc.data.len() == ATA_ACCOUNT_SIZE
                    && &acc.data[..32] == mint.as_ref()
                    && &acc.data[32..64] == payer.as_ref()
                    && acc.data[108] == 1
                    && (acc.data[129..133] == 0u32.to_le_bytes()
                        || (acc.data[129..133] == 1u32.to_le_bytes()
                            && &acc.data[133..165] == payer.as_ref())),
                "The NEIRO fee account has an unexpected mint, authority or state"
            );
            let amount = u64::from_le_bytes(acc.data[64..72].try_into()?);
            (amount, true, acc.lamports)
        }
        _ => (0, false, 0),
    };

    let (listing_terms, record_rent) = match select_listing(payer, expected_url, &accounts[2..])? {
        Some((terms, account)) => (Some(terms), account.lamports),
        None => (None, 0),
    };
    let listed_on_chain = listing_terms.is_some();
    let listing_matches_url =
        listing_terms.as_ref().and_then(|v| v["url"].as_str()) == Some(expected_url);
    Ok(OnChainState {
        sol_lamports,
        neiro_raw,
        listed_on_chain,
        listing_matches_url,
        listing_terms,
        has_neiro_ata,
        record_rent,
        ata_rent,
    })
}

/// A sibling's listing is never an update or close target. A matching
/// wallet-wide record remains usable until that installation migrates.
pub(crate) fn select_listing<'a>(
    payer: &Pubkey,
    expected_url: &str,
    records: &'a [Option<solana_sdk::account::Account>],
) -> Result<Option<(Value, &'a solana_sdk::account::Account)>> {
    let program = Pubkey::from_str(SPL_RECORD_PROGRAM)?;
    let checked = |account: &solana_sdk::account::Account, record: Pubkey| {
        if account.executable || account.owner != program || account.data.len() != RECORD_ACCOUNT_SIZE
            || account.data[0] != 1 || account.data.get(1..33) != Some(payer.as_ref())
        {
            return None;
        }
        verified_terms(&account.data, &record, payer)
    };
    if let Some(Some(account)) = records.get(1) {
        let node = node_from_url(expected_url).context("Invalid installation URL")?;
        let terms = checked(account, node_record_address(payer, &node)?)
            .context("Cannot verify this installation's signed listing")?;
        return Ok(Some((terms, account)));
    }
    if let Some(Some(account)) = records.first() {
        if let Some(terms) = checked(account, spl_record_address(payer)?) {
            if terms["url"] == expected_url {
                return Ok(Some((terms, account)));
            }
        }
    }
    Ok(None)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ListingQuote {
    pub rent: u64,
    #[serde(default)]
    pub fee_account_rent: u64,
    pub fee: u64,
    pub wallet_reserve: u64,
    #[serde(default)]
    review_id: [u8; 32],
}

impl ListingQuote {
    pub fn required(self) -> u64 {
        self.rent
            .saturating_add(self.fee)
            .saturating_add(self.wallet_reserve)
    }

    pub fn shortfall(self, balance: u64) -> u64 {
        self.required().saturating_sub(balance)
    }
}

struct ListingPlan {
    message: VersionedMessage,
    quote: ListingQuote,
    last_valid_height: u64,
}

async fn check_device_relay(config: &OperatorConfig, state: &OnChainState) -> Result<()> {
    use crate::config::HostingMode;
    if config.hosting_mode() == HostingMode::PublicServer || state.legacy() {
        return Ok(());
    }
    let node = config.node_id.context("Missing installation identity")?.to_string();
    let origin = config.normalized_relay_origin()?;
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(15))
        .tcp_nodelay(true)
        .build()?;
    let mut last_err = None;
    let mut fetched = None;
    for attempt in 0..3 {
        match crate::custom_relay::node_metadata(&client, &origin, &node).await {
            Ok(pair) => {
                fetched = Some(pair);
                break;
            }
            Err(err) => {
                last_err = Some(err);
                if attempt < 2 {
                    tokio::time::sleep(Duration::from_millis(400 * (attempt as u64 + 1))).await;
                }
            }
        }
    }
    let (status, metadata) = match fetched {
        Some(pair) => pair,
        None => return Err(last_err.unwrap_or_else(|| anyhow!("Could not reach the public operator URL"))),
    };
    ensure!(
        status == 200 && metadata["protocol"] == "npn-relay/2" && metadata["node"] == node,
        "Verify this installation’s relay in Settings before listing."
    );
    ensure!(
        metadata["listingVersion"] == 7,
        "{}",
        match config.hosting_mode() {
            HostingMode::Npn => "The NPN relay needs a device listing update. Retry after the rollout.",
            _ => "Update your relay to support version 7 device listings before publishing.",
        }
    );
    Ok(())
}

pub(crate) async fn listing_quote(
    rpc: &RpcClient,
    payer: Pubkey,
    config: &OperatorConfig,
    state: &OnChainState,
) -> Result<ListingQuote> {
    let (_, plan) = tokio::try_join!(
        check_device_relay(config, state),
        listing_plan(rpc, payer, config, state, &[0; 64]),
    )?;
    Ok(plan.quote)
}

async fn listing_plan(
    rpc: &RpcClient,
    payer: Pubkey,
    config: &OperatorConfig,
    state: &OnChainState,
    proof: &[u8],
) -> Result<ListingPlan> {
    let (record, terms) = state.target(config, &payer)?;
    ensure!(
        terms.len() + 74 <= 700 && proof.len() == 64,
        "Listing payload exceeds SPL Record limit"
    );
    let program = Pubkey::from_str(SPL_RECORD_PROGRAM)?;
    let mint = Pubkey::from_str(NEIRO_MINT)?;
    let token = spl_token_interface::id();

    let mut instructions = Vec::new();
    if !state.has_neiro_ata {
        instructions.push(create_associated_token_account_idempotent(
            &payer, &payer, &mint, &token,
        ));
    }

    // Independent rent and freshness reads cost one round trip. Only the
    // transaction fee depends on the resulting message.
    let rent = |size: usize, needed: bool, label: &'static str| async move {
        if !needed {
            return Ok(0);
        }
        rpc.get_minimum_balance_for_rent_exemption(size).await.context(label)
    };
    let (record_rent, ata_rent, wallet_reserve, (blockhash, last_valid_height)) = tokio::try_join!(
        rent(RECORD_ACCOUNT_SIZE, state.record_rent == 0, "Could not quote listing rent"),
        rent(ATA_ACCOUNT_SIZE, !state.has_neiro_ata, "Could not quote token account rent"),
        rent(0, true, "Could not quote wallet reserve"),
        async {
            rpc.get_latest_blockhash_with_commitment(CommitmentConfig::confirmed())
                .await.context("Could not get a fresh mainnet blockhash")
        }
    )?;
    if state.record_rent == 0 {
        instructions.push(
            solana_system_interface::instruction::create_account_with_seed(
                &payer,
                &record,
                &payer,
                &node_seed(&config.node_id.context("Missing installation identity")?),
                record_rent,
                RECORD_ACCOUNT_SIZE as u64,
                &program,
            ),
        );
        instructions.push(Instruction::new_with_bytes(
            program,
            &[0],
            vec![
                AccountMeta::new(record, false),
                AccountMeta::new_readonly(payer, false),
            ],
        ));
    }

    let terms_value: Value = serde_json::from_slice(&terms)?;
    let write = state.listing_terms.as_ref() != Some(&terms_value);
    if write {
        // A created record is already zero-filled. On updates, clear all bytes after
        // the new signature because the registry rejects nonzero trailing padding.
        let write_len = if state.record_rent == 0 {
            74 + terms.len()
        } else {
            700
        };
        let mut data = vec![0u8; 13 + write_len];
        data[0] = 1; // SPL Record Write instruction
        data[9..13].copy_from_slice(&(write_len as u32).to_le_bytes());
        data[13..21].copy_from_slice(RECORD_HEADER);
        data[21..23].copy_from_slice(&(terms.len() as u16).to_le_bytes());
        data[23..23 + terms.len()].copy_from_slice(&terms);
        data[23 + terms.len()..87 + terms.len()].copy_from_slice(proof);
        instructions.push(Instruction::new_with_bytes(
            program,
            &data,
            vec![
                AccountMeta::new(record, false),
                AccountMeta::new_readonly(payer, true),
            ],
        ));
    }
    ensure!(
        !instructions.is_empty(),
        "This listing and NEIRO fee account are already current."
    );
    ensure!(
        (state.record_rent != 0 || (1..=7_000_000).contains(&record_rent))
            && (state.has_neiro_ata || (1..=4_000_000).contains(&ata_rent)),
        "Unexpected listing or token account rent."
    );
    let message = Message::new_with_blockhash(&instructions, Some(&payer), &blockhash);
    // Exactly one legacy signature is required. Its compact length prefix and
    // signature occupy 65 bytes before the serialized message.
    ensure!(
        message.header.num_required_signatures == 1 && message.serialize().len() + 65 <= 1232,
        "Listing transaction exceeds Solana's 1232-byte limit. Use a shorter public hostname."
    );
    let fee = rpc
        .get_fee_for_message(&message)
        .await
        .context("Could not quote the listing transaction fee")?;
    ensure!(
        (1..=10_000).contains(&fee),
        "Unexpected listing fee; refresh the quote."
    );
    use sha2::{Digest, Sha256};
    let mut digest = Sha256::new();
    digest.update(&terms);
    digest.update([
        write as u8,
        (state.record_rent == 0) as u8,
        (!state.has_neiro_ata) as u8,
    ]);
    let review_id = digest.finalize().into();
    Ok(ListingPlan {
        message: VersionedMessage::Legacy(message),
        last_valid_height,
        quote: ListingQuote {
            rent: record_rent + ata_rent,
            fee_account_rent: ata_rent,
            fee,
            wallet_reserve,
            review_id,
        },
    })
}

/// Publish a listing using the operator wallet. Payment confirmation uses the independent Kora fast path.
pub async fn join_network(
    rpc: &Arc<RpcClient>,
    confirmer: &WsTransactionConfirmer,
    keypair: &Keypair,
    config: &OperatorConfig,
) -> Result<String> {
    publish_listing(rpc, keypair, config, None, confirmer).await
}

pub(crate) async fn publish_listing(
    rpc: &RpcClient,
    keypair: &impl OperatorSigning,
    config: &OperatorConfig,
    reviewed: Option<ListingQuote>,
    confirmer: &WsTransactionConfirmer,
) -> Result<String> {
    let payer = keypair.address();
    ensure!(
        rpc.get_genesis_hash()
            .await
            .context("Could not verify Solana mainnet")?
            .to_string()
            == MAINNET_GENESIS,
        "Publishing requires Solana mainnet."
    );
    let state = fetch_on_chain_state(
        rpc,
        &payer,
        &config.public_operator_url()?,
    )
    .await?;
    ensure!(
        reviewed.is_none() || !state.listing_current(config, &payer)?,
        "This URL is already listed. Refresh the operator."
    );
    check_device_relay(config, &state).await?;
    let (record, terms) = state.target(config, &payer)?;
    let proof = listing_proof_message(&record, &terms)?;
    let plan = listing_plan(
        rpc,
        payer,
        config,
        &state,
        keypair.proof(&proof).await?.as_ref(),
    )
    .await?;
    if let Some(approved) = reviewed {
        ensure!(
            plan.quote.review_id == approved.review_id
                && plan.quote.rent <= approved.rent
                && plan.quote.fee_account_rent <= approved.fee_account_rent
                && plan.quote.rent - plan.quote.fee_account_rent
                    <= approved.rent.saturating_sub(approved.fee_account_rent)
                && plan.quote.fee <= approved.fee
                && plan.quote.wallet_reserve <= approved.wallet_reserve,
            "The listing terms or cost changed. Refresh and review them again."
        );
    }
    let missing = plan.quote.shortfall(state.sol_lamports);
    ensure!(
        missing == 0,
        "Add {:.9} SOL to cover the listing and keep the wallet rent-exempt.",
        missing as f64 / 1e9
    );
    let tx = keypair.single(plan.message).await?;
    confirm_listing(rpc, &tx, plan.last_valid_height, confirmer).await
}

// Only rebroadcast the original signed bytes. A new blockhash requires a new user review.
async fn confirm_listing(
    rpc: &RpcClient,
    tx: &VersionedTransaction,
    last_valid_height: u64,
    confirmer: &WsTransactionConfirmer,
) -> Result<String> {
    let signature = tx.signatures[0];
    let cfg = RpcSendTransactionConfig {
        skip_preflight: false,
        preflight_commitment: Some(CommitmentConfig::confirmed().commitment),
        ..Default::default()
    };
    let commitment = CommitmentConfig::confirmed();
    let (watch, (sent, sent_at)) = tokio::join!(confirmer.watch(signature, commitment), async {
        (
            rpc.send_transaction_with_config(tx, cfg).await,
            std::time::Instant::now(),
        )
    });
    let accepted = sent.is_ok();
    if let Err(e) = sent {
        // Provider failures can arrive after delivery. Only a definite first-attempt
        // preflight rejection rules out submission of these bytes by this client.
        if let Some(reason) = e.get_transaction_error() {
            if reason != solana_sdk::transaction::TransactionError::AlreadyProcessed {
                let message = format!(
                    "Mainnet preflight rejected the transaction ({reason}). Receipt {signature}"
                );
                return Err(anyhow::Error::new(reason).context(message));
            }
        }
    }
    if let Some(mut watch) = watch {
        let mut outcome = watch.ready();
        if outcome.is_none() && (watch.acknowledged_after(sent_at) || !accepted) {
            outcome = crate::ws_confirm::known_outcome(rpc, signature, commitment).await;
        }
        if outcome.is_none() {
            outcome = watch
                .wait(Duration::from_secs(if accepted { 25 } else { 5 }))
                .await;
        }
        match outcome {
            Some(crate::ws_confirm::SignatureOutcome::Landed) => return Ok(signature.to_string()),
            Some(crate::ws_confirm::SignatureOutcome::Failed(error)) => {
                anyhow::bail!("Mainnet rejected the transaction ({error}). Receipt {signature}")
            }
            None => {}
        }
    }
    let deadline = Instant::now() + Duration::from_secs(100);
    let mut next_retry = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if let Ok(status) = rpc.get_signature_statuses(&[signature]).await {
            if let Some(status) = status.value.into_iter().next().flatten() {
                if status.satisfies_commitment(CommitmentConfig::confirmed()) {
                    if let Some(reason) = status.err {
                        anyhow::bail!(
                            "Mainnet rejected the transaction ({reason}). Receipt {signature}"
                        );
                    }
                    return Ok(signature.to_string());
                }
            }
        }
        if Instant::now() >= next_retry {
            next_retry = Instant::now() + Duration::from_secs(5);
            if let Ok(height) = rpc
                .get_block_height_with_commitment(CommitmentConfig::finalized())
                .await
            {
                if height > last_valid_height {
                    if let Ok(history) = rpc.get_signature_statuses_with_history(&[signature]).await
                    {
                        match history.value.as_slice() {
                            [None] => anyhow::bail!("Listing expired without confirmation. Refresh and review again. Receipt: {signature}"),
                            [Some(s)] if s.satisfies_commitment(CommitmentConfig::confirmed()) => {
                                if let Some(reason) = &s.err { anyhow::bail!("Mainnet rejected the transaction ({reason}). Receipt {signature}"); }
                                return Ok(signature.to_string());
                            }
                            _ => {}
                        }
                    }
                } else {
                    let _ = rpc.send_transaction_with_config(tx, cfg).await;
                }
            }
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
    Err(anyhow!(
        "Listing confirmation unknown. Refresh before retrying. Receipt: {signature}"
    ))
}

/// Probe a candidate RPC URL (validating HTTPS, rejecting public rate-limited RPCs, verifying
/// Solana mainnet genesis hash, and measuring latency). Never leaks private RPC URLs/keys.
pub async fn test_rpc_endpoint(raw_url: &str) -> RpcProbeResult {
    let display_url = redact_rpc_url(raw_url);
    if let Err(e) = validate_rpc_url(raw_url) {
        return RpcProbeResult {
            ok: false,
            display_url,
            latency_ms: 0,
            detail: e.to_string(),
        };
    }

    let client = match reqwest::Client::builder()
        .tcp_nodelay(true)
        .timeout(Duration::from_secs(8))
        .redirect(reqwest::redirect::Policy::none())
        .build()
    {
        Ok(c) => c,
        Err(e) => {
            return RpcProbeResult {
                ok: false,
                display_url,
                latency_ms: 0,
                detail: format!("HTTP client error: {e}"),
            };
        }
    };

    probe_mainnet(&client,raw_url,display_url).await
}

async fn probe_mainnet(client:&reqwest::Client, raw_url:&str, display_url:String) -> RpcProbeResult {
    let started = Instant::now();
    let res = client
        .post(raw_url.trim())
        .header("content-type", "application/json")
        .body(r#"{"jsonrpc":"2.0","id":1,"method":"getGenesisHash","params":[]}"#)
        .send()
        .await;
    let latency_ms = started.elapsed().as_millis() as u64;

    match res {
        Ok(resp) => {
            let status = resp.status();
            if !status.is_success() {
                return RpcProbeResult {
                    ok: false,
                    display_url,
                    latency_ms,
                    detail: format!("HTTP {}", status.as_u16()),
                };
            }
            match resp.json::<Value>().await {
                Ok(v) if v.get("result").and_then(Value::as_str) == Some(MAINNET_GENESIS) => {
                    RpcProbeResult {
                        ok: true,
                        display_url,
                        latency_ms,
                        detail: "Solana mainnet verified".to_string(),
                    }
                }
                Ok(_) => RpcProbeResult {
                    ok: false,
                    display_url,
                    latency_ms,
                    detail: "Endpoint is not Solana mainnet".to_string(),
                },
                Err(_) => RpcProbeResult {
                    ok: false,
                    display_url,
                    latency_ms,
                    detail: "Invalid JSON-RPC response".to_string(),
                },
            }
        }
        Err(_) => RpcProbeResult {
            ok: false,
            display_url,
            latency_ms,
            detail: "Connection failed or timed out".to_string(),
        },
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PaymentReceipt {
    pub payer: Pubkey,
    pub earned_raw: u64,
    pub fee_lamports: u64,
    pub landed: bool,
}

pub(crate) async fn payment_receipt(rpc: &RpcClient, sig: &str) -> Result<Option<PaymentReceipt>> {
    use solana_rpc_client::api::request::RpcRequest;
    let tx: Value = rpc.send(RpcRequest::GetTransaction,
        json!([sig, {"encoding":"json","commitment":"finalized","maxSupportedTransactionVersion":0}])
    ).await?;
    if tx.is_null() { return Ok(None); }
    parse_payment_receipt(&tx, sig).map(Some)
}

pub(crate) async fn confirmed_payment(rpc: &RpcClient, payer: &Pubkey, sig: &str) -> Result<Option<(u64, u64, bool)>> {
    let Some(receipt) = payment_receipt(rpc, sig).await? else { return Ok(None) };
    ensure!(receipt.payer == *payer, "Receipt belongs to a different fee payer");
    Ok(Some((receipt.earned_raw, receipt.fee_lamports, receipt.landed)))
}

fn parse_payment_receipt(tx: &Value, sig: &str) -> Result<PaymentReceipt> {
    let meta = &tx["meta"];
    let message = &tx["transaction"]["message"];
    ensure!(tx["transaction"]["signatures"][0] == sig && meta.get("err").is_some(), "Incorrect receipt");
    let keys = message["accountKeys"].as_array().context("Missing keys")?;
    let payer: Pubkey = keys.first().and_then(Value::as_str).context("Missing fee payer")?.parse()?;
    let fee_lamports = meta["fee"].as_u64().context("Missing network fee")?;
    let mut receipt = PaymentReceipt { payer, fee_lamports, earned_raw: 0, landed: meta["err"].is_null() };
    if !receipt.landed { return Ok(receipt); }
    let loaded = &meta["loadedAddresses"];
    if message["addressTableLookups"].as_array().is_some_and(|v| !v.is_empty()) {
        ensure!(loaded["writable"].is_array() && loaded["readonly"].is_array(), "Missing loaded addresses");
    }
    let ata = neiro_ata(&payer).to_string();
    let index = keys.iter()
        .chain(loaded["writable"].as_array().into_iter().flatten())
        .chain(loaded["readonly"].as_array().into_iter().flatten())
        .position(|key| key.as_str() == Some(&ata));
    if let Some(index) = index {
        let balance = |name: &str| -> Result<u64> {
            let rows = meta[name].as_array().context("Missing token balance metadata")?;
            let mut matching = rows.iter().filter(|row| row["accountIndex"].as_u64() == Some(index as u64));
            let Some(row) = matching.next() else { return Ok(0); };
            ensure!(matching.next().is_none() && row["owner"] == payer.to_string()
                && row["mint"] == NEIRO_MINT && row["uiTokenAmount"]["decimals"] == 6
                && row.get("programId").is_none_or(|id| id == &json!(spl_token_interface::id().to_string())),
                "Unexpected receipt token account");
            Ok(row["uiTokenAmount"]["amount"].as_str().context("Missing amount")?.parse()?)
        };
        receipt.earned_raw = balance("postTokenBalances")?.saturating_sub(balance("preTokenBalances")?);
    }
    Ok(receipt)
}

#[cfg(test)]
mod payment_receipt_tests {
    use super::*;
    use solana_sdk::signature::Signature;

    #[test]
    fn fee_is_the_operators_finalized_ata_delta_excluding_customer_transfers() {
        let payer = Pubkey::new_unique();
        let other = Pubkey::new_unique();
        let sig = Signature::new_unique().to_string();
        let balance = |i,owner:Pubkey,raw:&str| json!({"accountIndex":i,"owner":owner.to_string(),
            "mint":NEIRO_MINT,"programId":spl_token_interface::id().to_string(),
            "uiTokenAmount":{"amount":raw,"decimals":6}});
        let mut tx = json!({"transaction":{"signatures":[sig],"message":{
            "accountKeys":[payer.to_string()],"addressTableLookups":[{"writableIndexes":[0,1]}]}},
            "meta":{"err":null,"fee":10000,"loadedAddresses":{
                "writable":[neiro_ata(&other).to_string(),neiro_ata(&payer).to_string()],"readonly":[]},
                "preTokenBalances":[balance(1,other,"5"),balance(2,payer,"3100241")],
                "postTokenBalances":[balance(1,other,"1000005"),balance(2,payer,"6185690")]}});
        assert_eq!(parse_payment_receipt(&tx,&sig).unwrap(),PaymentReceipt{
            payer,earned_raw:3_085_449,fee_lamports:10_000,landed:true});
        assert!(parse_payment_receipt(&tx,&Signature::new_unique().to_string()).is_err());
        let meta = tx.get_mut("meta").unwrap().as_object_mut().unwrap();
        let loaded = meta.remove("loadedAddresses").unwrap();
        assert!(parse_payment_receipt(&tx,&sig).is_err());
        tx["meta"]["loadedAddresses"]=loaded;
        tx["meta"]["postTokenBalances"][1]["owner"] = json!(other.to_string());
        assert!(parse_payment_receipt(&tx,&sig).is_err());
        tx["meta"]["err"]=json!({"InstructionError":[1,"InvalidAccountData"]});
        assert_eq!(parse_payment_receipt(&tx,&sig).unwrap(),PaymentReceipt{
            payer,earned_raw:0,fee_lamports:10_000,landed:false});
    }
}


#[cfg(test)]
mod tests {
    use super::*;
    async fn publish_listing(
        rpc: &RpcClient,
        key: &impl OperatorSigning,
        config: &OperatorConfig,
        review: Option<ListingQuote>,
    ) -> Result<String> {
        super::publish_listing(
            rpc,
            key,
            config,
            review,
            &crate::ws_confirm::offline_fixture(),
        )
        .await
    }
    async fn remove_listing(
        rpc: &RpcClient,
        key: &impl OperatorSigning,
        config: &OperatorConfig,
        review: LeaveQuote,
        dir: &std::path::Path,
    ) -> Result<String> {
        super::remove_listing(
            rpc,
            key,
            config,
            review,
            dir,
            &crate::ws_confirm::offline_fixture(),
        )
        .await
    }

    use solana_rpc_client::{
        api::{client_error::Result as RpcResult, request::RpcRequest},
        rpc_client::RpcClientConfig,
        rpc_sender::{RpcSender, RpcTransportStats},
    };
    use solana_sdk::{hash::Hash, signature::{Signature,Signer}};
    use std::sync::Mutex;

    const RENT: u64 = 6_000_000;
    const ATA_RENT: u64 = 2_000_000;
    const WALLET_RENT: u64 = 890_880;
    const FEE: u64 = 5_000;

    fn signed_record(key: &Keypair, body: &[u8]) -> Vec<u8> {
        let body_value: Value = serde_json::from_slice(body).unwrap();
        let rec = if let Some(node) = body_value["node"].as_str() {
            node_record_address(&key.pubkey(), &node.parse().unwrap()).unwrap()
        } else {
            spl_record_address(&key.pubkey()).unwrap()
        };
        let sig = key.sign_message(&listing_proof_message(&rec, body).unwrap());
        let mut bytes = vec![0; 733];
        bytes[0] = 1;
        bytes[1..33].copy_from_slice(key.pubkey().as_ref());
        bytes[33..41].copy_from_slice(b"NEIRO069");
        bytes[41..43].copy_from_slice(&(body.len() as u16).to_le_bytes());
        bytes[43..43 + body.len()].copy_from_slice(body);
        bytes[43 + body.len()..107 + body.len()].copy_from_slice(sig.as_ref());
        bytes
    }

    #[tokio::test]
    async fn only_the_provided_endpoint_can_confirm_mainnet() {
        use tokio::io::{AsyncReadExt,AsyncWriteExt};
        for (genesis,ok) in [(MAINNET_GENESIS,true),("devnet",false)] {
            let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url=format!("http://{}/provider-private-token",socket.local_addr().unwrap());
            let expected=redact_rpc_url(&url);
            let backend=tokio::spawn(async move {
                let (mut client,_)=socket.accept().await.unwrap();
                let mut bytes=Vec::new();
                while !String::from_utf8_lossy(&bytes).contains("getGenesisHash") {
                    let mut buf=[0;512];
                    let n=client.read(&mut buf).await.unwrap();
                    assert!(n>0 && bytes.len()<4096);
                    bytes.extend_from_slice(&buf[..n]);
                }
                assert!(String::from_utf8_lossy(&bytes).starts_with("POST /provider-private-token "));
                let body=json!({"jsonrpc":"2.0","id":1,"result":genesis}).to_string();
                let reply=format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len());
                client.write_all(reply.as_bytes()).await.unwrap();
            });
            let probe=probe_mainnet(&reqwest::Client::new(), &url, expected.clone()).await;
            backend.await.unwrap();
            assert_eq!(probe.ok,ok);
            assert_eq!(probe.display_url,expected);
            assert!(!format!("{probe:?}").contains("provider-private-token"));
        }
    }

    #[test]
    fn compares_verified_android_canonical_terms_and_rejects_bad_padding_or_signature() {
        let kp = Keypair::new();
        let pk = kp.pubkey();
        let rec = spl_record_address(&pk).unwrap();
        for (price, android_price) in [
            (
                PricingConfig::Margin { markup_bps: 5000 },
                r#"{"margin":0.5,"type":"margin"}"#,
            ),
            (
                PricingConfig::Margin { markup_bps: 10000 },
                r#"{"margin":1,"type":"margin"}"#,
            ),
            (PricingConfig::Free, r#"{"type":"free"}"#),
        ] {
            let cfg = OperatorConfig {
            node_id: Some(Pubkey::new_unique()),
                pricing: price,
                ..Default::default()
            };
            let url = cfg.public_operator_url().unwrap();
            let body = format!(
                r#"{{"genesis":"{MAINNET_GENESIS}","mint":"{NEIRO_MINT}","operator":"{pk}","oracle":"Jupiter","payment":"{pk}","price":{android_price},"url":"{url}","v":6}}"#
            );
            assert_eq!(listing_bytes(&cfg, &pk, true).unwrap(), body.as_bytes());
            let mut data = signed_record(&kp, body.as_bytes());
            let listing = OnChainState {
                has_neiro_ata: true,
                listing_terms: verified_terms(&data, &rec, &pk),
                ..Default::default()
            };
            assert!(listing.listing_current(&cfg, &pk).unwrap());
            let changed = OperatorConfig {
                pricing: PricingConfig::Fixed {
                    amount_raw: 42,
                    strict: true,
                },
                ..cfg.clone()
            };
            assert!(!listing.listing_current(&changed, &pk).unwrap());
            let different_url = OperatorConfig {
                relay_url: "https://another.workers.dev".into(),
                ..cfg
            };
            assert!(!listing.listing_current(&different_url, &pk).unwrap());
            let end = data.len() - 1;
            data[end] = 1;
            assert!(verified_terms(&data, &rec, &pk).is_none());
            data[end] = 0;
            data[43] ^= 1;
            assert!(verified_terms(&data, &rec, &pk).is_none());
        }
        let cfg = OperatorConfig {
            node_id: Some(Pubkey::new_unique()),
            pricing: PricingConfig::Margin { markup_bps: 10000 },
            ..Default::default()
        };
        let body = String::from_utf8(listing_bytes(&cfg, &pk, true).unwrap())
            .unwrap()
            .replace(r#""margin":1,"#, r#""margin":1.0,"#);
        let listing = OnChainState {
            has_neiro_ata: true,
            listing_terms: verified_terms(&signed_record(&kp, body.as_bytes()), &rec, &pk),
            ..Default::default()
        };
        assert!(listing.listing_current(&cfg, &pk).unwrap());
    }

    #[derive(Clone, Copy)]
    enum FirstSubmission {
        LostConnection,
        UnhealthyProvider,
        PreflightRejection,
    }

    struct Network {
        funds: u64,
        first_submission: FirstSubmission,
        ata: Option<(u64, Vec<u8>)>,
        record: Option<(u64, Vec<u8>)>,
        wires: Vec<Vec<u8>>,
        submission: Arc<tokio::sync::Notify>,
        hash_requests: usize,
        expired: bool,
        history_queries: usize,
    }
    struct Mock {
        key: Pubkey,
        state: Arc<Mutex<Network>>,
    }
    #[async_trait::async_trait]
    impl RpcSender for Mock {
        fn url(&self) -> String {
            "mock://listing".into()
        }
        fn get_transport_stats(&self) -> RpcTransportStats {
            RpcTransportStats::default()
        }
        async fn send(&self, request: RpcRequest, params: Value) -> RpcResult<Value> {
            let ctx = |value| json!({"context":{"slot":1},"value":value});
            let mut state = self.state.lock().unwrap();
            Ok(match request {
                RpcRequest::GetGenesisHash => json!(MAINNET_GENESIS),
                RpcRequest::GetMultipleAccounts => {
                    assert_eq!(
                        params[0],
                        json!([
                            self.key.to_string(),
                            neiro_ata(&self.key).to_string(),
                            spl_record_address(&self.key).unwrap().to_string(),
                            params[0][3].as_str().unwrap(),
                        ])
                    );
                    let account = |lamports, owner: Pubkey, bytes: &[u8]| json!({
                        "lamports": lamports, "owner": owner.to_string(), "data": [B64.encode(bytes), "base64"],
                        "executable": false, "rentEpoch": 0
                    });
                    ctx(json!([
                        account(state.funds, Pubkey::default(), &[]),
                        state.ata.as_ref().map(|(rent, data)| account(*rent, spl_token_interface::id(), data)),
                        null,
                        state.record.as_ref().map(|(rent, data)| account(*rent, SPL_RECORD_PROGRAM.parse().unwrap(), data)),
                    ]))
                }
                RpcRequest::GetLatestBlockhash => {
                    state.hash_requests += 1;
                    ctx(
                        json!({"blockhash":Hash::new_unique().to_string(),"lastValidBlockHeight":100}),
                    )
                }
                RpcRequest::GetFeeForMessage => ctx(json!(FEE)),
                RpcRequest::GetMinimumBalanceForRentExemption => {
                    json!(match params[0].as_u64().unwrap() {
                        733 => RENT,
                        165 => ATA_RENT,
                        0 => WALLET_RENT,
                        n => panic!("Unexpected space {n}"),
                    })
                }
                RpcRequest::SendTransaction => {
                    assert_eq!(params[1]["skipPreflight"], false);
                    let raw = B64.decode(params[0].as_str().unwrap()).unwrap();
                    assert!(raw.len() <= 1232);
                    assert_eq!(raw[0], 1);
                    let sig = Signature::try_from(&raw[1..65]).unwrap();
                    assert!(sig.verify(self.key.as_ref(), &raw[65..]));
                    state.wires.push(raw);
                    state.submission.notify_one();
                    if state.wires.len() == 1 {
                        use solana_rpc_client::api::request::{RpcError, RpcResponseErrorData};
                        let (code, data) = match state.first_submission {
                            FirstSubmission::LostConnection => return Err(
                                std::io::Error::from(std::io::ErrorKind::ConnectionReset).into()
                            ),
                            FirstSubmission::UnhealthyProvider => (-32005, RpcResponseErrorData::Empty),
                            FirstSubmission::PreflightRejection => (-32002, RpcResponseErrorData::SendTransactionPreflightFailure(
                                serde_json::from_value(json!({"err":"InsufficientFundsForFee"})).unwrap()
                            )),
                        };
                        return Err(RpcError::RpcResponseError { code, message: "Test RPC error".into(), data }.into());
                    }
                    json!(sig.to_string())
                }
                RpcRequest::GetSignatureStatuses => {
                    if params
                        .get(1)
                        .is_some_and(|p| p["searchTransactionHistory"] == true)
                    {
                        state.history_queries += 1;
                    }
                    if state.wires.len() >= 2 {
                        ctx(
                            json!([{"slot":1,"confirmations":1,"status":{"Ok":null},"err":null,"confirmationStatus":"confirmed"}]),
                        )
                    } else {
                        ctx(json!([null]))
                    }
                }
                RpcRequest::GetBlockHeight => {
                    assert_eq!(params[0]["commitment"], "finalized");
                    if state.expired {
                        json!(101)
                    } else {
                        json!(90)
                    }
                }
                _ => panic!("Unexpected mock listing RPC {request:?}"),
            })
        }
    }

    fn fixture() -> (Keypair, RpcClient, Arc<Mutex<Network>>) {
        let key = Keypair::new();
        let state = Arc::new(Mutex::new(Network {
            funds: RENT + ATA_RENT + WALLET_RENT + FEE,
            first_submission: FirstSubmission::LostConnection,
            ata: None,
            record: None,
            wires: vec![],
            submission: Arc::new(tokio::sync::Notify::new()),
            hash_requests: 0,
            expired: false,
            history_queries: 0,
        }));
        let rpc = RpcClient::new_sender(
            Mock {
                key: key.pubkey(),
                state: state.clone(),
            },
            RpcClientConfig::with_commitment(CommitmentConfig::confirmed()),
        );
        (key, rpc, state)
    }

    fn listed_fixture() -> (Keypair, RpcClient, Arc<Mutex<Network>>, OperatorConfig) {
        let (key, rpc, network) = fixture();
        let payer = key.pubkey();
        let cfg = OperatorConfig {
            node_id: Some(Pubkey::new_unique()),
            pricing: PricingConfig::Margin { markup_bps: 5000 },
            ..Default::default()
        };
        let terms = listing_terms_bytes(&cfg, &payer).unwrap();
        let mut token_account = vec![0; ATA_ACCOUNT_SIZE];
        token_account[..32].copy_from_slice(Pubkey::from_str(NEIRO_MINT).unwrap().as_ref());
        token_account[32..64].copy_from_slice(payer.as_ref());
        token_account[108] = 1;
        {
            let mut net = network.lock().unwrap();
            net.ata = Some((ATA_RENT, token_account));
            net.record = Some((RENT, signed_record(&key, &terms)));
        }
        (key, rpc, network, cfg)
    }

    async fn review_leave(rpc: &RpcClient, cfg: &OperatorConfig, payer: Pubkey) -> LeaveQuote {
        let state = fetch_on_chain_state(rpc, &payer, &cfg.public_operator_url().unwrap())
            .await
            .unwrap();
        LeaveQuote::from_state(payer, &state).unwrap()
    }

    #[tokio::test]
    async fn leave_ignores_shared_ata_balance_but_rejects_changed_rent_or_terms_before_signing() {
        let (key, rpc, network, cfg) = listed_fixture();
        let payer = key.pubkey();
        let data = tempfile::tempdir().unwrap();
        let reviewed = review_leave(&rpc, &cfg, payer).await;
        assert_eq!(reviewed.record_lamports, RENT);
        // A payment arriving on another device must never prompt an ATA closure.
        network.lock().unwrap().ata.as_mut().unwrap().1[64..72]
            .copy_from_slice(&1u64.to_le_bytes());
        assert_eq!(review_leave(&rpc, &cfg, payer).await, reviewed);
        {
            let mut net = network.lock().unwrap();
            net.ata.as_mut().unwrap().1[64..72].fill(0);
            net.record.as_mut().unwrap().0 += 1;
        }
        let err = remove_listing(&rpc, &key, &cfg, reviewed, data.path())
            .await
            .unwrap_err();
        assert!(err.to_string().contains("changed"));
        let changed = OperatorConfig {
            pricing: PricingConfig::Free,
            ..cfg.clone()
        };
        let new_terms = listing_terms_bytes(&changed, &payer).unwrap();
        assert_ne!(listing_terms_bytes(&cfg, &payer).unwrap(), new_terms);
        network.lock().unwrap().record = Some((RENT, signed_record(&key, &new_terms)));
        let err = remove_listing(&rpc, &key, &cfg, reviewed, data.path())
            .await
            .unwrap_err();
        assert!(err.to_string().contains("changed"));
        let net = network.lock().unwrap();
        assert!(net.wires.is_empty());
        assert_eq!(net.hash_requests, 0);
        assert!(std::fs::read_dir(data.path()).unwrap().next().is_none());
    }

    #[tokio::test]
    async fn leave_retries_the_signed_refund_and_existing_receipt_blocks_a_second_submission() {
        let (key, rpc, network, cfg) = listed_fixture();
        let data = tempfile::tempdir().unwrap();
        let payer = key.pubkey();
        let reviewed = review_leave(&rpc, &cfg, payer).await;

        // Pause the in-flight call after the lost acknowledgement. A fresh call gets only
        // the journal and RPC state, just as it would on process restart.
        network.lock().unwrap().first_submission = FirstSubmission::UnhealthyProvider;
        let submission = network.lock().unwrap().submission.clone();
        let original = remove_listing(&rpc, &key, &cfg, reviewed, data.path());
        tokio::pin!(original);
        tokio::select! {
            result = &mut original => panic!("Removal ended before checking the lost acknowledgement: {result:?}"),
            result = tokio::time::timeout(Duration::from_secs(5), submission.notified()) => result.expect("No initial submission"),
        }
        let sig = {
            let net = network.lock().unwrap();
            assert_eq!(net.wires.len(), 1);
            Signature::try_from(&net.wires[0][1..65]).unwrap()
        };
        let receipt = std::fs::read(data.path().join(format!("leave-{payer}.json"))).unwrap();
        let receipt: Value = serde_json::from_slice(&receipt).unwrap();
        assert_eq!(
            serde_json::from_value::<Signature>(receipt["signature"].clone()).unwrap(),
            sig
        );
        assert_eq!(receipt["expiry"], 100);
        let err = remove_listing(&rpc, &key, &cfg, reviewed, data.path())
            .await
            .unwrap_err();
        assert!(
            err.to_string().contains("awaiting confirmation")
                && err.to_string().contains(&sig.to_string())
        );
        {
            let net = network.lock().unwrap();
            assert_eq!(net.hash_requests, 1);
            assert_eq!(net.wires.len(), 1);
        }

        // Resume reconciling the original signature. Verify the actual signed bytes, not a local plan.
        assert_eq!(original.await.unwrap(), sig.to_string());
        let net = network.lock().unwrap();
        assert_eq!(net.hash_requests, 1);
        assert_eq!(net.wires.len(), 2);
        assert_eq!(net.wires[0], net.wires[1]);
        let tx = kora_lib::transaction::TransactionUtil::decode_b64_transaction(
            &B64.encode(&net.wires[0]),
        )
        .unwrap();
        assert_eq!(tx.signatures, vec![sig]);
        let VersionedMessage::Legacy(msg) = tx.message else {
            panic!("Expected a legacy close transaction")
        };
        assert_eq!(msg.header.num_required_signatures, 1);
        assert_eq!(msg.header.num_readonly_signed_accounts, 0);
        assert_eq!(msg.header.num_readonly_unsigned_accounts, 1);
        assert_eq!(msg.account_keys.len(), 3);
        assert_eq!(msg.account_keys[0], payer);
        assert_eq!(msg.instructions.len(), 1);
        let check = |index: usize, program: Pubkey, expected: &[Pubkey], data: &[u8]| {
            let ix = &msg.instructions[index];
            assert_eq!(msg.account_keys[ix.program_id_index as usize], program);
            assert_eq!(
                ix.accounts
                    .iter()
                    .map(|slot| msg.account_keys[*slot as usize])
                    .collect::<Vec<_>>(),
                expected
            );
            assert_eq!(ix.data, data);
        };
        check(
            0,
            SPL_RECORD_PROGRAM.parse().unwrap(),
            &[node_record_address(&payer, &cfg.node_id.unwrap()).unwrap(), payer, payer],
            &[3],
        );
    }

    #[tokio::test]
    async fn leave_preflight_rejection_exposes_receipt_and_allows_another_review() {
        let (key, rpc, network, cfg) = listed_fixture();
        let data = tempfile::tempdir().unwrap();
        let payer = key.pubkey();
        let reviewed = review_leave(&rpc, &cfg, payer).await;
        network.lock().unwrap().first_submission = FirstSubmission::PreflightRejection;
        let err = remove_listing(&rpc, &key, &cfg, reviewed, data.path()).await.unwrap_err();
        let sig = {
            let net = network.lock().unwrap();
            assert_eq!(net.wires.len(), 1);
            Signature::try_from(&net.wires[0][1..65]).unwrap()
        };
        assert!(err.to_string().contains("preflight") && err.to_string().contains(&sig.to_string()));
        assert!(!data.path().join(format!("leave-{payer}.json")).exists());
        let reviewed = review_leave(&rpc, &cfg, payer).await;
        let sig2 = remove_listing(&rpc, &key, &cfg, reviewed, data.path()).await.unwrap();
        assert_ne!(sig2, sig.to_string());
    }

    #[test]
    fn device_seed_uses_raw_public_key_bytes() {
        let node = Pubkey::new_from_array(std::array::from_fn(|i| i as u8));
        assert_eq!(node_seed(&node), "a5eaf7bd9b675ee023101bd66bfc6c90");
    }

    #[tokio::test]
    async fn old_worker_cannot_trigger_an_unusable_paid_device_listing() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let node = Pubkey::new_unique();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let cfg = OperatorConfig {
            relay_url: format!("http://{}", listener.local_addr().unwrap()),
            hosting: Some(crate::HostingMode::CustomRelay),
            node_id: Some(node),
            ..Default::default()
        };
        let worker = tokio::spawn(async move {
            for version in [6, 7] {
                let (mut client, _) = listener.accept().await.unwrap();
                let mut buf = [0; 1024];
                let len = client.read(&mut buf).await.unwrap();
                assert!(String::from_utf8_lossy(&buf[..len]).starts_with(&format!("GET /n/{node} ")));
                let body = json!({"protocol":"npn-relay/2", "node":node.to_string(),"listingVersion":version}).to_string();
                let response = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len());
                client.write_all(response.as_bytes()).await.unwrap();
            }
        });
        let (key, rpc, network) = fixture();
        let error = publish_listing(&rpc, &key, &cfg, None).await.unwrap_err();
        assert!(error.to_string().contains("Update your relay"), "{error}");
        assert!(network.lock().unwrap().wires.is_empty());
        check_device_relay(&cfg, &OnChainState::default()).await.unwrap();
        worker.await.unwrap();
    }

    #[tokio::test]
    async fn sponsorship_cannot_use_the_payer_to_modify_sibling_records() {
        use kora_lib::{transaction::VersionedTransactionResolved, validator::transaction_validator::TransactionValidator};
        let key = Keypair::new();
        let payer = key.pubkey();
        let kora: kora_lib::config::Config = toml::from_str(include_str!("default_kora.toml")).unwrap();
        let validator = TransactionValidator::new(&kora, payer).unwrap();
        let record: Pubkey = SPL_RECORD_PROGRAM.parse().unwrap();
        let rpc = RpcClient::new_mock("succeeds".into());
        for (program, accounts, denied) in [
            (record, vec![payer], true),
            (Pubkey::new_unique(), vec![record,payer], true),
            (record, vec![Pubkey::new_unique()], false),
        ] {
            let accounts = accounts.into_iter().map(|pk| AccountMeta::new_readonly(pk, pk == payer)).collect();
            let instruction = Instruction::new_with_bytes(program, &[3], accounts);
            let message = Message::new(&[instruction], Some(&payer));
            let tx = VersionedTransaction::try_new(VersionedMessage::Legacy(message), &[&key]).unwrap();
            let mut resolved = VersionedTransactionResolved::from_kora_built_transaction(&tx).unwrap();
            let result = validator.validate_transaction(&kora, &mut resolved, &rpc).await;
            if denied {
                let err = result.unwrap_err().to_string();
                assert!(
                    err.contains("Fee payer participates in program")
                        || err.contains("SPL Record changes"),
                    "unexpected error: {err}"
                );
            } else {
                result.unwrap();
            }
        }
    }

    #[tokio::test]
    async fn two_installations_share_a_wallet_without_overwriting_or_closing_a_sibling() {
        let (wallet, rpc, _) = fixture();
        let payer = wallet.pubkey();
        let first = OperatorConfig {node_id:Some(Pubkey::new_unique()), ..Default::default()};
        let second = OperatorConfig {node_id:Some(Pubkey::new_unique()), ..Default::default()};
        let account = |body: &[u8]| Some(solana_sdk::account::Account {
            lamports: RENT, data: signed_record(&wallet, body),
            owner: SPL_RECORD_PROGRAM.parse().unwrap(), ..Default::default()
        });
        let legacy = account(&listing_bytes(&first, &payer, true).unwrap());
        let mut accounts = [None, None, legacy, None];
        let read = |cfg: &OperatorConfig, accounts: &[_]| {
            decode_on_chain_state(&payer, &cfg.public_operator_url().unwrap(), accounts)
        };
        let first_state = read(&first, &accounts).unwrap();
        assert_eq!(first_state.record_rent, RENT);
        let empty = read(&second, &accounts).unwrap();
        assert_eq!(empty.record_rent, 0);
        assert!(LeaveQuote::from_state(payer, &empty).is_none());
        let plan = listing_plan(&rpc, payer, &second, &empty, &[0;64]).await.unwrap();
        assert_eq!(plan.quote.rent, RENT + ATA_RENT);
        assert!(!plan.message.static_account_keys().contains(&spl_record_address(&payer).unwrap()));
        let body = listing_terms_bytes(&second, &payer).unwrap();
        accounts[3] = account(&body);
        let second_state = read(&second, &accounts).unwrap();
        assert_eq!(second_state.record_rent, RENT);
        assert!(second_state.listing_matches_url);
        let first_leave = LeaveQuote::from_state(payer, &first_state).unwrap();
        let second_leave = LeaveQuote::from_state(payer, &second_state).unwrap();
        assert_ne!(first_leave, second_leave);
        assert!(read(&first, &accounts).is_err(), "cross-device record replay");
        let mut tampered: Value = serde_json::from_slice(&body).unwrap();
        tampered["url"] = json!(first.public_operator_url().unwrap());
        accounts[3] = account(&serde_json::to_vec(&tampered).unwrap());
        assert!(read(&second, &accounts).is_err(), "URL must identify the signed node");
    }

    #[tokio::test]
    async fn compact_initial_write_and_complete_update_yield_valid_signed_records() {
        let (key, rpc, _) = fixture();
        let pk = key.pubkey();
        let cfg = OperatorConfig {
            node_id: Some(Pubkey::new_unique()),
            pricing: PricingConfig::Fixed {
                amount_raw: u64::MAX,
                strict: true,
            },
            ..Default::default()
        };
        let rec = node_record_address(&pk, &cfg.node_id.unwrap()).unwrap();
        let terms = listing_terms_bytes(&cfg, &pk).unwrap();
        let proof = key.sign_message(&listing_proof_message(&rec, &terms).unwrap());
        for existing in [false, true] {
            let present = OnChainState {
                record_rent: if existing { RENT } else { 0 },
                ..Default::default()
            };
            let plan = listing_plan(&rpc, pk, &cfg, &present, proof.as_ref())
                .await
                .unwrap();
            assert_eq!(
                plan.quote.rent,
                if existing { ATA_RENT } else { RENT + ATA_RENT }
            );
            assert_eq!(plan.quote.fee, FEE);
            let tx = VersionedTransaction::try_new(plan.message, &[&key]).unwrap();
            let wire = kora_lib::transaction::TransactionUtil::serialize_versioned_transaction(&tx)
                .unwrap();
            assert!(wire.len() <= 1232, "listing wire: {} bytes", wire.len());
            assert_eq!(
                tx.message.instructions().len(),
                if existing { 2 } else { 4 }
            );
            let write = &tx.message.instructions().last().unwrap().data;
            assert_eq!(write[0], 1);
            let count = u32::from_le_bytes(write[9..13].try_into().unwrap()) as usize;
            assert_eq!(count, if existing { 700 } else { 74 + terms.len() });
            assert_eq!(count + 13, write.len());
            let mut account = vec![if existing { 0xfe } else { 0 }; 733];
            account[33..33 + count].copy_from_slice(&write[13..]);
            assert_eq!(
                verified_terms(&account, &rec, &pk),
                Some(serde_json::from_slice(&terms).unwrap())
            );
        }
        let only_fee_account = OnChainState {
            record_rent: RENT,
            listing_terms: Some(serde_json::from_slice(&terms).unwrap()),
            ..Default::default()
        };
        let plan = listing_plan(&rpc, pk, &cfg, &only_fee_account, proof.as_ref())
            .await
            .unwrap();
        assert_eq!(plan.message.instructions().len(), 1);
    }

    #[tokio::test]
    async fn refuses_one_lamport_short_and_previously_reviewed_different_terms() {
        let (key, rpc, state) = fixture();
        let cfg = OperatorConfig {hosting: Some(crate::HostingMode::PublicServer), node_id:Some(Pubkey::new_unique()), ..Default::default()};
        let quote = listing_quote(&rpc, key.pubkey(), &cfg, &OnChainState::default())
            .await
            .unwrap();
        assert_eq!(quote.required(), RENT + ATA_RENT + WALLET_RENT + FEE);
        state.lock().unwrap().funds -= 1;
        let err = publish_listing(&rpc, &key, &cfg, Some(quote))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("0.000000001 SOL"));
        assert!(state.lock().unwrap().wires.is_empty());
        state.lock().unwrap().funds += 1;
        let changed = OperatorConfig {
            pricing: PricingConfig::Free,
            ..cfg.clone()
        };
        let err = publish_listing(&rpc, &key, &changed, Some(quote))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("terms or cost changed"));
        let mut stale_reserve = quote;
        stale_reserve.wallet_reserve -= 1;
        assert!(publish_listing(&rpc, &key, &cfg, Some(stale_reserve))
            .await
            .is_err());
        assert!(state.lock().unwrap().wires.is_empty());
    }

    #[tokio::test]
    async fn lost_ack_only_rebroadcasts_original_signed_wire_without_new_blockhash() {
        let (key, rpc, state) = fixture();
        let sig = publish_listing(&rpc, &key, &OperatorConfig {hosting: Some(crate::HostingMode::PublicServer), node_id:Some(Pubkey::new_unique()), ..Default::default()}, None)
            .await
            .unwrap();
        let net = state.lock().unwrap();
        assert_eq!(net.wires.len(), 2);
        assert_eq!(net.wires[0], net.wires[1]);
        assert_eq!(net.hash_requests, 1);
        assert_eq!(
            sig,
            Signature::try_from(&net.wires[0][1..65])
                .unwrap()
                .to_string()
        );
    }

    #[tokio::test]
    async fn finalized_expiry_checks_history_and_returns_original_receipt_without_resigning() {
        let (key, rpc, state) = fixture();
        state.lock().unwrap().expired = true;
        let err = publish_listing(&rpc, &key, &OperatorConfig {hosting: Some(crate::HostingMode::PublicServer), node_id:Some(Pubkey::new_unique()), ..Default::default()}, None)
            .await
            .unwrap_err();
        let net = state.lock().unwrap();
        assert_eq!(net.wires.len(), 1);
        assert_eq!(net.hash_requests, 1);
        assert_eq!(net.history_queries, 1);
        let sig = Signature::try_from(&net.wires[0][1..65]).unwrap();
        assert!(err.to_string().contains("expired"));
        assert!(err.to_string().contains(&sig.to_string()));
    }

    #[tokio::test]
    async fn fetch_signer_record_accounts_enumerates_all_authority_listings() {
        use solana_rpc_client::rpc_sender::RpcTransportStats;
        use solana_rpc_client::nonblocking::rpc_client::RpcClient as AsyncRpcClient;
        let payer = Pubkey::new_unique();
        let rec1 = Pubkey::new_unique();
        let rec2 = Pubkey::new_unique();
        let captured = Arc::new(std::sync::Mutex::new(None::<Value>));
        let cap_clone = captured.clone();
        struct MockGpa {
            rec1: Pubkey,
            rec2: Pubkey,
            captured: Arc<std::sync::Mutex<Option<Value>>>,
        }
        #[async_trait::async_trait]
        impl solana_rpc_client::rpc_sender::RpcSender for MockGpa {
            async fn send(
                &self,
                request: solana_rpc_client::api::request::RpcRequest,
                params: Value,
            ) -> solana_rpc_client::api::client_error::Result<Value> {
                assert_eq!(request, solana_rpc_client::api::request::RpcRequest::GetProgramAccounts);
                *self.captured.lock().unwrap() = Some(params);
                Ok(json!([
                    {
                        "pubkey": self.rec1.to_string(),
                        "account": {
                            "lamports": 1000,
                            "data": ["", "base64"],
                            "owner": SPL_RECORD_PROGRAM,
                            "executable": false,
                            "rentEpoch": 0
                        }
                    },
                    {
                        "pubkey": self.rec2.to_string(),
                        "account": {
                            "lamports": 1000,
                            "data": ["", "base64"],
                            "owner": SPL_RECORD_PROGRAM,
                            "executable": false,
                            "rentEpoch": 0
                        }
                    }
                ]))
            }
            fn get_transport_stats(&self) -> RpcTransportStats {
                RpcTransportStats::default()
            }
            fn url(&self) -> String {
                "http://mock".into()
            }
        }
        let rpc = AsyncRpcClient::new_sender(
            MockGpa {
                rec1,
                rec2,
                captured: cap_clone,
            },
            solana_rpc_client::rpc_client::RpcClientConfig::default(),
        );
        let found = fetch_signer_record_accounts(&rpc, &payer).await.unwrap();
        assert_eq!(found, vec![rec1, rec2]);
        let params = captured.lock().unwrap().clone().unwrap();
        assert_eq!(params[0], SPL_RECORD_PROGRAM);
        assert_eq!(params[1]["filters"][0]["memcmp"]["offset"], 1);
        assert_eq!(params[1]["dataSlice"]["offset"], 0);
        assert_eq!(params[1]["dataSlice"]["length"], 0);
    }
}
