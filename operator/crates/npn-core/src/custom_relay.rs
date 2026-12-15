//! Read-only compatibility check for an operator-supplied public relay.
use anyhow::{anyhow, bail, ensure, Context, Result};
use futures_util::StreamExt;
use reqwest::{Client, Url};
use serde_json::{json, Value};
use solana_sdk::pubkey::Pubkey;
use std::time::Duration;
use tokio_tungstenite::{
    connect_async_with_config,
    tungstenite::{protocol::WebSocketConfig, Message},
};

/// A checked endpoint is bound to the wallet that was queried. It contains no signing credential.
#[derive(Clone, Debug)]
pub struct CheckedRelay {
    origin: String,
    payer: Pubkey,
    node: Pubkey,
    pub status: RelayStatus,
}
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RelayStatus { Online, Offline, NeedsListing, NeedsMigration }
impl CheckedRelay {
    pub fn origin(&self) -> &str {
        &self.origin
    }
    pub fn node(&self) -> Pubkey { self.node }
    pub fn payer(&self) -> Pubkey {
        self.payer
    }
}

pub fn normalize(input: &str, node: Pubkey) -> Result<String> {
    let url = Url::parse(input.trim())
        .map_err(|_| anyhow!("Enter the public HTTPS address of your relay"))?;
    let domain = url
        .domain()
        .context("Enter a public hostname for the relay")?;
    ensure!(
        url.scheme() == "https"
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none(),
        "Enter an HTTPS relay address without credentials, query, or fragment"
    );
    ensure!(
        domain.contains('.')
            && !domain.ends_with('.')
            && !domain.ends_with(".localhost")
            && !domain.ends_with(".local"),
        "Enter a public hostname for the relay"
    );
    ensure!(
        url.path().trim_end_matches('/').is_empty()
            || url.path().trim_end_matches('/') == format!("/n/{node}"),
        "Enter the relay origin or this operator’s public URL"
    );
    Ok(url.origin().ascii_serialization())
}

pub async fn check(input: &str, node: Pubkey, payer: Pubkey) -> Result<CheckedRelay> {
    let origin = normalize(input, node)?;
    check_origin(&origin, node, payer).await
}

#[derive(Debug)]
pub struct ListingRequired;
impl std::fmt::Display for ListingRequired {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.write_str("The relay requires an active mainnet listing for this URL.")
    }
}
impl std::error::Error for ListingRequired {}

fn admission_error(status: u16, message: Option<&str>) -> Option<anyhow::Error> {
    match (status, message) {
        (403 | 404, Some("No active mainnet listing" | "Operator is not listed")) => {
            Some(ListingRequired.into())
        }
        (503, Some("Unable to verify mainnet listing")) => Some(anyhow!(
            "The relay could not check the mainnet registry. Try verification again."
        )),
        (403 | 404, Some("Unknown operator")) => Some(anyhow!(
            "This relay does not recognize this operator wallet. Check its listing or allowlist."
        )),
        (429, _) => Some(anyhow!(
            "The relay is rate-limiting requests. Try again shortly."
        )),
        _ => None,
    }
}

pub async fn node_metadata(http: &Client, origin: &str, node: &str) -> Result<(u16, Value)> {
    let mut res = http.get(format!("{origin}/n/{node}")).send().await
        .map_err(|e| if e.is_timeout() {
            anyhow!("Timed out reaching the public operator URL. Check your network and retry.")
        } else {
            anyhow!("Could not reach the public operator URL")
        })?;
    let status = res.status().as_u16();
    let mut body = Vec::new();
    while let Some(chunk) = res.chunk().await.context("Could not read the node response")? {
        ensure!(body.len().saturating_add(chunk.len()) <= 8192, "Unexpected node response size");
        body.extend_from_slice(&chunk);
    }
    let v = serde_json::from_slice::<Value>(&body).unwrap_or(Value::Null);
    Ok((status, v))
}

