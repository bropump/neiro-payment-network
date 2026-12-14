use anyhow::{ensure, Result};
use async_trait::async_trait;
use kora_lib::signer::SignerPool;
use solana_keychain::{GcpKmsSigner, PrivySigner, SolanaSigner};
use solana_sdk::{
    message::VersionedMessage,
    pubkey::Pubkey,
    signature::{Keypair, Signature, Signer},
    transaction::VersionedTransaction,
};
use std::sync::Arc;

#[derive(Clone)]
pub enum OperatorSigner {
    Local(Arc<Keypair>),
    Privy(Arc<PrivySigner>),
    GoogleCloud(Arc<GcpKmsSigner>),
}

impl From<Arc<Keypair>> for OperatorSigner {
    fn from(key: Arc<Keypair>) -> Self {
        Self::Local(key)
    }
}

impl OperatorSigner {
    pub fn pubkey(&self) -> Pubkey {
        match self {
            Self::Local(k) => k.pubkey(),
            Self::Privy(s) => s.pubkey(),
            Self::GoogleCloud(s) => s.pubkey(),
        }
    }

    pub(crate) fn pool(&self) -> SignerPool {
        match self {
            Self::Local(k) => SignerPool::from_wallet(Arc::new(crate::engine::CoreWalletSigner {
                key: k.clone(),
            })),
            Self::Privy(s) => SignerPool::from_transaction_wallet(s.clone()),
            Self::GoogleCloud(s) => SignerPool::from_transaction_wallet(s.clone()),
        }
    }
}

#[async_trait]
pub(crate) trait OperatorSigning: Sync {
    fn address(&self) -> Pubkey;
    async fn proof(&self, bytes: &[u8]) -> Result<Signature>;
    async fn single(&self, message: VersionedMessage) -> Result<VersionedTransaction>;
    async fn partial(&self, message: VersionedMessage) -> Result<VersionedTransaction>;
}

#[async_trait]
impl OperatorSigning for Keypair {
    fn address(&self) -> Pubkey {
        self.pubkey()
    }
    async fn proof(&self, bytes: &[u8]) -> Result<Signature> {
        Ok(self.sign_message(bytes))
    }
    async fn single(&self, message: VersionedMessage) -> Result<VersionedTransaction> {
        Ok(VersionedTransaction::try_new(message, &[self])?)
    }
    async fn partial(&self, message: VersionedMessage) -> Result<VersionedTransaction> {
        let num_sigs = message.header().num_required_signatures as usize;
        let pos = message
            .static_account_keys()
            .iter()
            .take(num_sigs)
            .position(|k| *k == self.pubkey())
            .ok_or_else(|| anyhow::anyhow!("Operator key not found in transaction signers"))?;
        let mut signatures = vec![Signature::default(); num_sigs];
        signatures[pos] = self.sign_message(&message.serialize());
        Ok(VersionedTransaction {
            signatures,
            message,
        })
    }
}

#[async_trait]
impl OperatorSigning for OperatorSigner {
    fn address(&self) -> Pubkey {
        self.pubkey()
    }
    async fn proof(&self, bytes: &[u8]) -> Result<Signature> {
        match self {
            Self::Local(k) => k.proof(bytes).await,
            Self::Privy(s) => Ok(s.sign_message(bytes).await?),
            Self::GoogleCloud(s) => Ok(s.sign_message(bytes).await?),
        }
    }
    async fn single(&self, message: VersionedMessage) -> Result<VersionedTransaction> {
        let signer: &dyn solana_keychain::TransactionSigner = match self {
            Self::Local(k) => return k.single(message).await,
            Self::GoogleCloud(s) => s.as_ref(),
            Self::Privy(s) => s.as_ref(),
        };
        ensure!(
            message.header().num_required_signatures == 1
                && message.static_account_keys().first() == Some(&signer.pubkey()),
            "Expected the operator as sole transaction signer"
        );
        let mut tx = VersionedTransaction {
            signatures: vec![Signature::default()],
            message,
        };
        tx.signatures[0] = kora_lib::signer::sign_transaction_slot(signer, &tx).await?;
        Ok(tx)
    }
    async fn partial(&self, message: VersionedMessage) -> Result<VersionedTransaction> {
        let signer: &dyn solana_keychain::TransactionSigner = match self {
            Self::Local(k) => return k.partial(message).await,
            Self::GoogleCloud(s) => s.as_ref(),
            Self::Privy(s) => s.as_ref(),
        };
        let num_sigs = message.header().num_required_signatures as usize;
        let pos = message
            .static_account_keys()
            .iter()
            .take(num_sigs)
            .position(|k| *k == signer.pubkey())
            .ok_or_else(|| anyhow::anyhow!("Operator key not found in transaction signers"))?;
        let mut tx = VersionedTransaction {
            signatures: vec![Signature::default(); num_sigs],
            message,
        };
        tx.signatures[pos] = kora_lib::signer::sign_transaction_slot(signer, &tx).await?;
        Ok(tx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use solana_keychain::{SignTransactionResult, SignerError, TransactionSigner};
    use solana_sdk::{
        hash::Hash,
        instruction::{AccountMeta, Instruction},
        message::Message,
    };

    struct SimulatedProvider {
        key: Keypair,
        alter: bool,
    }
    #[async_trait]
    impl SolanaSigner for SimulatedProvider {
        fn pubkey(&self) -> Pubkey {
            self.key.pubkey()
        }
        async fn sign_message(&self, _: &[u8]) -> std::result::Result<Signature, SignerError> {
            panic!("a transaction must never be downgraded to signMessage");
        }
        async fn is_available(&self) -> bool {
            true
        }
    }
    #[async_trait]
    impl TransactionSigner for SimulatedProvider {
        async fn sign_transaction(
            &self,
            tx: &mut VersionedTransaction,
        ) -> std::result::Result<SignTransactionResult, SignerError> {
            assert!(tx.signatures[1].verify(
                tx.message.static_account_keys()[1].as_ref(),
                &tx.message.serialize()
            ));
            if self.alter {
                tx.message.set_recent_blockhash(Hash::new_unique());
            }
            let signature = self.key.sign_message(&tx.message.serialize());
            tx.signatures[0] = signature;
            tx.signatures[1] = Signature::default(); // A provider cannot replace the client's signature.
            Ok(SignTransactionResult::Partial((String::new(), signature)))
        }
    }

    #[tokio::test]
    async fn cosigning_preserves_the_client_and_rejects_an_altered_message() {
        for alter in [false, true] {
            let provider = SimulatedProvider {
                key: Keypair::new(),
                alter,
            };
            let client = Keypair::new();
            let instruction = Instruction::new_with_bytes(
                Pubkey::new_unique(),
                b"NPN fixture",
                vec![AccountMeta::new_readonly(client.pubkey(), true)],
            );
            let message = VersionedMessage::Legacy(Message::new_with_blockhash(
                &[instruction],
                Some(&provider.pubkey()),
                &Hash::new_unique(),
            ));
            let client_signature = client.sign_message(&message.serialize());
            let mut tx = VersionedTransaction {
                signatures: vec![Signature::default(), client_signature],
                message,
            };
            let signature = kora_lib::signer::sign_transaction_slot(&provider, &tx).await;
            if alter {
                assert!(signature.is_err());
            } else {
                tx.signatures[0] = signature.unwrap();
                assert!(tx.verify_and_hash_message().is_ok());
            }
            assert_eq!(tx.signatures[1], client_signature);
        }
    }
}
