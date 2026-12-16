use anyhow::{anyhow, bail, ensure, Context, Result};
use directories::ProjectDirs;
use aes_gcm::{aead::Aead, Nonce};
use base64::{engine::general_purpose::STANDARD, Engine};
use rand::RngCore;
use solana_sdk::signature::Keypair;
use zeroize::Zeroizing;

const RPC_CONTEXT: &[u8] = b"NPN-Operator Solana RPC endpoint v1";
use serde::{Deserialize, Serialize};
use std::{
    fmt, fs,
    path::{Path, PathBuf},
};

pub const MAINNET_GENESIS: &str = "5eykt4UsFv8P8NJdTREpY1vzqKqZKvdpKuc147dw2N9d";
pub const NEIRO_MINT: &str = "CTg3ZgYx79zrE1MteDVkmkcGniiFrK1hJ6yiabropump";
pub const SPL_RECORD_PROGRAM: &str = "recr1L3PCGKLbckBqMNcJhuuyU1zgo8nBhfLVsJNwr5";
pub const DEFAULT_RELAY_URL: &str = "https://relay.neiropay.com";
pub const LEGACY_MAC_RELAY_URL: &str = "https://mac.neiropay.com";
const BLOCKED_PUBLIC_RPC_HOSTS: &[&str] = &[
    "api.mainnet-beta.solana.com",
    "solana-rpc.publicnode.com",
    "publicnode.com",
    "rpc.neiropay.app",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HostingMode {
    Npn,
    #[serde(alias = "cloudflare_domain", alias = "cloudflare")]
    CustomRelay,
    PublicServer,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "type")]
pub enum PricingConfig {
    Margin { markup_bps: u64 },
    Fixed { amount_raw: u64, strict: bool },
    Free,
}

impl Default for PricingConfig {
    fn default() -> Self {
        Self::Margin { markup_bps: 5000 }
    }
}

fn default_true() -> bool {
    true
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct OperatorConfig {
    /// Relay base URL (default: `https://relay.neiropay.com`).
    pub relay_url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hosting: Option<HostingMode>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_custom_relay: Option<String>,
    /// Installation key loaded independently of funding-wallet recovery. Never read from settings.
    #[serde(skip)]
    pub node_id: Option<solana_sdk::pubkey::Pubkey>,
    /// Legacy/native endpoint. Never populated with a Docker input or mounted secret.
    pub custom_rpc_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) rpc_credential: Option<String>,
    /// Unlocked and mounted URLs must never pass through serialization, including settings saves.
    #[serde(skip)]
    pub(crate) rpc_session: Option<Zeroizing<String>>,
    #[serde(skip)]
    pub(crate) rpc_mounted: bool,
    /// Local NEIRO/SOL data source. Both providers use Jupiter V3 prices.
    pub price_feed: crate::PriceFeed,
    #[serde(skip_serializing_if="Option::is_none")]
    pub(crate) jupiter_credential: Option<String>,
    /// Runtime view of the sponsorship fields in kora.toml.
    #[serde(skip)]
    pub sponsorship: crate::policy::SponsorshipPolicy,
    /// Exact values read from the active Kora file for signed discovery records.
    #[serde(skip)]
    pub policy_terms: Option<(serde_json::Value, serde_json::Value, Option<String>)>,
    /// Pricing policy advertised on-chain and enforced by Kora.
    #[serde(skip_serializing)]
    pub pricing: PricingConfig,
    /// Maximum lamports Kora is allowed to sponsor per transaction.
    #[serde(skip_serializing)]
    pub max_allowed_lamports: u64,
    /// Requests allowed per second.
    #[serde(skip_serializing)]
    pub rate_limit: u64,
    /// Whether the user has completed a `.npn-wallet` backup or confirmed mnemonic backup.
    pub has_backup: bool,
    /// Send signed transactions directly to upcoming leaders via QUIC (`tpu-client-next`)
    /// with automatic RPC `sendTransaction` fallback after 2.5s.
    #[serde(default = "default_true")]
    pub direct_tpu: bool,
    /// Override app data directory (primarily for tests or portable/Docker deployments).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data_dir_override: Option<PathBuf>,
}

