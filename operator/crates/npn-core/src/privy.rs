use anyhow::{anyhow, ensure, Result};
use kora_lib::signer::SignerPool;
use solana_keychain::{privy::PrivyAuthorizationContext, PrivySigner, SignerError, SolanaSigner};
use solana_sdk::{pubkey::Pubkey, signature::Signature};
use std::{sync::Arc, time::Duration};
use zeroize::Zeroizing;

#[derive(Clone, Copy)]
enum Step {
    Lookup,
    Sign,
}

impl Step {
    // The pinned SDK redacts its Display and stores the HTTP status in this exact format.
    // Treat everything else in the error, including any response text, as private.
    fn status(self, error: &SignerError) -> Option<u16> {
        let SignerError::RemoteApiError { detail, .. } = error else {
            return None;
        };
        let prefix = match self {
            Self::Lookup => "Privy API fetch_public_key error ",
            Self::Sign => "Privy API rpc error ",
        };
        let code = detail.strip_prefix(prefix)?;
        if code.len() != 3 || !code.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        code.parse::<u16>().ok().filter(|n| (100..600).contains(n))
    }

    fn failure(self, error: SignerError, provider_hint: Option<&'static str>) -> anyhow::Error {
        let label = match self {
            Self::Lookup => "Wallet lookup",
            Self::Sign => "Message signing",
        };
        if let Some(status) = self.status(&error) {
            let hint = provider_hint.unwrap_or(match (self, status) {
                (Self::Lookup, 400 | 422) => "Privy rejected the lookup. Copy the App ID and Wallet ID from the same Privy app.",
                (Self::Lookup, 401) => "Privy rejected app authentication. Copy the App ID and App Secret from the same Privy app.",
                (Self::Lookup, 403) => "Privy denied access. Check this app’s access restrictions.",
                (_, 404) => "Privy could not find this wallet. Copy Wallet ID from Wallets in this Privy app.",
                (Self::Sign, 401 | 403) => "Wallet found. Check App Secret has Full access and this wallet allows signMessage.",
                (Self::Sign, 400 | 422) => "Wallet found. Check the wallet policy and authorization for signMessage.",
                (_, 429) => "Privy is rate limiting requests. Wait before retrying.",
                (_, 500..=599) => "Privy reported a service error. Try again shortly.",
                _ => "Privy rejected the request.",
            });
            return anyhow!("{label} failed (HTTP {status}). {hint}");
        }
        let hint = match error {
            SignerError::HttpError(_) => {
                "Could not reach Privy. Check the connection and try again."
            }
            SignerError::InvalidPublicKey(_) => {
                "The returned address is invalid for Solana. Choose a Solana wallet."
            }
            SignerError::InvalidPrivateKey(_) => "Check the format of the Privy authorization key.",
            SignerError::ConfigError(_) if matches!(self, Self::Sign) => {
                "Check the Privy authorization key format and signer configuration."
            }
            SignerError::SerializationError(_) => {
                "The wallet service returned an unreadable response."
            }
            _ => "The signer could not complete this step.",
        };
        anyhow!("{label} failed. {hint}")
    }
}

// The SDK discards Privy's reason code. On an ambiguous 400, repeat only the read-only
// lookup to distinguish an invalid App ID from a malformed wallet request.
async fn bad_request_hint(app_id: &str, secret: &str, wallet_id: &str) -> Option<&'static str> {
    let mut url = reqwest::Url::parse("https://api.privy.io/v1/wallets/").ok()?;
    url.path_segments_mut().ok()?.pop_if_empty().push(wallet_id);
    let client = reqwest::Client::builder()
        .https_only(true)
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(4))
        .build()
        .ok()?;
    let mut response = client
        .get(url)
        .basic_auth(app_id, Some(secret))
        .header("privy-app-id", app_id)
        .send()
        .await
        .ok()?;
    if response.status() != reqwest::StatusCode::BAD_REQUEST {
        return None;
    }
    let mut body = Zeroizing::new(Vec::new());
    while let Some(chunk) = response.chunk().await.ok()? {
        if chunk.len() > 4096 - body.len() {
            return None;
        }
        body.extend_from_slice(&chunk);
    }
    bad_request_reason(&body)
}

fn bad_request_reason(body: &[u8]) -> Option<&'static str> {
    #[derive(serde::Deserialize)]
    struct ProviderError<'a> {
        code: &'a str,
    }
    match serde_json::from_slice::<ProviderError>(body).ok()?.code {
        "missing_or_invalid_privy_app_id" => {
            Some("Privy rejected the App ID. Copy App ID from your Privy dashboard.")
        }
        _ => None,
    }
}

