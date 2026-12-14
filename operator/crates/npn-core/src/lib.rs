//! Cross-platform shared Rust operator engine for NPN Kora (macOS, Linux, Windows, Android JNI).

mod account_feed;
pub mod activity;
pub mod config;
pub mod policy;
pub mod custom_relay;
pub mod engine;
mod hosting;
pub mod rpc;
pub mod node;
pub mod owner_auth;
pub mod prices;
pub mod gcp;
pub mod privy;
pub mod privy_store;
pub mod operator_signer;
pub use prices::PriceFeed;
pub mod register;
pub mod relay;
pub mod swap;
pub mod tpu_sender;
pub mod withdrawal;
pub mod wallet;
pub mod wallet_directory;
pub mod ws_confirm;

pub use activity::{is_client_activity_method, ActivityItem, ActivityKind, ActivityStore};
pub use config::{
    config_dir, config_file_path, data_dir, redact_rpc_url, validate_rpc_url, HostingMode, OperatorConfig,
    PricingConfig, DEFAULT_RELAY_URL,
    MAINNET_GENESIS, NEIRO_MINT, SPL_RECORD_PROGRAM,
};
pub use engine::{
    ensure_rustls_crypto_provider, EngineCommand, EngineEvent, EngineHandle, EngineSnapshot,
    EngineStatus,
};
pub use rpc::{CachingRpcSender, RpcReadCache};
pub use owner_auth::{NativeOwnerAuthorizer, OwnerAuthError, OwnerAuthorizer};
pub use register::{
    fetch_on_chain_state, join_network, neiro_ata, spl_record_address, test_rpc_endpoint,
    ListingQuote, OnChainState, RpcProbeResult,
};
pub use wallet::{
    import_macos_legacy_operator, slip0010_derive_ed25519, EncryptedWalletBackup, OperatorWallet,
    SOLANA_DERIVATION_PATH,
};
pub use tpu_sender::{DirectTpuSender, TpuClusterProbe, TpuStatsSnapshot};
pub use ws_confirm::{derive_ws_url, WsTarget, WsTransactionConfirmer};

#[cfg(target_os="macos")]
mod mac_operator;

pub use kora_lib::rpc_server::method::get_version::get_version as kora_version;