impl Default for OperatorConfig {
    fn default() -> Self {
        Self {
            relay_url: DEFAULT_RELAY_URL.to_string(),
            hosting: None,
            last_custom_relay: None,
            custom_rpc_url: None,
            rpc_credential: None,
            rpc_session: None,
            rpc_mounted: false,
            node_id: None,
            price_feed: crate::PriceFeed::Npn,
            jupiter_credential: None,
            sponsorship: Default::default(),
            policy_terms: None,
            pricing: PricingConfig::default(),
            max_allowed_lamports: 50_000_000,
            rate_limit: 10,
            has_backup: false,
            direct_tpu: true,
            data_dir_override: None,
        }
    }
}

/// Custom Debug impl redacts private Custom RPC URLs (which often embed API keys).
impl fmt::Debug for OperatorConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OperatorConfig")
            .field("relay_url", &self.relay_url)
            .field("rpc_display", &self.rpc_display_url())
            .field("price_feed", &self.price_feed)
            .field("pricing", &self.pricing)
            .field("max_allowed_lamports", &self.max_allowed_lamports)
            .field("rate_limit", &self.rate_limit)
            .field("has_backup", &self.has_backup)
            .finish()
    }
}

impl OperatorConfig {
    pub fn effective_direct_tpu(&self) -> bool {
        crate::tpu_sender::apply_env_override(self.direct_tpu)
    }

    pub fn hosting_mode(&self) -> HostingMode {
        self.hosting.unwrap_or_else(|| {
            match self.relay_url.trim().trim_end_matches('/') {
                "" | DEFAULT_RELAY_URL | LEGACY_MAC_RELAY_URL => HostingMode::Npn,
                _ => HostingMode::CustomRelay,
            }
        })
    }

    pub fn last_relay_origin(&self, mode: HostingMode) -> Option<&str> {
        if self.hosting_mode() == mode { return Some(&self.relay_url); }
        match mode {
            HostingMode::CustomRelay => self.last_custom_relay.as_deref(),
            _ => None,
        }
    }

    pub fn set_hosting(&mut self, mode: HostingMode, origin: String) {
        if self.hosting_mode() == HostingMode::CustomRelay {
            self.last_custom_relay = Some(self.relay_url.clone());
        }
        self.relay_url = origin;
        self.hosting = Some(mode);
    }

    fn rpc_endpoint(&self) -> Option<&str> {
        self.rpc_session.as_ref().map(|s| s.as_str()).or(self.custom_rpc_url.as_deref())
    }

    pub fn rpc_is_encrypted(&self) -> bool { self.rpc_credential.is_some() }
    pub fn rpc_is_mounted(&self) -> bool { self.rpc_mounted }

    pub fn use_mounted_rpc(&mut self, value: &str) -> Result<()> {
        validate_rpc_url(value)?;
        self.rpc_session = Some(Zeroizing::new(value.trim().to_owned()));
        self.rpc_mounted = true;
        Ok(())
    }

    pub fn set_rpc(&mut self, value: &str, node: Option<&Keypair>) -> Result<()> {
        ensure!(!self.rpc_mounted, "Update the mounted RPC file and restart the operator");
        let value = value.trim();
        validate_rpc_url(value)?;
        if let Some(node) = node {
            let mut nonce = [0u8; 12];
            rand::rngs::OsRng.fill_bytes(&mut nonce);
            let mut sealed = nonce.to_vec();
            sealed.extend(crate::prices::credential_cipher(node, RPC_CONTEXT)?
                .encrypt(Nonce::from_slice(&nonce), value.as_bytes())
                .map_err(|_| anyhow!("Could not protect the RPC endpoint"))?);
            self.rpc_credential = Some(STANDARD.encode(sealed));
            self.rpc_session = Some(Zeroizing::new(value.to_owned()));
            self.custom_rpc_url = None;
        } else {
            ensure!(!self.rpc_is_encrypted(), "Unlock the installation key to change this RPC");
            self.custom_rpc_url = Some(value.to_owned());
        }
        Ok(())
    }

