//! Confirmed changes to the payer, its NEIRO ATA, and its device and legacy listings.
use crate::ws_confirm::{open_ws_connection, WsTarget};
use anyhow::{anyhow, ensure, Context, Result};
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use solana_account_decoder_client_types::UiAccount;
use solana_commitment_config::CommitmentConfig;
use solana_rpc_client::nonblocking::rpc_client::RpcClient;
use solana_sdk::{account::Account, pubkey::Pubkey};
use std::time::Duration;
use tokio::{
    sync::mpsc,
    task::JoinHandle,
    time::{timeout_at, Instant},
};
use tokio_tungstenite::tungstenite::Message;

const ACCOUNT_COUNT: usize = 4;

pub(crate) enum Event {
    Subscribed,
    Offline,
    Reconcile,
    Changed {
        index: usize,
        slot: u64,
        account: Option<Account>,
    },
}

pub(crate) struct TrackedAccounts {
    pub keys: [Pubkey; ACCOUNT_COUNT],
    pub values: [Option<Account>; ACCOUNT_COUNT],
    slots: [Option<u64>; ACCOUNT_COUNT],
    pub retry_at: Option<Instant>,
}
impl TrackedAccounts {
    pub fn new(keys: [Pubkey; ACCOUNT_COUNT]) -> Self {
        Self {
            keys,
            values: Default::default(),
            slots: [None; ACCOUNT_COUNT],
            retry_at: None,
        }
    }

    pub fn ready(&self) -> bool {
        self.retry_at.is_none() && self.slots.iter().all(Option::is_some)
    }

    pub fn apply(&mut self, index: usize, slot: u64, account: Option<Account>) -> bool {
        if self.slots[index].is_some_and(|previous| previous > slot) {
            return false;
        }
        let account = account.filter(|a| a.lamports != 0);
        let changed = self.slots[index].is_none() || self.values[index] != account;
        self.slots[index] = Some(slot);
        self.values[index] = account;
        changed
    }

    pub async fn reconcile(&mut self, rpc: &RpcClient) -> Result<()> {
        self.retry_at = Some(Instant::now() + Duration::from_secs(15));
        let response = rpc
            .get_multiple_accounts_with_commitment(&self.keys, CommitmentConfig::confirmed())
            .await
            .context("Cannot read the operator accounts")?;
        ensure!(
            response.value.len() == self.keys.len(),
            "Incomplete operator account snapshot"
        );
        for (index, account) in response.value.into_iter().enumerate() {
            self.apply(index, response.context.slot, account);
        }
        self.retry_at = None;
        Ok(())
    }
}

pub(crate) struct Feed {
    pub events: mpsc::Receiver<Event>,
    task: JoinHandle<()>,
}
impl Drop for Feed {
    fn drop(&mut self) {
        self.task.abort();
    }
}
impl Feed {
    pub fn start(target: WsTarget, keys: [Pubkey; ACCOUNT_COUNT]) -> Self {
        let (tx, events) = mpsc::channel(64);
        let task = tokio::spawn(async move {
            let mut delay = 1;
            let mut fallback = Instant::now();
            loop {
                let started = Instant::now();
                let _ = session(&target, &keys, &tx).await;
                if tx.send(Event::Offline).await.is_err() {
                    return;
                }
                if started.elapsed() > Duration::from_secs(30) {
                    delay = 1;
                }
                if Instant::now() >= fallback {
                    if tx.send(Event::Reconcile).await.is_err() {
                        return;
                    }
                    fallback = Instant::now() + Duration::from_secs(60);
                }
                tokio::time::sleep(Duration::from_secs(delay)).await;
                delay = (delay * 2).min(30);
            }
        });
        Self { events, task }
    }
}

