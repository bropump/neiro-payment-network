//! Wallet attribution for signed payments recorded before histories were scoped by payer.
use super::{read_activity, valid_signature, ActivityItem, ActivityKind, ActivityStore};
use crate::{
    config::{ensure_secure_dir, write_secure_file},
    register::PaymentReceipt,
};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use solana_sdk::pubkey::Pubkey;
use std::{
    collections::BTreeMap,
    fs,
    future::Future,
    io,
    path::{Path, PathBuf},
    time::Duration,
};

// These small records retain the original local event and verified attribution even if
// the operator subsequently archives the original unscoped activity file.
#[derive(Serialize, Deserialize)]
struct Attribution {
    payer: Pubkey,
    payment: ActivityItem,
}

pub(crate) struct Recovery {
    directory: PathBuf,
    items: Vec<ActivityItem>,
}

pub(crate) struct Report {
    pub payments: Vec<ActivityItem>,
    pub unresolved_confirmed: usize,
}

impl Recovery {
    pub fn open(root: &Path, payer: &Pubkey) -> Result<(Vec<ActivityItem>, Self)> {
        let directory = root.join("legacy-payment-receipts");
        let mut candidates = BTreeMap::new();
        read_activity(&root.join("activity.jsonl"), |row| {
            if matches!(
                row.method.as_str(),
                "signTransaction" | "signAndSendTransaction"
            ) {
                if let Some(sig) = row.signature.as_ref().filter(|s| valid_signature(s)) {
                    // Prefer a confirmed historical row over a replayed or abandoned request.
                    let slot = candidates.entry(sig.clone()).or_insert_with(|| row.clone());
                    if slot.status != "Confirmed" {
                        *slot = row;
                    }
                }
            }
        })?;
        let mut recovered = Vec::new();
        let entries = match fs::read_dir(&directory) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            result => Some(result?),
        };
        for entry in entries.into_iter().flatten() {
            let path = entry?.path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            let Some(sig) = path
                .file_stem()
                .and_then(|s| s.to_str())
                .filter(|s| valid_signature(s))
            else {
                continue;
            };
            let att: Attribution = match serde_json::from_slice(&fs::read(&path)?) {
                Ok(data) => data,
                Err(_) if candidates.contains_key(sig) => continue, // recover from original evidence
                Err(e) => return Err(e.into()),
            };
            anyhow::ensure!(
                att.payment.signature.as_deref() == Some(sig),
                "Invalid archived payment association"
            );
            candidates.remove(sig);
            if &att.payer == payer {
                recovered.push(att.payment);
            }
        }
        recovered.sort_by_key(|r| r.timestamp_secs);
        Ok((
            recovered,
            Self {
                directory,
                items: candidates.into_values().collect(),
            },
        ))
    }

    pub fn exclude_scoped(&mut self, store: &ActivityStore) {
        self.items.retain(|row| {
            row.signature.as_ref().is_some_and(|sig| {
                !store.counted.contains(sig) && !store.awaiting.contains_key(sig)
            })
        });
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    // One finite startup pass. A pruned/missing receipt stays in the source file for a
    // future archive-capable RPC. A transient provider error gets one delayed retry.
    pub async fn run<F, Fut>(self, payer: Pubkey, mut read: F) -> Result<Report>
    where
        F: FnMut(String) -> Fut,
        Fut: Future<Output = Result<Option<PaymentReceipt>>>,
    {
        ensure_secure_dir(&self.directory)?;
        let mut result = Report {
            payments: Vec::new(),
            unresolved_confirmed: 0,
        };
        let mut consecutive_errors = 0;
        for mut row in self.items {
            let signature = row.signature.clone().expect("signed recovery candidate");
            let mut receipt = if consecutive_errors < 3 {
                read(signature.clone()).await
            } else {
                if row.status == "Confirmed" {
                    result.unresolved_confirmed += 1;
                }
                continue;
            };
            if receipt.is_err() {
                tokio::time::sleep(Duration::from_millis(500)).await;
                receipt = read(signature.clone()).await;
            }
            if receipt.is_err() {
                consecutive_errors += 1;
            } else {
                consecutive_errors = 0;
            }
            let Ok(Some(receipt)) = receipt else {
                if row.status == "Confirmed" {
                    result.unresolved_confirmed += 1;
                }
                continue;
            };
            row.ok = receipt.landed;
            row.kind = if row.ok {
                ActivityKind::Payment
            } else {
                ActivityKind::Failed
            };
            row.status = if row.ok { "Confirmed" } else { "Failed" }.into();
            row.fee_neiro_raw = Some(receipt.earned_raw);
            row.fee_lamports = Some(receipt.fee_lamports);
            let attribution = Attribution {
                payer: receipt.payer,
                payment: row,
            };
            write_secure_file(
                &self.directory.join(format!("{signature}.json")),
                &serde_json::to_vec(&attribution)?,
            )?;
            if attribution.payer == payer {
                result.payments.push(attribution.payment);
            }
        }
        result.payments.sort_by_key(|row| row.timestamp_secs);
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use solana_sdk::signature::Signature;
    use std::{cell::RefCell, future::ready};

    fn event(signature: &str, timestamp_secs: u64, raw: Option<u64>) -> ActivityItem {
        ActivityItem {
            id: format!("event-{timestamp_secs}"),
            timestamp_secs,
            kind: ActivityKind::Payment,
            method: "signAndSendTransaction".into(),
            purpose: "Transfer".into(),
            ok: true,
            latency_ms: 20,
            signature: Some(signature.into()),
            fee_neiro_raw: raw,
            fee_lamports: None,
            status: if raw.is_some() {
                "Confirmed"
            } else {
                "Pending"
            }
            .into(),
            error_code: None,
        }
    }

    fn receipt(payer: Pubkey, earned_raw: u64) -> PaymentReceipt {
        PaymentReceipt {
            payer,
            earned_raw,
            fee_lamports: 10_000,
            landed: true,
        }
    }

    #[tokio::test]
    async fn mixed_old_history_is_attributed_to_actual_payers_and_independent_of_signer_backend() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let [a, b, c] = std::array::from_fn(|_| Pubkey::new_unique());
        let [s, t, u] = std::array::from_fn(|_| Signature::new_unique().to_string());
        let mut old = ActivityStore::open(root).unwrap();
        old.record(event(&s, 4, None)).unwrap();
        old.record(event(&s, 4, Some(9_000_000))).unwrap(); // stale local amount
        old.record(event(&t, 3, Some(2))).unwrap();
        old.record(event(&u, 5, Some(3))).unwrap();
        let old_path = root.join("activity.jsonl");
        let before = fs::read(&old_path).unwrap();
        let (mut current, recovery) = ActivityStore::open_for_wallet(root, &a).unwrap();
        assert_eq!((current.tips_served(), current.neiro_earned_raw()), (0, 0));
        assert!(current.recent().is_empty());
        let reads = RefCell::new(Vec::new());
        let report = recovery
            .run(a, |id| {
                reads.borrow_mut().push(id.clone());
                ready(Ok(if id == s {
                    Some(receipt(a, 3_100_241))
                } else if id == t {
                    Some(receipt(b, 3_085_449))
                } else {
                    None
                }))
            })
            .await
            .unwrap();
        assert_eq!(reads.borrow().len(), 3);
        assert_eq!(report.unresolved_confirmed, 1);
        assert_eq!(report.payments.len(), 1);
        for row in report.payments {
            current.apply_in_memory(row);
        }
        assert_eq!(
            (current.tips_served(), current.neiro_earned_raw()),
            (1, 3_100_241)
        );
        assert!(!current.record(event(&s, 4, Some(9))).unwrap()); // replay in scoped history
        let live = Signature::new_unique().to_string();
        current.record(event(&live, 10, Some(20))).unwrap();
        assert_eq!(current.neiro_earned_raw(), 3_100_261);
        let (other, retry) = ActivityStore::open_for_wallet(root, &b).unwrap();
        assert_eq!(
            (other.tips_served(), other.neiro_earned_raw()),
            (1, 3_085_449)
        );
        let report = retry
            .run(b, |id| {
                assert_eq!(id, u);
                ready(Ok(Some(receipt(c, 7))))
            })
            .await
            .unwrap();
        assert_eq!(report.unresolved_confirmed, 0);
        assert!(report.payments.is_empty());
        assert_eq!(fs::read(&old_path).unwrap(), before);
        fs::rename(old_path, root.join("archived-original.jsonl")).unwrap();
        for (payer, tips, raw) in [(a, 2, 3_100_261), (b, 1, 3_085_449), (c, 1, 7)] {
            let (store, retry) = ActivityStore::open_for_wallet(root, &payer).unwrap();
            assert!(retry.is_empty());
            assert_eq!((store.tips_served(), store.neiro_earned_raw()), (tips, raw));
            assert!(store
                .recent()
                .windows(2)
                .all(|rows| rows[0].timestamp_secs >= rows[1].timestamp_secs));
        }
    }

    #[test]
    fn replayed_pending_and_final_receipts_keep_one_payment_and_ignore_unverified_amounts() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("activity.jsonl");
        let id = Signature::new_unique().to_string();
        let mut partial = event(&id, 1, None);
        partial.status = "Confirmed".into();
        let mut missing = event(&id, 2, Some(999));
        missing.signature = None;
        fs::write(
            &path,
            format!(
                "{}\n{}\n",
                serde_json::to_string(&partial).unwrap(),
                serde_json::to_string(&missing).unwrap()
            ),
        )
        .unwrap();
        let mut store = ActivityStore::open(temp.path()).unwrap();
        assert_eq!(store.tips_served(), 0);
        assert_eq!(store.pending().count(), 1);
        let old_bytes = fs::read(&path).unwrap();
        assert!(!store.record(event(&id, 99, None)).unwrap());
        assert_eq!(store.pending().next().unwrap().timestamp_secs, 1);
        assert_eq!(fs::read(&path).unwrap(), old_bytes);
        assert!(store.record(event(&id, 1, Some(3))).unwrap());
        assert!(!store.record(event(&id, 99, Some(3))).unwrap());
        let store = ActivityStore::open(temp.path()).unwrap();
        assert_eq!(store.pending().count(), 0);
        assert_eq!((store.tips_served(), store.neiro_earned_raw()), (1, 3));
    }
}
