pub mod bundle_signer;
pub mod config;
pub mod init;
pub mod pool;
pub mod signer;
pub mod utils;

pub use config::{
    MemorySignerConfig, OpenfortSignerConfig, PrivySignerConfig, SelectionStrategy, SignerConfig,
    SignerPoolConfig, SignerTypeConfig, TurnkeySignerConfig, VaultSignerConfig,
};
pub use pool::{SignerInfo, SignerPool};
pub use signer::SolanaSigner;

/// Ask a remote signer to sign the full wire transaction and accept only its verified slot.
pub async fn sign_transaction_slot(
    signer: &dyn solana_keychain::TransactionSigner,
    original: &solana_sdk::transaction::VersionedTransaction,
) -> Result<solana_sdk::signature::Signature, crate::KoraError> {
    let count = usize::from(original.message.header().num_required_signatures);
    let address = signer.pubkey();
    let position = original.message.static_account_keys().get(..count)
        .and_then(|keys| keys.iter().position(|key| *key == address))
        .ok_or_else(|| crate::KoraError::SigningError("Wallet is not a required signer".into()))?;
    if original.signatures.len() > count {
        return Err(crate::KoraError::SigningError("Invalid signature count".into()));
    }
    let mut candidate = original.clone();
    candidate.signatures.resize(count, Default::default());
    signer.sign_transaction(&mut candidate).await
        .map_err(|err| crate::KoraError::SigningError(format!("Remote transaction signing failed ({err})")))?;
    let signature = candidate.signatures.get(position).copied()
        .filter(|s| s.verify(address.as_ref(), &original.message.serialize()))
        .ok_or_else(|| crate::KoraError::SigningError("Invalid remote transaction signature".into()))?;
    Ok(signature)
}

