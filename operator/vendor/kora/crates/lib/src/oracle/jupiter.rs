use super::{PriceOracle, PriceSource, TokenPrice};
use crate::{
    constant::{JUPITER_API_URL, SOL_MINT},
    error::KoraError,
    validator::math_validator,
};
use once_cell::sync::Lazy;
use parking_lot::RwLock;
use reqwest::{header::HeaderValue, Client};
use crate::sanitize_error;
use reqwest::StatusCode;
use rust_decimal::Decimal;
use serde::Deserialize;
use std::{
    collections::HashMap,
    sync::Arc,
    time::{Duration, Instant, SystemTime},
};
pub(crate) const OPERATOR_PRICE_TTL: Duration = Duration::from_secs(15);
const NEIRO_MINT: &str = "CTg3ZgYx79zrE1MteDVkmkcGniiFrK1hJ6yiabropump";

pub(crate) fn operator_price_mints(mints: &[String]) -> bool {
    mints.iter().all(|mint| matches!(mint.as_str(), SOL_MINT | NEIRO_MINT))
}

static PRICE_HTTP_CLIENT: Lazy<Client> = Lazy::new(|| {
    Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .tcp_nodelay(true)
        .pool_max_idle_per_host(8)
        .pool_idle_timeout(Duration::from_secs(120))
        .connect_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(10))
        .build()
        .expect("Failed to build price HTTP client")
});

struct PriceSnapshot {
    requested_at: Instant,
    wall_time: SystemTime,
    prices: HashMap<String, TokenPrice>,
}

impl PriceSnapshot {
    fn fresh_prices(&self, mints: &[String]) -> Option<HashMap<String, TokenPrice>> {
        // Wall time also advances during laptop sleep on platforms whose monotonic clock pauses.
        if self.requested_at.elapsed() >= OPERATOR_PRICE_TTL
            || self.wall_time.elapsed().ok()? >= OPERATOR_PRICE_TTL
        {
            return None;
        }
        mints.iter().map(|mint| Some((mint.clone(), self.prices.get(mint)?.clone()))).collect()
    }
}

/// Optional warm-up for embedders using the managed feed. The standalone operator fetches on demand.
pub fn prewarm_neiro_prices() {
    if keyless_enabled() {
        tokio::spawn(async {
            if let Ok(oracle) = JupiterPriceOracle::new() {
                let _ = oracle.get_prices(&PRICE_HTTP_CLIENT, &[NEIRO_MINT.to_owned()]).await;
            }
        });
    }
}

const JUPITER_AUTH_HEADER: &str = "x-api-key";

const JUPITER_DEFAULT_CONFIDENCE: f64 = 0.95;

const MAX_REASONABLE_PRICE: f64 = 1_000_000.0;
const MIN_REASONABLE_PRICE: f64 = 0.000_000_001;

static GLOBAL_JUPITER_API_KEY: Lazy<Arc<RwLock<Option<String>>>> =
    Lazy::new(|| Arc::new(RwLock::new(None)));

// The operator sets this explicitly before Kora initializes its process-wide oracle.
// Each settings change restarts the operator with the new feed.
static OPERATOR_FEED: Lazy<RwLock<Option<JupiterPriceOracle>>> = Lazy::new(|| RwLock::new(None));
pub(crate) fn operator_cache_id() -> Option<&'static str> {
    OPERATOR_FEED.read().as_ref().map(|feed| if feed.api_key.is_some() {"jupiter-direct-v3"} else {"npn-jupiter-v3"})
}

/// Policy validation runs before the operator installs the selected feed.
/// The explicit selection takes precedence once the wallet is unlocked.
pub(crate) fn keyless_enabled() -> bool {
    OPERATOR_FEED.read().as_ref().map_or(
        cfg!(any(feature = "npn-price-feed", target_os = "android", target_os = "macos")),
        |feed| feed.api_key.is_none(),
    )
}

/// Get the global Jupiter API key, falling back to environment variable
fn get_jupiter_api_key() -> Option<String> {
    let api_key_guard = GLOBAL_JUPITER_API_KEY.read();
    api_key_guard.clone().or_else(|| std::env::var("JUPITER_API_KEY").ok())
}

type JupiterResponse = HashMap<String, JupiterPriceData>;

#[derive(Debug, Deserialize)]
struct JupiterPriceData {
    #[serde(rename = "usdPrice")]
    usd_price: f64,
    #[serde(rename = "blockId")]
    block_id: u64,
    #[allow(dead_code)]
    decimals: u8,
    #[serde(rename = "priceChange24h")]
    #[allow(dead_code)]
    price_change_24h: Option<f64>,
}