/// A Worker with an old wallet pin permits migration only when both the old wallet
/// and the new installation key authenticate. Discovery itself never signs or binds.
pub async fn inspect_node(http: &Client, origin: &str, node: &str, payer: Option<&str>) -> Result<bool> {
    let (status, v) = node_metadata(http, origin, node).await?;
    if let Some(error) = admission_error(status, v["error"].as_str()) { return Err(error); }
    ensure!(v["protocol"] == "npn-relay/2" && v["node"] == node,
        "Expected an NPN v2 relay for this installation. Update the existing relay or set up a v2 Worker.");
    match status {
        200 => Ok(false),
        409 if payer.is_some() && v["requiresLegacyWallet"].as_str() == payer => Ok(true),
        409 => bail!("This relay is pinned to a different wallet"),
        _ => bail!("Node verification returned HTTP {status}"),
    }
}

async fn check_origin(origin: &str, node: Pubkey, payer: Pubkey) -> Result<CheckedRelay> {
    let http = Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(8))
        .build()?;
    let migration = inspect_node(&http, origin, &node.to_string(), Some(&payer.to_string())).await?;
    if migration {
        check_challenge(origin, node).await?;
        return Ok(CheckedRelay { origin: origin.to_owned(), node, payer, status: RelayStatus::NeedsMigration });
    }
    let id = rand::random::<u64>().to_string();
    let mut response = http
        .post(format!("{origin}/n/{node}"))
        .json(&json!({"jsonrpc":"2.0","id":id,"method":"getPayerSigner","params":{}}))
        .send()
        .await
        .map_err(|_| anyhow!("Could not reach the public operator URL"))?;
    let status = response.status().as_u16();
    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .context("Could not read the operator response")?
    {
        ensure!(
            body.len().saturating_add(chunk.len()) <= 8192,
            "Unexpected operator response size"
        );
        body.extend_from_slice(&chunk);
    }
    let parsed = serde_json::from_slice::<Value>(&body);
    let message = parsed
        .as_ref()
        .ok()
        .and_then(|v| v.get("error"))
        .and_then(Value::as_str);
    if let Some(error) = admission_error(status, message) {
        if error.is::<ListingRequired>() {
            check_challenge(origin, node).await?;
            return Ok(CheckedRelay {origin:origin.to_owned(),node,payer,status:RelayStatus::NeedsListing});
        }
        return Err(error);
    }
    ensure!(
        matches!(status, 200 | 503),
        "Operator endpoint returned HTTP {status}. Check the URL and operator allowlist"
    );
    let reply = parsed.context("The relay returned an invalid operator response")?;
    let online = status == 200;
    if online {
        let wallet = payer.to_string();
        ensure!(
            reply["jsonrpc"] == "2.0"
                && reply["id"] == id
                && reply["result"]["signer_address"] == wallet
                && reply["result"]["payment_address"] == wallet,
            "The public endpoint did not identify this operator wallet"
        );
    } else {
        ensure!(
            reply["error"] == "Operator offline",
            "The relay did not report this operator online or offline"
        );
    }
    check_challenge(origin, node).await?;
    Ok(CheckedRelay {
        origin: origin.to_owned(),
        payer, node,
        status: if online {RelayStatus::Online} else {RelayStatus::Offline},
    })
}

pub async fn check_challenge(origin:&str, node:Pubkey) -> Result<()> {
    tokio::time::timeout(Duration::from_secs(8), challenge(origin, node))
        .await.context("The relay timed out before sending an operator challenge")?
}

