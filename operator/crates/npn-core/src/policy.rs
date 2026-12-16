//! The same Kora TOML is used by the terminal editor, daemon and local Kora server.
use crate::config::{
    config_dir, ensure_secure_dir, write_secure_file, OperatorConfig, PricingConfig, NEIRO_MINT,
};
use anyhow::{anyhow, ensure, Context, Result};
use kora_lib::{
    config::SplTokenConfig, fee::price::PriceModel, validator::config_validator::ConfigValidator,
    Config,
};
use solana_sdk::pubkey::Pubkey;
use std::{
    fs,
    io::{ErrorKind, Write},
    path::{Path, PathBuf},
};
use toml_edit::{value, DocumentMut, Item, Table, TableLike};

const TEMPLATE: &str = include_str!("default_kora.toml");
const LISTING_ACCOUNT: &str = "${NPN_LISTING_ACCOUNT}";

/// Core Solana + NPN programs permitted to receive the operator fee-payer account.
/// Covers Solana Pay, NEIRO P2P + ATA + Memo, NEIRO ID (SPL Record), full 0-SOL NEIRO OTC
/// (DvP + immutable refund signer `otcf8...`), and ALL Solana trading (Jupiter, Pump.fun
/// buy/sell, PumpSwap, Meteora, Raydium, etc.) via `sponsor_only_programs = "All"` without
/// ever passing the operator wallet into DEX/dApp programs.
pub const DEFAULT_ALLOWED_PROGRAMS: [&str; 11] = [
    "11111111111111111111111111111111",
    "TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA",
    "TokenzQdBNbLqP5VEhdkAS6EPFLC1PHnBqCXEpPxuEb",
    "ATokenGPvbdGVxr1b2hvZbsiqW5xWH25efTNsLJA8knL",
    "ComputeBudget111111111111111111111111111111",
    "AddressLookupTab1e1111111111111111111111111",
    "MemoSq4gqABAXKb96qnH8TysNcWxMyWCqXgDLGmfcHr",
    "Memo1UhkJRfHyvLMcVucJwxXeuD728EqVDDwQDxFMNo",
    "recr1L3PCGKLbckBqMNcJhuuyU1zgo8nBhfLVsJNwr5",
    "dvp34bdbcEm4f4FCUjGV4mDAkDshaQR4LkK8fdcsyZq",
    "otcf8Zvc5WQaCnzuz8kJ13Xosp1RvZMJeKKWRqiqs6J",
];

/// Opt-in launchpad creation programs (Pump.fun, Pump fee, Meteora DBC, Raydium LaunchLab,
/// Metaplex Metadata). Use ONLY on a dedicated low-balance wallet.
pub const LAUNCH_EXTRA_PROGRAMS: [&str; 5] = [
    "6EF8rrecthR5Dkzon8Nwu78hRvfCKubJ14M5uBEwF6P",
    "pfeeUxB6jkeY1Hxd7CsFCAjcbHA9rWtchMGdZ6VojVZ",
    "dbcij3LWUppWqq96dh6gJWwBifmcGfLSB5D4DuSMaqN",
    "LanMV9sAd7wArD4vJFi2qDdfnVhFxYSUg6eADduJ3uj",
    "metaqbxxUerdq28cj1RbAWkYQm3ybzjb6a8bt518x1s",
];

/// Launchpad programs that require relaxed Kora fee-payer policy flags (System Transfer for
/// Pump create, Token-2022 extension authorities for DBC/LaunchLab, and >=6M lamports rent).
const LAUNCH_POLICY_TRIGGERS: [&str; 3] = [
    "6EF8rrecthR5Dkzon8Nwu78hRvfCKubJ14M5uBEwF6P",
    "dbcij3LWUppWqq96dh6gJWwBifmcGfLSB5D4DuSMaqN",
    "LanMV9sAd7wArD4vJFi2qDdfnVhFxYSUg6eADduJ3uj",
];

/// Previous v0.11.0 7-program list (included upgradeable Jupiter v6 and omitted Memos/Record/DvP).
const LEGACY_SEVEN_PROGRAMS: [&str; 7] = [
    "11111111111111111111111111111111",
    "TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA",
    "TokenzQdBNbLqP5VEhdkAS6EPFLC1PHnBqCXEpPxuEb",
    "ATokenGPvbdGVxr1b2hvZbsiqW5xWH25efTNsLJA8knL",
    "ComputeBudget111111111111111111111111111111",
    "AddressLookupTab1e1111111111111111111111111",
    "JUP6LkbZbjS1jKKwapdHNy74zcZ3tLUZoi5QNyVTaV4",
];

/// Previous v0.11.0 8-program list (omitted SPL Record, DvP, and otcf8).
const LEGACY_EIGHT_PROGRAMS: [&str; 8] = [
    "11111111111111111111111111111111",
    "TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA",
    "TokenzQdBNbLqP5VEhdkAS6EPFLC1PHnBqCXEpPxuEb",
    "ATokenGPvbdGVxr1b2hvZbsiqW5xWH25efTNsLJA8knL",
    "ComputeBudget111111111111111111111111111111",
    "AddressLookupTab1e1111111111111111111111111",
    "MemoSq4gqABAXKb96qnH8TysNcWxMyWCqXgDLGmfcHr",
    "Memo1UhkJRfHyvLMcVucJwxXeuD728EqVDDwQDxFMNo",
];