    pub fn unlock_rpc(&mut self, node: &Keypair) -> Result<()> {
        if self.rpc_mounted { return Ok(()); }
        let Some(sealed) = self.rpc_credential.as_deref() else { return Ok(()); };
        let invalid = || anyhow!("Cannot open the saved RPC with this installation key. Run npn rpc to replace it.");
        ensure!(sealed.len() <= 65536, "Invalid encrypted RPC endpoint");
        let data = STANDARD.decode(sealed).map_err(|_| invalid())?;
        if data.len() <= 28 { return Err(invalid()); }
        let plain = crate::prices::credential_cipher(node, RPC_CONTEXT)?
            .decrypt(Nonce::from_slice(&data[..12]), &data[12..]).map_err(|_| invalid())?;
        let url = Zeroizing::new(String::from_utf8(plain).map_err(|_| invalid())?);
        validate_rpc_url(&url)?;
        self.rpc_session = Some(url);
        Ok(())
    }

    /// Convert legacy plaintext RPC settings to AES-256-GCM encrypted storage on all
    /// platforms (desktop OS keychain node key or container encrypted node key). A
    /// formerly copied mounted secret is removed, never re-wrapped.
    pub fn migrate_rpc(&mut self, node: &Keypair, _portable: bool) -> Result<bool> {
        let Some(old) = self.custom_rpc_url.as_deref() else { return Ok(false); };
        if self.rpc_mounted && self.rpc_endpoint() == Some(old.trim()) {
            self.custom_rpc_url = None;
        } else {
            ensure!(!self.rpc_is_encrypted(), "Conflicting saved RPC settings");
            let mut next = self.clone();
            next.rpc_mounted = false;
            next.set_rpc(old, Some(node))?;
            if !self.rpc_mounted { self.rpc_session = next.rpc_session; }
            self.rpc_credential = next.rpc_credential;
            self.custom_rpc_url = None;
        }
        Ok(true)
    }

    pub fn reload_price_settings(&mut self) -> Result<()> {
        let saved = Self::load()?;
        self.price_feed = saved.price_feed;
        self.jupiter_credential = saved.jupiter_credential;
        Ok(())
    }

    /// Returns a safe display URL with any query/path API key redacted.
    pub fn rpc_display_url(&self) -> String {
        match self.rpc_endpoint().map(str::trim) {
            Some(url) if !url.is_empty() => redact_rpc_url(url),
            _ => "Set up your mainnet RPC".to_owned(),
        }
    }

    pub fn effective_rpc_url(&self) -> Result<String> {
        match self.rpc_endpoint().map(str::trim) {
            Some(url) if !url.is_empty() => {
                validate_rpc_url(url)?;
                Ok(url.to_string())
            }
            _ => bail!("Set up your Solana mainnet HTTPS RPC before starting the operator"),
        }
    }

    pub fn normalized_relay_origin(&self) -> Result<String> {
        let trimmed = self.relay_url.trim().trim_end_matches('/');
        let raw = if trimmed.is_empty() {
            DEFAULT_RELAY_URL
        } else {
            trimmed
        };
        let parsed = reqwest::Url::parse(raw).context("Invalid relay URL")?;
        let allow_loopback = cfg!(test)
            && parsed.scheme() == "http"
            && parsed.host_str() == Some("127.0.0.1");
        ensure!(
            parsed.scheme() == "https" || allow_loopback,
            "Relay URL must use HTTPS"
        );
        ensure!(
            parsed.host_str().is_some() && parsed.username().is_empty() && parsed.password().is_none()
                && parsed.query().is_none() && parsed.fragment().is_none() && parsed.path() == "/",
            "Enter a public HTTPS origin without a path, credentials, query, or fragment"
        );
        Ok(parsed.origin().ascii_serialization())
    }

    pub fn public_operator_url(&self) -> Result<String> {
        let node = self.node_id.context("Installation identity is unavailable")?;
        Ok(format!("{}/n/{node}", self.normalized_relay_origin()?))
    }

