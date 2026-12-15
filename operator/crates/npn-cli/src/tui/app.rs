use crate::language::tr;
#[cfg(test)]
use npn_core::EngineStatus;
use npn_core::{
    ActivityItem, ActivityKind, EngineSnapshot, OperatorConfig, OperatorWallet, OwnerAuthError,
    OwnerAuthorizer, RpcProbeResult,
};
use ratatui::layout::Rect;
use std::{
    path::Path,
    time::{Duration, Instant},
};
use zeroize::Zeroizing;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Overview,
    Activity,
    Wallet,
    Settings,
}

impl Tab {
    pub const ALL: [Tab; 4] = [Tab::Overview, Tab::Activity, Tab::Wallet, Tab::Settings];

    pub fn index(self) -> usize {
        match self {
            Tab::Overview => 0,
            Tab::Activity => 1,
            Tab::Wallet => 2,
            Tab::Settings => 3,
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Tab::Overview => tr("1 Overview"),
            Tab::Activity => tr("2 Activity"),
            Tab::Wallet => tr("3 Wallet"),
            Tab::Settings => tr("4 Settings"),
        }
    }

    pub fn next(self) -> Tab {
        Tab::ALL[(self.index() + 1) % Tab::ALL.len()]
    }

    pub fn prev(self) -> Tab {
        Tab::ALL[(self.index() + Tab::ALL.len() - 1) % Tab::ALL.len()]
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActivityFilter {
    All,
    Payments,
    Quotes,
}

impl ActivityFilter {
    pub fn next(self) -> Self {
        match self {
            Self::All => Self::Payments,
            Self::Payments => Self::Quotes,
            Self::Quotes => Self::All,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::All => tr("All"),
            Self::Payments => tr("Payments"),
            Self::Quotes => tr("Quotes"),
        }
    }

    pub fn matches(self, item: &ActivityItem) -> bool {
        match self {
            Self::All => true,
            Self::Payments => item.kind == ActivityKind::Payment,
            Self::Quotes => item.kind == ActivityKind::Quote,
        }
    }
}

pub use super::settings::SettingsField;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImportMode {
    Mnemonic,
    Base58,
    BackupFile,
    MacKeychain,
}

impl ImportMode {
    pub const METHODS: &'static [(Self, &'static str)] = &[
        (Self::BackupFile, "Backup file"),
        (Self::Mnemonic, "Phrase"),
        (Self::Base58, "Private key"),
        #[cfg(target_os = "macos")]
        (Self::MacKeychain, "Mac wallet"),
    ];

    pub fn next(self) -> Self {
        let i = Self::METHODS.iter().position(|(mode, _)| *mode == self).unwrap_or_default();
        Self::METHODS[(i + 1) % Self::METHODS.len()].0
    }

}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JoinPhase {
    Review,
    Submitting,
    Confirmed(String),
    Failed(String),
}

pub enum Modal {
    Language(super::language_picker::Picker),
    Wallets(super::wallets::Picker),
    PrivateKey(Zeroizing<String>),
    Privy(super::privy::Dialog),
    Cloud(super::gcp::Dialog),
    Prices(super::prices::PriceDialog),
    Swap(super::swap::SwapDialog),
    Receive,
    Recovery { has_words:bool, backed_up:bool, address:String },
    Withdraw(super::withdrawal::WithdrawalDialog),
    Join { quote: npn_core::ListingQuote, phase: JoinPhase },
    Leave { quote: npn_core::register::LeaveQuote, review_visible: std::cell::Cell<bool> },
    Relay(super::relay_picker::RelayPicker),
    Help,
    Backup {
        passphrase: Zeroizing<String>,
        confirm: Zeroizing<String>,
        path: String,
        active_field: usize, // 0 = pass, 1 = confirm, 2 = path
        error: Option<String>,
    },
    RevealMnemonic(Zeroizing<String>),
    ImportWallet {
        adding: bool,
        mode: ImportMode,
        input: Zeroizing<String>,
        passphrase: Zeroizing<String>,
        active_field: usize, // 0 = input, 1 = passphrase (BackupFile only)
        error: Option<String>,
    },
    Setting(super::settings::Editor),
    PolicyList(super::policy_lists::Dialog),
    Palette(super::palette::Palette),

}