/// Previous v0.11.0 10-program list (omitted immutable OTC refund signer `otcf8...`).
const LEGACY_TEN_PROGRAMS: [&str; 10] = [
    "11111111111111111111111111111111",
    "TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA",
    "TokenzQdBNbLqP5VEhdkAS6EPFLC1PHnBqCXEpPxuEb",
    "ATokenGPvbdGVxr1b2hvZbsiqW5xWH25efTNsLJA8knL",
    "ComputeBudget111111111111111111111111111111",
    "AddressLookupTab1e1111111111111111111111111",
    "MemoSq4gqABAXKb96qnH8TysNcWxMyWCqXgDLGmfcHr",
    "Memo1UhkJRfHyvLMcVucJwxXeuD728EqVDDwQDxFMNo",
    "recr1L3PCGKLbckBqMNcJhuuyU1zgo8nBhfLVsJNwr5",
    "dvp34bdbcEm4f4FCUjGV4mDAkDshaQR4LkK8fdcsyZq",
];

pub use kora_lib::config::ProgramsConfig;

#[derive(Clone, Debug, PartialEq)]
pub struct SponsorshipPolicy {
    pub programs: ProgramsConfig,
    pub mints: Vec<String>,
    pub max_signatures: u64,
}

impl Default for SponsorshipPolicy {
    fn default() -> Self {
        Self {
            programs: ProgramsConfig::Allowlist(
                DEFAULT_ALLOWED_PROGRAMS.iter().map(|s| (*s).into()).collect(),
            ),
            mints: vec![NEIRO_MINT.into()],
            max_signatures: 10,
        }
    }
}

pub fn path() -> Result<PathBuf> {
    Ok(config_dir()?.join("kora.toml"))
}

// The Docker entrypoint or KORA_REDIS_URL supplies an external Redis at runtime.
// Never write credentials to disk; default installs use the built-in memory:// TTL cache.
fn managed_cache(doc: &mut DocumentMut, managed_redis: bool) -> Result<()> {
    let kora = doc.get_mut("kora").and_then(Item::as_table_like_mut).context("Missing [kora]")?;
    let cache = kora.entry("cache").or_insert(Item::Table(Table::new()))
        .as_table_like_mut().context("Invalid [kora.cache]")?;
    match cache.get_mut("enabled") {
        Some(flag) if flag.as_bool() == Some(false) => {
            let decor = flag.as_value().unwrap().decor().clone();
            *flag = value(true);
            *flag.as_value_mut().unwrap().decor_mut() = decor;
        }
        None => { cache.insert("enabled", value(true)); }
        _ => {}
    }
    cache.entry("default_ttl").or_insert(value(60));
    cache.entry("account_ttl").or_insert(value(60));
    cache.entry("price_ttl").or_insert(value(0));
    if managed_redis {
        let is_mem = cache.get("url").and_then(Item::as_str).is_none_or(|u| u.is_empty() || u.eq_ignore_ascii_case("memory://"));
        if is_mem {
            cache.insert("url", value("redis://127.0.0.1:6379"));
        }
    } else {
        cache.entry("url").or_insert(value("memory://"));
    }
    Ok(())
}

fn migrate_legacy_cache(doc: &mut DocumentMut) {
    let Some(cache) = doc
        .get_mut("kora")
        .and_then(Item::as_table_like_mut)
        .and_then(|k| k.get_mut("cache"))
        .and_then(Item::as_table_like_mut)
    else {
        return;
    };
    let disabled = cache.get("enabled").and_then(Item::as_bool) == Some(false);
    let legacy_url = cache.get("url").and_then(Item::as_str).is_none_or(|u| {
        u.is_empty()
            || u.eq_ignore_ascii_case("redis://localhost:6379")
            || u.eq_ignore_ascii_case("redis://127.0.0.1:6379")
    });
    if disabled && legacy_url {
        cache.insert("enabled", value(true));
        cache.insert("url", value("memory://"));
        cache.insert("default_ttl", value(60));
        cache.insert("account_ttl", value(60));
        cache.insert("price_ttl", value(0));
    }
}

fn migrate_legacy_staleness(doc: &mut DocumentMut) {
    let Some(validation) = doc.get_mut("validation").and_then(Item::as_table_like_mut) else {
        return;
    };
    if validation
        .get("max_price_staleness_slots")
        .and_then(Item::as_integer)
        == Some(150)
    {
        validation.insert("max_price_staleness_slots", value(0));
    }
}