    pub fn validate(&self) -> Result<()> {
        let _ = self.normalized_relay_origin()?;
        if self.rpc_endpoint().is_some() { self.effective_rpc_url()?; }
        if self.policy_terms.is_some() { return Ok(()); }
        ensure!(!matches!(self.pricing, PricingConfig::Fixed { amount_raw: 0, .. }), "Enter a positive fixed NEIRO fee");
        ensure!(
            self.max_allowed_lamports > 0,
            "Enter a positive SOL spending limit"
        );
        ensure!(
            self.rate_limit > 0,
            "Enter a positive number of requests per second"
        );
        Ok(())
    }

    pub fn load() -> Result<Self> {
        let path = config_file_path()?;
        let mut cfg = Self::load_from(&path)?;
        let policy = crate::policy::path()?;
        crate::policy::ensure_file(&policy, &cfg)?;
        let parsed = crate::policy::read(&policy, solana_sdk::pubkey::Pubkey::new_from_array([1;32]))?;
        crate::policy::sync_controls(&mut cfg, &parsed)?;
        Ok(cfg)
    }

    pub fn load_from(path: &Path) -> Result<Self> {
        if !path.exists() {
            return Ok(Self::default());
        }
        let text = fs::read_to_string(path)
            .with_context(|| format!("Failed to read config at {}", path.display()))?;
        let invalid = || anyhow!("Invalid TOML config at {}", path.display());
        let mut table:toml::Table=toml::from_str(&text).map_err(|_|invalid())?;
        // Dormant relay fields from earlier versions remain available in Custom relay.
        for legacy in ["last_cloudflare_domain", "last_personal_relay"] {
            if let Some(previous) = table.remove(legacy) {
                table.entry("last_custom_relay").or_insert(previous);
            }
        }
        table.try_into().map_err(|_|invalid())

    }

    pub fn save(&self) -> Result<PathBuf> {
        let path = config_file_path()?;
        self.save_to(&path)?;
        Ok(path)
    }

    pub fn save_to(&self, path: &Path) -> Result<()> {
        self.validate()?;
        if let Some(parent) = path.parent() {
            ensure_secure_dir(parent)?;
        }
        let encoded = toml::to_string_pretty(self).context("Failed to serialize config")?;
        write_secure_file(path, encoded.as_bytes())
    }
}

/// Validates a Solana RPC endpoint and rejects rate-limited public endpoints.
pub fn validate_rpc_url(raw: &str) -> Result<()> {
    let trimmed = raw.trim();
    ensure!(!trimmed.is_empty(), "RPC URL cannot be empty");
    let parsed = reqwest::Url::parse(trimmed).context("Invalid RPC URL")?;
    let host = parsed
        .host_str()
        .ok_or_else(|| anyhow!("RPC URL missing hostname"))?
        .to_ascii_lowercase();
    ensure!(
        parsed.scheme() == "https" && parsed.username().is_empty() && parsed.password().is_none() && parsed.fragment().is_none(),
        "Enter your provider’s HTTPS RPC URL without a username, password or fragment"
    );
    for blocked in BLOCKED_PUBLIC_RPC_HOSTS {
        if host == *blocked || host.ends_with(&format!(".{blocked}")) {
            bail!(
                "Enter your own mainnet RPC provider URL instead of {host}."
            );
        }
    }
    Ok(())
}

/// Redacts query parameters and token-like path segments from an RPC URL for safe display/logging.
pub fn redact_rpc_url(raw: &str) -> String {
    let Ok(parsed) = reqwest::Url::parse(raw.trim()) else {
        return "<redacted-rpc>".to_string();
    };
    let Some(host) = parsed.host_str() else {
        return "<redacted-rpc>".to_string();
    };
    let port = parsed
        .port()
        .map(|p| format!(":{p}"))
        .unwrap_or_default();
    if parsed.query().is_some() || parsed.path().len() > 1 {
        format!("{}://{host}{port}/***", parsed.scheme())
    } else {
        format!("{}://{host}{port}", parsed.scheme())
    }
}

pub fn project_dirs() -> Result<ProjectDirs> {
    ProjectDirs::from("app", "neiropay", "npn-operator")
        .ok_or_else(|| anyhow!("Could not resolve OS application directories"))
}