#[derive(Clone)]
pub struct JupiterPriceOracle {
    api_url: String,
    api_key: Option<HeaderValue>,
    // Every configured feed/key has its own cache, shared only with clones of that oracle.
    snapshot: Arc<tokio::sync::Mutex<Option<PriceSnapshot>>>,
}

impl JupiterPriceOracle {
    pub fn for_operator(api_key: Option<&str>) -> Result<Self, KoraError> {
        let header = api_key.map(|value| {
            if value.is_empty() || value.len() > 1024 || !value.bytes().all(|b| b.is_ascii_graphic()) {
                return Err(KoraError::ConfigError("Enter a valid Jupiter API key".into()));
            }
            let mut header=HeaderValue::from_str(value).map_err(|_| KoraError::ConfigError("Invalid Jupiter key".into()))?;
            header.set_sensitive(true);
            Ok(header)
        }).transpose()?;
        let base=if header.is_some() {JUPITER_API_URL} else {"https://price.neiropay.app"};
        Ok(Self {
            api_url: Self::build_price_api_url(base),
            api_key: header,
            snapshot: Arc::default(),
        })
    }
    pub fn use_for_operator(self) { *OPERATOR_FEED.write()=Some(self); }
    /// Fetch live SOL and token prices using the exact same request and parser as quotes.
    pub async fn test_operator_feed(&self, mint: &str) -> Result<TokenPrice, KoraError> {
        let prices=self.fetch_prices_from_url(&PRICE_HTTP_CLIENT,&self.api_url,&[mint.to_owned()],&self.api_key).await?;
        prices.get(mint).cloned().ok_or_else(||KoraError::RpcError("Price feed did not return this token".into()))
    }
    pub async fn verify_operator_key(&self) -> Result<(), KoraError> {
        if self.api_key.is_none() {return Err(KoraError::ConfigError("Enter your Jupiter API key".into()));}
        self.test_operator_feed(SOL_MINT).await?;
        Ok(())
    }

    pub fn new() -> Result<Self, KoraError> {
        if let Some(feed)=OPERATOR_FEED.read().as_ref() { return Ok(feed.clone()); }
        if keyless_enabled() {
            return Self::for_operator(None);
        }
        let api_key = get_jupiter_api_key().ok_or_else(|| {
            log::error!("Jupiter API key not found. Set JUPITER_API_KEY environment variable.");
            KoraError::ConfigError(
                "Jupiter API key not found. Set JUPITER_API_KEY environment variable".to_string(),
            )
        })?;

        Self::for_operator(Some(&api_key))
    }

    fn build_price_api_url(base_url: &str) -> String {
        let trimmed = base_url.trim_end_matches('/');
        format!("{trimmed}/price/v3")
    }
}

#[async_trait::async_trait]
impl PriceOracle for JupiterPriceOracle {
    async fn get_price(
        &self,
        client: &Client,
        mint_address: &str,
    ) -> Result<TokenPrice, KoraError> {
        let prices = self.get_prices(client, &[mint_address.to_string()]).await?;

        prices.get(mint_address).cloned().ok_or_else(|| {
            KoraError::RpcError(format!("No price data from Jupiter for mint {mint_address}"))
        })
    }

    async fn get_prices(
        &self,
        client: &Client,
        mint_addresses: &[String],
    ) -> Result<HashMap<String, TokenPrice>, KoraError> {
        if mint_addresses.is_empty() {
            return Ok(HashMap::new());
        }

        // A terminal only needs prices for these two assets. Other mints use an ordinary
        // live fetch and cannot grow the operator's cache or evict its current price.
        if crate::cache::redis_owns_prices() || !operator_price_mints(mint_addresses) {
            return self.fetch_prices_from_url(client, &self.api_url, mint_addresses, &self.api_key).await;
        }
        let mut snapshot = self.snapshot.lock().await;
        if let Some(prices) = snapshot.as_ref().and_then(|hit| hit.fresh_prices(mint_addresses)) {
            return Ok(prices);
        }
        // Only a successful fetch publishes a replacement. A cancelled request releases the
        // lock, and failures propagate without allowing an expired quote to be used.
        let requested_at = Instant::now();
        let wall_time = SystemTime::now();
        let prices = self.fetch_prices_from_url(client, &self.api_url, mint_addresses, &self.api_key).await?;
        if requested_at.elapsed() >= OPERATOR_PRICE_TTL || wall_time.elapsed().map_or(true, |age| age >= OPERATOR_PRICE_TTL) {
            return Err(KoraError::RpcError("Price expired. Please retry.".into()));
        }
        *snapshot = Some(PriceSnapshot { requested_at, wall_time, prices: prices.clone() });
        Ok(prices)
    }
}

