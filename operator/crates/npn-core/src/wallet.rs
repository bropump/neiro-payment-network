use crate::{
    config::{data_dir, write_secure_file},
    owner_auth::{OwnerAuthError, OwnerAuthorizer},
};
use aes_gcm::{
    aead::{Aead, KeyInit},
    Aes256Gcm, Nonce,
};
use anyhow::{anyhow, bail, ensure, Context, Result};
use argon2::{Algorithm, Argon2, Params, Version};
use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use bip39::{Language, Mnemonic};
use hmac::{Hmac, Mac};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha2::Sha512;
use solana_sdk::{
    pubkey::Pubkey,
    signature::{keypair_from_seed, Keypair, Signer},
};
use std::{fmt, fs, path::Path, sync::Arc};
use zeroize::{Zeroize, Zeroizing};

type HmacSha512 = Hmac<Sha512>;

const KEYRING_SERVICE: &str = "app.neiropay.npn-operator.wallet";
const KEYRING_ACCOUNT: &str = "operator-keypair-v1";
#[cfg(target_os = "macos")]
const LEGACY_MAC_KEYCHAIN_SERVICE: &str = "app.neiropay.kora.mac.v1";
#[cfg(target_os = "macos")]
const LEGACY_MAC_KEYCHAIN_ACCOUNT: &str = "operator-ed25519";

/// Minimum passphrase length for newly created encrypted wallet backups and node keys.
/// Existing backups encrypted under the legacy 8-character minimum still restore cleanly.
pub const MIN_BACKUP_PASSPHRASE_LEN: usize = 12;

/// Standard Solana derivation path compatible with Phantom, Solflare, and Solana CLI:
/// `m/44'/501'/0'/0'`
pub const SOLANA_DERIVATION_PATH: &[u32] = &[44, 501, 0, 0];

/// Operator wallet holding the Ed25519 Solana keypair and optional BIP-39 mnemonic.
/// Custom `Debug` implementation strictly redacts secret material.
#[derive(Clone)]
pub struct OperatorWallet {
    keypair: Arc<Keypair>,
    mnemonic: Option<Arc<Zeroizing<String>>>,
}

impl fmt::Debug for OperatorWallet {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OperatorWallet")
            .field("pubkey", &self.pubkey().to_string())
            .field("has_mnemonic", &self.mnemonic.is_some())
            .finish()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EncryptedWalletBackup {
    pub version: u32,
    pub pubkey: String,
    pub kdf: String,
    pub salt_b64: String,
    pub nonce_b64: String,
    pub ciphertext_b64: String,
}

#[derive(Serialize, Deserialize)]
struct BackupPlaintext {
    secret_key_b58: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    mnemonic: Option<String>,
}

impl Drop for BackupPlaintext {
    fn drop(&mut self) {
        self.secret_key_b58.zeroize();
        if let Some(m) = self.mnemonic.as_mut() {
            m.zeroize();
        }
    }
}

/// Derive a 32-byte Ed25519 private seed via SLIP-0010 hardened derivation (`m/44'/501'/0'/0'`).
pub fn slip0010_derive_ed25519(seed: &[u8], path: &[u32]) -> Result<Zeroizing<[u8; 32]>> {
    let mut mac = <HmacSha512 as Mac>::new_from_slice(b"ed25519 seed")
        .map_err(|_| anyhow!("HMAC initialization failed"))?;
    mac.update(seed);
    let mut digest = Zeroizing::new(mac.finalize().into_bytes());

    let mut key = Zeroizing::new([0u8; 32]);
    let mut chain_code = Zeroizing::new([0u8; 32]);
    key.copy_from_slice(&digest[..32]);
    chain_code.copy_from_slice(&digest[32..64]);

    for &index in path {
        let hardened = index | 0x8000_0000;
        let mut data = Zeroizing::new([0u8; 37]);
        data[0] = 0x00;
        data[1..33].copy_from_slice(&*key);
        data[33..37].copy_from_slice(&hardened.to_be_bytes());

        let mut child_mac = <HmacSha512 as Mac>::new_from_slice(&*chain_code)
            .map_err(|_| anyhow!("HMAC child initialization failed"))?;
        child_mac.update(&*data);
        digest = Zeroizing::new(child_mac.finalize().into_bytes());
        key.copy_from_slice(&digest[..32]);
        chain_code.copy_from_slice(&digest[32..64]);
    }

    Ok(key)
}

impl OperatorWallet {
    /// Generate a brand new operator wallet backed by a 12-word BIP-39 mnemonic
    /// derived at Solana's standard path `m/44'/501'/0'/0'` (Phantom/Solflare compatible).
    pub fn generate_new() -> Result<Self> {
        let mut entropy = Zeroizing::new([0u8; 16]); // 128 bits = 12 words
        rand::thread_rng().fill_bytes(&mut *entropy);
        let mnemonic = Mnemonic::from_entropy_in(Language::English, &*entropy)
            .context("Failed to generate BIP-39 mnemonic")?;
        Self::from_mnemonic(&mnemonic.to_string())
    }