async fn challenge(origin: &str, node: Pubkey) -> Result<()> {
    let mut socket = Url::parse(origin)?.join(&format!("/connect/n/{node}"))?;
    socket
        .set_scheme(if socket.scheme() == "https" {
            "wss"
        } else {
            "ws"
        })
        .map_err(|_| anyhow!("Invalid WebSocket address"))?;
    let config = WebSocketConfig::default()
        .max_message_size(Some(2048))
        .max_frame_size(Some(2048));
    let (mut ws, _) = connect_async_with_config(socket.as_str(), Some(config), true)
        .await
        .map_err(|error| {
            if let tokio_tungstenite::tungstenite::Error::Http(response) = &error {
                let body = response
                    .body()
                    .as_deref()
                    .and_then(|b| serde_json::from_slice::<Value>(b).ok());
                let message = body
                    .as_ref()
                    .and_then(|v| v.get("error"))
                    .and_then(Value::as_str);
                return admission_error(response.status().as_u16(), message).unwrap_or_else(|| {
                    anyhow!(
                        "The operator WebSocket returned HTTP {}.",
                        response.status().as_u16()
                    )
                });
            }
            anyhow!("The operator WebSocket did not accept the connection")
        })?;
    loop {
        match ws
            .next()
            .await
            .context("Relay closed before its operator challenge")??
        {
            Message::Text(text) => {
                let msg: Value =
                    serde_json::from_str(text.as_str()).context("Invalid challenge message")?;
                crate::relay::challenge_nonce(&msg)?;
                // Close before proving ownership. The active tunnel continues serving during a check.
                let _ = ws.close(None).await;
                return Ok(());
            }
            Message::Ping(_) | Message::Pong(_) => continue,
            _ => bail!("Expected the relay’s operator challenge"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bytes::Bytes;
    use futures_util::SinkExt;
    use http_body_util::{BodyExt, Full};
    use hyper::service::service_fn;
    use hyper_util::rt::TokioIo;
    use std::{convert::Infallible, sync::Arc};
    use tokio::{net::TcpListener, sync::Mutex};
    use tokio_tungstenite::{
        accept_hdr_async,
        tungstenite::handshake::server::{Request, Response},
    };

    #[test]
    fn registry_denials_are_distinct_from_an_offline_operator() {
        assert!(admission_error(404,Some("No active mainnet listing")).unwrap().is::<ListingRequired>());
        assert!(admission_error(503,Some("Unable to verify mainnet listing")).unwrap().to_string().contains("registry"));
        assert!(admission_error(404,Some("Unknown operator")).unwrap().to_string().contains("allowlist"));
        assert!(admission_error(503,Some("Operator offline")).is_none());
    }

    #[test]
    fn url_may_name_only_the_current_wallet_on_a_public_https_host() {
        let wallet = Pubkey::new_unique();
        let base = "https://relay.example.com";
        assert_eq!(
            normalize(&format!("{base}/n/{wallet}"), wallet).unwrap(),
            base
        );
        for bad in [
            "http://relay.example.com",
            "https://user:pass@relay.example.com",
            "https://relay.example.com?key=hidden",
            "https://relay.example.com/#pair=secret",
            "https://127.0.0.1",
            "https://localhost",
            "https://relay.local",
            "https://relay.example.com/another",
        ] {
            assert!(normalize(bad, wallet).is_err(), "{bad}");
        }
    }

    #[tokio::test]
    async fn both_probe_paths_are_read_only_and_tied_to_the_wallet() {
        for case in [
            "online",
            "offline",
            "legacy-pin",
            "listing-first",
            "wrong-pin",
            "wrong-node",
            "wrong-wallet",
            "wrong-id",
            "generic-503",
            "bad-challenge",
        ] {
            let wallet = Pubkey::new_unique();
            let node = Pubkey::new_unique();
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let endpoint = format!("http://{}", listener.local_addr().unwrap());
            let frames = Arc::new(Mutex::new(Vec::new()));
            let server_frames = frames.clone();
            let server = tokio::spawn(async move {
                let (stream, _) = listener.accept().await.unwrap();
                let discovery = service_fn(move |req: hyper::Request<hyper::body::Incoming>| async move {
                    assert_eq!(req.method(), hyper::Method::GET);
                    assert_eq!(req.uri().path(), format!("/n/{node}"));
                    let (status,response) = match case {
                        "legacy-pin" | "wrong-pin" => (409,json!({"protocol":"npn-relay/2","node":node.to_string(),
                            "requiresLegacyWallet": if case=="wrong-pin" { Pubkey::new_unique() } else {wallet}.to_string()})),
                        "wrong-node" => (200,json!({"protocol":"npn-relay/2","node":Pubkey::new_unique().to_string()})),
                        _ => (200,json!({"protocol":"npn-relay/2","node":node.to_string()})),
                    };
                    Ok::<_, Infallible>(hyper::Response::builder().status(status).body(Full::new(Bytes::from(response.to_string()))).unwrap())
                });
                hyper::server::conn::http1::Builder::new().keep_alive(false)
                    .serve_connection(TokioIo::new(stream),discovery).await.unwrap();
                if matches!(case, "wrong-pin" | "wrong-node") { return; }
                if case != "legacy-pin" {
                let (stream, _) = listener.accept().await.unwrap();
                let service = service_fn(
                    move |req: hyper::Request<hyper::body::Incoming>| async move {
                        assert_eq!(req.method(), hyper::Method::POST);
                        assert_eq!(req.uri().path(), format!("/n/{node}"));
                        assert!(req.headers().get("authorization").is_none());
                        let obj: Value =
                            serde_json::from_slice(&req.collect().await.unwrap().to_bytes())
                                .unwrap();
                        assert_eq!(obj["method"], "getPayerSigner");
                        let (status, response) = match case {
                            "offline" => (503, json!({"error":"Operator offline"})),
                            "listing-first" => (404,json!({"error":"No active mainnet listing"})),
                            "generic-503" => (503, json!({"error":"Service unavailable"})),
                            _ => (
                                200,
                                json!({"jsonrpc":"2.0","id": if case=="wrong-id" { json!("different") } else {obj["id"].clone()},"result":{"signer_address":wallet.to_string(),"payment_address": if case=="wrong-wallet" {Pubkey::new_unique()} else {wallet}.to_string()}}),
                            ),
                        };
                        Ok::<_, Infallible>(
                            hyper::Response::builder()
                                .status(status)
                                .body(Full::new(Bytes::from(response.to_string())))
                                .unwrap(),
                        )
                    },
                );
                hyper::server::conn::http1::Builder::new()
                    .keep_alive(false)
                    .serve_connection(TokioIo::new(stream), service)
                    .await
                    .unwrap();
                }
                if matches!(case, "wrong-wallet" | "wrong-id" | "generic-503") {
                    return;
                }
                let (stream, _) = listener.accept().await.unwrap();
                let mut ws = accept_hdr_async(stream, move |r: &Request, res: Response| {
                    assert_eq!(r.uri().path(), format!("/connect/n/{node}"));
                    Ok(res)
                })
                .await
                .unwrap();
                let nonce = if case == "bad-challenge" {
                    "bad".into()
                } else {
                    "X".repeat(43)
                };
                ws.send(Message::Text(
                    json!({"type":"challenge","nonce":nonce}).to_string().into(),
                ))
                .await
                .unwrap();
                while let Some(Ok(frame)) = ws.next().await {
                    if frame.is_close() {
                        break;
                    }
                    server_frames.lock().await.push(frame);
                }
            });
            let result = check_origin(&endpoint, node, wallet).await;
            if matches!(case, "online" | "offline" | "legacy-pin" | "listing-first") {
                let checked = result.unwrap();
                assert_eq!(checked.payer(), wallet);
                assert_eq!(checked.node(), node);
                assert_eq!(checked.status == RelayStatus::NeedsListing,case=="listing-first");
                assert_eq!(checked.status == RelayStatus::NeedsMigration, case=="legacy-pin");
                assert_eq!(checked.status == RelayStatus::Online, case == "online");
            } else {
                assert!(result.is_err(), "{case}");
            }
            tokio::time::timeout(Duration::from_secs(2), server)
                .await
                .unwrap()
                .unwrap();
            assert!(
                frames.lock().await.is_empty(),
                "Probe sent application data for {case}"
            );
        }
    }
}
