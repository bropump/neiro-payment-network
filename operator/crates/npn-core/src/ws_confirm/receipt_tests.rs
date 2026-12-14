use super::*;
use solana_rpc_client::{
    api::{client_error::Result as RpcResult, request::RpcRequest},
    rpc_client::RpcClientConfig,
    rpc_sender::{RpcSender, RpcTransportStats},
};
use std::sync::atomic::{AtomicUsize, Ordering};

struct ReadOnlyHistory {
    calls: Arc<AtomicUsize>,
    status: &'static str,
}
#[async_trait]
impl RpcSender for ReadOnlyHistory {
    async fn send(&self, req: RpcRequest, params: Value) -> RpcResult<Value> {
        assert_eq!(
            req,
            RpcRequest::GetSignatureStatuses,
            "receipt reconciliation must be read only"
        );
        assert_eq!(params[1]["searchTransactionHistory"], true);
        self.calls.fetch_add(1, Ordering::SeqCst);
        let confirmations = if self.status == "finalized" {
            Value::Null
        } else {
            json!(1)
        };
        Ok(
            json!({"context":{"slot":12},"value":[{"slot":12,"confirmations":confirmations,"status":{"Ok":null},"err":null,"confirmationStatus":self.status}]}),
        )
    }
    fn url(&self) -> String {
        "redacted".into()
    }
    fn get_transport_stats(&self) -> RpcTransportStats {
        RpcTransportStats::default()
    }
}
fn history(status: &'static str) -> (RpcClient, Arc<AtomicUsize>) {
    let calls = Arc::new(AtomicUsize::new(0));
    (
        RpcClient::new_sender(
            ReadOnlyHistory {
                calls: calls.clone(),
                status,
            },
            RpcClientConfig::with_commitment(CommitmentConfig::confirmed()),
        ),
        calls,
    )
}

/// Only a fabricated signature is supplied to this loopback server. It never has a transaction.
pub(crate) async fn socket_fixture(
    sig: Signature,
    commitment: &'static str,
    err: Option<Value>,
) -> (WsTransactionConfirmer, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
        let req: Value =
            serde_json::from_str(ws.next().await.unwrap().unwrap().to_text().unwrap()).unwrap();
        assert_eq!(req["method"], "signatureSubscribe");
        assert_eq!(
            req["params"],
            json!([sig.to_string(),{"commitment":commitment}])
        );
        ws.send(Message::text(
            json!({"jsonrpc":"2.0","id":req["id"],"result":971}).to_string(),
        ))
        .await
        .unwrap();
        let notify = |value: Value| {
            Message::text(json!({"jsonrpc":"2.0","method":"signatureNotification","params":{"subscription":971,"result":{"context":{"slot":12},"value":value}}}).to_string())
        };
        ws.send(notify(json!("receivedSignature"))).await.unwrap();
        ws.send(notify(json!({}))).await.unwrap();
        if let Some(err) = err {
            tokio::time::sleep(Duration::from_millis(55)).await;
            let _ = ws.send(notify(json!({"err":err}))).await;
        } else {
            ws.close(None).await.unwrap();
        }
    });
    (
        WsTransactionConfirmer::new(WsTarget::Custom {
            ws_url: format!("ws://{addr}"),
        }),
        server,
    )
}

#[tokio::test]
async fn finalized_receipts_ignore_received_hints_and_require_the_requested_commitment() {
    let signature = Signature::from([5; 64]);
    let (rpc, calls) = history("confirmed");
    let (confirmer, server) =
        socket_fixture(signature, "finalized", Some(json!("AccountNotFound"))).await;
    let status = crate::swap::wait_finalized(&rpc, &confirmer, signature, 200, true)
        .await
        .unwrap();
    assert_eq!(status, crate::swap::SwapStatus::Failed);
    assert_eq!(
        calls.load(Ordering::SeqCst),
        1,
        "old submission needs a single baseline"
    );
    server.await.unwrap();
}

#[tokio::test]
async fn signed_wallet_receipt_uses_no_http_until_a_notification_is_missed() {
    let signature = Signature::from([6; 64]);
    for close in [false, true] {
        let (rpc, calls) = history("finalized");
        let (confirmer, server) =
            socket_fixture(signature, "finalized", (!close).then_some(Value::Null)).await;
        let status = crate::swap::wait_finalized(&rpc, &confirmer, signature, 200, false)
            .await
            .unwrap();
        assert_eq!(status, crate::swap::SwapStatus::Finalized);
        assert_eq!(calls.load(Ordering::SeqCst), usize::from(close));
        server.await.unwrap();
    }
}

#[tokio::test]
async fn historical_signature_does_not_wait_for_a_notification_that_already_happened() {
    let signature = Signature::from([9; 64]);
    let (rpc, calls) = history("finalized");
    let (confirmer, server) = socket_fixture(signature, "finalized", None).await;
    assert_eq!(
        crate::swap::wait_finalized(&rpc, &confirmer, signature, 200, true)
            .await
            .unwrap(),
        crate::swap::SwapStatus::Finalized
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    server.await.unwrap();
}