/// Migrate legacy default `[metrics] enabled = true` + `[metrics.fee_payer_balance] enabled = true`
/// so upgraded desktop/server nodes do not silently bind an unauthenticated metrics port on 127.0.0.1:8080.
fn migrate_legacy_metrics(doc: &mut DocumentMut) {
    let Some(metrics) = doc.get_mut("metrics").and_then(Item::as_table_like_mut) else {
        return;
    };
    let metrics_on = metrics.get("enabled").and_then(Item::as_bool) == Some(true);
    let balance_on = metrics
        .get("fee_payer_balance")
        .and_then(Item::as_table_like)
        .and_then(|t| t.get("enabled"))
        .and_then(Item::as_bool)
        == Some(true);
    if metrics_on && balance_on {
        metrics.insert("enabled", value(false));
        if let Some(bal) = metrics
            .get_mut("fee_payer_balance")
            .and_then(Item::as_table_like_mut)
        {
            bal.insert("enabled", value(false));
        }
    }
}

/// Migrate unsafe legacy Kora settings to hardened defaults (zero core-Kora changes):
/// - Always replace `allowed_programs = "All"` (or prior 7/8-program defaults) with the
///   Core 10 allowlist (8 immutable Solana programs + SPL Record for NEIRO ID + DvP for
///   0-SOL NEIRO OTC) + `sponsor_only_programs = "All"`.
/// - Tighten legacy `max_priority_fee_lamports` (100k or 25k) to 0 to eliminate
///   uncharged priority-fee bleed.
/// - Unless launchpad creation programs are explicitly allowlisted, disable
///   `fee_payer_policy.system.allow_transfer` and normalize legacy caps (50M / 250M / 3M)
///   to 4M lamports (covers mainnet NEIRO ID 1.38M, ATA 2.04M, and 0-SOL DvP 3.35M).
fn migrate_legacy_security(doc: &mut DocumentMut) {
    if let Some(validation) = doc.get_mut("validation").and_then(Item::as_table_like_mut) {
        let legacy_all = validation
            .get("allowed_programs")
            .and_then(Item::as_str)
            .is_some_and(|s| s.eq_ignore_ascii_case("all"));
        let array_matches = |expected: &[&str]| {
            validation
                .get("allowed_programs")
                .and_then(Item::as_array)
                .is_some_and(|arr| {
                    arr.len() == expected.len()
                        && arr
                            .iter()
                            .zip(expected.iter())
                            .all(|(v, id)| v.as_str() == Some(*id))
                })
        };
        let legacy_seven = array_matches(&LEGACY_SEVEN_PROGRAMS);
        let legacy_eight = array_matches(&LEGACY_EIGHT_PROGRAMS);
        let legacy_ten = array_matches(&LEGACY_TEN_PROGRAMS);
        if legacy_all || legacy_seven || legacy_eight || legacy_ten {
            validation.insert(
                "allowed_programs",
                value(
                    DEFAULT_ALLOWED_PROGRAMS
                        .iter()
                        .copied()
                        .collect::<toml_edit::Array>(),
                ),
            );
            validation.insert("sponsor_only_programs", value("All"));
        }
        if matches!(
            validation
                .get("max_priority_fee_lamports")
                .and_then(Item::as_integer),
            Some(100_000 | 25_000 | 0)
        ) {
            validation.insert("max_priority_fee_lamports", value(1_000));
        }
        let has_launch_programs = validation
            .get("allowed_programs")
            .and_then(Item::as_array)
            .is_some_and(|arr| {
                arr.iter()
                    .filter_map(toml_edit::Value::as_str)
                    .any(|id| LAUNCH_POLICY_TRIGGERS.contains(&id))
            });
        let had_legacy_transfer = if !has_launch_programs {
            validation
                .get_mut("fee_payer_policy")
                .and_then(Item::as_table_like_mut)
                .and_then(|p| p.get_mut("system"))
                .and_then(Item::as_table_like_mut)
                .is_some_and(|sys| {
                    if sys.get("allow_transfer").and_then(Item::as_bool) == Some(true) {
                        sys.insert("allow_transfer", value(false));
                        true
                    } else {
                        false
                    }
                })
        } else {
            false
        };
        if (legacy_all || legacy_seven || legacy_eight || legacy_ten || had_legacy_transfer)
            && matches!(
                validation
                    .get("max_allowed_lamports")
                    .and_then(Item::as_integer),
                Some(50_000_000 | 250_000_000 | 3_000_000 | 4_000_000)
            )
        {
            validation.insert("max_allowed_lamports", value(5_000_000));
        }
    }
}