    /// Restore a wallet from a 12-word or 24-word BIP-39 mnemonic at `m/44'/501'/0'/0'`.
    pub fn from_mnemonic(phrase: &str) -> Result<Self> {
        let normalized: String = phrase
            .split_whitespace()
            .map(|w| w.to_ascii_lowercase())
            .collect::<Vec<_>>()
            .join(" ");
        let mnemonic = Mnemonic::parse_in_normalized(Language::English, &normalized)
            .map_err(|_| anyhow!("Invalid BIP-39 mnemonic phrase (expected 12 or 24 valid words)"))?;
        let seed = Zeroizing::new(mnemonic.to_seed(""));
        let derived = slip0010_derive_ed25519(&*seed, SOLANA_DERIVATION_PATH)?;
        let kp = keypair_from_seed(&*derived)
            .map_err(|e| anyhow!("Failed to derive Solana keypair: {e}"))?;
        Ok(Self {
            keypair: Arc::new(kp),
            mnemonic: Some(Arc::new(Zeroizing::new(normalized))),
        })
    }

    /// Import a wallet from a Base58-encoded Solana private key (64-byte keypair or 32-byte seed)
    /// OR a JSON byte array (Solana CLI `id.json` format).
    pub fn from_base58_secret(raw: &str) -> Result<Self> {
        let trimmed = raw.trim();
        let bytes = Zeroizing::new(if trimmed.starts_with('[') {
            serde_json::from_str::<Vec<u8>>(trimmed)
                .context("Invalid Solana JSON keypair array")?
        } else {
            bs58::decode(trimmed)
                .into_vec()
                .context("Invalid Base58 secret key")?
        });
        Self::from_key_bytes(&bytes)
    }

    /// Construct from raw 64-byte Solana keypair or 32-byte Ed25519 seed.
    pub fn from_key_bytes(bytes: &[u8]) -> Result<Self> {
        let kp = match bytes.len() {
            64 => Keypair::try_from(bytes)
                .map_err(|_| anyhow!("Invalid 64-byte Solana keypair"))?,
            32 => keypair_from_seed(bytes)
                .map_err(|e| anyhow!("Invalid 32-byte Ed25519 seed: {e}"))?,
            n => bail!("Expected 64-byte keypair or 32-byte seed, got {n} bytes"),
        };
        Ok(Self {
            keypair: Arc::new(kp),
            mnemonic: None,
        })
    }

    pub fn from_keypair(keypair: Keypair) -> Self {
        Self {
            keypair: Arc::new(keypair),
            mnemonic: None,
        }
    }

    pub fn pubkey(&self) -> Pubkey {
        self.keypair.pubkey()
    }

    pub fn keypair(&self) -> Arc<Keypair> {
        self.keypair.clone()
    }

    /// Returns a signing-only clone with any recovery phrase stripped so the
    /// background Kora engine never holds recovery words in memory.
    #[cfg(test)]
    pub fn signing_only(&self) -> Self {
        Self {
            keypair: self.keypair.clone(),
            mnemonic: None,
        }
    }

    pub fn has_mnemonic(&self) -> bool {
        self.mnemonic.is_some()
    }

    /// Returns the BIP-39 mnemonic phrase if this wallet was generated/restored from one.
    pub fn mnemonic_phrase(&self) -> Option<&str> {
        self.mnemonic.as_deref().map(|z| z.as_str())
    }

