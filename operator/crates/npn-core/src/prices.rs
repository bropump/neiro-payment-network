//! Price-feed selection and installation-bound storage for a Jupiter API key.
use crate::{OperatorConfig, NEIRO_MINT};
use aes_gcm::{
    aead::{Aead, KeyInit},
    Aes256Gcm, Nonce,
};
use anyhow::{anyhow, ensure, Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use hkdf::Hkdf;
use kora_lib::oracle::jupiter::JupiterPriceOracle;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use solana_sdk::signature::Keypair;
use zeroize::Zeroizing;

#[derive(Clone, Copy, Default, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PriceFeed {
    #[default]
    Npn,
    Jupiter,
}

impl PriceFeed {
    pub fn label(self) -> &'static str {
        match self {
            Self::Npn => "NPN (free)",
            Self::Jupiter => "Jupiter",
        }
    }
}

const CONTEXT: &[u8] = b"NPN-Operator Jupiter API key v1";

pub(crate) fn credential_cipher(node: &Keypair, context: &[u8]) -> Result<Aes256Gcm> {
    let mut key = Zeroizing::new([0u8; 32]);
    Hkdf::<Sha256>::new(None, node.secret_bytes())
        .expand(context, key.as_mut())
        .map_err(|_| anyhow!("Could not derive the installation credential key"))?;
    Ok(Aes256Gcm::new(key.as_ref().into()))
}

impl OperatorConfig {
    pub fn has_jupiter_key(&self) -> bool {
        self.jupiter_credential.is_some()
    }

    fn save_jupiter_key(&mut self, value: &str, node: &Keypair) -> Result<()> {
        let key = value.trim();
        JupiterPriceOracle::for_operator(Some(key))?;
        let mut nonce = [0u8; 12];
        rand::rngs::OsRng.fill_bytes(&mut nonce);
        let mut data = nonce.to_vec();
        data.extend(
            credential_cipher(node, CONTEXT)?
                .encrypt(Nonce::from_slice(&nonce), key.as_bytes())
                .map_err(|_| anyhow!("Could not protect the Jupiter key"))?,
        );
        self.jupiter_credential = Some(STANDARD.encode(data));
        Ok(())
    }

    fn open_jupiter_key(&self, node: &Keypair) -> Result<Zeroizing<String>> {
        let sealed = self
            .jupiter_credential
            .as_deref()
            .context("Enter your Jupiter API key")?;
        let error = || {
            anyhow!("The saved Jupiter key cannot be opened by this installation. Enter it again or select NPN.")
        };
        ensure!(sealed.len() <= 1500, "Invalid encrypted Jupiter key");
        let data = STANDARD.decode(sealed).map_err(|_| error())?;
        ensure!(data.len() > 28, "Invalid encrypted Jupiter key");
        let plain = credential_cipher(node, CONTEXT)?
            .decrypt(Nonce::from_slice(&data[..12]), &data[12..])
            .map_err(|_| error())?;
        Ok(Zeroizing::new(
            String::from_utf8(plain).map_err(|_| error())?,
        ))
    }

    pub fn operator_price_oracle(&self, node: &Keypair) -> Result<JupiterPriceOracle> {
        let key = match self.price_feed {
            PriceFeed::Npn => None,
            PriceFeed::Jupiter => Some(self.open_jupiter_key(node)?),
        };
        Ok(JupiterPriceOracle::for_operator(
            key.as_ref().map(|s| s.as_str()),
        )?)
    }
}

#[derive(Clone)]
pub enum PriceRequest {
    Select(PriceFeed),
    Check(PriceFeed),
    Save {
        key: Zeroizing<String>,
        select: bool,
    },
    Verify(Option<Zeroizing<String>>),
    Delete,
}

pub struct PriceChange {
    pub message: String,
    pub next: Option<OperatorConfig>,
    pub restart: bool,
}

impl PriceRequest {
    pub fn needs_node(&self) -> bool {
        !matches!(
            self,
            Self::Select(PriceFeed::Npn)
                | Self::Check(PriceFeed::Npn)
                | Self::Verify(Some(_))
                | Self::Delete
        )
    }

