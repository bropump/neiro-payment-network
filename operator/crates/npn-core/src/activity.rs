mod legacy;
mod purpose;

use crate::config::ensure_secure_dir;
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, OpenOptions},
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

const MAX_RECENT_ACTIVITY: usize = 200;
const MAX_LATENCY_HISTORY: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActivityKind {
    Payment,
    Quote,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActivityItem {
    pub id: String,
    pub timestamp_secs: u64,
    pub kind: ActivityKind,
    pub method: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub purpose: String,
    pub ok: bool,
    pub latency_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fee_neiro_raw: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fee_lamports: Option<u64>,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_code: Option<i64>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FeeHistoryStatus {
    #[default]
    Ready,
    Checking,
    Partial,
}

/// Strictly filter activity to real client Payments and Fee Quotes ONLY.
/// Internal/system RPC calls (`getConfig`, `getBlockhash`, `getPayerSigner`,
/// `getSupportedTokens`, `getVersion`, `liveness`, etc.) are NEVER recorded.
pub fn is_client_activity_method(method: &str) -> bool {
    matches!(
        method,
        "estimateTransactionFee" | "signTransaction" | "signAndSendTransaction"
    )
}

/// Projection of a Kora response for local history. Neither the wire transaction
/// nor the full customer addresses are written to the activity file.
pub(crate) fn client_event(
    body: &serde_json::Value,
    reply: &serde_json::Value,
    latency_ms: u64,
    recipient: &solana_sdk::pubkey::Pubkey,
) -> Option<ActivityItem> {
    let method = body["method"].as_str()?;
    if !is_client_activity_method(method) {
        return None;
    }
    let params = &body["params"];
    // JSON-RPC callers may use named fields or a positional list. Kora defines
    // transaction as the first positional parameter.
    let wire = params["transaction"]
        .as_str()
        .or_else(|| params.get(0)?.as_str());
    let result = reply.get("result")?;
    if reply.get("error").is_some() || !result.is_object() {
        return None;
    }
    let quote = method == "estimateTransactionFee";
    let wire = if quote {
        wire
    } else {
        result["signed_transaction"].as_str().or(wire)
    };
    let description = wire.and_then(|wire| purpose::describe(wire, recipient));
    let signature = if quote {
        None
    } else {
        Some(
            result["signature"]
                .as_str()
                .and_then(|value| value.parse::<solana_sdk::signature::Signature>().ok())
                .filter(|s| *s != solana_sdk::signature::Signature::default())
                .map(|s| s.to_string())
                .or_else(|| description.as_ref()?.signature.clone())?,
        )
    };
    let purpose = description.map(|d| d.purpose).unwrap_or_default();
    if quote && purpose.is_empty() {
        return None;
    }
    let amount = |field: &str| {
        result[field]
            .as_u64()
            .or_else(|| result[field].as_str()?.parse().ok())
    };
    let fee_token = params["fee_token"]
        .as_str()
        .or_else(|| params.get(1)?.as_str());
    Some(ActivityItem {
        id: new_activity_id(),
        timestamp_secs: now_secs(),
        kind: if quote {
            ActivityKind::Quote
        } else {
            ActivityKind::Payment
        },
        method: method.to_string(),
        purpose,
        ok: true,
        latency_ms,
        signature,
        fee_neiro_raw: if quote && fee_token == Some(crate::config::NEIRO_MINT) {
            amount("fee_in_token")
        } else {
            None
        },
        fee_lamports: if quote {
            amount("fee_in_lamports")
        } else {
            None
        },
        status: if quote { "Quoted" } else { "Pending" }.into(),
        error_code: None,
    })
}

fn visible_item(item: &ActivityItem) -> bool {
    is_client_activity_method(&item.method)
        && (item.method != "estimateTransactionFee"
            || (item.kind == ActivityKind::Quote && item.ok && !item.purpose.is_empty()))
}

#[derive(Debug, Default)]
pub struct ActivityStore {
    path: PathBuf,
    awaiting: std::collections::BTreeMap<String, ActivityItem>,
    counted: std::collections::HashSet<String>,
    recent: Vec<ActivityItem>,
    latency_history: Vec<u64>,
    tips_served: u64,
    neiro_earned_raw: u64,
}

impl ActivityStore {
    pub fn open(dir: &Path) -> Result<Self> {
        Self::open_with_history(dir, Vec::new())
    }

    pub(crate) fn open_for_wallet(dir: &Path, payer: &solana_sdk::pubkey::Pubkey) -> Result<(Self, legacy::Recovery)> {
        let (history, mut recovery) = legacy::Recovery::open(dir, payer)?;
        let store = Self::open_with_history(&dir.join("wallets").join(payer.to_string()), history)?;
        recovery.exclude_scoped(&store);
        Ok((store, recovery))
    }

    fn open_with_history(dir: &Path, history: Vec<ActivityItem>) -> Result<Self> {
        ensure_secure_dir(dir)?;
        let path = dir.join("activity.jsonl");
        let mut store = Self { path: path.clone(), ..Default::default() };
        for item in history { store.apply_in_memory(item); }
        read_activity(&path, |item| {
            if visible_item(&item) { store.apply_in_memory(item); }
        })?;
        Ok(store)
    }

    pub fn record(&mut self, item: ActivityItem) -> Result<bool> {
        if !visible_item(&item) || self.already_recorded(&item) {
            return Ok(false);
        }
        let line = serde_json::to_string(&item)?;
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)?;
        writeln!(file, "{line}")?;
        self.apply_in_memory(item);
        Ok(true)
    }

    fn already_recorded(&self, item: &ActivityItem) -> bool {
        item.signature.as_ref().is_some_and(|sig| self.counted.contains(sig)
            || (item.status == "Pending" && self.awaiting.contains_key(sig)))
    }

    pub(crate) fn apply_in_memory(&mut self, mut item: ActivityItem) {
        if self.already_recorded(&item) { return; }
        let receipt = item.signature.as_deref().is_some_and(valid_signature);
        let payment = item.kind == ActivityKind::Payment && item.ok && receipt;
        let settled = payment && item.status == "Confirmed" && item.fee_neiro_raw.is_some();
        let mut repeated = false;
        if let Some(sig) = &item.signature {
            if payment && item.status == "Confirmed" && item.fee_neiro_raw.is_none() {
                // Older clients could save confirmation before fetching the receipt's amount.
                item.status = "Pending".into();
            }
            if item.status == "Pending" && payment {
                if self.awaiting.contains_key(sig) { return; }
                self.awaiting.insert(sig.clone(), item.clone());
            } else {
                repeated = self.awaiting.remove(sig).is_some();
                if settled || (receipt && item.kind == ActivityKind::Failed && item.status == "Failed" && item.fee_lamports.is_some()) {
                    self.counted.insert(sig.clone());
                }
            }
            self.recent.retain(|row| row.signature.as_ref() != Some(sig));
        }
        if !repeated && item.ok && item.latency_ms > 0 {
            self.latency_history.push(item.latency_ms);
            if self.latency_history.len() > MAX_LATENCY_HISTORY {
                let excess = self.latency_history.len() - MAX_LATENCY_HISTORY;
                self.latency_history.drain(0..excess);
            }
        }
        if settled {
            self.tips_served = self.tips_served.saturating_add(1);
            self.neiro_earned_raw = self
                .neiro_earned_raw
                .saturating_add(item.fee_neiro_raw.unwrap_or(0));
        }
        let position = self.recent.partition_point(|row| row.timestamp_secs > item.timestamp_secs);
        self.recent.insert(position, item);
        if self.recent.len() > MAX_RECENT_ACTIVITY {
            self.recent.truncate(MAX_RECENT_ACTIVITY);
        }
    }

    pub fn pending(&self) -> impl Iterator<Item = &ActivityItem> {
        self.awaiting.values()
    }
    pub fn recent(&self) -> Vec<ActivityItem> {
        self.recent.clone()
    }

    pub fn latency_history(&self) -> Vec<u64> {
        self.latency_history.clone()
    }

    pub fn median_latency_ms(&self) -> u64 {
        if self.latency_history.is_empty() {
            return 0;
        }
        let mut sorted = self.latency_history.clone();
        sorted.sort_unstable();
        let mid = sorted.len() / 2;
        if sorted.len() % 2 == 1 {
            sorted[mid]
        } else {
            (sorted[mid - 1] + sorted[mid]) / 2
        }
    }

    pub fn tips_served(&self) -> u64 {
        self.tips_served
    }

    pub fn neiro_earned_raw(&self) -> u64 {
        self.neiro_earned_raw
    }
}

fn valid_signature(value: &str) -> bool {
    use solana_sdk::signature::Signature;
    value.parse::<Signature>().is_ok_and(|sig| sig != Signature::default())
}

fn read_activity(path: &Path, mut apply: impl FnMut(ActivityItem)) -> Result<()> {
    let file = match fs::File::open(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        other => other?,
    };
    for line in BufReader::new(file).lines() {
        let line = line?;
        if let Ok(item) = serde_json::from_str(line.trim()) { apply(item); }
    }
    Ok(())
}

pub fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

pub fn new_activity_id() -> String {
    format!("{:032x}", rand::random::<u128>())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filters_system_methods_and_tracks_payments_quotes_and_median_latency() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = ActivityStore::open(dir.path()).unwrap();

        // System methods must NEVER be logged
        for sys in [
            "getConfig",
            "getBlockhash",
            "getPayerSigner",
            "getSupportedTokens",
            "getVersion",
            "liveness",
        ] {
            let kept = store
                .record(ActivityItem {
                    id: new_activity_id(),
                    timestamp_secs: now_secs(),
                    kind: ActivityKind::Quote,
                    method: sys.into(),
                    purpose: String::new(),
                    ok: true,
                    latency_ms: 15,
                    signature: None,
                    fee_neiro_raw: None,
                    fee_lamports: None,
                    status: "OK".into(),
                    error_code: None,
                })
                .unwrap();
            assert!(!kept, "{sys} must be filtered out");
        }
        assert!(store.recent().is_empty());

        // Real quotes & payments are recorded and persisted
        store
            .record(ActivityItem {
                id: new_activity_id(),
                timestamp_secs: now_secs(),
                kind: ActivityKind::Quote,
                method: "estimateTransactionFee".into(),
                purpose: "0.5 SOL transfer".into(),
                ok: true,
                latency_ms: 200,
                signature: None,
                fee_neiro_raw: Some(1_500_000),
                fee_lamports: Some(7_575),
                status: "Quoted".into(),
                error_code: None,
            })
            .unwrap();
        store
            .record(ActivityItem {
                id: new_activity_id(),
                timestamp_secs: now_secs(),
                kind: ActivityKind::Payment,
                method: "signAndSendTransaction".into(),
                purpose: "0.5 SOL transfer".into(),
                ok: true,
                latency_ms: 400,
                signature: Some(solana_sdk::signature::Signature::new_unique().to_string()),
                fee_neiro_raw: Some(2_500_000),
                fee_lamports: Some(10_000),
                status: "Confirmed".into(),
                error_code: None,
            })
            .unwrap();

        assert_eq!(store.recent().len(), 2);
        assert_eq!(store.tips_served(), 1);
        assert_eq!(store.neiro_earned_raw(), 2_500_000);
        assert_eq!(store.median_latency_ms(), 300);

        // Reload from JSONL on disk
        let reloaded = ActivityStore::open(dir.path()).unwrap();
        assert_eq!(reloaded.recent().len(), 2);
        assert_eq!(reloaded.tips_served(), 1);
        assert_eq!(reloaded.neiro_earned_raw(), 2_500_000);
    }
}

