// Display-only classification shared by the direct and tunneled Kora request paths.
// Keep these instruction labels aligned with Seeker's mobile/native/src/activity.rs.
use crate::config::{NEIRO_MINT, SPL_RECORD_PROGRAM};
use kora_lib::transaction::TransactionUtil;
use solana_sdk::{pubkey::Pubkey, signature::Signature};
use std::str::FromStr;

const COMPUTE: &str = "ComputeBudget111111111111111111111111111111";
const MEMO: &str = "MemoSq4gqABAXKb96qnH8TysNcWxMyWCqXgDLGmfcHr";

pub(super) struct Description {
    pub(super) purpose: String,
    pub(super) signature: Option<String>,
}
fn units(raw: u64, decimals: usize) -> String {
    let n = 10u64.pow(decimals as u32);
    let s = format!("{}.{:0decimals$}", raw / n, raw % n);
    s.trim_end_matches('0').trim_end_matches('.').into()
}

fn short(key: &str) -> String {
    if key.len() > 14 {
        format!("{}…{}", &key[..6], &key[key.len() - 6..])
    } else {
        key.into()
    }
}

pub(super) fn describe(wire: &str, recipient: &Pubkey) -> Option<Description> {
    if wire.len() > solana_sdk::message::v1::MAX_TRANSACTION_SIZE.div_ceil(3) * 4 {
        return None;
    }
    let tx = TransactionUtil::decode_b64_transaction(wire).ok()?;
    let keys = tx.message.static_account_keys();
    let mint = Pubkey::from_str(NEIRO_MINT).ok()?;
    let fees = crate::register::neiro_ata(recipient);
    let mut actions = Vec::new();
    let mut memo = String::new();
    let mut record = None;
    let mut setup = false;
    let mut fee_transfer = false;
    for ix in tx.message.instructions() {
        let program = keys
            .get(ix.program_id_index as usize)
            .map(ToString::to_string)
            .unwrap_or_default();
        let data = ix.data.as_slice();
        let key = |n: usize| ix.accounts.get(n).and_then(|&i| keys.get(i as usize));
        let target = |n| {
            key(n)
                .map(|k| short(&k.to_string()))
                .unwrap_or_else(|| "lookup account".into())
        };
        match program.as_str() {
            COMPUTE => continue,
            MEMO | "Memo1UhkJRfHyvLMcVucJwxXeuD728EqVDDwQDxFMNo" => {
                if let Ok(text) = std::str::from_utf8(data) {
                    memo = text
                        .chars()
                        .filter(|c| {
                            !c.is_control()
                                && !matches!(*c,'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}')
                        })
                        .take(96)
                        .collect();
                }
                if memo.trim().is_empty() {
                    actions.push("Memo".into());
                }
            }
            SPL_RECORD_PROGRAM => {
                let purpose = if data.first() == Some(&1) && data.get(13..21) == Some(b"NEIROID1") {
                    let name = std::str::from_utf8(data.get(21..45).unwrap_or_default())
                        .unwrap_or("")
                        .trim_end_matches('\0');
                    if name.is_empty()
                        || !name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
                    {
                        "Neiro ID registration".into()
                    } else {
                        format!("Register Neiro ID @{name}")
                    }
                } else if data.first() == Some(&1) && data.get(13..17) == Some(b"NLK2") {
                    "Update Neiro ID links".into()
                } else if data == [3] {
                    format!("Close record {}", target(0))
                } else {
                    format!("Update record {}", target(0))
                };
                record = Some(purpose);
            }
            "11111111111111111111111111111111" if data.len() == 12 && data[..4] == [2, 0, 0, 0] => {
                let amount = u64::from_le_bytes(data[4..12].try_into().ok()?);
                actions.push(format!("{} SOL to {}", units(amount, 9), target(1)));
            }
            "11111111111111111111111111111111"
                if data.starts_with(&[3, 0, 0, 0]) || data.starts_with(&[0, 0, 0, 0]) =>
            {
                setup = true
            }
            "ATokenGPvbdGVxr1b2hvZbsiqW5xWH25efTNsLJA8knL" => setup = true,
            "TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA"
                if data.len() == 10 && data[0] == 12 && data[9] == 6 && key(1) == Some(&mint) =>
            {
                if key(2) == Some(&fees) {
                    fee_transfer = true;
                } else {
                    let amount = u64::from_le_bytes(data[1..9].try_into().ok()?);
                    actions.push(format!("{} NEIRO to {}", units(amount, 6), target(2)));
                }
            }
            "TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA" => actions.push("Token operation".into()),
            "" => actions.push("Solana program call (address lookup)".into()),
            _ => actions.push(format!("Program {}", short(&program))),
        }
    }
    if let Some(record) = record {
        actions.insert(0, record);
    }
    if actions.is_empty() && setup {
        actions.push("Account setup".into());
    }
    if actions.is_empty() && fee_transfer {
        actions.push("Operator fee transfer".into());
    }
    if !memo.trim().is_empty() {
        actions.push(format!("Memo: {memo}"));
    }
    let signature = tx
        .signatures
        .first()
        .filter(|sig| **sig != Signature::default())
        .map(ToString::to_string);
    Some(Description {
        purpose: actions.join(" · "),
        signature,
    })
}