    /// Reveal the BIP-39 recovery phrase ONLY after fresh native OS owner authorization.
    pub fn reveal_mnemonic_with_auth(
        &self,
        auth: &dyn OwnerAuthorizer,
        reason: &str,
    ) -> Result<Option<Zeroizing<String>>, OwnerAuthError> {
        auth.authorize(reason)?;
        Ok(self
            .mnemonic
            .as_deref()
            .map(|phrase| Zeroizing::new(phrase.as_str().to_string())))
    }

    /// Export and save an encrypted `.npn-wallet` backup ONLY after fresh OS owner authorization.
    pub fn save_encrypted_backup_with_auth(
        &self,
        path: &Path,
        passphrase: &str,
        auth: &dyn OwnerAuthorizer,
        reason: &str,
    ) -> Result<()> {
        auth.authorize(reason)?;
        self.save_encrypted_backup_file(path, passphrase)
    }

    /// Export 64-byte Solana keypair as Base58 (zeroized wrapper).
    pub fn secret_key_b58(&self) -> Zeroizing<String> {
        let raw = Zeroizing::new(self.keypair.to_bytes());
        Zeroizing::new(bs58::encode(&*raw).into_string())
    }

    /// Encrypt wallet (secret key + optional mnemonic) into `.npn-wallet` JSON using Argon2id + AES-256-GCM.
    pub fn export_encrypted_backup(&self, passphrase: &str) -> Result<EncryptedWalletBackup> {
        ensure!(
            passphrase.len() >= MIN_BACKUP_PASSPHRASE_LEN,
            "Backup passphrase must be at least {MIN_BACKUP_PASSPHRASE_LEN} characters"
        );
        let mut salt = [0u8; 16];
        let mut nonce_bytes = [0u8; 12];
        rand::thread_rng().fill_bytes(&mut salt);
        rand::thread_rng().fill_bytes(&mut nonce_bytes);

        let key = derive_argon2id_key(passphrase.as_bytes(), &salt)?;
        let cipher = Aes256Gcm::new_from_slice(&*key)
            .map_err(|_| anyhow!("AES-256-GCM key initialization failed"))?;

        let plaintext = BackupPlaintext {
            secret_key_b58: self.secret_key_b58().to_string(),
            mnemonic: self.mnemonic_phrase().map(ToOwned::to_owned),
        };
        let plain_bytes = Zeroizing::new(serde_json::to_vec(&plaintext)?);
        let ciphertext = cipher
            .encrypt(Nonce::from_slice(&nonce_bytes), plain_bytes.as_slice())
            .map_err(|_| anyhow!("Wallet backup encryption failed"))?;

        Ok(EncryptedWalletBackup {
            version: 1,
            pubkey: self.pubkey().to_string(),
            kdf: "argon2id".to_string(),
            salt_b64: B64.encode(salt),
            nonce_b64: B64.encode(nonce_bytes),
            ciphertext_b64: B64.encode(ciphertext),
        })
    }

    pub fn save_encrypted_backup_file(&self, path: &Path, passphrase: &str) -> Result<()> {
        let backup = self.export_encrypted_backup(passphrase)?;
        let json = serde_json::to_vec_pretty(&backup)?;
        let parent = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
        let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
        std::io::Write::write_all(&mut tmp, &json)?;
        tmp.as_file().sync_all()?;
        tmp.persist_noclobber(path).context("Cannot save backup; choose a new file name")?;
        Ok(())
    }