async fn session(target: &WsTarget, keys: &[Pubkey; ACCOUNT_COUNT], tx: &mpsc::Sender<Event>) -> Result<()> {
    let mut socket = open_ws_connection(target).await?;
    for (index, key) in keys.iter().enumerate() {
        let request = json!({"jsonrpc":"2.0","id": index + 1,"method":"accountSubscribe",
            "params":[key.to_string(),{"encoding":"base64","commitment":"confirmed"}]});
        socket
            .send(Message::Text(request.to_string().into()))
            .await?;
    }
    let mut ids = [None; ACCOUNT_COUNT];
    let ack_deadline = Instant::now() + Duration::from_secs(10);
    let mut waiting_pong = false;
    loop {
        let ready = ids.iter().all(Option::is_some);
        let deadline = if ready {
            Instant::now() + Duration::from_secs(30)
        } else {
            ack_deadline
        };
        let frame = match timeout_at(deadline, socket.next()).await {
            Err(_) if ready && !waiting_pong => {
                socket.send(Message::Ping(Default::default())).await?;
                waiting_pong = true;
                continue;
            }
            Err(_) => anyhow::bail!("Account socket did not respond"),
            Ok(frame) => frame.context("Account socket closed")??,
        };
        waiting_pong = false;
        match frame {
            Message::Ping(p) => {
                socket.send(Message::Pong(p)).await?;
            }
            Message::Close(_) => anyhow::bail!("Account socket closed"),
            Message::Text(text) => {
                let v: Value = serde_json::from_str(&text)?;
                if let Some(id) = v["id"].as_u64() {
                    ensure!((1..=ACCOUNT_COUNT as u64).contains(&id), "Unknown subscription response");
                    let n = v["result"]
                        .as_u64()
                        .context("Account subscription unavailable")?;
                    ensure!(
                        !ids.contains(&Some(n)) && ids[id as usize - 1].is_none(),
                        "Duplicate subscription"
                    );
                    ids[id as usize - 1] = Some(n);
                    // Subscribe first. This read fills any gap during startup or reconnection.
                    if ids.iter().all(Option::is_some) {
                        tx.send(Event::Subscribed).await?;
                    }
                } else if v["method"] == "accountNotification" {
                    let sub = v["params"]["subscription"]
                        .as_u64()
                        .context("Missing subscription")?;
                    let index = ids
                        .iter()
                        .position(|id| *id == Some(sub))
                        .context("Unknown account")?;
                    let result = &v["params"]["result"];
                    let slot = result["context"]["slot"]
                        .as_u64()
                        .context("Missing account slot")?;
                    let raw = result.get("value").context("Missing account")?;
                    let account = if raw.is_null() {
                        None
                    } else {
                        Some(
                            serde_json::from_value::<UiAccount>(raw.clone())?
                                .to_account()
                                .ok_or_else(|| anyhow!("Invalid account encoding"))?,
                        )
                    };
                    tx.send(Event::Changed {
                        index,
                        slot,
                        account,
                    })
                    .await?;
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::{net::TcpListener, time::timeout};
    use tokio_tungstenite::accept_async;

    fn balance(lamports: u64) -> Option<Account> {
        Some(Account {
            lamports,
            ..Default::default()
        })
    }

    #[test]
    fn new_slot_for_one_account_does_not_skip_another_or_resurrect_a_closed_ata() {
        let mut tracked = TrackedAccounts::new(std::array::from_fn(|_| Pubkey::new_unique()));
        assert!(tracked.apply(0, 14, balance(22)));
        assert!(!tracked.apply(0, 10, balance(10)));
        assert!(tracked.apply(1, 10, balance(1)));
        assert!(tracked.apply(2, 10, None));
        assert!(!tracked.ready());
        assert!(tracked.apply(3, 10, None));
        assert!(tracked.ready());
        assert_eq!(tracked.values[0], balance(22));
        assert!(tracked.apply(1, 17, balance(0)));
        assert!(!tracked.apply(1, 16, balance(5)));
        assert_eq!(tracked.values[1], None);
    }

    #[tokio::test]
    async fn watches_all_accounts_and_resubscribes_after_connection_loss() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let target = WsTarget::Custom {
            ws_url: format!("ws://{}", listener.local_addr().unwrap()),
        };
        let keys = std::array::from_fn(|_| Pubkey::new_unique());
        let provider = tokio::spawn(async move {
            for round in 0..2 {
                let mut ws = accept_async(listener.accept().await.unwrap().0)
                    .await
                    .unwrap();
                for (i, key) in keys.iter().enumerate() {
                    let msg = ws.next().await.unwrap().unwrap();
                    let req: Value = serde_json::from_str(msg.to_text().unwrap()).unwrap();
                    assert_eq!(req["id"], i + 1);
                    assert_eq!(req["method"], "accountSubscribe");
                    assert_eq!(
                        req["params"],
                        json!([key.to_string(),{"encoding":"base64","commitment":"confirmed"}])
                    );
                }
                for id in [3, 1, 4, 2] {
                    ws.send(Message::Text(
                        json!({"jsonrpc":"2.0","id":id,"result":100+id})
                            .to_string()
                            .into(),
                    ))
                    .await
                    .unwrap();
                }
                let account = json!({"lamports": 10+round, "data":["","base64"], "executable":false,
                    "rentEpoch":0,"owner":Pubkey::default().to_string()});
                let notification = json!({"jsonrpc":"2.0","method":"accountNotification",
                    "params":{"subscription":101,"result":{"context":{"slot":20+round},"value":account}}});
                ws.send(Message::Text(notification.to_string().into()))
                    .await
                    .unwrap();
                assert!(
                    timeout(Duration::from_millis(50), ws.next()).await.is_err(),
                    "unexpected idle request"
                );
                ws.close(None).await.unwrap();
            }
        });
        let mut feed = Feed::start(target, keys);
        for round in 0..2 {
            loop {
                match timeout(Duration::from_secs(5), feed.events.recv())
                    .await
                    .unwrap()
                    .unwrap()
                {
                    Event::Subscribed => break,
                    Event::Offline | Event::Reconcile if round == 1 => (),
                    _ => panic!("missing subscription acknowledgments"),
                }
            }
            match feed.events.recv().await.unwrap() {
                Event::Changed {
                    index,
                    slot,
                    account,
                } => {
                    assert_eq!(
                        (index, slot, account.unwrap().lamports),
                        (0, 20 + round, 10 + round)
                    );
                }
                _ => panic!("deposit notification missing"),
            }
        }
        provider.await.unwrap();
    }
}