#[cfg(test)]
mod purpose_tests {
    use super::*;
    use kora_lib::transaction::TransactionUtil;
    use serde_json::json;
    use solana_sdk::{
        instruction::Instruction,
        message::Message,
        pubkey::Pubkey,
        signature::Signature,
        transaction::{Transaction, VersionedTransaction},
    };
    use std::str::FromStr;

    fn wire(instructions: &[Instruction], payer: &Pubkey) -> String {
        let tx = Transaction::new_unsigned(Message::new(instructions, Some(payer)));
        TransactionUtil::encode_versioned_transaction(&VersionedTransaction::from(tx)).unwrap()
    }
    fn reply() -> serde_json::Value {
        json!({"jsonrpc":"2.0","id":1,"result":{"fee_in_lamports":5000,"fee_in_token":"123"}})
    }
    fn request(wire: &str) -> serde_json::Value {
        json!({"method":"estimateTransactionFee","params":{"transaction":wire,"fee_token":crate::config::NEIRO_MINT}})
    }
    #[test]
    fn client_transfer_records_purpose_without_full_customer_addresses_or_wire() {
        let operator = Pubkey::new_unique();
        let customer = Pubkey::new_unique();
        let encoded = wire(
            &[solana_system_interface::instruction::transfer(
                &operator,
                &customer,
                1_250_000_000,
            )],
            &operator,
        );
        let mut req = request(&encoded);
        let event = client_event(&req, &reply(), 12, &operator).unwrap();
        assert_eq!(event.kind, ActivityKind::Quote);
        assert!(event.purpose.starts_with("1.25 SOL to ") && event.purpose.contains('…'));
        assert_eq!(
            (event.fee_lamports, event.fee_neiro_raw),
            (Some(5000), Some(123))
        );
        let serialized = serde_json::to_string(&event).unwrap();
        assert!(!serialized.contains(&customer.to_string()) && !serialized.contains(&encoded));
        req["params"]["fee_token"] = json!(Pubkey::new_unique().to_string());
        assert_eq!(
            client_event(&req, &reply(), 10, &operator)
                .unwrap()
                .fee_neiro_raw,
            None
        );
        req["method"] = json!("signAndSendTransaction");
        let signature = Signature::from([3; 64]).to_string();
        let result = json!({"result":{"signature":signature,"signed_transaction":encoded}});
        let payment = client_event(&req, &result, 18, &operator).unwrap();
        assert_eq!(payment.purpose, event.purpose);
        assert_eq!(payment.signature.as_deref(), Some(signature.as_str()));
        assert_eq!(payment.status, "Pending");
    }

