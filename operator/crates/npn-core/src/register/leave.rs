use super::*;
use sha2::{Digest, Sha256};

/// The only destination for reclaimed rent is the operator that owns these accounts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct LeaveQuote {
    pub record_lamports: u64,
    record: Pubkey,
    payer: Pubkey,
    terms_hash: [u8; 32],
}

impl LeaveQuote {
    pub const MAX_FEE: u64 = 10_000;

    pub(crate) fn from_state(payer: Pubkey, state: &OnChainState) -> Option<Self> {
        if state.record_rent == 0 {
            return None;
        }
        let terms = state.listing_terms.as_ref()?;
        let record = if state.legacy() && state.listing_matches_url {
            spl_record_address(&payer).ok()?
        } else if terms["v"] == 7 {
            let node = terms["node"].as_str()?.parse().ok()?;
            node_record_address(&payer, &node).ok()?
        } else {
            return None;
        };
        let terms_hash = Sha256::digest(serde_json::to_vec(terms).ok()?).into();
        Some(Self {
            payer,
            terms_hash,
            record_lamports: state.record_rent,
            record,
        })
    }

    fn instructions(&self) -> Result<Vec<Instruction>> {
        let payer = self.payer;
        // A shared fee account may still be collecting payments for other nodes.
        Ok(vec![Instruction::new_with_bytes(
            Pubkey::from_str(SPL_RECORD_PROGRAM)?,
            &[3],
            vec![
                AccountMeta::new(self.record, false),
                AccountMeta::new_readonly(payer, true),
                AccountMeta::new(payer, false),
            ],
        )])
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
struct LeaveReceipt {
    signature: solana_sdk::signature::Signature,
    expiry: u64,
}

pub(crate) async fn remove_listing(
    rpc: &RpcClient,
    key: &impl OperatorSigning,
    config: &OperatorConfig,
    reviewed: LeaveQuote,
    data_dir: &std::path::Path,
    confirmer: &WsTransactionConfirmer,
) -> Result<String> {
    let payer = key.address();
    ensure!(
        rpc.get_genesis_hash().await?.to_string() == MAINNET_GENESIS,
        "Leaving requires Solana mainnet."
    );
    let journal = data_dir.join(format!("leave-{payer}.json"));
    match std::fs::read(&journal) {
        Ok(bytes) => {
            let receipt: LeaveReceipt =
                serde_json::from_slice(&bytes).context("Cannot read the previous leave receipt")?;
            let status =
                crate::swap::receipt_status(rpc, receipt.signature, receipt.expiry).await?;
            ensure!(
                status != crate::swap::SwapStatus::Pending,
                "The previous removal is awaiting confirmation. Receipt {}",
                receipt.signature
            );
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    let state = fetch_on_chain_state(rpc, &payer, &config.public_operator_url()?).await?;
    ensure!(
        LeaveQuote::from_state(payer, &state) == Some(reviewed),
        "The listing or refundable rent changed. Refresh and review it again."
    );
    let (hash, expiry) = rpc
        .get_latest_blockhash_with_commitment(CommitmentConfig::confirmed())
        .await?;
    let message = Message::new_with_blockhash(&reviewed.instructions()?, Some(&payer), &hash);
    let fee = rpc.get_fee_for_message(&message).await?;
    ensure!(
        (1..=LeaveQuote::MAX_FEE).contains(&fee),
        "The current network fee exceeds the reviewed limit."
    );
    ensure!(
        state.sol_lamports >= fee,
        "Add enough SOL to cover the network fee before leaving."
    );
    let tx = key.single(VersionedMessage::Legacy(message)).await?;
    let receipt = LeaveReceipt {
        signature: tx.signatures[0],
        expiry,
    };
    crate::config::write_secure_file(&journal, &serde_json::to_vec(&receipt)?)?;
    let outcome = confirm_listing(rpc, &tx, expiry, confirmer).await;
    if outcome
        .as_ref()
        .is_err_and(|e| e.is::<solana_sdk::transaction::TransactionError>())
    {
        // A preflight rejection on the first attempt means no transfer was submitted.
        std::fs::remove_file(&journal).with_context(|| {
            format!(
                "Cannot clear rejected removal receipt {}",
                receipt.signature
            )
        })?;
    }
    outcome
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn removal_only_touches_the_reviewed_installation_and_refunds_the_payer() {
        let payer = Pubkey::new_unique();
        let node = Pubkey::new_unique();
        let mut state = OnChainState {
            record_rent: 5_000_000,
            has_neiro_ata: true,
            ata_rent: 2_000_000,
            neiro_raw: 1,
            ..Default::default()
        };
        assert!(LeaveQuote::from_state(payer, &state).is_none());
        state.listing_terms = Some(json!({"v":6,"url":"https://other.example"}));
        assert!(LeaveQuote::from_state(payer, &state).is_none());
        state.listing_terms = Some(json!({"v":7, "node":node.to_string()}));
        let quote = LeaveQuote::from_state(payer, &state).unwrap();
        let ix = quote.instructions().unwrap();
        assert_eq!(ix.len(), 1);
        assert_eq!(ix[0].data, vec![3]);
        assert_eq!(ix[0].accounts[0].pubkey, node_record_address(&payer, &node).unwrap());
        assert_eq!(ix[0].accounts[2].pubkey, payer);
        state.neiro_raw = 0;
        assert_eq!(LeaveQuote::from_state(payer, &state), Some(quote));
    }
}