impl JupiterPriceOracle {
    fn validate_price_data(price_data: &JupiterPriceData, mint: &str) -> Result<(), KoraError> {
        let price = price_data.usd_price;

        math_validator::validate_division(price)?;

        // Sanity check: price should be within reasonable bounds
        if price > MAX_REASONABLE_PRICE {
            log::error!(
                "Price data for mint {} exceeds reasonable bounds: {} > {}",
                mint,
                price,
                MAX_REASONABLE_PRICE
            );
            return Err(KoraError::RpcError(format!(
                "Price data for mint {} exceeds reasonable bounds",
                mint
            )));
        }

        if price < MIN_REASONABLE_PRICE {
            log::error!(
                "Price data for mint {} below reasonable bounds: {} < {}",
                mint,
                price,
                MIN_REASONABLE_PRICE
            );
            return Err(KoraError::RpcError(format!(
                "Price data for mint {} below reasonable bounds",
                mint
            )));
        }

        Ok(())
    }

    async fn fetch_prices_from_url(
        &self,
        client: &Client,
        api_url: &str,
        mint_addresses: &[String],
        api_key: &Option<HeaderValue>,
    ) -> Result<HashMap<String, TokenPrice>, KoraError> {
        if mint_addresses.is_empty() {
            return Ok(HashMap::new());
        }

        let mut all_mints = vec![SOL_MINT.to_string()];
        all_mints.extend(mint_addresses.iter().filter(|mint| mint.as_str()!=SOL_MINT).cloned());
        let ids = all_mints.join(",");

        let _ = client;
        let url = format!("{api_url}?ids={ids}");

        // Never follow redirects for price fetches (keyed or keyless) so headers are
        // never leaked and keyless endpoints cannot be bounced to untrusted hosts.
        let mut request = PRICE_HTTP_CLIENT.get(&url);
        if let Some(header) = api_key {
            request = request.header(JUPITER_AUTH_HEADER, header.clone());
        }

        let response = request.send().await.map_err(|e| {
            KoraError::RpcError(format!("Jupiter API request failed: {}", sanitize_error!(e)))
        })?;

        if !response.status().is_success() {
            match response.status() {
                StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN if api_key.is_some() => {
                    return Err(KoraError::RpcError("Jupiter rejected this API key".into()));
                }
                StatusCode::TOO_MANY_REQUESTS => {
                    return Err(KoraError::RateLimitExceeded);
                }
                _ => {
                    return Err(KoraError::RpcError(format!(
                        "Jupiter API error: {}",
                        response.status()
                    )));
                }
            }
        }

        let jupiter_response: JupiterResponse = response.json().await.map_err(|e| {
            KoraError::RpcError(format!("Failed to parse Jupiter response: {}", sanitize_error!(e)))
        })?;

        // Get SOL price for conversion
        let sol_price = jupiter_response
            .get(SOL_MINT)
            .ok_or_else(|| KoraError::RpcError("No SOL price data from Jupiter".to_string()))?;

        Self::validate_price_data(sol_price, SOL_MINT)?;

        let mut result = HashMap::new();
        for mint_address in mint_addresses {
            if let Some(price_data) = jupiter_response.get(mint_address.as_str()) {
                Self::validate_price_data(price_data, mint_address)?;

                // Convert f64 USD prices to Decimal at API boundary
                let token_usd =
                    Decimal::from_f64_retain(price_data.usd_price).ok_or_else(|| {
                        KoraError::RpcError(format!("Invalid token price for mint {mint_address}"))
                    })?;
                let sol_usd = Decimal::from_f64_retain(sol_price.usd_price).ok_or_else(|| {
                    KoraError::RpcError("Invalid SOL price from Jupiter".to_string())
                })?;

                let price_in_sol = token_usd / sol_usd;

                result.insert(
                    mint_address.clone(),
                    TokenPrice {
                        price: price_in_sol,
                        confidence: JUPITER_DEFAULT_CONFIDENCE,
                        source: PriceSource::Jupiter,
                        block_id: Some(std::cmp::min(price_data.block_id, sol_price.block_id)),
                    },
                );
            } else {
                log::error!("No price data for mint {mint_address} from Jupiter");
                return Err(KoraError::RpcError(format!(
                    "No price data from Jupiter for mint {mint_address}"
                )));
            }
        }

        if result.is_empty() {
            return Err(KoraError::RpcError("No price data from Jupiter".to_string()));
        }

        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mockito::{Matcher, Server};
    use serial_test::serial;

    #[tokio::test]
    async fn operator_price_cache_coalesces_both_feeds_and_requires_fresh_data_after_expiry() {
        let mut host = Server::new_async().await;
        let response = serde_json::json!({
            SOL_MINT: {"usdPrice": 100.0, "blockId": 99, "decimals": 9},
            NEIRO_MINT: {"usdPrice": 0.1, "blockId": 100, "decimals": 9}
        }).to_string();
        let mints = [NEIRO_MINT.to_owned()];
        for (path, key) in [("/npn", None), ("/jupiter", Some("fixture"))] {
            let url = format!("{}{path}", host.url());
            let mut oracle = JupiterPriceOracle::for_operator(key).unwrap();
            oracle.api_url = url.clone();
            let header = key.map_or(Matcher::Missing, |value| Matcher::Exact(value.to_owned()));
            let fresh = host.mock("GET", path).match_query(Matcher::Any)
                .match_header("x-api-key", header).with_body(&response).expect(1).create_async().await;
            let (one, two) = tokio::join!(
                oracle.get_prices(&PRICE_HTTP_CLIENT, &mints),
                oracle.get_prices(&PRICE_HTTP_CLIENT, &mints),
            );
            assert_eq!(one.unwrap()[NEIRO_MINT].block_id, Some(99));
            assert_eq!(two.unwrap()[NEIRO_MINT].block_id, Some(99));
            fresh.assert_async().await;
            fresh.remove_async().await;

            let reject = host.mock("GET", path).match_query(Matcher::Any).with_status(503)
                .expect(3).create_async().await;
            // Independent provider instances (including replacement keys) cannot reuse the hit.
            let mut replacement = JupiterPriceOracle::for_operator(key).unwrap();
            replacement.api_url = url;
            assert!(replacement.get_prices(&PRICE_HTTP_CLIENT, &mints).await.is_err());
            // The UI's explicit check bypasses a warm cache.
            assert!(oracle.test_operator_feed(NEIRO_MINT).await.is_err());
            assert!(oracle.get_prices(&PRICE_HTTP_CLIENT, &mints).await.is_ok());
            // Laptops may sleep while their monotonic clock pauses.
            oracle.snapshot.lock().await.as_mut().unwrap().wall_time -= OPERATOR_PRICE_TTL;
            assert!(oracle.get_prices(&PRICE_HTTP_CLIENT, &mints).await.is_err());
            reject.assert_async().await;
            let recovered = host.mock("GET", path).match_query(Matcher::Any)
                .with_body(&response).expect(1).create_async().await;
            oracle.get_prices(&PRICE_HTTP_CLIENT, &mints).await.unwrap();
            recovered.assert_async().await;
        }
    }

    #[tokio::test]
    async fn operator_feeds_use_exact_hosts_headers_prices_and_never_redirect_the_key() {
        let mint="CTg3ZgYx79zrE1MteDVkmkcGniiFrK1hJ6yiabropump";
        let mut direct=JupiterPriceOracle::for_operator(Some("unit-test-only")).unwrap();
        let mut shared=JupiterPriceOracle::for_operator(None).unwrap();
        assert_eq!(direct.api_url, "https://api.jup.ag/price/v3");
        assert_eq!(shared.api_url, "https://price.neiropay.app/price/v3");
        assert!(shared.api_key.is_none());
        assert!(direct.api_key.as_ref().unwrap().is_sensitive());
        let mut host=Server::new_async().await;
        let mut other=Server::new_async().await;
        let prices=serde_json::json!({SOL_MINT:{"usdPrice":120.0,"blockId":4,"decimals":9},mint:{"usdPrice":0.001,"blockId":4,"decimals":6}}).to_string();
        let keyed=host.mock("GET","/direct").match_query(Matcher::Any).match_header("x-api-key","unit-test-only").with_body(&prices).create();
        let keyless=host.mock("GET","/shared").match_query(Matcher::Any).match_header("x-api-key",Matcher::Missing).with_body(&prices).create();
        direct.api_url=format!("{}/direct",host.url());
        shared.api_url=format!("{}/shared",host.url());
        direct.test_operator_feed(mint).await.unwrap();
        shared.test_operator_feed(mint).await.unwrap();
        keyed.assert();keyless.assert();
        let redirected=other.mock("GET","/outside").expect(0).create();
        let redirect=host.mock("GET","/redirect").match_query(Matcher::Any).with_status(302)
            .with_header("location",format!("{}/outside",other.url()).as_str()).create();
        direct.api_url=format!("{}/redirect",host.url());
        let err=direct.test_operator_feed(mint).await.unwrap_err().to_string();
        assert!(!err.contains("unit-test-only"));redirect.assert();redirected.assert();
        // Keyless price fetches must also refuse redirects even when passed a default client.
        let redirect_keyless=host.mock("GET","/redirect-keyless").match_query(Matcher::Any).with_status(302)
            .with_header("location",format!("{}/outside",other.url()).as_str()).create();
        shared.api_url=format!("{}/redirect-keyless",host.url());
        assert!(shared.get_price(&Client::new(), mint).await.is_err());
        redirect_keyless.assert();redirected.assert();
    }

    #[tokio::test]
    async fn operator_key_check_requests_only_sol_and_redacts_auth_failures() {
        let mut direct = JupiterPriceOracle::for_operator(Some("unit-test-only")).unwrap();
        let mut host = Server::new_async().await;
        let price = serde_json::json!({SOL_MINT:{"usdPrice":120.0,"blockId":4,"decimals":9}});
        let accepted = host.mock("GET", "/sol")
            .match_query(Matcher::UrlEncoded("ids".into(), SOL_MINT.into()))
            .match_header("x-api-key", "unit-test-only").with_body(price.to_string()).create();
        direct.api_url = format!("{}/sol", host.url());
        direct.verify_operator_key().await.unwrap();
        accepted.assert();
        let denied = host.mock("GET", "/denied").match_query(Matcher::Any)
            .with_status(403).with_body("unit-test-only").create();
        direct.api_url = format!("{}/denied", host.url());
        let err = direct.verify_operator_key().await.unwrap_err().to_string();
        assert!(err.contains("Jupiter rejected this API key") && !err.contains("unit-test-only"));
        denied.assert();
    }

    #[test]
    #[serial]
    fn test_new_fails_without_api_key() {
        std::env::remove_var("JUPITER_API_KEY");
        {
            let mut api_key_guard = GLOBAL_JUPITER_API_KEY.write();
            *api_key_guard = None;
        }

        let result = JupiterPriceOracle::new();
        assert!(result.is_err());
        assert!(matches!(result.err(), Some(KoraError::ConfigError(_))));
    }

    #[tokio::test]
    #[serial]
    async fn test_jupiter_price_fetch_with_api_key() {
        {
            let mut api_key_guard = GLOBAL_JUPITER_API_KEY.write();
            *api_key_guard = Some("test-api-key".to_string());
        }

        let mock_response = r#"{
            "So11111111111111111111111111111111111111112": {
                "usdPrice": 100.0,
                "blockId": 12345,
                "decimals": 9,
                "priceChange24h": 2.5
            },
            "JUPyiwrYJFskUPiHa7hkeR8VUtAeFoSYbKedZNsDvCN": {
                "usdPrice": 0.532,
                "blockId": 12345,
                "decimals": 6,
                "priceChange24h": -1.2
            }
        }"#;

        let mut server = Server::new_async().await;
        let _m = server
            .mock("GET", "/price/v3")
            .match_header("x-api-key", "test-api-key")
            .match_query(Matcher::Any)
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(mock_response)
            .create();

        let client = Client::new();
        let mut oracle = JupiterPriceOracle::new().unwrap();
        oracle.api_url = format!("{}/price/v3", server.url());

        let result = oracle.get_price(&client, "So11111111111111111111111111111111111111112").await;
        assert!(result.is_ok());
        let price = result.unwrap();
        assert_eq!(price.price, Decimal::from(1));
        assert_eq!(price.source, PriceSource::Jupiter);
    }

