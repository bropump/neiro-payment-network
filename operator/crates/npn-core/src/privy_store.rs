//! Active and parked remote signer references. Public KMS version names never contain credentials.
use crate::{
    config::{ensure_secure_dir, write_secure_file},
    operator_signer::OperatorSigner,
};
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use solana_keychain::SolanaSigner;
use solana_sdk::pubkey::Pubkey;
use std::{fs, path::Path};
use zeroize::{ZeroizeOnDrop, Zeroizing};

const SAVED_GCP: &str = "saved-gcp-wallet.json";
const PARKED: &str = "saved-privy-wallet.json";
const MARKER: &str = "privy-wallet.json";
pub const FILE_ENV: &str = "NPN_PRIVY_CREDENTIALS_FILE";

#[derive(Serialize, Deserialize, ZeroizeOnDrop)]
#[serde(deny_unknown_fields)]
pub struct Credentials {
    pub app_id: String,
    pub app_secret: String,
    pub wallet_id: String,
    #[serde(default)]
    pub auth_key: String,
}

impl Credentials {
    pub async fn verify(&self) -> Result<Pubkey> {
        crate::privy::verify_signer(
            self.app_id.clone(),
            self.app_secret.clone(),
            self.wallet_id.clone(),
            self.auth_key.clone(),
        )
        .await
    }

    fn decode(bytes: &[u8]) -> Result<Self> {
        let c: Self = serde_json::from_slice(bytes).map_err(|_| anyhow::anyhow!("Invalid Privy credential JSON. Expected app_id, app_secret, wallet_id and optional auth_key."))?;
        ensure!(
            !c.app_id.is_empty() && !c.wallet_id.is_empty() && !c.app_secret.is_empty(),
            "A Privy credential field is empty"
        );
        Ok(c)
    }
}

#[derive(Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    Keyring,
    ServiceFile,
    GoogleCloud,
}

#[derive(Serialize, Deserialize)]
pub struct Selection {
    pub address: Pubkey,
    pub source: Source,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_version: Option<String>,
}

pub fn selected(root: &Path) -> Result<Option<Selection>> {
    read_selection(&root.join(MARKER))
}