/// Test a provider wallet using Kora's signer pool. The active engine and wallet store are never opened.
pub async fn verify_signer(
    app_id: String,
    app_secret: String,
    wallet_id: String,
    auth_key: String,
) -> Result<Pubkey> {
    let signer = connect(app_id, app_secret, wallet_id, auth_key).await?;
    check_signature(signer).await
}

pub(crate) async fn connect(
    app_id: String,
    app_secret: String,
    wallet_id: String,
    auth_key: String,
) -> Result<Arc<PrivySigner>> {
    let app_secret = Zeroizing::new(app_secret);
    let mut signer = PrivySigner::new(app_id.clone(), app_secret.to_string(), wallet_id.clone())?;
    if !auth_key.is_empty() {
        signer = signer.with_authorization_context(PrivyAuthorizationContext {
            authorization_private_keys: vec![auth_key],
            ..Default::default()
        });
    }
    if let Err(error) = signer.init().await {
        let hint = if Step::Lookup.status(&error) == Some(400) {
            bad_request_hint(&app_id, &app_secret, &wallet_id).await
        } else {
            None
        };
        return Err(Step::Lookup.failure(error, hint));
    }
    drop(app_secret);
    Ok(Arc::new(signer))
}

async fn check_signature(signer: Arc<dyn SolanaSigner>) -> Result<Pubkey> {
    let address = signer.pubkey();
    let pool = SignerPool::from_wallet(signer);
    let selected = pool.get_signer_by_pubkey(&address.to_string())?;
    let nonce = bs58::encode(rand::random::<[u8; 32]>()).into_string();
    let message = format!("NPN Kora off-chain signer test\nNonce: {nonce}");
    let signature = selected
        .sign_message(message.as_bytes())
        .await
        .map_err(|e| Step::Sign.failure(e, None))?;
    verify(&address, message.as_bytes(), &signature)?;
    Ok(address)
}

fn verify(address: &Pubkey, message: &[u8], signature: &Signature) -> Result<()> {
    ensure!(
        signature.verify(address.as_ref(), message),
        "Signature did not match the wallet and challenge"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use solana_sdk::signature::{Keypair, Signer};

    #[test]
    fn errors_report_the_step_and_status_without_echoing_private_details() {
        let lookup = |n| SignerError::remote_api(format!("Privy API fetch_public_key error {n}"));
        let signing = |n| SignerError::remote_api(format!("Privy API rpc error {n}"));
        for (error, hint) in [
            (lookup(401), "App Secret"),
            (lookup(404), "Wallet ID"),
            (lookup(429), "rate limiting"),
            (lookup(503), "service error"),
        ] {
            let message = Step::Lookup.failure(error, None).to_string();
            assert!(message.starts_with("Wallet lookup failed (HTTP ") && message.contains(hint));
        }
        let message = Step::Sign.failure(signing(403), None).to_string();
        assert!(
            message.contains("Message signing failed (HTTP 403)")
                && message.contains("signMessage")
        );
        assert!(Step::Lookup.status(&signing(400)).is_none());
        for error in [
            SignerError::remote_api("Privy API fetch_public_key error 401 secret-fixture"),
            SignerError::HttpError("secret-fixture".into()),
        ] {
            assert!(!Step::Lookup
                .failure(error, None)
                .to_string()
                .contains("secret-fixture"));
        }
        let hint = bad_request_reason(
            br#"{"code":"missing_or_invalid_privy_app_id","error":"secret-fixture"}"#,
        );
        assert!(Step::Lookup
            .failure(lookup(400), hint)
            .to_string()
            .contains("Privy rejected the App ID."));
        assert!(bad_request_reason(br#"{"code":"secret-fixture"}"#).is_none());
    }

    #[tokio::test]
    async fn kora_pool_signs_the_challenge_with_its_selected_key() {
        let key = Keypair::new();
        let signer = solana_keychain::Signer::from_memory(&key.to_base58_string()).unwrap();
        assert_eq!(
            check_signature(Arc::new(signer)).await.unwrap(),
            key.pubkey()
        );
    }

    #[test]
    fn rejects_signatures_for_a_different_challenge_or_wallet() {
        let key = Keypair::new();
        let signature = key.sign_message(b"original");
        assert!(verify(&key.pubkey(), b"different", &signature).is_err());
        assert!(verify(&Keypair::new().pubkey(), b"original", &signature).is_err());
    }
}
