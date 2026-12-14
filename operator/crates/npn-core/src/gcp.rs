//! Google Cloud KMS holds the Ed25519 key. Only the version name and pinned address are persisted.
use anyhow::{anyhow, ensure, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use google_cloud_kms_v1::{
    client::KeyManagementService, model::crypto_key_version::CryptoKeyVersionAlgorithm,
};
use solana_keychain::{GcpKmsSigner, SolanaSigner};
use solana_sdk::pubkey::Pubkey;
use std::time::Duration;

/// Accept only public resource identifiers. Transport always uses the Google SDK.
pub fn resource_name(input:&str) -> Result<String> {
    let path=input.trim();
    let path=path.strip_prefix("https://cloudkms.googleapis.com/v1/")
        .or_else(||path.strip_prefix("//cloudkms.googleapis.com/")).unwrap_or(path);
    let path=path.strip_suffix("/publicKey").unwrap_or(path);
    let parts:Vec<_>=path.split('/').collect();
    let full=if let [project,location,ring,key,version]=parts.as_slice(){
        format!("projects/{project}/locations/{location}/keyRings/{ring}/cryptoKeys/{key}/cryptoKeyVersions/{version}")
    } else { path.to_owned() };
    validate_name(&full)?;
    Ok(full)
}

pub fn validate_name(name: &str) -> Result<()> {
    let parts: Vec<_> = name.split('/').collect();
    let labels = [
        "projects",
        "locations",
        "keyRings",
        "cryptoKeys",
        "cryptoKeyVersions",
    ];
    ensure!(
        parts.len() == 10 && labels.iter().enumerate().all(|(i, label)| {
            let value = parts[i * 2 + 1];
            parts[i * 2] == *label && !value.is_empty() && value.len() <= 128
                && value.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        }) && parts[9].bytes().all(|b| b.is_ascii_digit()) && !parts[9].starts_with('0') && parts[9].len() <= 19,
        "Paste the full KMS key version path, ending in /cryptoKeyVersions/1 or your version number."
    );
    Ok(())
}

fn parse_address(pem: &str) -> Result<Pubkey> {
    let body = pem
        .trim()
        .strip_prefix("-----BEGIN PUBLIC KEY-----")
        .and_then(|v| v.strip_suffix("-----END PUBLIC KEY-----"))
        .ok_or_else(|| anyhow!("Expected an Ed25519 public key"))?;
    let encoded: String = body.split_ascii_whitespace().collect();
    let bytes = STANDARD.decode(encoded)?;
    // RFC 8410 SubjectPublicKeyInfo with id-Ed25519 and a 32-byte BIT STRING.
    let prefix = [
        0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00,
    ];
    ensure!(
        bytes.len() == 44 && bytes.starts_with(&prefix),
        "Invalid Ed25519 key"
    );
    let address = Pubkey::try_from(&bytes[12..])?;
    ensure!(address.is_on_curve(), "Invalid Solana signer");
    Ok(address)
}

async fn checked_signer(
    client: KeyManagementService,
    name: &str,
    expected: Option<Pubkey>,
) -> Result<GcpKmsSigner> {
    let key = client.get_public_key().set_name(name).send().await
        .map_err(|_| anyhow!("Cannot read this KMS version. Check the key path, Google credentials and viewPublicKey access."))?;
    ensure!(
        key.algorithm == CryptoKeyVersionAlgorithm::EcSignEd25519,
        "Choose an EC_SIGN_ED25519 key version."
    );
    let address = parse_address(&key.pem)?;
    ensure!(
        expected.is_none_or(|old| old == address),
        "KMS returned a different signing address."
    );
    let signer = GcpKmsSigner::with_client(client, name.to_owned(), address.to_string())
        .map_err(|_| anyhow!("Cannot initialize the KMS signer"))?;
    Ok(signer)
}

pub async fn connect(name: &str, expected: Option<Pubkey>) -> Result<GcpKmsSigner> {
    validate_name(name)?;
    crate::engine::ensure_rustls_crypto_provider();
    tokio::time::timeout(Duration::from_secs(20), async {
        let client = KeyManagementService::builder()
            .with_attempt_timeout(Duration::from_secs(8))
            .build()
            .await
            .map_err(|_| anyhow!("Set Google Application Default Credentials for this account."))?;
        let signer = checked_signer(client, name, expected).await?;
        let mut proof = b"\xffNPN Kora Google KMS wallet verification\n".to_vec();
        proof.extend_from_slice(&rand::random::<[u8;32]>());
        let sig = signer.sign_message(&proof).await.map_err(|_| {
            anyhow!("Check that this KMS version is enabled and has useToSign permission.")
        })?;
        ensure!(
            sig.verify(signer.pubkey().as_ref(), &proof),
            "KMS signature verification failed"
        );
        Ok(signer)
    })
    .await
    .map_err(|_| anyhow!("Google Cloud KMS timed out. Check your connection and credentials."))?
}

pub async fn verify(name: &str) -> Result<Pubkey> {
    verify_expected(name,None).await
}

pub async fn verify_expected(name:&str, expected:Option<Pubkey>) -> Result<Pubkey> {
    Ok(connect(name, expected).await?.pubkey())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_a_pinned_version_and_ed25519_spki_are_accepted() {
        let name =
            "projects/example/locations/global/keyRings/test/cryptoKeys/signer/cryptoKeyVersions/1";
        validate_name(name).unwrap();
        for bad in ["latest", "1?x", "0", "1/extra", "../1", ""] {
            assert!(validate_name(&format!("{}{bad}", &name[..name.len() - 1])).is_err());
        }
        let pubkey = solana_sdk::signature::Keypair::new();
        let addr = solana_sdk::signature::Signer::pubkey(&pubkey);
        let mut bytes = vec![
            0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00,
        ];
        bytes.extend(addr.to_bytes());
        let pem = |b: &[u8]| {
            format!(
                "-----BEGIN PUBLIC KEY-----\n{}\n-----END PUBLIC KEY-----",
                STANDARD.encode(b)
            )
        };
        assert_eq!(parse_address(&pem(&bytes)).unwrap(), addr);
        bytes[8] ^= 1;
        assert!(parse_address(&pem(&bytes)).is_err());
    }

    #[test]
    fn only_public_kms_resources_are_accepted(){
        let name="projects/test/locations/global/keyRings/test/cryptoKeys/sol/cryptoKeyVersions/1";
        for value in [name.to_owned(),format!("https://cloudkms.googleapis.com/v1/{name}/publicKey"),format!("//cloudkms.googleapis.com/{name}"),"test/global/test/sol/1".into()]{
            assert_eq!(resource_name(&value).unwrap(),name);
        }
        for value in ["test/global/ring/key/01", "test/global/ring/key/0", "test/global/ring/key/1?x=y", "token", "https://example.com/v1/test", "test/global/../key/1","test/global/test/sol/latest"]{
            assert!(resource_name(value).is_err());
        }
    }

    #[tokio::test]
    async fn keychain_verifies_remote_message_and_transaction_before_accepting_signatures() {
        use crate::operator_signer::{OperatorSigner, OperatorSigning};
        use http_body_util::{BodyExt, Full};
        use hyper::{server::conn::http1, service::service_fn, Response};
        use hyper_util::rt::TokioIo;
        use solana_sdk::{
            message::{Message, VersionedMessage},
            signature::{Keypair, Signer},
        };
        use std::{convert::Infallible, sync::Arc};
        crate::engine::ensure_rustls_crypto_provider();
        let name =
            "projects/test/locations/global/keyRings/test/cryptoKeys/sol/cryptoKeyVersions/1";
        let key = Arc::new(Keypair::new());
        let addr = key.pubkey();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let key = key.clone();
                tokio::spawn(async move {
                    let service = service_fn(move |req: hyper::Request<hyper::body::Incoming>| {
                        let key = key.clone();
                        async move {
                            let path = req.uri().path();
                            let result = if path == format!("/v1/{name}/publicKey") {
                                let mut der = vec![48, 42, 48, 5, 6, 3, 43, 101, 112, 3, 33, 0];
                                der.extend(addr.to_bytes());
                                let pem = format!(
                                    "-----BEGIN PUBLIC KEY-----\n{}\n-----END PUBLIC KEY-----",
                                    STANDARD.encode(der)
                                );
                                serde_json::json!({"algorithm":"EC_SIGN_ED25519","name":name,"pem":pem})
                            } else {
                                assert_eq!(path, format!("/v1/{name}:asymmetricSign"));
                                let body = req.into_body().collect().await.unwrap().to_bytes();
                                let data: serde_json::Value =
                                    serde_json::from_slice(&body).unwrap();
                                let bytes =
                                    STANDARD.decode(data["data"].as_str().unwrap()).unwrap();
                                let signature = if bytes == b"reject" {
                                    key.sign_message(b"changed")
                                } else {
                                    key.sign_message(&bytes)
                                };
                                serde_json::json!({"signature":STANDARD.encode(signature.as_ref()),"name":name})
                            };
                            Ok::<_, Infallible>(
                                Response::builder()
                                    .header("Content-Type", "application/json")
                                    .body(Full::new(bytes::Bytes::from(result.to_string())))
                                    .unwrap(),
                            )
                        }
                    });
                    let _ = http1::Builder::new()
                        .serve_connection(TokioIo::new(stream), service)
                        .await;
                });
            }
        });
        let client = KeyManagementService::builder()
            .with_endpoint(base)
            .with_credentials(google_cloud_auth::credentials::anonymous::Builder::new().build())
            .build()
            .await
            .unwrap();
        assert!(
            checked_signer(client.clone(), name, Some(Pubkey::new_unique()))
                .await
                .is_err()
        );
        let signer = checked_signer(client, name, Some(addr)).await.unwrap();
        let signer = OperatorSigner::GoogleCloud(Arc::new(signer));
        assert!(signer
            .proof(b"test")
            .await
            .unwrap()
            .verify(addr.as_ref(), b"test"));
        assert!(signer.proof(b"reject").await.is_err());
        let tx = signer
            .single(VersionedMessage::Legacy(Message::new(&[], Some(&addr))))
            .await
            .unwrap();
        tx.verify_and_hash_message().unwrap();
        server.abort();
    }
}