#[derive(Debug, Clone)]
pub struct Toast {
    pub message: String,
    pub is_error: bool,
    pub until: Instant,
}

/// The interactive session keeps the address and a way to reopen its storage.
pub struct RecoveryWallet {
    address: String,
    has_words: bool,
    load: Box<dyn Fn() -> anyhow::Result<OperatorWallet>>,
}

impl RecoveryWallet {
    pub fn from_storage(wallet: &OperatorWallet, file: Option<std::path::PathBuf>) -> Self {
        Self {
            address: wallet.pubkey().to_string(),
            has_words: wallet.has_mnemonic(),
            load: Box::new(move || match &file {
                Some(path) => super::read_portable_wallet(path),
                None => OperatorWallet::load_active()?.ok_or_else(|| anyhow::anyhow!(tr("Wallet unavailable"))),
            }),
        }
    }

    pub fn for_address(wallet: &OperatorWallet, file: Option<std::path::PathBuf>) -> Self {
        let address = wallet.pubkey();
        Self { address:address.to_string(), has_words:wallet.has_mnemonic(), load:Box::new(move || {
            if let Some(path)=&file { return super::read_portable_wallet(path); }
            let root=npn_core::data_dir()?;
            npn_core::wallet_directory::LocalWallets::read(&root)?.open(&root,address)
        }) }
    }

    fn reopen(&self) -> anyhow::Result<OperatorWallet> {
        let wallet = (self.load)()?;
        anyhow::ensure!(wallet.pubkey().to_string() == self.address, tr("Stored wallet address changed"));
        Ok(wallet)
    }

    #[cfg(test)]
    pub fn fixture(wallet: OperatorWallet) -> Self {
        Self { address: wallet.pubkey().to_string(), has_words: wallet.has_mnemonic(),
               load: Box::new(move || Ok(wallet.clone())) }
    }
}

pub struct AppState {
    pub tab: Tab,
    pub snapshot: EngineSnapshot,
    recovery_wallet: Option<RecoveryWallet>,
    pub export_target: Option<RecoveryWallet>,
    pub wallet_has_mnemonic: bool,
    pub portable_file: Option<std::path::PathBuf>,
    pub receipts: super::wallet_screen::WalletReceipts,
    pub config: OperatorConfig,
    pub activity_filter: ActivityFilter,
    pub activity_scroll: usize,
    pub activity_selected: usize,
    pub frame_tick: u64,
    pub settings_field: SettingsField,
    pub rpc_probe: Option<RpcProbeResult>,
    pub modal: Option<Modal>,
    pub toast: Option<Toast>,
    pub local_update: Option<String>,
    pub kora_update: Option<String>,
    pub hit: super::pointer::Pointer,
    pub tab_rects: Vec<(Tab, Rect)>,
    pub qr_lines: Vec<String>,
    pub qr_pubkey: String,
    pub should_quit: bool,
    pub relay_applying: bool,
    pub recovery_deadline: Option<Instant>,
    pub needs_redraw: bool,
}

impl AppState {
    pub fn new(
        snapshot: EngineSnapshot,
        wallet: Option<RecoveryWallet>,
        config: OperatorConfig,
    ) -> Self {
        let qr_pubkey = snapshot.pubkey.clone();
        let qr_lines = crate::tui::qr::render_half_block_qr(&qr_pubkey);
        let wallet_has_mnemonic = wallet.as_ref().is_some_and(|w| w.has_words);
        Self {
            tab: Tab::Overview,
            snapshot,
            recovery_wallet: wallet,
            wallet_has_mnemonic,
            export_target:None,
            portable_file: None,
            receipts: Default::default(),
            config,
            activity_filter: ActivityFilter::All,
            activity_scroll: 0,
            activity_selected: 0,
            frame_tick: 0,
            settings_field: SettingsField::Listing,
            rpc_probe: None,
            modal: None,
            toast: None,
            local_update: None,
            kora_update: None,
            hit: Default::default(),
            tab_rects: Vec::new(),
            qr_lines,
            qr_pubkey,
            should_quit: false,
            relay_applying: false,
            recovery_deadline: None,
            needs_redraw: false,
        }
    }

    fn recovery_source(&self) -> Option<&RecoveryWallet> {
        self.export_target.as_ref().or(self.recovery_wallet.as_ref())
    }