fn read_selection(path: &Path) -> Result<Option<Selection>> {
    match fs::read(path) {
        Ok(data) => Ok(Some(serde_json::from_slice(&data).context(
            "Damaged remote wallet selection. Restore the public wallet selection before starting.",
        )?)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

pub fn saved(root: &Path) -> Result<Option<Selection>> {
    match selected(root)? {
        Some(active) if active.source != Source::GoogleCloud => Ok(Some(active)),
        _ => read_selection(&root.join(PARKED)),
    }
}

/// Disconnect from the running signer while retaining its credential for later use.
pub fn use_local(root: &Path) -> Result<()> {
    if let Some(active) = selected(root)? {
        let parked = if active.source == Source::GoogleCloud {
            SAVED_GCP
        } else {
            PARKED
        };
        ensure!(
            !root.join(parked).try_exists()?,
            "A saved wallet selection already exists"
        );
        fs::rename(root.join(MARKER), root.join(parked))?;
    }
    Ok(())
}

pub fn saved_gcp(root: &Path) -> Result<Option<Selection>> {
    match selected(root)? {
        Some(active) if active.source == Source::GoogleCloud => Ok(Some(active)),
        _ => read_selection(&root.join(SAVED_GCP)),
    }
}

pub fn activate_gcp(root: &Path, address: Pubkey, name: &str) -> Result<()> {
    ensure_secure_dir(root)?;
    crate::gcp::validate_name(name)?;
    ensure!(
        saved_gcp(root)?.is_none(),
        "Forget the existing Google Cloud connection first."
    );
    let record = Selection {
        address,
        source: Source::GoogleCloud,
        key_version: Some(name.into()),
    };
    write_secure_file(&root.join(SAVED_GCP), &serde_json::to_vec(&record)?)?;
    select_gcp(root, address)
}

pub fn forget_gcp(root: &Path) -> Result<()> {
    if saved_gcp(root)?.is_some() {
        let active = selected(root)?.is_some_and(|s| s.source == Source::GoogleCloud);
        fs::remove_file(root.join(if active { MARKER } else { SAVED_GCP }))?;
    }
    Ok(())
}

pub async fn verify_gcp(root: &Path) -> Result<Pubkey> {
    let choice = saved_gcp(root)?.context("Connect Google Cloud KMS first")?;
    ensure!(
        choice.source == Source::GoogleCloud,
        "Invalid Google Cloud selection"
    );
    signer(root, &choice).await?;
    Ok(choice.address)
}

fn switch_remote(root: &Path, target: &str) -> Result<()> {
    let previous = selected(root)?.map(|s| {
        if s.source == Source::GoogleCloud {
            SAVED_GCP
        } else {
            PARKED
        }
    });
    if previous == Some(target) {
        return Ok(());
    }
    use_local(root)?;
    if let Err(e) = fs::rename(root.join(target), root.join(MARKER)) {
        if let Some(old) = previous {
            fs::rename(root.join(old), root.join(MARKER))?;
        }
        return Err(e.into());
    }
    Ok(())
}

pub fn select_gcp(root: &Path, address: Pubkey) -> Result<()> {
    ensure!(
        saved_gcp(root)?.is_some_and(|s| s.source == Source::GoogleCloud && s.address == address),
        "Saved Google Cloud key changed"
    );
    switch_remote(root, SAVED_GCP)
}

pub async fn verify_saved(root: &Path) -> Result<Pubkey> {
    let choice = saved(root)?.context("Connect a Privy wallet first")?;
    signer(root, &choice).await?;
    Ok(choice.address)
}

pub fn select_verified(root: &Path, address: Pubkey) -> Result<()> {
    ensure!(
        saved(root)?.is_some_and(|s| s.address == address),
        "Saved Privy wallet changed"
    );
    switch_remote(root, PARKED)
}

pub async fn resume(root: &Path) -> Result<Pubkey> {
    let address = verify_saved(root).await?;
    select_verified(root, address)?;
    Ok(address)
}

fn entry(root: &Path, address: Pubkey) -> Result<keyring::Entry> {
    let install = Sha256::digest(root.canonicalize()?.as_os_str().as_encoded_bytes());
    Ok(keyring::Entry::new(
        "NPN Operator Privy credentials",
        &format!("{install:x}-{address}"),
    )?)
}

pub fn env_credentials() -> Result<Option<Credentials>> {
    if let Ok(raw) = std::env::var("NPN_PRIVY_CREDENTIALS_JSON") {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            return Credentials::decode(trimmed.as_bytes()).map(Some);
        }
    }
    let app_id = std::env::var("NPN_PRIVY_APP_ID").ok().map(|s| s.trim().to_owned()).filter(|s| !s.is_empty());
    let app_secret = std::env::var("NPN_PRIVY_APP_SECRET").ok().map(|s| s.trim().to_owned()).filter(|s| !s.is_empty());
    let wallet_id = std::env::var("NPN_PRIVY_WALLET_ID").ok().map(|s| s.trim().to_owned()).filter(|s| !s.is_empty());
    let auth_key = std::env::var("NPN_PRIVY_AUTH_KEY").ok().map(|s| s.trim().to_owned()).unwrap_or_default();
    if app_id.is_none() && app_secret.is_none() && wallet_id.is_none() {
        return Ok(None);
    }
    let app_id = app_id.context("Missing NPN_PRIVY_APP_ID")?;
    let app_secret = app_secret.context("Missing NPN_PRIVY_APP_SECRET")?;
    let wallet_id = wallet_id.context("Missing NPN_PRIVY_WALLET_ID")?;
    Ok(Some(Credentials {
        app_id,
        app_secret,
        wallet_id,
        auth_key,
    }))
}

pub fn service_file() -> Result<Credentials> {
    #[cfg(not(unix))]
    {
        if let Some(c) = env_credentials()? {
            return Ok(c);
        }
        anyhow::bail!("Use the native credential store under the Windows service account");
    }
    #[cfg(unix)]
    {
        if let Some(path) = std::env::var_os(FILE_ENV) {
            return read_service_file(Path::new(&path));
        }
        if let Some(c) = env_credentials()? {
            return Ok(c);
        }
        anyhow::bail!(
            "Provide Privy credentials via NPN_PRIVY_CREDENTIALS_FILE or NPN_PRIVY_APP_ID / NPN_PRIVY_APP_SECRET / NPN_PRIVY_WALLET_ID"
        );
    }
}

#[cfg(unix)]
fn read_service_file(path: &Path) -> Result<Credentials> {
    use std::{io::Read, os::unix::fs::PermissionsExt};
    let f = fs::File::open(path).context("Cannot open the Privy service credential")?;
    let meta = f.metadata()?;
    ensure!(
        meta.is_file() && meta.permissions().mode() & 0o077 == 0,
        "Mount the Privy credential as an owner-only regular file (0400 or 0600)"
    );
    let mut bytes = Zeroizing::new(Vec::new());
    f.take(16385).read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= 16384, "Privy credential is too large");
    Credentials::decode(&bytes)
}

/// Called under the operator's exclusive run lock, only after an explicit selection.
pub fn activate(root: &Path, address: Pubkey, source: Source, c: &Credentials) -> Result<()> {
    ensure_secure_dir(root)?;
    ensure!(
        source != Source::GoogleCloud,
        "Use Google Cloud setup for this signer"
    );
    let active = selected(root)?;
    let active_cloud = active
        .as_ref()
        .is_some_and(|s| s.source == Source::GoogleCloud);
    let existing = active.filter(|s| s.source != Source::GoogleCloud);
    if let Some(old) = &existing {
        ensure!(
            old.address == address && old.source == source,
            "Disconnect the active Privy wallet before selecting a different one."
        );
    }
    ensure!(
        !root.join(PARKED).try_exists()?,
        "Use the saved Privy wallet or forget its connection first"
    );
    let marker = root.join(if active_cloud { PARKED } else { MARKER });
    let native = if source == Source::Keyring {
        Some((
            entry(root, address)?,
            Zeroizing::new(serde_json::to_vec(c)?),
        ))
    } else {
        None
    };
    // Persist the reference first. A crash can leave a disconnected selection
    // that can be removed, but cannot leave an unreferenced full-access secret.
    if existing.is_none() {
        write_secure_file(
            &marker,
            &serde_json::to_vec(&Selection {
                address,
                source,
                key_version: None,
            })?,
        )?;
    }
    if let Some((entry, bytes)) = native {
        if let Err(error) = entry.set_secret(&bytes) {
            let in_container = std::env::var_os("NPN_CONTAINER").as_deref()
                == Some(std::ffi::OsStr::new("1"));
            // Keep the marker on desktops if the OS could have saved the credential before reporting failure;
            // in containers without an OS keyring, always roll back the newly created marker.
            if existing.is_none()
                && (in_container
                    || matches!(
                        entry.delete_credential(),
                        Ok(()) | Err(keyring::Error::NoEntry)
                    ))
            {
                let _ = fs::remove_file(&marker);
            }
            return Err(error)
                .context("Could not save credentials in the operating system credential store");
        }
    }
    if active_cloud {
        switch_remote(root, PARKED)?;
    }
    Ok(())
}

pub async fn signer(root: &Path, choice: &Selection) -> Result<OperatorSigner> {
    let c = match choice.source {
        Source::Keyring => {
            let bytes =
                Zeroizing::new(entry(root, choice.address)?.get_secret().context(
                    "Unlock the operating system credential store for the Privy wallet",
                )?);
            Credentials::decode(&bytes)?
        }
        Source::ServiceFile => service_file()?,
        Source::GoogleCloud => {
            let name = choice
                .key_version
                .as_deref()
                .context("Missing KMS key version")?;
            let s = crate::gcp::connect(name, Some(choice.address)).await?;
            return Ok(OperatorSigner::GoogleCloud(std::sync::Arc::new(s)));
        }
    };
    let s = crate::privy::connect(
        c.app_id.clone(),
        c.app_secret.clone(),
        c.wallet_id.clone(),
        c.auth_key.clone(),
    )
    .await?;
    ensure!(
        s.pubkey() == choice.address,
        "Privy returned a different wallet. The operator cannot start."
    );
    Ok(OperatorSigner::Privy(s))
}

pub fn disconnect(root: &Path) -> Result<()> {
    let Some(choice) = saved(root)? else {
        return Ok(());
    };
    let in_container =
        std::env::var_os("NPN_CONTAINER").as_deref() == Some(std::ffi::OsStr::new("1"));
    if choice.source == Source::Keyring && !in_container {
        match entry(root, choice.address)?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => {}
            Err(e) => {
                return Err(e).context(
                    "Could not remove Privy credentials from the operating system credential store",
                )
            }
        }
    }
    let marker = if selected(root)?.is_some_and(|s| s.source != Source::GoogleCloud) {
        MARKER
    } else {
        PARKED
    };
    fs::remove_file(root.join(marker))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cloud_selection_never_discards_privy_or_local_choices() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let privy = Pubkey::new_unique();
        let gcp = Pubkey::new_unique();
        activate(root, privy, Source::ServiceFile, &credentials()).unwrap();
        let path =
            "projects/test/locations/global/keyRings/test/cryptoKeys/sol/cryptoKeyVersions/2";
        activate_gcp(root, gcp, path).unwrap();
        assert_eq!(selected(root).unwrap().unwrap().address, gcp);
        assert_eq!(saved(root).unwrap().unwrap().address, privy);
        select_verified(root, privy).unwrap();
        assert_eq!(
            saved_gcp(root).unwrap().unwrap().key_version.as_deref(),
            Some(path)
        );
        select_gcp(root, gcp).unwrap();
        disconnect(root).unwrap();
        assert_eq!(selected(root).unwrap().unwrap().address, gcp);
        use_local(root).unwrap();
        assert!(selected(root).unwrap().is_none());
        forget_gcp(root).unwrap();
        assert!(saved_gcp(root).unwrap().is_none());
    }

    fn credentials() -> Credentials {
        Credentials {
            app_id: "fixture-app".into(),
            app_secret: "test-secret-060".into(),
            wallet_id: "fixture-id".into(),
            auth_key: "test-auth-060".into(),
        }
    }

    #[test]
    fn switching_away_and_back_retains_the_same_privy_reference() {
        let root = tempfile::tempdir().unwrap();
        let address = Pubkey::new_unique();
        activate(root.path(), address, Source::ServiceFile, &credentials()).unwrap();
        use_local(root.path()).unwrap();
        assert!(selected(root.path()).unwrap().is_none());
        assert_eq!(saved(root.path()).unwrap().unwrap().address, address);
        assert!(select_verified(root.path(), Pubkey::new_unique()).is_err());
        assert!(selected(root.path()).unwrap().is_none());
        select_verified(root.path(), address).unwrap();
        assert_eq!(selected(root.path()).unwrap().unwrap().address, address);
    }

    #[test]
    fn selection_is_public_and_disconnect_preserves_operator_data() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let original = root.join("operator.address");
        fs::write(&original, "existing-local-address").unwrap();
        let address = Pubkey::new_unique();
        activate(root, address, Source::ServiceFile, &credentials()).unwrap();
        assert_eq!(selected(root).unwrap().unwrap().address, address);
        let marker = fs::read_to_string(root.join(MARKER)).unwrap();
        assert!(
            !marker.contains("test-secret")
                && !marker.contains("test-auth")
                && !marker.contains("fixture")
        );
        assert!(activate(
            root,
            Pubkey::new_unique(),
            Source::ServiceFile,
            &credentials()
        )
        .is_err());
        disconnect(root).unwrap();
        assert!(selected(root).unwrap().is_none());
        assert_eq!(
            fs::read_to_string(original).unwrap(),
            "existing-local-address"
        );
    }

    #[cfg(unix)]
    #[test]
    fn service_credential_rejects_broad_permissions_and_hides_bad_input() {
        use std::os::unix::fs::PermissionsExt;
        let temp = tempfile::NamedTempFile::new().unwrap();
        let path = temp.path();
        fs::write(path, serde_json::to_vec(&credentials()).unwrap()).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(read_service_file(path).is_err());
        fs::set_permissions(path, fs::Permissions::from_mode(0o400)).unwrap();
        assert_eq!(read_service_file(path).unwrap().wallet_id, "fixture-id");
        let err = Credentials::decode(br#"{"app_secret":"private-input","extra":42}"#)
            .err()
            .unwrap()
            .to_string();
        assert!(!err.contains("private-input"));
    }

    #[test]
    #[ignore = "requires an unlocked operating system credential store"]
    fn native_store_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let address = Pubkey::new_unique();
        activate(dir.path(), address, Source::Keyring, &credentials()).unwrap();
        let item = entry(dir.path(), address).unwrap();
        let stored = Zeroizing::new(item.get_secret().unwrap());
        assert_eq!(
            Credentials::decode(&stored).unwrap().app_secret,
            "test-secret-060"
        );
        disconnect(dir.path()).unwrap();
        assert!(matches!(item.get_secret(), Err(keyring::Error::NoEntry)));
    }
}