    #[tokio::test]
    #[serial]
    async fn test_jupiter_missing_price_data_returns_error() {
        {
            let mut api_key_guard = GLOBAL_JUPITER_API_KEY.write();
            *api_key_guard = Some("test-api-key".to_string());
        }

        let no_price_response = r#"{
            "So11111111111111111111111111111111111111112": {
                "usdPrice": 100.0,
                "blockId": 12345,
                "decimals": 9,
                "priceChange24h": 2.5
            }
        }"#;

        let mut server = Server::new_async().await;
        let _m = server
            .mock("GET", "/price/v3")
            .match_header("x-api-key", "test-api-key")
            .match_query(Matcher::Any)
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(no_price_response)
            .create();

        let client = Client::new();
        let mut oracle = JupiterPriceOracle::new().unwrap();
        oracle.api_url = format!("{}/price/v3", server.url());

        let result = oracle.get_price(&client, "JUPyiwrYJFskUPiHa7hkeR8VUtAeFoSYbKedZNsDvCN").await;
        assert!(result.is_err());
        assert_eq!(
            result.err(),
            Some(KoraError::RpcError(
                "No price data from Jupiter for mint JUPyiwrYJFskUPiHa7hkeR8VUtAeFoSYbKedZNsDvCN"
                    .to_string()
            ))
        );
    }

    #[tokio::test]
    #[serial]
    async fn test_jupiter_rate_limit_429() {
        {
            let mut api_key_guard = GLOBAL_JUPITER_API_KEY.write();
            *api_key_guard = Some("test-api-key".to_string());
        }

        let mut server = Server::new_async().await;
        let _m = server
            .mock("GET", "/price/v3")
            .match_header("x-api-key", "test-api-key")
            .match_query(Matcher::Any)
            .with_status(429)
            .with_body("Too Many Requests")
            .create();

        let client = Client::new();
        let mut oracle = JupiterPriceOracle::new().unwrap();
        oracle.api_url = format!("{}/price/v3", server.url());

        let result = oracle
            .get_prices(&client, &["So11111111111111111111111111111111111111112".to_string()])
            .await;
        assert!(result.is_err());
        assert_eq!(result.err(), Some(KoraError::RateLimitExceeded));
    }
    #[tokio::test]
    #[serial]
    async fn test_jupiter_price_exceeds_max_bounds() {
        {
            let mut api_key_guard = GLOBAL_JUPITER_API_KEY.write();
            *api_key_guard = Some("test-api-key".to_string());
        }

        let mock_response = r#"{
            "So11111111111111111111111111111111111111112": {
                "usdPrice": 100.0,
                "blockId": 12345,
                "decimals": 9,
                "priceChange24h": 2.5
            },
            "TokenMintExceedsMaxBounds1111111111111111": {
                "usdPrice": 9999999.0,
                "blockId": 12345,
                "decimals": 6,
                "priceChange24h": 0.0
            }
        }"#;

        let mut server = Server::new_async().await;
        let _m = server
            .mock("GET", "/price/v3")
            .match_header("x-api-key", "test-api-key")
            .match_query(Matcher::Any)
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(mock_response)
            .create();

        let client = Client::new();
        let mut oracle = JupiterPriceOracle::new().unwrap();
        oracle.api_url = format!("{}/price/v3", server.url());

        let result = oracle
            .get_prices(&client, &["TokenMintExceedsMaxBounds1111111111111111".to_string()])
            .await;
        assert!(result.is_err());
        assert!(
            matches!(result.err(), Some(KoraError::RpcError(msg)) if msg.contains("exceeds reasonable bounds"))
        );
    }
    #[tokio::test]
    #[serial]
    async fn test_jupiter_price_below_min_bounds() {
        {
            let mut api_key_guard = GLOBAL_JUPITER_API_KEY.write();
            *api_key_guard = Some("test-api-key".to_string());
        }

        let mock_response = r#"{
            "So11111111111111111111111111111111111111112": {
                "usdPrice": 100.0,
                "blockId": 12345,
                "decimals": 9,
                "priceChange24h": 2.5
            },
            "TokenMintBelowMinBounds11111111111111111111": {
                "usdPrice": 0.0000000001,
                "blockId": 12345,
                "decimals": 6,
                "priceChange24h": 0.0
            }
        }"#;

        let mut server = Server::new_async().await;
        let _m = server
            .mock("GET", "/price/v3")
            .match_header("x-api-key", "test-api-key")
            .match_query(Matcher::Any)
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(mock_response)
            .create();

        let client = Client::new();
        let mut oracle = JupiterPriceOracle::new().unwrap();
        oracle.api_url = format!("{}/price/v3", server.url());

        let result = oracle
            .get_prices(&client, &["TokenMintBelowMinBounds11111111111111111111".to_string()])
            .await;
        assert!(result.is_err());
        assert!(
            matches!(result.err(), Some(KoraError::RpcError(msg)) if msg.contains("below reasonable bounds"))
        );
    }
}