pub fn config_dir() -> Result<PathBuf> {
    if let Ok(override_dir) = std::env::var("NPN_OPERATOR_CONFIG_DIR") {
        if !override_dir.trim().is_empty() {
            return Ok(PathBuf::from(override_dir));
        }
    }
    Ok(project_dirs()?.config_dir().to_path_buf())
}

pub fn data_dir() -> Result<PathBuf> {
    if let Ok(override_dir) = std::env::var("NPN_OPERATOR_DATA_DIR") {
        if !override_dir.trim().is_empty() {
            return Ok(PathBuf::from(override_dir));
        }
    }
    Ok(project_dirs()?.data_local_dir().to_path_buf())
}

pub fn config_file_path() -> Result<PathBuf> {
    Ok(config_dir()?.join("config.toml"))
}

pub fn ensure_secure_dir(path: &Path) -> Result<()> {
    fs::create_dir_all(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o700));
    }
    Ok(())
}

pub fn write_secure_file(path: &Path, bytes: &[u8]) -> Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() { fs::create_dir_all(parent)?; }
    }
    let tmp = path.with_extension(format!("tmp-{:016x}", rand::random::<u64>()));
    let mut opts = fs::OpenOptions::new();
    opts.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    {
        use std::io::Write;
        let mut f = opts.open(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
    }
    fs::rename(&tmp, path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocks_public_solana_and_publicnode_rpcs() {
        assert!(validate_rpc_url("https://api.mainnet-beta.solana.com").is_err());
        assert!(validate_rpc_url("https://solana-rpc.publicnode.com").is_err());
        assert!(validate_rpc_url("http://example.com").is_err());
        assert!(validate_rpc_url("https://rpc.neiropay.app").is_err());
        assert!(validate_rpc_url("https://my-rpc.triton.one/secret-token").is_ok());
        assert!(validate_rpc_url("http://127.0.0.1:8899").is_err());
        assert!(OperatorConfig::default().effective_rpc_url().is_err());
    }

    #[test]
    fn redacts_rpc_secrets_in_display_and_debug() {
        let cfg = OperatorConfig {
            custom_rpc_url: Some("https://mainnet.helius-rpc.com/?api-key=SUPERSECRET123".into()),
            ..Default::default()
        };
        let shown = cfg.rpc_display_url();
        assert!(!shown.contains("SUPERSECRET123"));
        assert_eq!(shown, "https://mainnet.helius-rpc.com/***");
        let dbg = format!("{cfg:?}");
        assert!(!dbg.contains("SUPERSECRET123"));
    }

    #[test]
    fn old_relay_configs_keep_their_outbound_transport() {
        let cfg: OperatorConfig = toml::from_str(r#"relay_url="https://npn-personal-example.example.workers.dev""#).unwrap();
        assert_eq!(cfg.hosting_mode(), HostingMode::CustomRelay);
        let legacy_cf: OperatorConfig = toml::from_str(r#"hosting="cloudflare"
relay_url="https://npn-personal-example.example.workers.dev""#).unwrap();
        assert_eq!(legacy_cf.hosting_mode(), HostingMode::CustomRelay);
        assert_eq!(OperatorConfig::default().hosting_mode(), HostingMode::Npn);
        let direct = OperatorConfig { hosting:Some(HostingMode::PublicServer), relay_url:"https://example.up.railway.app".into(), ..cfg };
        let persisted = toml::to_string(&direct).unwrap();
        let reloaded: OperatorConfig = toml::from_str(&persisted).unwrap();
        assert_eq!(reloaded.hosting_mode(), HostingMode::PublicServer);
        let node = solana_sdk::pubkey::Pubkey::new_unique();
        assert_eq!(OperatorConfig { node_id:Some(node), ..reloaded }.public_operator_url().unwrap(), format!("https://example.up.railway.app/n/{node}"));
    }

    #[test]
    fn custom_relay_survives_switching_routes_and_legacy_configs() {
        let mut cfg: OperatorConfig = toml::from_str(r#"relay_url="https://relay.operator.example""#).unwrap();
        assert_eq!(cfg.hosting_mode(), HostingMode::CustomRelay);
        cfg.set_hosting(HostingMode::Npn, DEFAULT_RELAY_URL.to_owned());
        let reload: OperatorConfig=toml::from_str(&toml::to_string(&cfg).unwrap()).unwrap();
        assert_eq!(reload.last_relay_origin(HostingMode::CustomRelay), Some("https://relay.operator.example"));
        assert_eq!(reload.hosting_mode(),HostingMode::Npn);
    }

    #[test]
    fn former_domain_settings_load_as_custom_and_round_trip_without_alias_state() {
        let dir=tempfile::tempdir().unwrap();
        let path=dir.path().join("config.toml");
        let text=r#"hosting="cloudflare_domain"
relay_url="https://pay.operator.example"
last_personal_relay="https://npn-personal-demo.owner.workers.dev"
last_custom_relay="https://other.operator.example"
last_cloudflare_domain="https://previous.operator.example"
has_backup=true
max_allowed_lamports=50000000
[pricing]
type="fixed"
amount_raw=1234567
strict=true
"#;
        fs::write(&path,text).unwrap();
        let cfg=OperatorConfig::load_from(&path).unwrap();
        assert_eq!(cfg.hosting_mode(),HostingMode::CustomRelay);
        assert_eq!(cfg.last_relay_origin(HostingMode::CustomRelay),Some("https://pay.operator.example"));
        assert_eq!(cfg.last_custom_relay.as_deref(),Some("https://other.operator.example"));
        assert!(cfg.has_backup);assert_eq!(cfg.max_allowed_lamports,50_000_000);
        assert_eq!(cfg.pricing,PricingConfig::Fixed{amount_raw:1_234_567,strict:true});
        assert_eq!(fs::read_to_string(&path).unwrap(),text);
        cfg.save_to(&path).unwrap();
        let updated=fs::read_to_string(&path).unwrap();
        assert!(updated.contains("custom_relay") && !updated.contains("cloudflare_domain"));
        assert_eq!(OperatorConfig::load_from(&path).unwrap().relay_url,"https://pay.operator.example");
    }

    #[test]
    fn dormant_domain_is_kept_as_last_custom_relay_when_that_slot_was_empty() {
        let dir=tempfile::tempdir().unwrap();let path=dir.path().join("config.toml");
        fs::write(&path,"hosting='npn'\nlast_cloudflare_domain='https://my.domain.example'\n").unwrap();
        let cfg=OperatorConfig::load_from(&path).unwrap();
        assert_eq!(cfg.hosting_mode(),HostingMode::Npn);
        assert_eq!(cfg.last_relay_origin(HostingMode::CustomRelay),Some("https://my.domain.example"));
    }

    #[test]
    fn public_origins_cannot_include_private_data_or_hidden_paths() {
        for origin in ["https://user:token@example.org", "https://example.org/private", "https://example.org/?token=key", "https://example.org/#secret"] {
            let config = OperatorConfig { relay_url:origin.to_owned(), ..Default::default() };
            assert!(config.normalized_relay_origin().is_err());
        }
    }

    #[test]
    fn config_toml_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let cfg = OperatorConfig {
            relay_url: "https://relay.neiropay.com".into(),
            custom_rpc_url: Some("https://my-private-rpc.example.com/v1".into()),
            has_backup: true,
            ..Default::default()
        };
        cfg.save_to(&path).unwrap();
        let loaded = OperatorConfig::load_from(&path).unwrap();
        assert_eq!(loaded.relay_url, cfg.relay_url);
        assert_eq!(loaded.custom_rpc_url, cfg.custom_rpc_url);
        assert!(loaded.has_backup);
    }
}

#[cfg(test)]
mod rpc_credential_tests {
    use super::*;

    const SAVED: &str = "https://rpc.example.org/private-old-provider-key";
    const ROTATED: &str = "https://rpc.example.org/?api-key=rotated-secret";

    #[test]
    fn portable_rpc_migration_preserves_settings_and_never_resaves_plaintext() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        fs::write(&path, format!("custom_rpc_url = '{SAVED}'\nhas_backup = true\n")).unwrap();
        let node = Keypair::new();
        let mut cfg = OperatorConfig::load_from(&path).unwrap();
        assert!(cfg.migrate_rpc(&node, true).unwrap());
        cfg.save_to(&path).unwrap();
        let raw = fs::read_to_string(&path).unwrap();
        assert!(!raw.contains("private-old-provider-key") && !raw.contains("custom_rpc_url"));
        let mut reopened = OperatorConfig::load_from(&path).unwrap();
        assert!(reopened.has_backup);
        assert!(reopened.effective_rpc_url().is_err());
        assert!(reopened.unlock_rpc(&Keypair::new()).is_err());
        reopened.unlock_rpc(&node).unwrap();
        assert_eq!(reopened.effective_rpc_url().unwrap(), SAVED);
        assert!(!reopened.migrate_rpc(&node, true).unwrap());
        assert!(reopened.set_rpc(ROTATED, None).is_err());
        reopened.set_rpc(ROTATED, Some(&node)).unwrap();
        reopened.set_hosting(HostingMode::Npn, DEFAULT_RELAY_URL.to_owned());
        reopened.save_to(&path).unwrap();
        assert!(!fs::read_to_string(&path).unwrap().contains("rotated-secret"));
        let mut updated = OperatorConfig::load_from(&path).unwrap();
        updated.unlock_rpc(&node).unwrap();
        assert_eq!(updated.effective_rpc_url().unwrap(), ROTATED);
        assert!(!format!("{updated:?}").contains("rotated-secret"));
    }

    #[test]
    fn mounted_rpc_is_runtime_only_and_never_overwrites_a_separate_saved_url() {
        let node = Keypair::new();
        let mut cfg = OperatorConfig::default();
        cfg.set_rpc(SAVED, Some(&node)).unwrap();
        let original = toml::to_string(&cfg).unwrap();
        cfg.use_mounted_rpc(ROTATED).unwrap();
        cfg.unlock_rpc(&node).unwrap();
        assert_eq!(cfg.effective_rpc_url().unwrap(), ROTATED);
        assert!(cfg.set_rpc(SAVED, Some(&node)).is_err());
        assert_eq!(toml::to_string(&cfg).unwrap(), original);
        let mut reopened: OperatorConfig = toml::from_str(&original).unwrap();
        reopened.unlock_rpc(&node).unwrap();
        assert_eq!(reopened.effective_rpc_url().unwrap(), SAVED);
    }

    #[test]
    fn legacy_copy_of_mounted_rpc_is_removed_without_creating_a_credential() {
        let mut cfg = OperatorConfig::default();
        cfg.custom_rpc_url = Some(SAVED.into());
        cfg.use_mounted_rpc(SAVED).unwrap();
        assert!(cfg.migrate_rpc(&Keypair::new(), true).unwrap());
        assert!(!cfg.rpc_is_encrypted());
        assert_eq!(cfg.effective_rpc_url().unwrap(), SAVED);
        assert!(!toml::to_string(&cfg).unwrap().contains("private-old-provider-key"));
    }

    #[test]
    fn native_profile_migrates_plaintext_rpc_and_jupiter_cannot_decrypt_rpc() {
        let node = Keypair::new();
        let mut cfg = OperatorConfig::default();
        cfg.custom_rpc_url = Some(SAVED.into());
        assert!(cfg.migrate_rpc(&node, false).unwrap());
        assert!(cfg.custom_rpc_url.is_none());
        assert!(cfg.rpc_is_encrypted());
        assert_eq!(cfg.effective_rpc_url().unwrap(), SAVED);
        let raw = toml::to_string(&cfg).unwrap();
        assert!(!raw.contains("private-old-provider-key") && !raw.contains("custom_rpc_url"));
        let bytes = STANDARD.decode(cfg.rpc_credential.as_ref().unwrap()).unwrap();
        let other = crate::prices::credential_cipher(&node, b"NPN-Operator Jupiter API key v1").unwrap();
        assert!(other.decrypt(Nonce::from_slice(&bytes[..12]), &bytes[12..]).is_err());
        cfg.rpc_credential = Some("damaged".into());
        assert!(cfg.unlock_rpc(&node).is_err());
    }
}
