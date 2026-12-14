use crate::{error::KoraError, sanitize_error};
use async_trait::async_trait;
use solana_client::nonblocking::rpc_client::RpcClient;
use solana_commitment_config::CommitmentConfig;
use solana_sdk::{hash::Hash, signature::Signature, transaction::VersionedTransaction};
use std::{
    sync::{Arc, OnceLock},
    time::{Duration, Instant},
};

/// Pluggable high-speed transaction broadcaster & confirmer (e.g. WebSocket `signatureSubscribe`).
#[async_trait]
pub trait TransactionConfirmer: Send + Sync {
    async fn send_and_confirm(
        &self,
        rpc_client: &Arc<RpcClient>,
        transaction: &VersionedTransaction,
    ) -> Result<String, KoraError>;
}

static TRANSACTION_CONFIRMER: OnceLock<Arc<dyn TransactionConfirmer>> = OnceLock::new();

/// Register a process-wide WebSocket transaction confirmer before serving Kora RPCs.
pub fn set_transaction_confirmer(confirmer: Arc<dyn TransactionConfirmer>) {
    let _ = TRANSACTION_CONFIRMER.set(confirmer);
}

pub fn get_transaction_confirmer() -> Option<Arc<dyn TransactionConfirmer>> {
    TRANSACTION_CONFIRMER.get().cloned()
}

/// Lean fallback confirmation poller used ONLY when WebSocket `signatureSubscribe` is unavailable
/// (e.g. a custom RPC without WS support, or unit tests with no confirmer installed).
///
/// Unlike `solana-rpc-client`'s `send_and_confirm_transaction`:
/// - Waits `350ms` initially (one Solana slot) before the first status check
/// - Polls `getSignatureStatuses` every `200ms` for crisp detection
/// - Makes ZERO `isBlockhashValid` RPC calls for the first `15s`, then checks at most once every `5s`
pub async fn lean_poll_confirm(
    rpc_client: &RpcClient,
    signature: &Signature,
    recent_blockhash: &Hash,
) -> Result<(), KoraError> {
    let started = Instant::now();
    let max_wait = Duration::from_secs(45);
    let blockhash_grace = Duration::from_secs(15);
    let blockhash_check_interval = Duration::from_secs(5);
    let mut last_blockhash_check: Option<Instant> = None;

    tokio::time::sleep(Duration::from_millis(350)).await;

    loop {
        if let Ok(resp) = rpc_client.get_signature_statuses(&[*signature]).await {
            if let Some(Some(status)) = resp.value.first() {
                if let Some(err) = &status.err {
                    return Err(KoraError::RpcError(format!(
                        "Transaction failed on-chain: {err}"
                    )));
                }
                if status.satisfies_commitment(CommitmentConfig::confirmed()) {
                    return Ok(());
                }
            }
        }

        let elapsed = started.elapsed();
        if elapsed >= max_wait {
            return Err(KoraError::RpcError(format!(
                "Transaction {signature} was not confirmed within {}s",
                max_wait.as_secs()
            )));
        }

        if elapsed >= blockhash_grace
            && last_blockhash_check.is_none_or(|t| t.elapsed() >= blockhash_check_interval)
        {
            last_blockhash_check = Some(Instant::now());
            match rpc_client
                .is_blockhash_valid(recent_blockhash, CommitmentConfig::confirmed())
                .await
            {
                Ok(false) => {
                    return Err(KoraError::RpcError(format!(
                        "Transaction {signature} expired before confirmation (blockhash no longer valid)"
                    )));
                }
                Ok(true) => {}
                Err(e) => {
                    log::debug!("isBlockhashValid check transient error: {}", sanitize_error!(e));
                }
            }
        }

        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}