pub fn ensure_file(path: &Path, legacy: &OperatorConfig) -> Result<()> {
    let managed_redis = std::env::var_os("NPN_MANAGED_REDIS").as_deref() == Some(std::ffi::OsStr::new("1"));
    let external_redis = std::env::var_os("KORA_REDIS_URL").is_some_and(|v| !v.is_empty());
    let managed = managed_redis || external_redis;
    if managed { ensure!(!path.is_symlink(), "Use a regular file for kora.toml"); }
    match fs::read_to_string(path) {
        Ok(existing) => {
            let mut updated = existing.clone();
            if managed {
                let mut doc = updated.parse::<DocumentMut>().map_err(|_| anyhow!("Invalid kora.toml"))?;
                managed_cache(&mut doc, managed_redis)?;
                migrate_legacy_staleness(&mut doc);
                migrate_legacy_security(&mut doc);
                migrate_legacy_metrics(&mut doc);
                updated = doc.to_string();
            } else if let Ok(mut doc) = updated.parse::<DocumentMut>() {
                migrate_legacy_cache(&mut doc);
                migrate_legacy_staleness(&mut doc);
                migrate_legacy_security(&mut doc);
                migrate_legacy_metrics(&mut doc);
                updated = doc.to_string();
            }
            if updated != existing {
                parse(&updated, Pubkey::new_from_array([1; 32]))?;
                ensure!(
                    fs::read_to_string(path)? == existing,
                    "kora.toml changed during the upgrade; retry"
                );
                write_secure_file(path, updated.as_bytes())?;
            }
            return Ok(());
        }
        Err(e) if e.kind() == ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    let dir = path.parent().context("Missing Kora policy directory")?;
    ensure_secure_dir(dir)?;
    let mut doc = default_policy()?;
    if managed { managed_cache(&mut doc, managed_redis)?; }
    let defaults = OperatorConfig::default();
    let mut migrated = legacy.clone();
    // Old terminals shipped a four-program template with a 0.0001 SOL default.
    if migrated.max_allowed_lamports == 100_000 {
        migrated.max_allowed_lamports = defaults.max_allowed_lamports;
    }
    patch_controls(&mut doc, &defaults, &migrated)?;
    let mut temp = tempfile::NamedTempFile::new_in(dir)?;
    temp.write_all(doc.to_string().as_bytes())?;
    temp.as_file().sync_all()?;
    match temp.persist_noclobber(path) {
        Ok(_) => Ok(()),
        Err(e) if e.error.kind() == ErrorKind::AlreadyExists => Ok(()),
        Err(e) => Err(e.error.into()),
    }
}

fn default_policy() -> Result<DocumentMut> {
    let mut doc: DocumentMut = TEMPLATE.parse()?;
    // Bunny's template asks each operator to add its own listing to this array.
    doc["validation"]["disallowed_accounts"]
        .as_array_mut()
        .context("Missing listing protection in bundled Bunny TOML")?
        .push(LISTING_ACCOUNT);
    // Keep metrics & idle balance polling disabled by default unless explicitly opted in.
    doc["metrics"]["enabled"] = value(false);
    doc["metrics"]["fee_payer_balance"]["enabled"] = value(false);
    Ok(doc)
}

fn write_price(doc: &mut DocumentMut, model: &dyn TableLike) -> Result<()> {
    let policy = doc["validation"]
        .as_table_like_mut()
        .context("Missing [validation]")?
        .entry("price")
        .or_insert(Item::Table(Table::new()))
        .as_table_like_mut()
        .context("Expected [validation.price]")?;
    for field in ["type", "margin", "amount", "token", "strict"] {
        if !model.contains_key(field) {
            policy.remove(field);
        }
    }
    for (field, incoming) in model.iter() {
        let mut next = incoming.clone();
        if let (Some(old), Some(new)) = (
            policy.get(field).and_then(Item::as_value),
            next.as_value_mut(),
        ) {
            *new.decor_mut() = old.decor().clone();
        }
        policy.insert(field, next);
    }
    Ok(())
}

fn parse(text: &str, record: Pubkey) -> Result<Config> {
    let mut k: Config = toml::from_str(text).map_err(|e| {
        let line = e.span().map(|s| {
            text.as_bytes()[..s.start.min(text.len())]
                .iter()
                .filter(|b| **b == b'\n')
                .count()
                + 1
        });
        anyhow!(
            "Invalid kora.toml{}; check the Kora field name, value and type",
            line.map(|n| format!(" near line {n}")).unwrap_or_default()
        )
    })?;
    ensure!(
        !k.validation.allowed_programs.is_all(),
        "allowed_programs = \"All\" disables Kora's fee-payer protection; use an explicit allowlist with sponsor_only_programs = \"All\""
    );
    ensure!(
        k.validation.allowed_spl_paid_tokens == SplTokenConfig::Allowlist(vec![NEIRO_MINT.into()]),
        "NPN requires allowed_spl_paid_tokens = [\"{NEIRO_MINT}\"]"
    );
    ensure!(
        k.validation
            .allowed_tokens
            .iter()
            .any(|mint| mint == NEIRO_MINT),
        "Keep the NPN NEIRO mint {NEIRO_MINT} in allowed_tokens"
    );
    if let PriceModel::Fixed { token, .. } = &k.validation.price.model {
        ensure!(
            token == NEIRO_MINT,
            "Fixed fees must use the NEIRO mint {NEIRO_MINT}"
        );
    }
    for a in &mut k.validation.disallowed_accounts {
        if a == LISTING_ACCOUNT {
            *a = record.to_string();
        }
    }
    k.validation
        .token_2022
        .initialize()
        .map_err(|e| anyhow!("Invalid Token-2022 policy: {e}"))?;
    let mut errors = Vec::new();
    ConfigValidator::check_static(&k, &mut errors, &mut Vec::new());
    ensure!(
        errors.is_empty(),
        "Invalid Kora policy: {}",
        errors.join(". ")
    );
    Ok(k)
}

pub fn read(path: &Path, record: Pubkey) -> Result<Config> {
    Ok(read_version(path, record)?.0)
}

pub(crate) fn read_version(path: &Path, record: Pubkey) -> Result<(Config, [u8; 32])> {
    use sha2::{Digest, Sha256};
    let text =
        fs::read_to_string(path).with_context(|| format!("Could not read {}", path.display()))?;
    let cfg = parse(&text, record).with_context(|| format!("Check {}", path.display()))?;
    Ok((cfg, Sha256::digest(text.as_bytes()).into()))
}

pub fn sync_controls(operator: &mut OperatorConfig, k: &Config) -> Result<()> {
    operator.sponsorship = SponsorshipPolicy {
        programs: k.validation.allowed_programs.clone(),
        mints: k.validation.allowed_tokens.clone(),
        max_signatures: k.validation.max_signatures,
    };
    operator.pricing = match &k.validation.price.model {
        PriceModel::Margin { margin } => PricingConfig::Margin {
            markup_bps: (margin * 10_000.0).round() as u64,
        },
        PriceModel::Fixed { amount, strict, .. } => PricingConfig::Fixed {
            amount_raw: *amount,
            strict: *strict,
        },
        PriceModel::Free => PricingConfig::Free,
    };
    operator.max_allowed_lamports = k.validation.max_allowed_lamports;
    operator.rate_limit = k.kora.rate_limit;
    operator.policy_terms = Some((
        serde_json::to_value(&k.validation.price)?,
        serde_json::to_value(&k.validation.price_source)?,
        k.kora.payment_address.clone(),
    ));
    Ok(())
}

fn patch_controls(
    doc: &mut DocumentMut,
    old: &OperatorConfig,
    next: &OperatorConfig,
) -> Result<()> {
    if old.sponsorship.programs != next.sponsorship.programs {
        doc["validation"]["allowed_programs"] = match &next.sponsorship.programs {
            ProgramsConfig::All => value("All"),
            ProgramsConfig::Allowlist(ids) => {
                value(ids.iter().map(String::as_str).collect::<toml_edit::Array>())
            }
        };
        let wants_launch = next
            .sponsorship
            .programs
            .as_slice()
            .iter()
            .any(|id| LAUNCH_POLICY_TRIGGERS.contains(&id.as_str()));
        let had_launch = old
            .sponsorship
            .programs
            .as_slice()
            .iter()
            .any(|id| LAUNCH_POLICY_TRIGGERS.contains(&id.as_str()));
        if wants_launch != had_launch {
            if let Some(fpp) = doc["validation"]
                .as_table_like_mut()
                .and_then(|v| v.get_mut("fee_payer_policy"))
                .and_then(Item::as_table_like_mut)
            {
                if let Some(sys) = fpp.get_mut("system").and_then(Item::as_table_like_mut) {
                    sys.insert("allow_transfer", value(wants_launch));
                }
                if let Some(t22) = fpp.get_mut("token_2022").and_then(Item::as_table_like_mut) {
                    t22.insert("allow_initialize_extension_authority", value(wants_launch));
                    t22.insert("allow_update_extension_authority", value(wants_launch));
                }
            }
            if wants_launch
                && doc["validation"]["max_allowed_lamports"]
                    .as_integer()
                    .is_some_and(|cap| cap < 15_000_000)
            {
                doc["validation"]["max_allowed_lamports"] = value(15_000_000);
            } else if !wants_launch
                && matches!(
                    doc["validation"]["max_allowed_lamports"].as_integer(),
                    Some(15_000_000 | 6_000_000)
                )
            {
                doc["validation"]["max_allowed_lamports"] = value(5_000_000);
            }
        }
    }
    if old.sponsorship.mints != next.sponsorship.mints {
        doc["validation"]["allowed_tokens"] = value(
            next.sponsorship
                .mints
                .iter()
                .map(String::as_str)
                .collect::<toml_edit::Array>(),
        );
    }
    if old.sponsorship.max_signatures != next.sponsorship.max_signatures {
        doc["validation"]["max_signatures"] =
            value(i64::try_from(next.sponsorship.max_signatures)?);
    }
    if old.max_allowed_lamports != next.max_allowed_lamports {
        doc["validation"]["max_allowed_lamports"] =
            value(i64::try_from(next.max_allowed_lamports)?);
    }
    if old.rate_limit != next.rate_limit {
        let k = doc["kora"].as_table_like_mut().context("Missing [kora]")?;
        if k.get("global_rate_limit").and_then(Item::as_integer)
            == k.get("rate_limit").and_then(Item::as_integer)
        {
            k.insert("global_rate_limit", value(i64::try_from(next.rate_limit)?));
        }
        k.insert("rate_limit", value(i64::try_from(next.rate_limit)?));
    }
    if old.pricing != next.pricing {
        let mut p = Table::new();
        match next.pricing {
            PricingConfig::Margin { markup_bps } => {
                p["type"] = value("margin");
                p["margin"] = value(markup_bps as f64 / 10_000.0);
            }
            PricingConfig::Fixed { amount_raw, strict } => {
                p["type"] = value("fixed");
                p["amount"] = value(i64::try_from(amount_raw)?);
                p["token"] = value(NEIRO_MINT);
                p["strict"] = value(strict);
            }
            PricingConfig::Free => {
                p["type"] = value("free");
            }
        }
        write_price(doc, &p)?;
    }
    Ok(())
}

pub(crate) fn update(
    path: &Path,
    active: &OperatorConfig,
    next: &OperatorConfig,
    record: Pubkey,
) -> Result<()> {
    let original = fs::read_to_string(path)?;
    let on_disk = parse(&original, record)?;
    let previous = &active.sponsorship;
    let edit = &next.sponsorship;
    let disk = &on_disk.validation;
    ensure!(
        (edit.programs == previous.programs || disk.allowed_programs == previous.programs)
            && (edit.mints == previous.mints || disk.allowed_tokens == previous.mints)
            && (edit.max_signatures == previous.max_signatures
                || disk.max_signatures == previous.max_signatures),
        "This setting changed in kora.toml. Reload the file before editing it here."
    );
    let mut doc: DocumentMut = original.parse()?;
    patch_controls(&mut doc, active, next)?;
    let output = doc.to_string();
    parse(&output, record)?;
    ensure!(
        fs::read_to_string(path)? == original,
        "kora.toml changed during the update. Reopen Settings and try again."
    );
    write_secure_file(path, output.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn default_feed_validates_before_wallet_unlock() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("kora.toml");
        let operator = OperatorConfig::default();
        assert_eq!(operator.price_feed, crate::PriceFeed::Npn);
        ensure_file(&file, &operator).unwrap();
        read(&file, Pubkey::new_unique()).unwrap();
    }

    #[test]
    fn sponsorship_controls_share_the_file_and_preserve_unrelated_keys() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("kora.toml");
        let record = Pubkey::new_unique();
        let mut active = OperatorConfig::default();
        ensure_file(&file, &active).unwrap();
        sync_controls(&mut active, &read(&file, record).unwrap()).unwrap();
        let before: toml::Value = toml::from_str(&fs::read_to_string(&file).unwrap()).unwrap();
        let mut changed = active.clone();
        let other = Pubkey::new_unique().to_string();
        let token_program = spl_token_interface::id().to_string();
        changed.sponsorship.programs = ProgramsConfig::Allowlist(vec![token_program.clone()]);
        changed.sponsorship.mints.push(other.clone());
        changed.sponsorship.max_signatures = 6;
        update(&file, &active, &changed, record).unwrap();
        let text = fs::read_to_string(&file).unwrap();
        let mut expected = before;
        expected["validation"]["allowed_programs"] = vec![token_program].into();
        expected["validation"]["allowed_tokens"] = vec![NEIRO_MINT.to_owned(), other].into();
        expected["validation"]["max_signatures"] = 6.into();
        assert_eq!(toml::from_str::<toml::Value>(&text).unwrap(), expected);
        sync_controls(&mut active, &read(&file, record).unwrap()).unwrap();
        assert_eq!(active.sponsorship, changed.sponsorship);
        changed.sponsorship.mints.clear();
        assert!(update(&file, &active, &changed, record).is_err());
        assert_eq!(fs::read_to_string(&file).unwrap(), text);
        fs::write(
            &file,
            text.replace("max_signatures = 6", "max_signatures = 8"),
        )
        .unwrap();
        changed = active.clone();
        changed.sponsorship.max_signatures = 12;
        assert!(update(&file, &active, &changed, record).is_err());
        assert_eq!(read(&file, record).unwrap().validation.max_signatures, 8);
    }

    #[test]
    fn migration_and_ui_edits_use_one_operator_owned_policy() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("kora.toml");
        let record = Pubkey::new_unique();
        let legacy = OperatorConfig {
            pricing: PricingConfig::Free,
            max_allowed_lamports: 100_000,
            ..Default::default()
        };
        ensure_file(&file, &legacy).unwrap();
        let k = read(&file, record).unwrap();
        assert!(!k.validation.allowed_programs.is_all());
        assert!(k.validation.sponsor_only_programs.is_all());
        assert_eq!(k.validation.allowed_programs.as_slice().len(), DEFAULT_ALLOWED_PROGRAMS.len());
        assert_eq!(k.validation.max_allowed_lamports, 5_000_000);
        assert_eq!(k.validation.max_priority_fee_lamports, Some(1_000));
        assert!(!k.validation.fee_payer_policy.system.allow_transfer);
        assert!(k.validation.fee_payer_policy.system.allow_create_account);
        assert_eq!(k.validation.max_price_staleness_slots, 0);
        assert!(!k.metrics.enabled);
        assert!(!k.metrics.fee_payer_balance.enabled);
        assert!(matches!(k.validation.price.model, PriceModel::Free));
        assert_eq!(k.validation.disallowed_accounts, [record.to_string()]);
        let mut customized: DocumentMut = fs::read_to_string(&file).unwrap().parse().unwrap();
        customized["validation"]["max_signatures"] = value(7);
        customized["kora"]["global_rate_limit"] = value(37);
        let original = format!("{customized}\n# operator note\n");
        fs::write(&file, &original).unwrap();
        ensure_file(&file, &OperatorConfig::default()).unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), original);
        let mut active = OperatorConfig::default();
        sync_controls(&mut active, &read(&file, record).unwrap()).unwrap();
        let mut changed = active.clone();
        changed.rate_limit = 13;
        update(&file, &active, &changed, record).unwrap();
        let k = read(&file, record).unwrap();
        assert_eq!(k.kora.rate_limit, 13);
        assert_eq!(k.kora.global_rate_limit, Some(37));
        assert_eq!(k.validation.max_signatures, 7);
        assert!(fs::read_to_string(&file)
            .unwrap()
            .contains("# operator note"));
    }

    #[test]
    fn fresh_policy_disables_metrics_and_preserves_operator_opt_in() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("kora.toml");
        let record = Pubkey::new_unique();
        ensure_file(&file, &OperatorConfig::default()).unwrap();
        let k = read(&file, record).unwrap();
        assert!(!k.metrics.enabled);
        assert!(!k.metrics.fee_payer_balance.enabled);
        assert_eq!(k.validation.max_price_staleness_slots, 0);
        assert_eq!(k.validation.max_allowed_lamports, 5_000_000);
        assert_eq!(k.validation.max_priority_fee_lamports, Some(1_000));
        assert!(!k.validation.fee_payer_policy.system.allow_transfer);
        assert!(k.kora.cache.enabled);
        assert_eq!(k.kora.cache.url.as_deref(), Some("memory://"));
        assert_eq!(k.kora.cache.default_ttl, 60);
        assert_eq!(k.kora.cache.account_ttl, 60);
        assert_eq!(k.kora.cache.price_ttl, 0);

        // Legacy 150-slot default, unsafe allowed_programs="All" (even WITH sponsor_only_programs),
        // legacy 100k/25k priority cap, allow_transfer=true, and 50M cap all auto-migrate safely.
        let mut legacy_stale: DocumentMut = fs::read_to_string(&file).unwrap().parse().unwrap();
        legacy_stale["validation"]["max_price_staleness_slots"] = value(150);
        legacy_stale["validation"]["allowed_programs"] = value("All");
        legacy_stale["validation"]["sponsor_only_programs"] = value("All");
        legacy_stale["validation"]["max_priority_fee_lamports"] = value(100_000);
        legacy_stale["validation"]["max_allowed_lamports"] = value(50_000_000);
        legacy_stale["validation"]["fee_payer_policy"]["system"]["allow_transfer"] = value(true);
        fs::write(&file, legacy_stale.to_string()).unwrap();
        assert!(read(&file, record).is_err(), "parse must reject allowed_programs = All");
        ensure_file(&file, &OperatorConfig::default()).unwrap();
        let migrated = read(&file, record).unwrap();
        assert_eq!(migrated.validation.max_price_staleness_slots, 0);
        assert!(!migrated.validation.allowed_programs.is_all());
        assert_eq!(migrated.validation.allowed_programs.as_slice().len(), DEFAULT_ALLOWED_PROGRAMS.len());
        assert!(migrated.validation.sponsor_only_programs.is_all());
        assert_eq!(migrated.validation.max_priority_fee_lamports, Some(1_000));
        assert_eq!(migrated.validation.max_allowed_lamports, 5_000_000);
        assert!(!migrated.validation.fee_payer_policy.system.allow_transfer);

        // Legacy shipped default enabled BOTH metrics + fee_payer_balance; auto-migrates to disabled.
        let mut legacy_metrics: DocumentMut = fs::read_to_string(&file).unwrap().parse().unwrap();
        legacy_metrics["metrics"]["enabled"] = value(true);
        legacy_metrics["metrics"]["fee_payer_balance"]["enabled"] = value(true);
        fs::write(&file, legacy_metrics.to_string()).unwrap();
        ensure_file(&file, &OperatorConfig::default()).unwrap();
        let migrated_metrics = read(&file, record).unwrap();
        assert!(!migrated_metrics.metrics.enabled);
        assert!(!migrated_metrics.metrics.fee_payer_balance.enabled);

        // Explicit operator opt-in is preserved on subsequent runs.
        let mut doc: DocumentMut = fs::read_to_string(&file).unwrap().parse().unwrap();
        doc["metrics"]["enabled"] = value(true);
        fs::write(&file, doc.to_string()).unwrap();
        ensure_file(&file, &OperatorConfig::default()).unwrap();
        let opted_in = read(&file, record).unwrap();
        assert!(opted_in.metrics.enabled);

        // Legacy unconfigured Redis cache default migrates to in-process memory:// cache.
        let mut legacy_doc: DocumentMut = fs::read_to_string(&file).unwrap().parse().unwrap();
        legacy_doc["kora"]["cache"]["enabled"] = value(false);
        legacy_doc["kora"]["cache"]["url"] = value("redis://localhost:6379");
        fs::write(&file, legacy_doc.to_string()).unwrap();
        ensure_file(&file, &OperatorConfig::default()).unwrap();
        let migrated = read(&file, record).unwrap();
        assert!(migrated.kora.cache.enabled);
        assert_eq!(migrated.kora.cache.url.as_deref(), Some("memory://"));
    }

    #[test]
    fn payment_mint_is_pinned_independently_of_programs_and_supported_assets() {
        let rec = Pubkey::new_unique();
        let other = Pubkey::new_unique();
        let original = format!("allowed_spl_paid_tokens = [\"{NEIRO_MINT}\"]");
        for wrong in [
            "[]".into(),
            "\"All\"".into(),
            format!("[\"{other}\"]"),
            format!("[\"{NEIRO_MINT}\",\"{other}\"]"),
        ] {
            assert!(parse(
                &TEMPLATE.replace(&original, &format!("allowed_spl_paid_tokens = {wrong}")),
                rec
            )
            .is_err());
        }
        let mut supported = default_policy().unwrap();
        let tokens = supported["validation"]["allowed_tokens"]
            .as_array_mut()
            .unwrap();
        tokens.clear();
        assert!(parse(&supported.to_string(), rec)
            .err()
            .expect("removing NEIRO must fail")
            .to_string()
            .contains("in allowed_tokens"));
        supported["validation"]["allowed_tokens"]
            .as_array_mut()
            .unwrap()
            .push(other.to_string());
        assert!(parse(&supported.to_string(), rec).is_err());
        let mut doc = default_policy().unwrap();
        let fixed: DocumentMut =
            format!("[price]\ntype='fixed'\namount=32\ntoken='{other}'\nstrict=true")
                .parse()
                .unwrap();
        write_price(&mut doc, fixed["price"].as_table_like().unwrap()).unwrap();
        assert!(parse(&doc.to_string(), rec).is_err());
        let mut custom = default_policy().unwrap();
        custom["validation"]["allowed_tokens"]
            .as_array_mut()
            .unwrap()
            .push(other.to_string());
        custom["validation"]["price"]["margin"] = value(0.123456);
        let custom = custom.to_string();
        let k = parse(&custom, rec).unwrap();
        let mut cfg = OperatorConfig::default();
        cfg.node_id = Some(rec);
        sync_controls(&mut cfg, &k).unwrap();
        let terms: serde_json::Value =
            serde_json::from_slice(&crate::register::listing_terms_bytes(&cfg, &other).unwrap())
                .unwrap();
        assert_eq!(terms["price"]["margin"], 0.123456);
    }

    #[test]
    fn launch_preset_toggles_required_kora_flags_and_reverts_cleanly_to_core_10() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("kora.toml");
        let record = Pubkey::new_unique();
        ensure_file(&file, &OperatorConfig::default()).unwrap();

        let mut active = OperatorConfig::default();
        sync_controls(&mut active, &read(&file, record).unwrap()).unwrap();
        let mut launch = active.clone();
        launch.sponsorship.programs = ProgramsConfig::Allowlist(
            DEFAULT_ALLOWED_PROGRAMS
                .iter()
                .chain(LAUNCH_EXTRA_PROGRAMS.iter())
                .map(|s| (*s).into())
                .collect(),
        );
        update(&file, &active, &launch, record).unwrap();
        let k_launch = read(&file, record).unwrap();
        assert!(k_launch.validation.fee_payer_policy.system.allow_transfer);
        assert!(k_launch.validation.fee_payer_policy.token_2022.allow_initialize_extension_authority);
        assert!(k_launch.validation.fee_payer_policy.token_2022.allow_update_extension_authority);
        assert!(k_launch.validation.max_allowed_lamports >= 15_000_000);
        // Re-running ensure_file preserves launch flags while launch programs are present.
        ensure_file(&file, &OperatorConfig::default()).unwrap();
        assert!(read(&file, record).unwrap().validation.fee_payer_policy.system.allow_transfer);

        // Switching back to Core 11 re-locks System Transfer, Token-2022 extension flags, and resets cap.
        sync_controls(&mut active, &k_launch).unwrap();
        let mut core = active.clone();
        core.sponsorship.programs = ProgramsConfig::Allowlist(
            DEFAULT_ALLOWED_PROGRAMS.iter().map(|s| (*s).into()).collect(),
        );
        update(&file, &active, &core, record).unwrap();
        let k_core = read(&file, record).unwrap();
        assert!(!k_core.validation.fee_payer_policy.system.allow_transfer);
        assert!(!k_core.validation.fee_payer_policy.token_2022.allow_initialize_extension_authority);
        assert!(!k_core.validation.fee_payer_policy.token_2022.allow_update_extension_authority);
        assert_eq!(k_core.validation.max_allowed_lamports, 5_000_000);
    }
}