    /// Decrypt and restore a wallet from an `.npn-wallet` backup payload + passphrase.
    pub fn restore_encrypted_backup(
        backup: &EncryptedWalletBackup,
        passphrase: &str,
    ) -> Result<Self> {
        ensure!(
            backup.version == 1,
            "Unsupported .npn-wallet version: {}",
            backup.version
        );
        ensure!(
            backup.kdf == "argon2id",
            "Unsupported .npn-wallet KDF: {}",
            backup.kdf
        );
        let salt = B64
            .decode(&backup.salt_b64)
            .context("Invalid salt in .npn-wallet")?;
        let nonce_bytes = B64
            .decode(&backup.nonce_b64)
            .context("Invalid nonce in .npn-wallet")?;
        ensure!(nonce_bytes.len() == 12, "Invalid AES-GCM nonce length");
        let ciphertext = B64
            .decode(&backup.ciphertext_b64)
            .context("Invalid ciphertext in .npn-wallet")?;

        let key = derive_argon2id_key(passphrase.as_bytes(), &salt)?;
        let cipher = Aes256Gcm::new_from_slice(&*key)
            .map_err(|_| anyhow!("AES-256-GCM key initialization failed"))?;
        let plain_bytes = Zeroizing::new(
            cipher
                .decrypt(Nonce::from_slice(&nonce_bytes), ciphertext.as_slice())
                .map_err(|_| anyhow!("Wrong passphrase or corrupted .npn-wallet backup"))?,
        );
        let plaintext: BackupPlaintext = serde_json::from_slice(&plain_bytes)
            .context("Corrupted .npn-wallet plaintext payload")?;

        let mut wallet = Self::from_base58_secret(&plaintext.secret_key_b58)?;
        if let Some(ref phrase) = plaintext.mnemonic {
            wallet.mnemonic = Some(Arc::new(Zeroizing::new(phrase.clone())));
        }
        ensure!(
            wallet.pubkey().to_string() == backup.pubkey,
            "Restored pubkey does not match .npn-wallet metadata"
        );
        Ok(wallet)
    }

    pub fn restore_encrypted_backup_file(path: &Path, passphrase: &str) -> Result<Self> {
        let bytes = fs::read(path)
            .with_context(|| format!("Failed to read backup file {}", path.display()))?;
        let backup: EncryptedWalletBackup = serde_json::from_slice(&bytes)
            .context("Invalid .npn-wallet JSON file")?;
        Self::restore_encrypted_backup(&backup, passphrase)
    }

    /// Store the active identity under an exclusive lock. Updating this application
    /// must never silently replace an existing operator.
    pub fn save_active(&self) -> Result<()> {
        use fs2::FileExt;
        let dir = data_dir()?;
        crate::config::ensure_secure_dir(&dir)?;
        let lock = fs::OpenOptions::new().create(true).truncate(false).read(true).write(true)
            .open(dir.join("wallet.lock"))?;
        lock.lock_exclusive()?;
        if let Some(old) = Self::load_active()? {
            ensure!(old.pubkey() == self.pubkey(), "An operator wallet already exists; refusing to replace it");
            return Ok(());
        }
        crate::wallet_directory::LocalWallets::read(&dir)?.add(&dir, self)
    }

    pub fn load_active() -> Result<Option<Self>> {
        let root = data_dir()?;
        let book = crate::wallet_directory::LocalWallets::read(&root)?;
        match book.current(&root)? {
            Some(address) => Ok(Some(book.open(&root, address)?)),
            None if root == crate::config::project_dirs()?.data_local_dir() || fallback_wallet_path()?.try_exists()? => Self::load_original(),
            None => Ok(None),
        }
    }

    fn named_entry(root: &Path, address: Pubkey) -> Result<keyring::Entry> {
        use sha2::{Digest, Sha256};
        let profile = Sha256::digest(root.canonicalize()?.as_os_str().as_encoded_bytes());
        Ok(keyring::Entry::new(KEYRING_SERVICE, &format!("local-{profile:x}-{address}"))?)
    }

    pub(super) fn save_named(&self, root: &Path) -> Result<()> {
        let entry = Self::named_entry(root, self.pubkey())?;
        match entry.get_password() {
            Ok(raw) => {
                let saved = Self::parse_stored_payload(&Zeroizing::new(raw))?;
                ensure!(saved.pubkey() == self.pubkey(), "Stored wallet address mismatch");
                return Ok(());
            }
            Err(keyring::Error::NoEntry) => (),
            Err(e) => return Err(e).context("Unlock the operating system credential store"),
        }
        let payload = Zeroizing::new(serde_json::to_string(&BackupPlaintext {
            secret_key_b58: self.secret_key_b58().to_string(),
            mnemonic: self.mnemonic_phrase().map(ToOwned::to_owned),
        })?);
        entry.set_password(&payload).context("Could not save wallet in the operating system credential store")?;
        Self::load_named(root, self.pubkey())?;
        Ok(())
    }

    pub(super) fn load_named(root: &Path, address: Pubkey) -> Result<Self> {
        let raw = Zeroizing::new(Self::named_entry(root, address)?.get_password()
            .context("Unlock the operating system credential store to open this wallet")?);
        let wallet = Self::parse_stored_payload(&raw)?;
        ensure!(wallet.pubkey() == address, "Stored wallet address mismatch");
        Ok(wallet)
    }