    pub fn recovery_address(&self) -> Option<&str> {
        self.recovery_source().map(|w|w.address.as_str())
    }

    pub fn has_recovery_wallet(&self) -> bool {
        self.recovery_source().is_some()
    }

    pub fn has_mnemonic(&self) -> bool {
        self.export_target.as_ref().map_or(self.wallet_has_mnemonic, |w| w.has_words)
    }

    pub fn expire_recovery(&mut self, now: Instant) {
        if self.recovery_deadline.is_some_and(|deadline| deadline <= now) {
            if matches!(self.modal, Some(Modal::RevealMnemonic(_) | Modal::PrivateKey(_) | Modal::Backup { .. })) {
                self.modal = None;
                self.show_toast(tr("Recovery view closed"), false);
            }
            self.recovery_deadline = None;
        }
    }

    pub fn open_reveal_mnemonic(&mut self, auth: &dyn OwnerAuthorizer) -> Result<(), OwnerAuthError> {
        let Some(wallet) = self.recovery_source() else {
            return Err(OwnerAuthError::Unavailable(tr("Wallet unavailable").into()));
        };
        if !wallet.has_words {
            return Err(OwnerAuthError::Unavailable(
                tr("Raw-key wallet has no 12-word recovery phrase").into(),
            ));
        }
        auth.authorize(tr("Show your NPN operator recovery phrase"))?;
        let opened = wallet.reopen().map_err(|e| OwnerAuthError::Failed(e.to_string()))?;
        self.needs_redraw = true;
        if let Some(words) = opened.mnemonic_phrase() {
            self.modal = Some(Modal::RevealMnemonic(Zeroizing::new(words.to_owned())));
            self.recovery_deadline = Some(Instant::now() + Duration::from_secs(60));
            Ok(())
        } else {
            Err(OwnerAuthError::Unavailable(
                tr("Raw-key wallet has no 12-word recovery phrase").into(),
            ))
        }
    }

    pub fn reveal_private_key(&mut self, auth: &dyn OwnerAuthorizer) -> anyhow::Result<()> {
        let source = self.recovery_source().ok_or_else(|| anyhow::anyhow!(tr("The local wallet is unavailable")))?;
        auth.authorize(tr("Show the private key for your local NPN wallet"))?;
        let key = source.reopen()?.secret_key_b58();
        self.needs_redraw = true;
        self.modal = Some(Modal::PrivateKey(key));
        self.recovery_deadline = Some(Instant::now() + Duration::from_secs(60));
        Ok(())
    }

    pub fn open_backup_modal(&mut self, auth: &dyn OwnerAuthorizer) -> Result<(), OwnerAuthError> {
        if self.recovery_source().is_none() {
            return Err(OwnerAuthError::Unavailable(tr("Wallet unavailable").into()));
        }
        auth.authorize(tr("Export encrypted NPN operator wallet backup"))?;
        self.recovery_deadline = Some(Instant::now() + Duration::from_secs(120));
        self.modal = Some(Modal::Backup {
            passphrase: Zeroizing::new(String::new()),
            confirm: Zeroizing::new(String::new()),
            path: "operator.npn-wallet".into(),
            active_field: 0,
            error: None,
        });
        Ok(())
    }

    pub fn save_authorized_backup(&mut self, path: &Path, passphrase: &str) -> anyhow::Result<()> {
        anyhow::ensure!(matches!(self.modal, Some(Modal::Backup { .. })) &&
            self.recovery_deadline.is_some_and(|d| d > Instant::now()), tr("Backup approval expired"));
        self.needs_redraw = true;
        let wallet = self.recovery_source().ok_or_else(|| anyhow::anyhow!(tr("Wallet unavailable")))?.reopen()?;
        anyhow::ensure!(self.recovery_deadline.is_some_and(|d| d > Instant::now()), tr("Backup approval expired"));
        wallet.save_encrypted_backup_file(path, passphrase)
    }

    pub fn verify_recovery_matches(&self, recovered: &OperatorWallet) -> bool {
        self.recovery_source()
            .is_some_and(|w| w.address == recovered.pubkey().to_string())
    }

    pub fn update_snapshot(&mut self, snap: EngineSnapshot) {
        if snap.pubkey != self.qr_pubkey {
            self.qr_pubkey = snap.pubkey.clone();
            self.qr_lines = crate::tui::qr::render_half_block_qr(&self.qr_pubkey);
        }
        self.snapshot = snap;
    }

