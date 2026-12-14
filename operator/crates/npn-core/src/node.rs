//! Per-installation relay identity. Wallet import/export never accesses this store.
use crate::{
    config::{ensure_secure_dir, write_secure_file},
    OperatorWallet,
};
use anyhow::{anyhow, ensure, Context, Result};
use fs2::FileExt;
use sha2::{Digest, Sha256};
use solana_sdk::{
    pubkey::Pubkey,
    signature::{Keypair, Signer},
};
use std::{fs, path::Path, sync::Arc};
use zeroize::Zeroizing;

const MARKER: &str = "node.address";
pub const ENCRYPTED_NODE: &str = "installation-key.encrypted";

pub fn public_id(root: &Path) -> Result<Option<Pubkey>> {
    match fs::read_to_string(root.join(MARKER)) {
        Ok(value) => Ok(Some(
            value
                .trim()
                .parse()
                .context("Invalid saved installation identity")?,
        )),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

pub fn load_or_create(root: &Path, passphrase: Option<&str>) -> Result<Arc<Keypair>> {
    ensure_secure_dir(root)?;
    let lock = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(root.join("node.lock"))?;
    lock.lock_exclusive()?;
    let expected = public_id(root)?;
    let encrypted = root.join(ENCRYPTED_NODE);
    let account = format!(
        "{:x}",
        Sha256::digest(root.canonicalize()?.as_os_str().as_encoded_bytes())
    );
    let needs_existing = || {
        anyhow!("Saved installation key is missing or locked. Restore its original store to keep this node’s URL.")
    };
    let key = if encrypted.try_exists()? {
        let pass =
            passphrase.context("Unlock the installation key with its separate passphrase")?;
        OperatorWallet::restore_encrypted_backup_file(&encrypted, pass)?.keypair()
    } else if let Some(pass) = passphrase {
        ensure!(
            expected.is_none(),
            "This node uses the OS keyring or its encrypted key is missing"
        );
        let key = Keypair::new();
        let secret = Zeroizing::new(key.to_base58_string());
        OperatorWallet::from_base58_secret(&secret)?
            .save_encrypted_backup_file(&encrypted, pass)?;
        Arc::new(key)
    } else {
        let entry = keyring::Entry::new("NPN Operator installation key", &account)?;
        match entry.get_secret() {
            Ok(raw) => Arc::new(
                Keypair::try_from(Zeroizing::new(raw).as_slice())
                    .context("Damaged installation key in OS keyring")?,
            ),
            Err(keyring::Error::NoEntry) if expected.is_none() => {
                let key = Keypair::new();
                entry.set_secret(Zeroizing::new(key.to_bytes()).as_slice())
                    .context("Unlock the OS keyring to create this node, or configure an encrypted installation key for your server")?;
                Arc::new(key)
            }
            Err(_) => return Err(needs_existing()),
        }
    };
    if let Some(id) = expected {
        ensure!(
            key.pubkey() == id,
            "Installation key does not match the saved node address"
        );
    } else {
        write_secure_file(&root.join(MARKER), key.pubkey().to_string().as_bytes())?;
    }
    Ok(key)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn encrypted_identity_persists_independently_and_fails_closed_if_missing() {
        let dir = tempfile::tempdir().unwrap();
        let password = "separate test node passphrase";
        let a = load_or_create(dir.path(), Some(password)).unwrap();
        assert_ne!(a.pubkey(), OperatorWallet::generate_new().unwrap().pubkey());
        assert_eq!(public_id(dir.path()).unwrap(), Some(a.pubkey()));
        assert!(load_or_create(dir.path(), Some("a different password")).is_err());
        assert_eq!(
            load_or_create(dir.path(), Some(password)).unwrap().pubkey(),
            a.pubkey()
        );
        fs::remove_file(dir.path().join(ENCRYPTED_NODE)).unwrap();
        assert!(load_or_create(dir.path(), Some(password)).is_err());
        assert_eq!(public_id(dir.path()).unwrap(), Some(a.pubkey()));
    }
}