    pub(super) fn load_original() -> Result<Option<Self>> {
        let marker = data_dir()?.join("operator.address");
        let entry = keyring::Entry::new(KEYRING_SERVICE, KEYRING_ACCOUNT)?;
        let wallet = match entry.get_password() {
            Ok(raw) => Self::parse_stored_payload(&Zeroizing::new(raw))?,
            Err(keyring::Error::NoEntry) => {
                let legacy = fallback_wallet_path()?;
                if legacy.try_exists()? {
                    // Older preview builds could store a wallet here. Preserve the
                    // identity, and require a working keyring before using it again.
                    let raw = Zeroizing::new(fs::read_to_string(&legacy)?);
                    let wallet = Self::parse_stored_payload(&raw)?;
                    if marker.try_exists()? {
                        ensure!(fs::read_to_string(&marker)? == wallet.pubkey().to_string(), "Saved wallet address mismatch");
                    }
                    entry.set_password(&raw).context("Unlock keyring to migrate the legacy wallet")?;
                    let check = Zeroizing::new(entry.get_password()?);
                    ensure!(Self::parse_stored_payload(&check)?.pubkey() == wallet.pubkey(), "Wallet migration verification failed");
                    write_secure_file(&marker, wallet.pubkey().to_string().as_bytes())?;
                    fs::remove_file(legacy)?;
                    wallet
                } else {
                    ensure!(!marker.try_exists()?, "Existing operator key is unavailable. Unlock the keyring or recover the original wallet.");
                    return Ok(None);
                }
            }
            Err(err) => return Err(err).context("Unlock the operating system keyring to access the operator wallet"),
        };
        if marker.try_exists()? {
            ensure!(fs::read_to_string(&marker)? == wallet.pubkey().to_string(), "Stored operator identity mismatch");
        } else {
            write_secure_file(&marker, wallet.pubkey().to_string().as_bytes())?;
        }
        Ok(Some(wallet))
    }

    fn parse_stored_payload(raw: &str) -> Result<Self> {
        if raw.trim_start().starts_with('{') {
            let p: BackupPlaintext = serde_json::from_str(raw)?;
            let mut wallet = Self::from_base58_secret(&p.secret_key_b58)?;
            if let Some(ref m) = p.mnemonic {
                wallet.mnemonic = Some(Arc::new(Zeroizing::new(m.clone())));
            }
            Ok(wallet)
        } else {
            Self::from_base58_secret(raw)
        }
    }
}

fn fallback_wallet_path() -> Result<std::path::PathBuf> {
    Ok(data_dir()?.join("wallet.key"))
}

fn derive_argon2id_key(passphrase: &[u8], salt: &[u8]) -> Result<Zeroizing<[u8; 32]>> {
    // OWASP-aligned interactive Argon2id params: 64 MiB memory, 3 iterations, 1 lane.
    let params = Params::new(65_536, 3, 1, Some(32))
        .map_err(|e| anyhow!("Argon2id parameter error: {e}"))?;
    let argon2 = Argon2::new(Algorithm::Argon2id, Version::V0x13, params);
    let mut key = Zeroizing::new([0u8; 32]);
    argon2
        .hash_password_into(passphrase, salt, &mut *key)
        .map_err(|e| anyhow!("Argon2id key derivation failed: {e}"))?;
    Ok(key)
}

/// On macOS, detect if the existing `NPN Kora.app` has a saved operator wallet in Keychain
/// (read-only; NEVER mutates or breaks `/Applications/NPN Kora.app`).
#[cfg(target_os = "macos")]
pub fn import_macos_legacy_operator() -> Result<Option<OperatorWallet>> {
    match security_framework::passwords::get_generic_password(
        LEGACY_MAC_KEYCHAIN_SERVICE,
        LEGACY_MAC_KEYCHAIN_ACCOUNT,
    ) {
        Ok(raw) => {
            let raw = Zeroizing::new(raw);
            Ok(Some(OperatorWallet::from_key_bytes(&raw)?))
        }
        Err(e) if e.code() == -25300 => Ok(None),
        Err(e) => Err(anyhow!(
            "Could not read existing macOS NPN Kora Keychain wallet (status {})",
            e.code()
        )),
    }
}

#[cfg(not(target_os = "macos"))]
pub fn import_macos_legacy_operator() -> Result<Option<OperatorWallet>> {
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bip39_solana_standard_derivation_vector() {
        // Official SLIP-0010 Ed25519 Test Vector 1:
        // seed = 000102030405060708090a0b0c0d0e0f, path = m/0'
        // expected private key = 68e0fe46dfb67e368c75379acec591dad19df3cde26e63b93a8e704f1dade7a3
        let seed: [u8; 16] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15];
        let derived = slip0010_derive_ed25519(&seed, &[0]).unwrap();
        let hex_key: String = derived.iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(
            hex_key,
            "68e0fe46dfb67e368c75379acec591dad19df3cde26e63b93a8e704f1dade7a3"
        );

        // Standard 12-word BIP-39 test mnemonic derived at Phantom/Solflare path m/44'/501'/0'/0'
        let phrase = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";
        let w1 = OperatorWallet::from_mnemonic(phrase).unwrap();
        let w2 = OperatorWallet::from_mnemonic(&format!("  ABANDON  {}  ", &phrase[8..])).unwrap();
        assert_eq!(w1.pubkey(), w2.pubkey());
        // Verified Phantom/Solflare m/44'/501'/0'/0' address for "abandon ... about":
        assert_eq!(
            w1.pubkey().to_string(),
            "HAgk14JpMQLgt6rVgv7cBQFJWFto5Dqxi472uT3DKpqk"
        );
    }

