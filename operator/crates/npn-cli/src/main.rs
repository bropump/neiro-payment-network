use crate::language::tr;
#[macro_use]
mod language;
mod policy_file;
mod tui;
mod update;

use anyhow::{bail, ensure, Context, Result};
use clap::{Args, Parser, Subcommand};
use fs2::FileExt;
use npn_core::{
    config::ensure_secure_dir, data_dir, EngineHandle, NativeOwnerAuthorizer, OperatorConfig,
    OperatorWallet, OwnerAuthorizer,
};
use std::{fs, io::{self, IsTerminal, Write}, path::{Path, PathBuf}};
use zeroize::Zeroizing;

#[derive(Parser)]
#[command(name="npn",version,about="Neiro Payment Network operator")]
struct Cli {
    #[arg(long, global=true, help="Use an encrypted .npn-wallet instead of the OS keyring")]
    wallet_file: Option<PathBuf>,
    #[command(subcommand)]
    command: Option<Command>,
}
#[derive(Subcommand)]
enum Command {
    /// Start the operator. --daemon runs in the foreground for a service manager.
    Start { #[arg(long)] daemon: bool },
    Status,
    /// Edit or validate the operator's Kora TOML without unlocking a wallet.
    Kora { #[command(subcommand)] action: KoraAction },
    /// Configure and verify your own Solana mainnet HTTPS endpoint. Input is hidden.
    Rpc,
    /// Manage or probe direct-to-leader QUIC transaction delivery (tpu-client-next).
    Tpu { #[command(subcommand)] action: TpuAction },
    /// Choose a NEIRO/SOL price feed or run its read-only price check.
    Prices { #[command(subcommand)] action: PriceAction },
    /// Read confirmed mainnet balances and listing directly from the configured RPC.
    Balance,
    Wallet { #[command(subcommand)] action: WalletAction },
    /// Check NPN and Kora versions or install a verified local NPN release.
    Update {
        #[arg(long, group="source", requires="sha256", value_name="EXECUTABLE")]
        from: Option<PathBuf>,
        /// Expected digest obtained from the trusted build output.
        #[arg(long, requires="source")]
        sha256: Option<String>,
        /// Prepare a verified local build and notify this user's running dashboard.
        #[arg(long,requires="from")]
        stage: bool,
        /// Install the newest local candidate using an independently trusted checksum.
        #[arg(long,group="source",requires="sha256",conflicts_with="from")]
        install: bool,
    },
}
#[derive(Subcommand)]
enum KoraAction {
    /// Print the path to the editable Kora policy.
    Path,
    /// Open the Kora policy in VISUAL or EDITOR.
    Edit,
    /// Validate the file and verify the NEIRO payment mint.
    Check,
}

#[derive(Subcommand)]
enum TpuAction {
    /// Show Direct-to-TPU configuration and live landing stats.
    Status,
    /// Enable Direct-to-TPU QUIC delivery (with 2.5s automatic RPC fallback).
    On,
    /// Disable Direct-to-TPU and send all transactions via RPC sendTransaction.
    Off,
    /// Read-only probe of upcoming mainnet leaders' TPU QUIC reachability (0 SOL spent).
    Probe,
}

#[derive(Subcommand)]
enum PriceAction {
    /// Select the free NPN price feed.
    Npn,
    /// Use Jupiter with the saved key or enter a new one privately.
    Jupiter,
    /// Check the current NEIRO/SOL price.
    Test,
    /// Manage the Jupiter key independently of the active feed.
    Key { #[command(subcommand)] action:JupiterKeyAction },
}
#[derive(Subcommand)]
enum JupiterKeyAction {
    /// Save a new or replacement key. Keeps the active provider.
    Save,
    /// Verify the saved key, or a separately supplied new key.
    Verify { #[arg(long, help="Enter a candidate key privately")] new:bool },
    /// Remove the saved key. Switches active Jupiter pricing to NPN.
    Delete { #[arg(long,help="Confirm key deletion without an interactive prompt")] yes:bool },
}

fn jupiter_input()->Result<Zeroizing<String>>{
    match std::env::var_os("NPN_JUPITER_API_KEY_FILE") {
        Some(path)=>protected_input(Path::new(&path)),
        None=>{
            ensure!(io::stdin().is_terminal(),"Supply a private key file with NPN_JUPITER_API_KEY_FILE");
            secret(tr("Jupiter API key (hidden): "))
        }
    }
}

#[derive(Subcommand)]
enum WalletAction {
    /// Verify and select a Privy signer. Enter secrets privately or mount NPN_PRIVY_CREDENTIALS_FILE.
    Privy { #[arg(long, help="Pin the expected Solana address for unattended setup")] expect_address: Option<solana_sdk::pubkey::Pubkey> },
    /// Select a Google Cloud KMS Ed25519 key version using Application Default Credentials.
    Gcp {
        #[arg(long)] key_version: String,
        #[arg(long, help="Pin the expected Solana address for unattended setup")]
        expect_address: Option<solana_sdk::pubkey::Pubkey>,
    },
    /// Choose a saved local wallet by address and retain saved remote signers.
    Local { address: Option<solana_sdk::pubkey::Pubkey> },
    /// List saved local wallets, Privy and Google Cloud KMS, with the active signer marked.
    List,
    /// Reconnect the saved Privy signer and use it for the next run.
    UsePrivy,

    Show, Create, Backup { file: PathBuf }, Restore(Restore),
    #[cfg(target_os="macos")]
    ImportMac,
}
#[derive(Args)]
#[group(required=true, multiple=false)]
struct Restore {
    #[arg(long)] file: Option<PathBuf>,
    #[arg(long)] mnemonic: bool,
    #[arg(long)] base58: bool,
}

fn secret(prompt: &str) -> Result<Zeroizing<String>> {
    Ok(Zeroizing::new(rpassword::prompt_password(prompt)?))
}
fn load(file: Option<&Path>) -> Result<Option<OperatorWallet>> {
    match file {
        Some(p) if p.try_exists()? => {
            let pass = match std::env::var_os("NPN_WALLET_PASSPHRASE_FILE") {
                Some(path) => protected_input(Path::new(&path))?,
                None => secret(tr("Wallet passphrase: "))?,
            };
            Ok(Some(OperatorWallet::restore_encrypted_backup_file(p, &pass)?))
        },
        Some(_) => Ok(None),
        None => OperatorWallet::load_active(),
    }
}
struct CliOwnerAuthorizer {
    #[cfg(target_os = "linux")]
    portable_file: Option<PathBuf>,
}

impl CliOwnerAuthorizer {
    fn new(_portable_file: Option<&Path>) -> Self {
        Self {
            #[cfg(target_os = "linux")]
            portable_file: _portable_file.map(Path::to_owned),
        }
    }
}

impl OwnerAuthorizer for CliOwnerAuthorizer {
    fn authorize(&self, reason: &str) -> Result<(), npn_core::OwnerAuthError> {
        #[cfg(target_os = "linux")]
        {
            use npn_core::owner_auth::{
                authorize_headless_with, authorize_with_fallback, detect_linux_auth_env,
                linux_auth_strategy, LinuxAuthStrategy,
            };
            let run_tty = || {
                let is_tty = io::stdin().is_terminal() && io::stderr().is_terminal();
                authorize_headless_with(
                    reason,
                    self.portable_file.as_deref(),
                    is_tty,
                    |prompt| rpassword::prompt_password(prompt),
                    |prompt| {
                        let mut err = io::stderr();
                        write!(err, "{prompt}")?;
                        err.flush()?;
                        let mut answer = String::new();
                        io::stdin().read_line(&mut answer)?;
                        Ok(answer.trim_end_matches(['\r', '\n']).to_owned())
                    },
                )
            };
            let env = detect_linux_auth_env(self.portable_file.is_some());
            if linux_auth_strategy(env) == LinuxAuthStrategy::HeadlessTty {
                return run_tty();
            }
            return authorize_with_fallback(
                NativeOwnerAuthorizer.try_linux_polkit("app.neiropay.npn-operator.recover"),
                run_tty,
            );
        }
        #[cfg(not(target_os = "linux"))]
        NativeOwnerAuthorizer.authorize(reason)
    }
}

fn backup_with_auth<F>(
    load_wallet: impl FnOnce() -> Result<OperatorWallet>,
    file: &Path,
    auth: &dyn OwnerAuthorizer,
    mut prompt: F,
) -> Result<()>
where
    F: FnMut(&str) -> Result<Zeroizing<String>>,
{
    auth.authorize(tr("Export encrypted NPN operator wallet backup"))?;
    let w = load_wallet()?;
    let password = prompt(tr("New backup passphrase: "))?;
    ensure!(
        *password == *prompt(tr("Confirm passphrase: "))?,
        tr("Passphrases differ")
    );
    w.save_encrypted_backup_file(file, &password)
}
fn save_wallet_file(w: &OperatorWallet, file: &Path) -> Result<()> {
    let password = secret(tr("New backup passphrase: "))?;
    ensure!(
        *password == *secret(tr("Confirm passphrase: "))?,
        tr("Passphrases differ")
    );
    w.save_encrypted_backup_file(file, &password)
}
fn save(w: &OperatorWallet, file: Option<&Path>) -> Result<()> {
    if let Some(p) = file {
        save_wallet_file(w, p)
    } else {
        w.save_active()
    }
}
fn restore(args: Restore) -> Result<OperatorWallet> {
    if let Some(p) = args.file {
        OperatorWallet::restore_encrypted_backup_file(&p, &secret(tr("Backup passphrase: "))?)
    } else if args.mnemonic {
        OperatorWallet::from_mnemonic(&secret(tr("Recovery phrase: "))?)
    } else {
        OperatorWallet::from_base58_secret(&secret(tr("Base58 secret key: "))?)
    }
}
fn import_mac_with_auth(auth: &dyn OwnerAuthorizer) -> Result<OperatorWallet> {
    auth.authorize("Import your existing NPN Kora Mac operator key")?;
    npn_core::import_macos_legacy_operator()?.context("No legacy Mac wallet found")
}
async fn choose_gcp(name: &str, expected: Option<solana_sdk::pubkey::Pubkey>) -> Result<solana_sdk::pubkey::Pubkey> {
    use npn_core::{gcp, privy_store};
    let root = data_dir()?;
    ensure!(expected.is_some() || io::stdin().is_terminal(), "Supply --expect-address for unattended setup");
    let canonical = gcp::resource_name(name)?;
    let name = canonical.as_str();
    let stored = privy_store::saved_gcp(&root)?;
    if let Some(old) = &stored {
        ensure!(old.key_version.as_deref() == Some(name), "Forget the existing Google Cloud connection first");
    }
    let pinned = stored.as_ref().map(|w| w.address);
    if let (Some(a),Some(b))=(pinned,expected){ensure!(a==b,"Expected address differs from the saved wallet");}
    let address=gcp::verify_expected(name,expected.or(pinned)).await?;
    if let Some(expected) = expected {
        ensure!(address == expected, "The KMS address differs from the expected signer");
    } else {
        eprint!("{}", localized!("Use {address} as the operator wallet? [y/N] ", address));
        io::stderr().flush()?;
        let mut answer = String::new();
        io::stdin().read_line(&mut answer)?;
        ensure!(matches!(answer.trim(), "Y" | "y"), tr("Wallet selection canceled"));
    }
    if stored.is_some() {
        privy_store::select_gcp(&root,address)?;
    } else {
        privy_store::activate_gcp(&root,address,name)?;
    }
    Ok(address)
}

async fn choose_privy(expect_address: Option<solana_sdk::pubkey::Pubkey>) -> Result<solana_sdk::pubkey::Pubkey> {
    use npn_core::privy_store::{self, Credentials, Source};
    let root = data_dir()?;
    let (credential, source) = if std::env::var_os(privy_store::FILE_ENV).is_some() {
        (privy_store::service_file()?, Source::ServiceFile)
    } else {
        ensure!(io::stdin().is_terminal(), "Mount your service credential using NPN_PRIVY_CREDENTIALS_FILE");
        (Credentials {
            app_id: secret(tr("Privy App ID: "))?.to_string(),
            app_secret: secret(tr("Full-access App Secret (hidden): "))?.to_string(),
            wallet_id: secret(tr("Privy Wallet ID: "))?.to_string(),
            auth_key: secret(tr("Wallet authorization key, if required (hidden): "))?.to_string(),
        }, Source::Keyring)
    };
    let address = credential.verify().await?;
    if let Some(expected) = expect_address {
        ensure!(address == expected, "The verified Privy wallet differs from the expected address");
    } else {
        ensure!(io::stdin().is_terminal(), "Supply --expect-address for unattended setup");
        eprint!("{}", localized!("Use {address} as the operator wallet? [y/N] ", address));
        io::stderr().flush()?;
        let mut answer = String::new(); io::stdin().read_line(&mut answer)?;
        ensure!(matches!(answer.trim(), "Y" | "y"), tr("Wallet selection canceled"));
    }
    privy_store::activate(&root,address,source,&credential)?;
    Ok(address)
}

fn first_run_local(file: Option<&Path>, choice: &str) -> Result<OperatorWallet> {
    let w=match choice.trim() {
        "1"=>OperatorWallet::generate_new()?,
        "2"=>{print!("{}", tr("Backup path: "));io::stdout().flush()?;let mut path=String::new();io::stdin().read_line(&mut path)?;
            restore(Restore{file:Some(path.trim().into()),mnemonic:false,base58:false})?}
        "3"|"4"=>restore(Restore{file:None,mnemonic:choice.trim()=="3",base58:choice.trim()=="4"})?,
        #[cfg(target_os="macos")]
        "5"=>import_mac_with_auth(&NativeOwnerAuthorizer)?,
        _=>bail!("Wallet setup cancelled"),
    };
    save(&w,file)?;
    Ok(w)
}

// The OS releases this lock even when the process crashes. Never remove the lock file.
fn run_lock() -> Result<fs::File> {
    let dir=data_dir()?; ensure_secure_dir(&dir)?;
    Ok(fs::OpenOptions::new().create(true).truncate(false).read(true).write(true).open(dir.join("operator.lock"))?)
}

fn protected_input(path: &Path) -> Result<Zeroizing<String>> {
    let file = fs::File::open(path).context("Cannot open the supplied private credential file")?;
    let meta = file.metadata()?;
    ensure!(meta.is_file() && meta.len() <= 8192, "Use a small regular credential file");
    #[cfg(unix)] {
        use std::os::unix::fs::PermissionsExt;
        ensure!(meta.permissions().mode() & 0o077 == 0, "Make the credential file private with chmod 600");
    }
    use std::io::Read;
    let mut value = Zeroizing::new(String::new());
    file.take(8193).read_to_string(&mut value)?;
    ensure!(value.len() <= 8192, "Credential file is too large");
    let len=value.trim_end_matches(['\r','\n']).len();
    value.truncate(len);
    ensure!(!value.is_empty(), "Credential file is empty");
    Ok(value)
}

fn installation_key(portable: bool) -> Result<std::sync::Arc<solana_sdk::signature::Keypair>> {
    let dir = data_dir()?;
    let encrypted = dir.join(npn_core::node::ENCRYPTED_NODE).try_exists()?;
    let credential = std::env::var_os("NPN_NODE_PASSPHRASE_FILE");
    let passphrase = if let Some(path) = credential {
        Some(protected_input(Path::new(&path))?)
    } else if encrypted || (portable && npn_core::node::public_id(&dir)?.is_none()) {
        ensure!(io::stdin().is_terminal(), "Supply the separate installation key passphrase using NPN_NODE_PASSPHRASE_FILE");
        let pass = secret(if encrypted { tr("Installation key passphrase: ") } else { tr("Create a separate installation key passphrase: ") })?;
        if !encrypted { ensure!(*pass == *secret(tr("Confirm installation key passphrase: "))?, tr("Passphrases differ")); }
        Some(pass)
    } else { None };
    npn_core::node::load_or_create(&dir, passphrase.as_ref().map(|s|s.as_str()))
}

fn portable_profile(file: Option<&Path>) -> bool {
    file.is_some()
        || std::env::var_os("NPN_CONTAINER").as_deref() == Some(std::ffi::OsStr::new("1"))
        || std::env::var_os("NPN_MANAGED_REDIS").as_deref() == Some(std::ffi::OsStr::new("1"))
}

fn mounted_rpc(cfg: &mut OperatorConfig) -> Result<bool> {
    let Some(path) = std::env::var_os("NPN_RPC_URL_FILE") else { return Ok(false); };
    cfg.use_mounted_rpc(&protected_input(Path::new(&path))?)?;
    Ok(true)
}

async fn configure_rpc(cfg: &mut OperatorConfig, portable: bool) -> Result<Option<std::sync::Arc<solana_sdk::signature::Keypair>>> {
    let supplied = std::env::var_os("NPN_RPC_URL_FILE");
    loop {
        let value = if let Some(path) = &supplied { protected_input(Path::new(path))? } else {
            ensure!(io::stdin().is_terminal(), "Run npn rpc in a terminal, or provide NPN_RPC_URL_FILE with your HTTPS endpoint");
            println!("{}", tr("Connect your Solana mainnet RPC. Paste the HTTPS endpoint from your provider. Enter a blank line to cancel."));
            secret(tr("Private RPC URL (hidden): "))?
        };
        ensure!(!value.trim().is_empty(), "RPC setup canceled");
        let probe = npn_core::test_rpc_endpoint(&value).await;
        if probe.ok {
            if supplied.is_some() {
                cfg.use_mounted_rpc(&value)?;
                println!("Mounted RPC verified. Keep NPN_RPC_URL_FILE set when starting the operator.");
                return Ok(None);
            }
            let node = if portable || cfg.rpc_is_encrypted() { Some(installation_key(portable)?) } else { None };
            cfg.set_rpc(&value, node.as_deref())?;
            cfg.save()?;
            println!("{}", localized!("Mainnet verified. Saved {}.", cfg.rpc_display_url()));
            return Ok(node);
        }
        if supplied.is_some() { bail!("{}",probe.detail); }
        eprintln!("{}", probe.detail);
    }
}

fn status_path() -> Result<PathBuf> { Ok(data_dir()?.join("operator-status.json")) }
async fn publish_status(b:&EngineHandle) -> Result<()> {
    let s=b.snapshot();
    let tpu=b.confirmer.tpu_stats().await;
    let value=serde_json::json!({
        "address":s.pubkey,
        "status":s.status,
        "listed":s.listed_on_chain,
        "relay":s.relay_url,
        "rpc":s.rpc_url,
        "priceFeed":s.price_feed,
        "directTpu":s.direct_tpu,
        "tpuStats":tpu
    });
    npn_core::config::write_secure_file(&status_path()?, &serde_json::to_vec_pretty(&value)?)
}
async fn shutdown_signal() -> Result<()> {
    #[cfg(unix)] {
        let mut term=tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
        tokio::select! { result=tokio::signal::ctrl_c()=>result?, _=term.recv()=>{} }
    }
    #[cfg(not(unix))] tokio::signal::ctrl_c().await?;
    Ok(())
}
#[cfg(windows)]
const RELOAD_WORKER: i32 = 75;

/// On Windows the foreground parent owns the console through every Kora restart.
/// It never opens the operator wallet or RPC credentials.
#[cfg(windows)]
fn supervise_terminal() -> Result<()> {
    let executable = std::env::current_exe()?;
    loop {
        let status = std::process::Command::new(&executable)
            .args(std::env::args_os().skip(1))
            .env("NPN_TERMINAL_WORKER", "1")
            .status()
            .context("Could not start the terminal operator")?;
        if status.code() != Some(RELOAD_WORKER) {
            std::process::exit(status.code().unwrap_or(1));
        }
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    npn_core::ensure_rustls_crypto_provider();
    let cli=Cli::parse();
    if matches!(&cli.command, None | Some(Command::Start { .. })) {
        update::native::on_start().await?;
    }
    language::init();
    #[cfg(windows)]
    if matches!(&cli.command, None | Some(Command::Start { daemon: false }))
        && std::env::var_os("NPN_TERMINAL_WORKER").is_none() {
        return supervise_terminal();
    }
    let file=cli.wallet_file.as_deref();
    let daemon=matches!(cli.command,Some(Command::Start{daemon:true}));
    match cli.command {
        Some(Command::Kora { action }) => {
            let path=policy_file::locate()?;
            match action {
                KoraAction::Path => println!("{}",path.display()),
                KoraAction::Check => {policy_file::check(&path)?;println!("Valid NPN Kora policy: {}",path.display());}
                KoraAction::Edit => { if policy_file::edit(&path)? {println!("Policy saved. Restart the operator to apply it.");} }
            }
            return Ok(());
        }
        Some(Command::Prices { action }) => {
            use npn_core::{PriceFeed,prices::PriceRequest};
            let lock=run_lock()?;
            if !matches!(action,PriceAction::Test|PriceAction::Key{action:JupiterKeyAction::Verify{..}}){
                lock.try_lock_exclusive().context("Use Settings to change the price feed or key while the operator is running")?;
            }
            let cfg=OperatorConfig::load()?;
            let supplied=std::env::var_os("NPN_JUPITER_API_KEY_FILE").is_some();
            let request=match action {
                PriceAction::Npn=>PriceRequest::Select(PriceFeed::Npn),
                PriceAction::Test=>PriceRequest::Check(cfg.price_feed),
                PriceAction::Jupiter if supplied || !cfg.has_jupiter_key()=>PriceRequest::Save{key:jupiter_input()?,select:true},
                PriceAction::Jupiter=>PriceRequest::Select(PriceFeed::Jupiter),
                PriceAction::Key{action:JupiterKeyAction::Save}=>PriceRequest::Save{key:jupiter_input()?,select:false},
                PriceAction::Key{action:JupiterKeyAction::Verify{new}}=>PriceRequest::Verify(if supplied||new {Some(jupiter_input()?)}else{None}),
                PriceAction::Key{action:JupiterKeyAction::Delete{yes}}=>{
                    if !yes {
                        ensure!(io::stdin().is_terminal(),"Pass --yes to confirm deletion");
                        eprint!("Delete the Jupiter key and use the NPN feed? [y/N] ");
                        io::stderr().flush()?;
                        let mut answer=String::new();io::stdin().read_line(&mut answer)?;
                        ensure!(matches!(answer.trim().to_ascii_lowercase().as_str(),"y"|"yes"),"Deletion canceled");
                    }
                    PriceRequest::Delete
                }
            };
            if matches!(request,PriceRequest::Verify(None)|PriceRequest::Select(PriceFeed::Jupiter)|PriceRequest::Check(PriceFeed::Jupiter)) {
                ensure!(cfg.has_jupiter_key(),"There is no saved Jupiter key. Use npn prices key save.");
            }
            let node=if request.needs_node(){Some(installation_key(file.is_some())?)}else{None};
            let change=request.prepare(&cfg,node.as_deref()).await?;
            if let Some(next)=change.next {next.save()?;}
            println!("{}",change.message);
            return Ok(());
        }
        Some(Command::Rpc) => {
            let lock = run_lock()?;
            lock.try_lock_exclusive().context("An operator is running. Use Settings to change its RPC.")?;
            return configure_rpc(&mut OperatorConfig::load()?, portable_profile(file)).await.map(|_| ());
        }
        Some(Command::Update { from, sha256, stage, install }) => {
            if install {
                let (_,path)=update::candidate()?.context("No newer NPN build is staged")?;
                return update::install_local(&path,sha256.as_deref().context("Provide the trusted SHA-256 digest")?,false);
            }
            if let (Some(path), Some(hash)) = (from, sha256) {
                return update::install_local(&path, &hash,stage);
            }
            if std::env::var_os("NPN_CONTAINER").is_none()
                && std::env::var_os("NPN_MANAGED_REDIS").is_none()
            {
                match update::native::available().await {
                    Ok(Some(v)) => println!("Signed NPN {v} available on next start"),
                    Ok(None) => println!("No newer signed native release found"),
                    Err(_) => println!("Native release check unavailable"),
                }
            }
            if let Some((v,path))=update::candidate()? {
                println!("NPN {v} staged at {}. Install with npn update --install --sha256 <trusted digest>.",path.display());
            } else {
                println!("NPN {} · no newer local build staged", update::CURRENT_VERSION);
            }
            println!("{}", update::Upstream::default().check().await.context(tr("Unable to check upstream Kora releases"))?.1);
            return Ok(());
        }
        Some(Command::Balance)=>{
            let address=if let Some(remote)=npn_core::privy_store::selected(&data_dir()?)? { remote.address } else if let Some(path)=file {load(Some(path))?.context("No wallet file")?.pubkey()}else{{let root=data_dir()?; npn_core::wallet_directory::LocalWallets::read(&root)?.current(&root)?.context("Set up the operator wallet first")?}};
            let mut config=OperatorConfig::load()?;
            if !mounted_rpc(&mut config)? && config.rpc_is_encrypted() {
                config.unlock_rpc(installation_key(portable_profile(file))?.as_ref())?;
            }
            config.node_id=npn_core::node::public_id(&data_dir()?)?;
            let balance=npn_core::engine::read_balances(&config,address).await?;
            println!("Wallet {address}\n{:.9} SOL\n{:.6} NEIRO\nListing matches operator URL: {}",balance.sol_lamports as f64/1e9,balance.neiro_raw as f64/1e6,balance.listing_matches_url);
            return Ok(())
        }
        Some(Command::Tpu{action})=>{
            let mut config=OperatorConfig::load()?;
            match action {
                TpuAction::On => {
                    config.direct_tpu = true;
                    config.save()?;
                    println!("Direct-to-TPU enabled (QUIC fanout=4, 400ms rebroadcast, 2.5s automatic RPC fallback). Restart npn to apply.");
                }
                TpuAction::Off => {
                    config.direct_tpu = false;
                    config.save()?;
                    println!("Direct-to-TPU disabled (using RPC sendTransaction). Restart npn to apply.");
                }
                TpuAction::Status => {
                    println!(
                        "Direct-to-TPU config: {} (effective: {}, env NPN_DIRECT_TPU={})",
                        if config.direct_tpu { "on" } else { "off" },
                        if config.effective_direct_tpu() { "on" } else { "off" },
                        std::env::var("NPN_DIRECT_TPU").unwrap_or_else(|_| "unset".into()),
                    );
                    if let Ok(raw) = fs::read_to_string(status_path()?) {
                        if let Ok(v) = serde_json::from_str::<serde_json::Value>(&raw) {
                            if let Some(stats) = v.get("tpuStats") {
                                println!("Live operator TPU stats: {}", serde_json::to_string_pretty(stats)?);
                            }
                        }
                    }
                }
                TpuAction::Probe => {
                    npn_core::ensure_rustls_crypto_provider();
                    if !mounted_rpc(&mut config)? && config.rpc_is_encrypted() {
                        config.unlock_rpc(installation_key(portable_profile(file))?.as_ref())?;
                    }
                    let http_url = config.effective_rpc_url()?;
                    let ws_url = npn_core::derive_ws_url(&http_url)?;
                    println!("Probing cluster TPU QUIC leaders via {}...", config.rpc_display_url());
                    let probe = npn_core::tpu_sender::probe_cluster(&http_url, &ws_url).await?;
                    println!(
                        "Cluster QUIC nodes: {}\nNext {} unique leaders: {}/{} advertise tpu_quic\nQUIC pre-connect ready: {} ({} ms)",
                        probe.total_quic_nodes,
                        probe.lookahead_unique_leaders,
                        probe.reachable_leaders,
                        probe.lookahead_unique_leaders,
                        probe.quic_ready,
                        probe.warmup_ms,
                    );
                }
            }
            return Ok(());
        }
        Some(Command::Status)=>{
            let lock=run_lock()?;
            match lock.try_lock_exclusive() {
                Ok(())=>println!("Operator stopped"),
                Err(e) if e.kind()==io::ErrorKind::WouldBlock=>{
                    match fs::read_to_string(status_path()?) {
                        Ok(state)=>println!("{state}"),
                        Err(e) if e.kind()==io::ErrorKind::NotFound=>println!("Operator starting"),
                        Err(e)=>return Err(e.into())
                    }
                }
                Err(e)=>return Err(e.into()),
            }
            return Ok(())
        }
        Some(Command::Wallet{action})=>{
            use npn_core::privy_store;
            let root = data_dir()?;
            let _guard = if !matches!(action, WalletAction::Show | WalletAction::List | WalletAction::Backup{..}) {
                let lock = run_lock()?;
                lock.try_lock_exclusive().context("Use Wallet in the running terminal or stop the service before changing its wallet")?;
                Some(lock)
            } else { None };
            let remote = privy_store::selected(&root)?;
            match action {
                WalletAction::Gcp { key_version, expect_address } => println!("Selected Google Cloud KMS wallet {}",choose_gcp(key_version.trim(),expect_address).await?),
                WalletAction::Privy { expect_address } => println!("Selected Privy wallet {}", choose_privy(expect_address).await?),
                WalletAction::Local { address } => {
                    let wallet = if let Some(address) = address {
                        ensure!(file.is_none(),"Use the explicit wallet file or omit --wallet-file to select a saved address");
                        npn_core::wallet_directory::LocalWallets::read(&root)?.select(&root,address)?;
                        address
                    } else { load(file)?.context("Create a local wallet first")?.pubkey() };
                    privy_store::use_local(&root)?;
                    println!("Selected local wallet {wallet}");
                }
                WalletAction::UsePrivy => println!("Selected Privy wallet {}",privy_store::resume(&root).await?),
                WalletAction::List => {
                    let book=npn_core::wallet_directory::LocalWallets::read(&root)?;
                    let (addresses,chosen) = if let Some(path)=file {
                        let address = if path.try_exists()? {
                            let info:npn_core::EncryptedWalletBackup=serde_json::from_slice(&fs::read(path)?)?;
                            Some(info.pubkey.parse()?)
                        } else {None};
                        (address.into_iter().collect(),address)
                    } else {(book.addresses(&root)?,book.current(&root)?)};
                    for a in addresses {println!("Local  {a}{}", if remote.is_none() && chosen==Some(a) {"  active"} else {""});}
                    if let Some(saved)=privy_store::saved(&root)? {println!("Privy  {}{}",saved.address,if remote.as_ref().is_some_and(|s| s.source != privy_store::Source::GoogleCloud) {"  active"}else{""});}
                    if let Some(saved)=privy_store::saved_gcp(&root)? {println!("Google Cloud KMS  {}{}",saved.address,if remote.as_ref().is_some_and(|s| s.source == privy_store::Source::GoogleCloud) {"  active"}else{""});}
                }
                WalletAction::Show => {
                    if let Some(choice) = remote {println!("{}",choice.address);}
                    else {println!("{}",load(file)?.context("No operator wallet configured")?.pubkey());}
                }
                WalletAction::Backup{..} if remote.is_some() => bail!("Select a local wallet to export its backup. Remote keys stay with their provider."),
                WalletAction::Backup { file: path } => backup_with_auth(
                    || load(file)?.context("No operator wallet configured"),
                    &path,
                    &CliOwnerAuthorizer::new(file),
                    secret,
                )?,
                action=>{
                    if let Some(path)=file {ensure!(!path.try_exists()?,"Choose a new wallet file path");}
                    let w=match action {
                        WalletAction::Create=>OperatorWallet::generate_new()?,
                        WalletAction::Restore(r)=>restore(r)?,
                        #[cfg(target_os="macos")]
                        WalletAction::ImportMac=>import_mac_with_auth(&NativeOwnerAuthorizer)?,
                        _=>unreachable!()
                    };
                    if let Some(path)=file {save_wallet_file(&w,path)?;}
                    else {
                        // Discover an older credential whose original public address marker is missing.
                        if npn_core::wallet_directory::LocalWallets::read(&root)?.current(&root)?.is_none() {
                            let _ = OperatorWallet::load_active()?;
                        }
                        npn_core::wallet_directory::LocalWallets::read(&root)?.add(&root,&w)?;
                    }
                    println!("Saved local wallet {}",w.pubkey());
                }
            }
            return Ok(())
        }
        _=>{}
    }
    ensure!(daemon || (io::stdin().is_terminal() && io::stdout().is_terminal()),"Use 'npn start --daemon' outside a terminal");
    let lock=run_lock()?;lock.try_lock_exclusive().context(tr("Another operator is already running"))?;
    let _=fs::remove_file(status_path()?);
    let mut cfg=OperatorConfig::load()?;
    let portable = portable_profile(file);
    let mut unlocked_node = None;
    if !mounted_rpc(&mut cfg)? && !cfg.rpc_is_encrypted() && cfg.effective_rpc_url().is_err() {
        ensure!(!daemon, "Set up your own Solana mainnet HTTPS endpoint with npn rpc before starting the service");
        // Preserve the first-run RPC prompt before wallet setup, without writing the secret.
        unlocked_node = configure_rpc(&mut cfg, portable).await?;
    }
    let root = data_dir()?;
    let mut remote = npn_core::privy_store::selected(&root)?;
    let mut local = None;
    if remote.is_none() {
        local = load(file)?;
        if local.is_none() {
            ensure!(!daemon, "Set up a local, Privy or Google Cloud wallet using npn wallet first");
            let choice = tui::setup_choice()?;
            if (cfg!(target_os="macos") && choice=="6") || (!cfg!(target_os="macos") && choice=="5") {
                choose_privy(None).await?;
                remote = npn_core::privy_store::selected(&root)?;
            } else if (cfg!(target_os="macos") && choice=="7") || (!cfg!(target_os="macos") && choice=="6") {
                eprint!("{}", tr("KMS key version path or project/location/ring/key/version: "));
                io::stderr().flush()?;
                let mut name = String::new();
                io::stdin().read_line(&mut name)?;
                choose_gcp(name.trim(),None).await?;
                remote = npn_core::privy_store::selected(&root)?;
            } else {
                local = Some(first_run_local(file,&choice)?);
            }
        }
    }
    let (signer,recovery) = match remote {
        Some(choice) => (npn_core::privy_store::signer(&root,&choice).await?, None),
        None => {
            let w = local.context("No operator wallet selected")?;
            let recovery=(!daemon).then(|| tui::app::RecoveryWallet::from_storage(&w, file.map(Path::to_owned)));
            (w.keypair().into(), recovery)
        }
    };
    let node_key = match unlocked_node {
        Some(key) => key,
        None => installation_key(portable)?,
    };
    if cfg.migrate_rpc(&node_key, portable)? { cfg.save()?; }
    cfg.unlock_rpc(&node_key)?;
    use solana_sdk::signature::Signer;
    cfg.node_id=Some(node_key.pubkey());
    let backend = EngineHandle::start_with_signer(cfg.clone(), signer, node_key).await?;
    let mut events=backend.subscribe(); publish_status(&backend).await?;
    let status_backend=backend.clone();
    let status_task=tokio::spawn(async move {
        let mut tick = tokio::time::interval(std::time::Duration::from_secs(5));
        loop {
            tokio::select! {
                ev = events.recv() => match ev {
                    Err(tokio::sync::broadcast::error::RecvError::Closed)=>break,
                    Ok(npn_core::EngineEvent::Snapshot(_))|Err(tokio::sync::broadcast::error::RecvError::Lagged(_))=>{let _=publish_status(&status_backend).await;}
                    _=>{}
                },
                _ = tick.tick() => {
                    let _ = publish_status(&status_backend).await;
                }
            }
        }
    });
    let outcome=if daemon {
        println!("Operator {}\nRelay {}",backend.snapshot().pubkey,backend.snapshot().relay_url);
        shutdown_signal().await.map(|_| false)
    }else{
        tui::run(&backend, recovery, cfg, file).await
    };
    status_task.abort();
    let _ = status_task.await;
    backend.shutdown().await?;
    let _ = fs::remove_file(status_path()?);
    if outcome? {
        drop(lock);
        drop(backend);
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            let error = std::process::Command::new(std::env::current_exe()?)
                .args(std::env::args_os().skip(1)).env("NPN_AFTER_UPDATE", "1").exec();
            return Err(error).context("Settings saved. Run npn start to apply them");
        }
        #[cfg(windows)]
        std::process::exit(RELOAD_WORKER);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use npn_core::OwnerAuthError;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct MockAuth(Result<(), OwnerAuthError>);
    impl OwnerAuthorizer for MockAuth {
        fn authorize(&self, _reason: &str) -> Result<(), OwnerAuthError> {
            self.0.clone()
        }
    }

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(label: &str) -> Self {
            static COUNTER: AtomicUsize = AtomicUsize::new(0);
            let dir = std::env::temp_dir().join(format!(
                "npn-cli-test-{}-{}-{}",
                label,
                std::process::id(),
                COUNTER.fetch_add(1, Ordering::SeqCst)
            ));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
        fn path(&self) -> &Path {
            &self.0
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn cli_backup_with_auth_approved_restores_exact_address_for_both_wallet_types() {
        let dir = TempDir::new("approved");
        let mnemonic_wallet = OperatorWallet::generate_new().unwrap();
        let raw_wallet =
            OperatorWallet::from_base58_secret(&mnemonic_wallet.secret_key_b58()).unwrap();

        let p1 = dir.path().join("mnemonic.npn-wallet");
        backup_with_auth(|| Ok(mnemonic_wallet.clone()), &p1, &MockAuth(Ok(())), |_| {
            Ok(Zeroizing::new("passphrase-1234".into()))
        })
        .unwrap();
        let r1 = OperatorWallet::restore_encrypted_backup_file(&p1, "passphrase-1234").unwrap();
        assert_eq!(r1.pubkey(), mnemonic_wallet.pubkey());
        assert_eq!(r1.mnemonic_phrase(), mnemonic_wallet.mnemonic_phrase());

        let p2 = dir.path().join("raw.npn-wallet");
        backup_with_auth(|| Ok(raw_wallet.clone()), &p2, &MockAuth(Ok(())), |_| {
            Ok(Zeroizing::new("passphrase-5678".into()))
        })
        .unwrap();
        let r2 = OperatorWallet::restore_encrypted_backup_file(&p2, "passphrase-5678").unwrap();
        assert_eq!(r2.pubkey(), raw_wallet.pubkey());
        assert!(r2.mnemonic_phrase().is_none());
    }

    #[test]
    fn cli_backup_with_auth_cancelled_or_unavailable_aborts_before_prompt_and_writes_no_file() {
        let dir = TempDir::new("denied");
        let prompt_calls = AtomicUsize::new(0);

        let p_cancel = dir.path().join("cancel.npn-wallet");
        let err = backup_with_auth(
            || panic!("denied export must not open the wallet"),
            &p_cancel,
            &MockAuth(Err(OwnerAuthError::Cancelled)),
            |_| {
                prompt_calls.fetch_add(1, Ordering::SeqCst);
                Ok(Zeroizing::new("passphrase-1234".into()))
            },
        )
        .unwrap_err();
        assert!(err.to_string().contains("cancelled"));
        assert_eq!(prompt_calls.load(Ordering::SeqCst), 0);
        assert!(!p_cancel.exists());

        let p_unavail = dir.path().join("unavail.npn-wallet");
        let err = backup_with_auth(
            || panic!("unavailable auth must not open the wallet"),
            &p_unavail,
            &MockAuth(Err(OwnerAuthError::Unavailable("No Touch ID".into()))),
            |_| {
                prompt_calls.fetch_add(1, Ordering::SeqCst);
                Ok(Zeroizing::new("passphrase-1234".into()))
            },
        )
        .unwrap_err();
        assert!(err.to_string().contains("unavailable"));
        assert_eq!(prompt_calls.load(Ordering::SeqCst), 0);
        assert!(!p_unavail.exists());
    }
}
