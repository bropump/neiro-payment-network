use crate::{
    activity::{ActivityItem, ActivityKind},
    register::confirmed_payment,
    ws_confirm::WsTransactionConfirmer,
};
use solana_commitment_config::CommitmentConfig;
use solana_rpc_client::nonblocking::rpc_client::RpcClient;
use solana_sdk::{pubkey::Pubkey, signature::Signature};
use std::{
    collections::{HashSet, VecDeque},
    sync::Arc,
    time::Duration,
};
use tokio::task::JoinSet;

#[derive(Default)]
pub(super) struct PaymentReceipts {
    known: HashSet<Signature>,
    queue: VecDeque<(Signature, ActivityItem, bool)>,
    running: JoinSet<(Signature, Option<ActivityItem>)>,
}
impl PaymentReceipts {
    pub(super) fn enqueue(&mut self, item: &ActivityItem, resume: bool) {
        if item.kind != ActivityKind::Payment || item.status != "Pending" {
            return;
        }
        if let Some(sig) = item
            .signature
            .as_deref()
            .and_then(|s| s.parse::<Signature>().ok())
        {
            if self.known.insert(sig) {
                self.queue.push_back((sig, item.clone(), resume));
            }
        }
    }
    pub(super) fn start(
        &mut self,
        rpc: &Arc<RpcClient>,
        payer: Pubkey,
        confirmer: &Arc<WsTransactionConfirmer>,
    ) {
        while self.running.len() < 16 {
            let Some((sig, item, resume)) = self.queue.pop_front() else {
                break;
            };
            let rpc = rpc.clone();
            let confirmer = confirmer.clone();
            self.running.spawn(async move {
                (
                    sig,
                    settle(&rpc, payer, &confirmer, sig, item, resume).await,
                )
            });
        }
    }
    pub(super) fn running(&self) -> bool {
        !self.running.is_empty()
    }
    pub(super) async fn next(&mut self) -> Option<ActivityItem> {
        let (sig, item) = self.running.join_next().await?.ok()?;
        self.known.remove(&sig);
        item
    }
}

async fn settle(
    rpc: &RpcClient,
    payer: Pubkey,
    confirmer: &WsTransactionConfirmer,
    sig: Signature,
    mut item: ActivityItem,
    resume: bool,
) -> Option<ActivityItem> {
    let signature = sig.to_string();
    let watch = confirmer.watch(sig, CommitmentConfig::finalized()).await;
    if let Some(mut watch) = watch {
        let ready = watch.ready().is_some();
        if (resume || crate::activity::now_secs().saturating_sub(item.timestamp_secs) >= 30)
            && !ready
            && apply_metadata(rpc, &payer, &signature, &mut item).await
        {
            return Some(item);
        }
        if !ready {
            let _ = watch.wait(Duration::from_secs(45)).await;
        }
    }
    // A final notification does not contain fee or token balance metadata. Read it
    // once, then retry with a bound if history indexing lags or the socket was lost.
    for delay in [0, 2, 5, 10, 20, 40, 60, 90, 120, 125, 130] {
        tokio::time::sleep(Duration::from_secs(delay)).await;
        if apply_metadata(rpc, &payer, &signature, &mut item).await {
            return Some(item);
        }
    }
    // Preserve the pending journal through provider outages for the next reconciliation.
    None
}

async fn apply_metadata(
    rpc: &RpcClient,
    payer: &Pubkey,
    sig: &str,
    item: &mut ActivityItem,
) -> bool {
    match confirmed_payment(rpc, payer, sig).await {
        Ok(Some((earned, fee, landed))) => {
            item.ok = landed;
            item.fee_lamports = Some(fee);
            item.fee_neiro_raw = Some(earned);
            item.status = if landed { "Confirmed" } else { "Failed" }.into();
            if !landed {
                item.kind = ActivityKind::Failed;
            }
            true
        }
        Ok(None) if crate::activity::now_secs().saturating_sub(item.timestamp_secs) > 600 => {
            item.ok = false;
            item.kind = ActivityKind::Failed;
            item.status = "Unconfirmed".into();
            true
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use serde_json::{json, Value};
    use solana_rpc_client::{
        api::{client_error::Result as RpcResult, request::RpcRequest},
        rpc_client::RpcClientConfig,
        rpc_sender::{RpcSender, RpcTransportStats},
    };
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Metadata {
        payer: Pubkey,
        calls: Arc<AtomicUsize>,
    }
    #[async_trait]
    impl RpcSender for Metadata {
        async fn send(&self, request: RpcRequest, params: Value) -> RpcResult<Value> {
            assert_eq!(request, RpcRequest::GetTransaction);
            assert_eq!(params[1]["commitment"], "finalized");
            self.calls.fetch_add(1, Ordering::SeqCst);
            let payer = self.payer.to_string();
            let balance = |amount: &str| json!({"accountIndex":1,"mint":crate::config::NEIRO_MINT,"owner":payer,"uiTokenAmount":{"amount":amount,"decimals":6}});
            Ok(
                json!({"transaction":{"signatures":[params[0]],"message":{"accountKeys":[payer,crate::register::neiro_ata(&self.payer).to_string()]}},"meta":{"err":null,"fee":5000,"preTokenBalances":[balance("700")],"postTokenBalances":[balance("742")]}}),
            )
        }
        fn get_transport_stats(&self) -> RpcTransportStats {
            RpcTransportStats::default()
        }
        fn url(&self) -> String {
            "redacted".into()
        }
    }

    #[tokio::test]
    async fn live_payment_reads_finalized_amount_once_and_coalesces_duplicate_signatures() {
        let sig = Signature::from([8; 64]);
        let payer = Pubkey::new_unique();
        let calls = Arc::new(AtomicUsize::new(0));
        let rpc = Arc::new(RpcClient::new_sender(
            Metadata {
                payer,
                calls: calls.clone(),
            },
            RpcClientConfig::with_commitment(CommitmentConfig::confirmed()),
        ));
        let (confirmer, server) =
            crate::ws_confirm::receipt_tests::socket_fixture(sig, "finalized", Some(Value::Null))
                .await;
        let mut receipts = PaymentReceipts::default();
        let item:ActivityItem=serde_json::from_value(json!({"id":"1","timestamp_secs":crate::activity::now_secs(),"kind":"payment","method":"signTransaction","status":"Pending","ok":true,"latency_ms":12,"signature":sig.to_string()})).unwrap();
        receipts.enqueue(&item, false);
        receipts.enqueue(&item, false);
        receipts.start(&rpc, payer, &Arc::new(confirmer));
        let settled = receipts.next().await.unwrap();
        assert_eq!(settled.status, "Confirmed");
        assert_eq!(settled.fee_neiro_raw, Some(42));
        assert_eq!(settled.fee_lamports, Some(5000));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert!(!receipts.running() && receipts.queue.is_empty());
        server.await.unwrap();
    }
}