    #[test]
    fn generated_12_word_mnemonic_round_trips() {
        let w = OperatorWallet::generate_new().unwrap();
        let phrase = w.mnemonic_phrase().expect("new wallet has mnemonic");
        assert_eq!(phrase.split_whitespace().count(), 12);
        let restored = OperatorWallet::from_mnemonic(phrase).unwrap();
        assert_eq!(w.pubkey(), restored.pubkey());
    }

    #[test]
    fn base58_import_round_trip_and_redacted_debug() {
        let w = OperatorWallet::generate_new().unwrap();
        let b58 = w.secret_key_b58();
        let imported = OperatorWallet::from_base58_secret(&b58).unwrap();
        assert_eq!(w.pubkey(), imported.pubkey());
        assert!(imported.mnemonic_phrase().is_none());

        let dbg = format!("{w:?}");
        assert!(dbg.contains(&w.pubkey().to_string()));
        assert!(!dbg.contains(b58.as_str()));
        assert!(!dbg.contains(w.mnemonic_phrase().unwrap()));
    }

    #[test]
    fn encrypted_npn_wallet_backup_restore_and_wrong_passphrase() {
        let w = OperatorWallet::generate_new().unwrap();
        assert!(
            w.export_encrypted_backup("short12345").is_err(),
            "new backups must reject passphrases shorter than 12 characters"
        );
        let backup = w.export_encrypted_backup("correct horse battery staple").unwrap();
        assert_eq!(backup.version, 1);
        assert_eq!(backup.kdf, "argon2id");
        assert_eq!(backup.pubkey, w.pubkey().to_string());

        let restored =
            OperatorWallet::restore_encrypted_backup(&backup, "correct horse battery staple")
                .unwrap();
        assert_eq!(restored.pubkey(), w.pubkey());
        assert_eq!(restored.mnemonic_phrase(), w.mnemonic_phrase());

        let wrong = OperatorWallet::restore_encrypted_backup(&backup, "wrong passphrase!");
        assert!(wrong.is_err(), "wrong passphrase must fail decryption");

        // Also test file persistence for raw Base58 imported key (mnemonic: None)
        let raw_only = OperatorWallet::from_base58_secret(&w.secret_key_b58()).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("backup.npn-wallet");
        raw_only
            .save_encrypted_backup_file(&path, "super-secure-pass")
            .unwrap();
        let restored_file =
            OperatorWallet::restore_encrypted_backup_file(&path, "super-secure-pass").unwrap();
        assert_eq!(restored_file.pubkey(), raw_only.pubkey());
        assert!(restored_file.mnemonic_phrase().is_none());
    }