    pub fn show_toast(&mut self, msg: impl Into<String>, is_error: bool) {
        self.toast = Some(Toast {
            message: msg.into(),
            is_error,
            until: Instant::now() + Duration::from_secs(5),
        });
    }

    pub fn active_toast(&self) -> Option<&Toast> {
        self.toast.as_ref().filter(|t| t.until > Instant::now())
    }

    pub fn filtered_activity(&self) -> Vec<&ActivityItem> {
        self.snapshot
            .recent_activity
            .iter()
            .filter(|i| self.activity_filter.matches(i))
            .collect()
    }

    #[cfg(test)]
    pub fn sample_snapshot() -> EngineSnapshot {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        EngineSnapshot {
            privy_wallet: false,
            gcp_wallet: false,
            leave_quote: None,
            status: EngineStatus::Running,
            pubkey: "HAgk14JpMQLgt6rVgv7cBQFJWFto5Dqxi472uT3DKpqk".to_string(),
            relay_url: "https://relay.neiropay.com/n/11111111111111111111111111111111"
                .to_string(),
            node_id: "11111111111111111111111111111111".into(),
            price_feed:npn_core::PriceFeed::Npn,
            rpc_url: "https://rpc.operator.example".to_string(),
            balances_known: true,
            wallet_feed_offline: false,
            listed_on_chain: true,
            listing_exists: true,
            listing_quote: None,
            sol_balance: 0.4820,
            sol_lamports: 482_000_000,
            neiro_balance: 14_250.50,
            neiro_raw: 14_250_500_000,
            tips_served: 128,
            neiro_earned: 312.40,
            neiro_earned_raw: 312_400_000,
            fee_history: npn_core::activity::FeeHistoryStatus::Ready,
            median_latency_ms: 172,
            latency_history: vec![
                210, 185, 165, 190, 158, 174, 162, 180, 155, 170, 168, 192, 160, 172, 154, 166,
            ],
            recent_activity: vec![
                ActivityItem {
                    id: "demo-1".into(),
                    timestamp_secs: now.saturating_sub(18),
                    kind: ActivityKind::Payment,
                    method: "signAndSendTransaction".into(),
                    purpose: "0.5 SOL to 4KmH…aPu7".into(),
                    ok: true,
                    latency_ms: 166,
                    signature: Some("5xK9vP2mR7nQ8tW3yB6jL4cF1hD9sA2eG8uV7pM3kX1n".into()),
                    fee_neiro_raw: Some(2_450_000),
                    fee_lamports: Some(10_000),
                    status: "Confirmed".into(),
                    error_code: None,
                },
                ActivityItem {
                    id: "demo-2".into(),
                    timestamp_secs: now.saturating_sub(42),
                    kind: ActivityKind::Quote,
                    method: "estimateTransactionFee".into(),
                    purpose: "0.75 NEIRO to AbFg…q38P".into(),
                    ok: true,
                    latency_ms: 154,
                    signature: None,
                    fee_neiro_raw: Some(2_450_000),
                    fee_lamports: Some(10_000),
                    status: "Quoted".into(),
                    error_code: None,
                },
                ActivityItem {
                    id: "demo-3".into(),
                    timestamp_secs: now.saturating_sub(135),
                    kind: ActivityKind::Payment,
                    method: "signAndSendTransaction".into(),
                    purpose: "0.5 SOL to 4KmH…aPu7".into(),
                    ok: true,
                    latency_ms: 172,
                    signature: Some("3mN8qR5vT2wY9kL6pJ4cB1xZ8hF7sD3eA5uG2vM9nP4q".into()),
                    fee_neiro_raw: Some(3_100_000),
                    fee_lamports: Some(12_500),
                    status: "Confirmed".into(),
                    error_code: None,
                },
            ],
            uptime_secs: 7_425,
            has_backup: false,
            direct_tpu: true,
            tpu_stats: Some(npn_core::tpu_sender::TpuStatsSnapshot {
                enabled: true,
                ready: true,
                tpu_attempts: 23,
                tpu_landed: 23,
                rpc_fallbacks: 0,
                rpc_only: 0,
                last_land_ms: Some(197),
                last_path: Some("tpu".into()),
                quic_sent: 104,
                quic_errors: 0,
            }),
            last_error: None,
        }
    }
}

