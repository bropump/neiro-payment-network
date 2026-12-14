//! Public references only. The original installation keeps its existing Keychain entry.
use crate::{config::ensure_secure_dir, wallet::OperatorWallet};
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use solana_sdk::pubkey::Pubkey;
use std::{
    fs,
    io::{ErrorKind, Write},
    path::Path,
};

#[derive(Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct LocalWallets {
    addresses: Vec<Pubkey>,
    selected: Option<Pubkey>,
}

fn read_optional(path: &Path) -> Result<Option<Vec<u8>>> {
    match fs::read(path) {
        Ok(data) => Ok(Some(data)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

pub fn original(root: &Path) -> Result<Option<Pubkey>> {
    read_optional(&root.join("operator.address"))?
        .map(|bytes| Ok(std::str::from_utf8(&bytes)?.trim().parse()?))
        .transpose()
}

impl LocalWallets {
    pub fn read(root: &Path) -> Result<Self> {
        let Some(bytes) = read_optional(&root.join("local-wallets.json"))? else {
            return Ok(Self::default());
        };
        let dir: Self =
            serde_json::from_slice(&bytes).context("Cannot read the local wallet directory")?;
        if let Some(active) = dir.selected {
            ensure!(
                dir.addresses.contains(&active),
                "Selected wallet is missing from the directory"
            );
        }
        Ok(dir)
    }

    pub fn addresses(&self, root: &Path) -> Result<Vec<Pubkey>> {
        let mut list: Vec<_> = original(root)?.into_iter().collect();
        list.extend(self.addresses.iter().copied());
        Ok(list)
    }

    pub fn current(&self, root: &Path) -> Result<Option<Pubkey>> {
        Ok(self.selected.or(original(root)?))
    }

    pub fn open(&self, root: &Path, address: Pubkey) -> Result<OperatorWallet> {
        if self.addresses.contains(&address) {
            OperatorWallet::load_named(root, address)
        } else {
            ensure!(original(root)? == Some(address), "Unknown local wallet");
            let wallet = OperatorWallet::load_original()?.context("Original wallet unavailable")?;
            ensure!(wallet.pubkey() == address, "Wallet address mismatch");
            Ok(wallet)
        }
    }

    // Mutations are serialized by the operator's run lock (including CLI commands).
    pub fn add(&mut self, root: &Path, wallet: &OperatorWallet) -> Result<()> {
        ensure_secure_dir(root)?;
        let address = wallet.pubkey();
        if self.addresses(root)?.contains(&address) {
            self.open(root, address)?;
            return Ok(());
        }
        wallet.save_named(root)?;
        let first = self.current(root)?.is_none();
        self.addresses.push(address);
        if first {
            self.selected = Some(address);
        }
        self.persist(root)
    }

    pub fn select(&mut self, root: &Path, address: Pubkey) -> Result<()> {
        self.open(root, address)?;
        self.selected = self.addresses.contains(&address).then_some(address);
        self.persist(root)
    }

    fn persist(&self, root: &Path) -> Result<()> {
        ensure_secure_dir(root)?;
        let mut file = tempfile::NamedTempFile::new_in(root)?;
        file.write_all(&serde_json::to_vec(self)?)?;
        file.as_file().sync_all()?;
        file.persist(root.join("local-wallets.json"))?;
        Ok(())
    }
}

pub fn backup_status(root: &Path, address: Pubkey, legacy_status: bool) -> Result<bool> {
    match read_optional(&root.join(format!("wallet-backup-{address}")))? {
        Some(value) => Ok(value == b"yes"),
        None => Ok(legacy_status && original(root)? == Some(address)),
    }
}

pub fn record_backup(root: &Path, address: Pubkey, backed_up: bool) -> Result<()> {
    crate::config::write_secure_file(
        &root.join(format!("wallet-backup-{address}")),
        if backed_up { b"yes" } else { b"no" },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn original_stays_discoverable_and_backup_status_is_per_address() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path();
        let a = Pubkey::new_unique();
        let b = Pubkey::new_unique();
        fs::write(root.join("operator.address"), a.to_string()).unwrap();
        let mut book = LocalWallets::read(root).unwrap();
        assert_eq!(book.current(root).unwrap(), Some(a));
        book.addresses.push(b);
        book.selected = Some(b);
        book.persist(root).unwrap();
        let book = LocalWallets::read(root).unwrap();
        assert_eq!(book.current(root).unwrap(), Some(b));
        assert_eq!(book.addresses(root).unwrap(), vec![a, b]);
        assert!(backup_status(root, a, true).unwrap());
        assert!(!backup_status(root, b, true).unwrap());
        record_backup(root, b, true).unwrap();
        assert!(backup_status(root, b, false).unwrap());
    }
}