    struct MockAuth(Result<(), OwnerAuthError>);
    impl OwnerAuthorizer for MockAuth {
        fn authorize(&self, _reason: &str) -> Result<(), OwnerAuthError> {
            self.0.clone()
        }
    }

    #[test]
    fn signing_only_strips_mnemonic_but_preserves_signing() {
        let w = OperatorWallet::generate_new().unwrap();
        assert!(w.has_mnemonic());
        let engine_wallet = w.signing_only();
        assert!(!engine_wallet.has_mnemonic());
        assert!(engine_wallet.mnemonic_phrase().is_none());
        assert_eq!(engine_wallet.pubkey(), w.pubkey());
        let msg = b"kora-auto-sign-check";
        let sig = engine_wallet.keypair().sign_message(msg);
        assert!(sig.verify(w.pubkey().as_ref(), msg));
    }

    #[test]
    fn gated_reveal_and_backup_enforce_owner_auth_for_mnemonic_and_raw_wallets() {
        let mnemonic_wallet = OperatorWallet::generate_new().unwrap();
        let raw_wallet = OperatorWallet::from_base58_secret(&mnemonic_wallet.secret_key_b58()).unwrap();

        let ok_auth = MockAuth(Ok(()));
        let cancel_auth = MockAuth(Err(OwnerAuthError::Cancelled));
        let unavail_auth = MockAuth(Err(OwnerAuthError::Unavailable("No biometry".into())));

        // 1. Approved auth reveals 12 words for mnemonic wallet and None for raw wallet
        let revealed = mnemonic_wallet
            .reveal_mnemonic_with_auth(&ok_auth, "Reveal test")
            .unwrap()
            .expect("mnemonic revealed");
        assert_eq!(revealed.as_str(), mnemonic_wallet.mnemonic_phrase().unwrap());
        assert!(raw_wallet
            .reveal_mnemonic_with_auth(&ok_auth, "Reveal test")
            .unwrap()
            .is_none());

        // 2. Cancelled & unavailable auth keep words hidden
        assert_eq!(
            mnemonic_wallet.reveal_mnemonic_with_auth(&cancel_auth, "Reveal test"),
            Err(OwnerAuthError::Cancelled)
        );
        assert!(matches!(
            mnemonic_wallet.reveal_mnemonic_with_auth(&unavail_auth, "Reveal test"),
            Err(OwnerAuthError::Unavailable(_))
        ));

        // 3. Approved backup writes & restores exact pubkey for BOTH 12-word and raw-key wallets
        let dir = tempfile::tempdir().unwrap();
        let p_mnemonic = dir.path().join("mnemonic.npn-wallet");
        let p_raw = dir.path().join("raw.npn-wallet");
        mnemonic_wallet
            .save_encrypted_backup_with_auth(&p_mnemonic, "passphrase-1234", &ok_auth, "Backup")
            .unwrap();
        raw_wallet
            .save_encrypted_backup_with_auth(&p_raw, "passphrase-1234", &ok_auth, "Backup")
            .unwrap();

        let r_mnemonic =
            OperatorWallet::restore_encrypted_backup_file(&p_mnemonic, "passphrase-1234").unwrap();
        assert_eq!(r_mnemonic.pubkey(), mnemonic_wallet.pubkey());
        assert_eq!(r_mnemonic.mnemonic_phrase(), mnemonic_wallet.mnemonic_phrase());

        let r_raw =
            OperatorWallet::restore_encrypted_backup_file(&p_raw, "passphrase-1234").unwrap();
        assert_eq!(r_raw.pubkey(), raw_wallet.pubkey());
        assert!(r_raw.mnemonic_phrase().is_none());

        // 4. Cancelled & unavailable backup write ZERO files
        let p_cancel = dir.path().join("cancelled.npn-wallet");
        let p_unavail = dir.path().join("unavailable.npn-wallet");
        assert!(mnemonic_wallet
            .save_encrypted_backup_with_auth(&p_cancel, "passphrase-1234", &cancel_auth, "Backup")
            .is_err());
        assert!(!p_cancel.exists(), "cancelled backup must not write file");

        assert!(raw_wallet
            .save_encrypted_backup_with_auth(&p_unavail, "passphrase-1234", &unavail_auth, "Backup")
            .is_err());
        assert!(!p_unavail.exists(), "unavailable backup must not write file");
    }
}
