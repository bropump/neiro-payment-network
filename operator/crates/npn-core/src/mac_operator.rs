//! Compatibility with the installed NPN Kora Mac operator. Only the public
//! operator identity and process lock are shared.
use anyhow::{Context,Result};
use solana_sdk::pubkey::Pubkey;
use std::{fs,io,path::{Path,PathBuf}};
use fs2::FileExt;

pub(crate) fn same_wallet_dir(payer: Pubkey)->Result<Option<PathBuf>> {
    let dir=PathBuf::from(std::env::var_os("HOME").context("Missing home directory")?)
        .join("Library/Application Support/NPN Kora Mac");
    match fs::read(dir.join("identity.json")) {
        Ok(bytes)=> Ok((serde_json::from_slice::<String>(&bytes)?==payer.to_string()).then_some(dir)),
        Err(err) if err.kind()==io::ErrorKind::NotFound=>Ok(None),
        Err(err)=>Err(err.into()),
    }
}
pub(crate) fn lock(dir:&Path)->Result<fs::File>{
    let file=fs::OpenOptions::new().create(true).truncate(false).read(true).write(true).open(dir.join("operator.lock"))?;
    file.try_lock_exclusive().context("NPN Kora Mac is running this wallet. Stop the operator there before starting the terminal.")?;
    Ok(file)
}

#[cfg(test)]
mod tests {
    #[test]fn mac_and_cli_sessions_exclude_one_another(){
        let dir=tempfile::tempdir().unwrap();
        let owner=super::lock(dir.path()).unwrap();
        assert!(super::lock(dir.path()).is_err());
        drop(owner);assert!(super::lock(dir.path()).is_ok());
    }
}