    pub async fn prepare(
        self,
        config: &OperatorConfig,
        node: Option<&Keypair>,
    ) -> Result<PriceChange> {
        self.prepare_with(config, node, |oracle, feed| async move {
            if let Some(provider) = feed {
                let started = std::time::Instant::now();
                let quote = oracle.test_operator_feed(NEIRO_MINT).await?.price;
                let rounded = quote.round_dp(12);
                let value = if rounded.is_zero() { quote } else { rounded }.normalize();
                Ok(format!(
                    "1 NEIRO = {value} SOL · {} · {} ms",
                    provider.label(),
                    started.elapsed().as_millis()
                ))
            } else {
                oracle.verify_operator_key().await?;
                Ok("Jupiter accepted this API key.".into())
            }
        })
        .await
    }

    async fn prepare_with<F, Fut>(
        self,
        config: &OperatorConfig,
        node: Option<&Keypair>,
        probe: F,
    ) -> Result<PriceChange>
    where
        F: FnOnce(JupiterPriceOracle, Option<PriceFeed>) -> Fut,
        Fut: std::future::Future<Output = Result<String>>,
    {
        let mut next = config.clone();
        let node = || node.context("Unlock this installation to use its encrypted Jupiter key");
        let oracle = |cfg: &OperatorConfig, provider: PriceFeed| -> Result<JupiterPriceOracle> {
            match provider {
                PriceFeed::Npn => Ok(JupiterPriceOracle::for_operator(None)?),
                PriceFeed::Jupiter => Ok(JupiterPriceOracle::for_operator(Some(
                    &cfg.open_jupiter_key(node()?)?,
                ))?),
            }
        };
        let (message, save, restart) = match self {
            Self::Select(provider) => {
                let changed = provider != next.price_feed;
                if provider == PriceFeed::Jupiter {
                    probe(oracle(&next, provider)?, Some(provider)).await?;
                }
                next.price_feed = provider;
                (
                    format!("{} price feed selected.", provider.label()),
                    changed,
                    changed,
                )
            }
            Self::Check(provider) => (
                probe(oracle(&next, provider)?, Some(provider)).await?,
                false,
                false,
            ),
            Self::Verify(typed) => {
                let candidate = match &typed {
                    Some(key) => JupiterPriceOracle::for_operator(Some(key.trim()))?,
                    None => oracle(&next, PriceFeed::Jupiter)?,
                };
                (probe(candidate, None).await?, false, false)
            }
            Self::Save { key, select } => {
                next.save_jupiter_key(&key, node()?)?;
                let activate = select || next.price_feed == PriceFeed::Jupiter;
                if activate {
                    probe(oracle(&next, PriceFeed::Jupiter)?, Some(PriceFeed::Jupiter)).await?;
                    next.price_feed = PriceFeed::Jupiter;
                }
                (
                    "Jupiter key saved on this installation.".into(),
                    true,
                    activate,
                )
            }
            Self::Delete => {
                ensure!(next.has_jupiter_key(), "There is no saved Jupiter key");
                let restart = next.price_feed == PriceFeed::Jupiter;
                next.jupiter_credential = None;
                next.price_feed = PriceFeed::Npn;
                (
                    "Jupiter key deleted. NPN (free) is selected.".into(),
                    true,
                    restart,
                )
            }
        };
        Ok(PriceChange {
            message,
            next: save.then_some(next),
            restart,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use solana_sdk::signer::Signer;
    #[tokio::test]
    async fn save_verify_select_rotate_and_delete_are_atomic_and_do_not_change_listings_or_rpc() {
        use std::future::ready;
        let node = Keypair::new();
        let payer = Keypair::new().pubkey();
        let mut initial = OperatorConfig::default();
        initial.node_id = Some(node.pubkey());
        initial.custom_rpc_url = Some("https://rpc.example.invalid/test".into());
        let terms = crate::register::listing_terms_bytes(&initial, &payer).unwrap();
        let save = |s: &str, select| PriceRequest::Save {
            key: Zeroizing::new(s.to_owned()),
            select,
        };
        let offline = |_, _| {
            panic!("Saving an inactive key contacted a provider");
            #[allow(unreachable_code)]
            ready(Ok(String::new()))
        };
        let saved = save("key-one", false)
            .prepare_with(&initial, Some(&node), offline)
            .await
            .unwrap();
        assert!(!saved.restart);
        let saved = saved.next.unwrap();
        assert_eq!(saved.price_feed, PriceFeed::Npn);
        let disk_before = toml::to_string(&saved).unwrap();
        let reject = |_, _| ready(Err(anyhow!("rejected")));
        assert!(PriceRequest::Select(PriceFeed::Jupiter)
            .prepare_with(&saved, Some(&node), reject)
            .await
            .is_err());
        assert_eq!(toml::to_string(&saved).unwrap(), disk_before);
        assert!(
            PriceRequest::Verify(Some(Zeroizing::new("other-key".into())))
                .prepare_with(&saved, None, reject)
                .await
                .is_err()
        );
        assert_eq!(saved.open_jupiter_key(&node).unwrap().as_str(), "key-one");
        let verified = PriceRequest::Verify(None)
            .prepare_with(&saved, Some(&node), |_, feed| {
                assert!(feed.is_none());
                ready(Ok("ok".into()))
            })
            .await
            .unwrap();
        assert!(verified.next.is_none() && !verified.restart);
        let accepted = |_, feed| {
            assert_eq!(feed, Some(PriceFeed::Jupiter));
            ready(Ok("ok".into()))
        };
        let use_it = PriceRequest::Select(PriceFeed::Jupiter)
            .prepare_with(&saved, Some(&node), accepted)
            .await
            .unwrap();
        assert!(use_it.restart);
        let live = use_it.next.unwrap();
        let before = toml::to_string(&live).unwrap();
        assert!(save("replacement", false)
            .prepare_with(&live, Some(&node), reject)
            .await
            .is_err());
        assert!(save("invalid key", false)
            .prepare_with(&live, Some(&node), accepted)
            .await
            .is_err());
        assert_eq!(toml::to_string(&live).unwrap(), before);
        let rotated = save("different-key", false)
            .prepare_with(&live, Some(&node), accepted)
            .await
            .unwrap();
        assert!(rotated.restart);
        let live = rotated.next.unwrap();
        assert_eq!(
            live.open_jupiter_key(&node).unwrap().as_str(),
            "different-key"
        );
        assert!(PriceRequest::Check(PriceFeed::Jupiter)
            .prepare_with(&live, Some(&node), reject)
            .await
            .is_err());
        assert_eq!(live.price_feed, PriceFeed::Jupiter);
        let deleted = PriceRequest::Delete
            .prepare_with(&live, None, offline)
            .await
            .unwrap();
        assert!(deleted.restart);
        let cleared = deleted.next.unwrap();
        assert!(!cleared.has_jupiter_key() && cleared.price_feed == PriceFeed::Npn);
        assert_eq!(cleared.custom_rpc_url, initial.custom_rpc_url);
        assert_eq!(
            crate::register::listing_terms_bytes(&cleared, &payer).unwrap(),
            terms
        );
        assert!(!toml::to_string(&cleared)
            .unwrap()
            .contains("jupiter_credential"));
    }

    #[test]
    fn credentials_are_bound_to_installation_and_never_part_of_listing_or_plain_config() {
        let node = Keypair::new();
        let payer = Keypair::new().pubkey();
        let k = "a-fake-api-key-for-this-test";
        let mut cfg: OperatorConfig =
            toml::from_str("custom_rpc_url='https://my-provider.example'").unwrap();
        cfg.node_id = Some(node.pubkey());
        let terms = crate::register::listing_terms_bytes(&cfg, &payer).unwrap();
        assert_eq!(cfg.price_feed, PriceFeed::Npn);
        cfg.save_jupiter_key(k, &node).unwrap();
        cfg.price_feed = PriceFeed::Jupiter;
        let encoded = toml::to_string(&cfg).unwrap();
        assert!(!encoded.contains(k) && !format!("{cfg:?}").contains(k));
        let stored: OperatorConfig = toml::from_str(&encoded).unwrap();
        assert_eq!(stored.price_feed, PriceFeed::Jupiter);
        assert_eq!(stored.open_jupiter_key(&node).unwrap().as_str(), k);
        assert!(stored.open_jupiter_key(&Keypair::new()).is_err());
        assert_eq!(
            crate::register::listing_terms_bytes(&cfg, &payer).unwrap(),
            terms
        );
        cfg.price_feed = PriceFeed::Npn;
        assert!(cfg.operator_price_oracle(&Keypair::new()).is_ok());
        cfg.price_feed = PriceFeed::Jupiter;
        assert_eq!(
            cfg.custom_rpc_url.as_deref(),
            Some("https://my-provider.example")
        );
        let corrupted = cfg
            .open_jupiter_key(&Keypair::new())
            .unwrap_err()
            .to_string();
        assert!(!corrupted.contains(k));
    }
}