    #[test]
    fn config_only_malformed_and_failed_estimates_never_enter_client_history() {
        let operator = Pubkey::new_unique();
        let compute = Instruction::new_with_bytes(
            Pubkey::from_str("ComputeBudget111111111111111111111111111111").unwrap(),
            &[2, 64, 13, 3, 0],
            vec![],
        );
        for wire in [
            wire(&[], &operator),
            wire(&[compute], &operator),
            "bad wire".to_string(),
        ] {
            assert!(client_event(&request(&wire), &reply(), 1, &operator).is_none());
        }
        let transfer = wire(
            &[solana_system_interface::instruction::transfer(
                &operator,
                &Pubkey::new_unique(),
                1,
            )],
            &operator,
        );
        assert!(client_event(
            &request(&transfer),
            &json!({"error":{"code":-32093}}),
            1,
            &operator
        )
        .is_none());
    }

    #[test]
    fn neiro_payment_distinguishes_the_operator_fee_and_keeps_memo_text_bounded() {
        let operator = Pubkey::new_unique();
        let authority = Pubkey::new_unique();
        let source = Pubkey::new_unique();
        let customer = Pubkey::new_unique();
        let mint = Pubkey::from_str(crate::config::NEIRO_MINT).unwrap();
        let fee = crate::register::neiro_ata(&operator);
        let token_transfer = |destination| {
            spl_token_interface::instruction::transfer_checked(
                &spl_token_interface::id(),
                &source,
                &mint,
                destination,
                &authority,
                &[],
                3_500_000,
                6,
            )
            .unwrap()
        };
        let fee_only = wire(&[token_transfer(&fee)], &operator);
        assert_eq!(
            client_event(&request(&fee_only), &reply(), 5, &operator)
                .unwrap()
                .purpose,
            "Operator fee transfer"
        );
        let text = format!("Tip for a concert\u{001b}\n\u{202e}{}", "x".repeat(140));
        let memo = Instruction::new_with_bytes(
            Pubkey::from_str("MemoSq4gqABAXKb96qnH8TysNcWxMyWCqXgDLGmfcHr").unwrap(),
            text.as_bytes(),
            vec![],
        );
        let encoded = wire(
            &[token_transfer(&customer), token_transfer(&fee), memo],
            &operator,
        );
        let purpose = client_event(&request(&encoded), &reply(), 5, &operator)
            .unwrap()
            .purpose;
        assert!(
            purpose.starts_with("3.5 NEIRO to ") && purpose.contains("Memo: Tip for a concert")
        );
        assert!(!purpose.contains("Operator fee") && !purpose.contains(&customer.to_string()));
        assert!(!purpose.chars().any(|c| c.is_control() || c == '\u{202e}'));
        assert_eq!(purpose.split_once("Memo: ").unwrap().1.chars().count(), 96);
    }

    #[test]
    fn unattributed_old_estimates_stay_on_disk_and_old_payment_receipts_remain_visible() {
        let dir = tempfile::tempdir().unwrap();
        let quote = json!({"id":"old-q","timestamp_secs":1,"kind":"quote","method":"estimateTransactionFee","ok":true,"latency_ms":1,"status":"Quoted"});
        let payment = json!({"id":"old-p","timestamp_secs":2,"kind":"payment","method":"signTransaction","ok":true,"latency_ms":3,"status":"Confirmed","signature":solana_sdk::signature::Signature::new_unique().to_string(),"fee_neiro_raw":42});
        let file = dir.path().join("activity.jsonl");
        let original = format!("{quote}\n{payment}\n");
        fs::write(&file, &original).unwrap();
        let store = ActivityStore::open(dir.path()).unwrap();
        assert_eq!(store.recent().len(), 1);
        assert_eq!(store.tips_served(), 1);
        assert_eq!(store.neiro_earned_raw(), 42);
        assert_eq!(store.latency_history(), vec![3]);
        assert_eq!(fs::read_to_string(file).unwrap(), original);
    }
}