pub fn short_addr(addr: &str) -> String {
    if addr.len() > 12 {
        format!("{}…{}", &addr[..6], &addr[addr.len() - 4..])
    } else {
        addr.to_string()
    }
}

pub(super) fn balance_placeholder(snapshot: &EngineSnapshot) -> &'static str {
    if snapshot.status == npn_core::EngineStatus::Starting && snapshot.last_error.is_none() {
        tr("Loading…")
    } else {
        tr("Unavailable")
    }
}

pub fn format_uptime(secs: u64) -> String {
    let h = secs / 3600;
    let m = (secs % 3600) / 60;
    let s = secs % 60;
    if h > 0 {
        format!("{h}h {m}m")
    } else if m > 0 {
        format!("{m}m {s}s")
    } else {
        format!("{s}s")
    }
}

pub fn format_ago(ts: u64) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let diff = now.saturating_sub(ts);
    if diff < 60 {
        localized!("{diff}s ago", diff)
    } else if diff < 3600 {
        localized!("{}m ago", diff / 60)
    } else {
        localized!("{}h ago", diff / 3600)
    }
}

#[cfg(test)]
mod recovery_tests {
    use super::*;
    use std::{cell::Cell, rc::Rc};

    struct Gate(bool);
    impl OwnerAuthorizer for Gate {
        fn authorize(&self, _: &str) -> Result<(), OwnerAuthError> {
            if self.0 { Ok(()) } else { Err(OwnerAuthError::Cancelled) }
        }
    }

    #[test]
    fn private_key_requires_fresh_approval_and_expires_for_the_chosen_local_wallet() {
        let wallet = OperatorWallet::generate_new().unwrap();
        let other = OperatorWallet::generate_new().unwrap();
        let expected = other.pubkey();
        let mut state = AppState::new(AppState::sample_snapshot(), Some(RecoveryWallet::fixture(wallet)), OperatorConfig::default());
        state.export_target = Some(RecoveryWallet::fixture(other));
        assert!(state.reveal_private_key(&Gate(false)).is_err());
        assert!(state.modal.is_none());
        state.reveal_private_key(&Gate(true)).unwrap();
        match &state.modal {
            Some(Modal::PrivateKey(s)) => assert_eq!(OperatorWallet::from_base58_secret(s).unwrap().pubkey(), expected),
            _ => panic!("missing local private key view"),
        }
        state.expire_recovery(Instant::now() + Duration::from_secs(61));
        assert!(state.modal.is_none());
    }

    #[test]
    fn cancelled_or_expired_recovery_never_reopens_stored_wallet() {
        let wallet = OperatorWallet::generate_new().unwrap();
        let calls = Rc::new(Cell::new(0));
        let reads = Rc::clone(&calls);
        let source = RecoveryWallet {
            address: wallet.pubkey().to_string(), has_words: true,
            load: Box::new(move || { reads.set(reads.get() + 1); Ok(wallet.clone()) }),
        };
        let mut state = AppState::new(AppState::sample_snapshot(), Some(source), OperatorConfig::default());
        assert!(state.open_reveal_mnemonic(&Gate(false)).is_err());
        assert_eq!(calls.get(), 0);
        state.open_backup_modal(&Gate(true)).unwrap();
        state.expire_recovery(Instant::now() + Duration::from_secs(121));
        assert!(state.modal.is_none());
        assert!(state.save_authorized_backup(Path::new("unused"), "unused").is_err());
        assert_eq!(calls.get(), 0);
        state.open_reveal_mnemonic(&Gate(true)).unwrap();
        assert_eq!(calls.get(), 1);
        state.expire_recovery(Instant::now() + Duration::from_secs(61));
        assert!(state.modal.is_none());
        assert!(state.open_reveal_mnemonic(&Gate(false)).is_err());
        assert_eq!(calls.get(), 1);
    }

    #[test]
    fn recovery_refuses_a_replaced_storage_identity() {
        let original = OperatorWallet::generate_new().unwrap();
        let source = RecoveryWallet {
            address: original.pubkey().to_string(), has_words: true,
            load: Box::new(OperatorWallet::generate_new),
        };
        assert!(source.reopen().is_err());
    }
}
