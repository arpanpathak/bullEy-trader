use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use reqwest::Method;
use serde::de::DeserializeOwned;
use thiserror::Error;

use crate::domain::{AccountHash, Candle, OrderId, OrderIntent, Symbol};
use crate::schwab::auth::{AuthError, SchwabAuth, SchwabCredentials};
use crate::schwab::types::{
    AccountEnvelope, AccountNumberHash, CandleList, ExpirationChain, Instrument,
    InstrumentResponse, MarketHoursResponse, MoversResponse, OptionChain, OrderRequest,
    OrderSummary, PreviewOrderResponse, QuoteEnvelope, UserPreference,
};

const TRADER_BASE: &str = "https://api.schwabapi.com/trader/v1";
const MARKETDATA_BASE: &str = "https://api.schwabapi.com/marketdata/v1";

#[derive(Debug, Error)]
pub enum SchwabError {
    #[error("auth error: {0}")]
    Auth(#[from] AuthError),
    #[error("http transport error: {0}")]
    Http(#[from] reqwest::Error),
    #[error("schwab API error ({status}) on {path}: {body}")]
    Api {
        status: u16,
        path: String,
        body: String,
    },
    #[error("json decode error on {path}: {source}")]
    Decode {
        path: String,
        source: serde_json::Error,
    },
}

/// Parameters for `GET /marketdata/v1/pricehistory`.
#[derive(Debug, Clone)]
pub struct PriceHistoryParams {
    pub period_type: &'static str,
    pub period: u32,
    pub frequency_type: &'static str,
    pub frequency: u32,
    pub need_extended_hours: bool,
}

impl PriceHistoryParams {
    pub fn daily_one_year() -> Self {
        Self {
            period_type: "year",
            period: 1,
            frequency_type: "daily",
            frequency: 1,
            need_extended_hours: false,
        }
    }

    pub fn intraday_5min_ten_days() -> Self {
        Self {
            period_type: "day",
            period: 10,
            frequency_type: "minute",
            frequency: 5,
            need_extended_hours: false,
        }
    }
}

/// Async Charles Schwab Trader + Market Data API client (pure rustls, zero OpenSSL).
#[derive(Clone)]
pub struct SchwabClient {
    http: reqwest::Client,
    auth: Arc<SchwabAuth>,
}

impl SchwabClient {
    pub fn from_env() -> Result<Self, SchwabError> {
        let creds = SchwabCredentials::from_env()?;
        Self::new(creds)
    }

    pub fn new(creds: SchwabCredentials) -> Result<Self, SchwabError> {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(15))
            .user_agent(concat!("bullEy-trader/", env!("CARGO_PKG_VERSION")))
            .build()?;

        let auth = Arc::new(SchwabAuth::new(creds, http.clone()));

        Ok(Self { http, auth })
    }

    pub fn auth(&self) -> &SchwabAuth {
        &self.auth
    }

    // ------------------------------------------------------------------------
    //  TRADER API v1
    // ------------------------------------------------------------------------

    pub async fn account_numbers(&self) -> Result<Vec<AccountNumberHash>, SchwabError> {
        self.get_json(TRADER_BASE, "/accounts/accountNumbers", &[])
            .await
    }

    pub async fn accounts(&self, include_positions: bool) -> Result<Vec<AccountEnvelope>, SchwabError> {
        let query = if include_positions {
            vec![("fields", "positions".to_string())]
        } else {
            vec![]
        };
        self.get_json(TRADER_BASE, "/accounts", &query).await
    }

    pub async fn account(
        &self,
        hash: &AccountHash,
        include_positions: bool,
    ) -> Result<AccountEnvelope, SchwabError> {
        let path = format!("/accounts/{}", hash.as_str());
        let query = if include_positions {
            vec![("fields", "positions".to_string())]
        } else {
            vec![]
        };
        self.get_json(TRADER_BASE, &path, &query).await
    }

    pub async fn orders(
        &self,
        hash: &AccountHash,
        from_iso: &str,
        to_iso: &str,
    ) -> Result<Vec<OrderSummary>, SchwabError> {
        let path = format!("/accounts/{}/orders", hash.as_str());
        let query = vec![
            ("fromEnteredTime", from_iso.to_string()),
            ("toEnteredTime", to_iso.to_string()),
        ];
        self.get_json(TRADER_BASE, &path, &query).await
    }

    pub async fn preview_order(
        &self,
        hash: &AccountHash,
        intent: &OrderIntent,
    ) -> Result<PreviewOrderResponse, SchwabError> {
        let path = format!("/accounts/{}/previewOrder", hash.as_str());
        let payload = OrderRequest::from(intent);
        self.post_json(TRADER_BASE, &path, &payload).await
    }

    pub async fn place_order(
        &self,
        hash: &AccountHash,
        intent: &OrderIntent,
    ) -> Result<Option<OrderId>, SchwabError> {
        let path = format!("/accounts/{}/orders", hash.as_str());
        let payload = OrderRequest::from(intent);
        let token = self.auth.access_token().await?;
        let url = format!("{TRADER_BASE}{path}");
        let resp = self
            .http
            .post(&url)
            .bearer_auth(token)
            .json(&payload)
            .send()
            .await?;
        let status = resp.status();
        let location = resp
            .headers()
            .get(reqwest::header::LOCATION)
            .and_then(|v| v.to_str().ok())
            .map(ToOwned::to_owned);
        let body = resp.text().await?;
        if !status.is_success() {
            return Err(SchwabError::Api {
                status: status.as_u16(),
                path,
                body,
            });
        }
        let order_id = location
            .and_then(|loc| loc.rsplit('/').next().map(ToOwned::to_owned))
            .map(OrderId);
        Ok(order_id)
    }

    pub async fn cancel_order(
        &self,
        hash: &AccountHash,
        order_id: &OrderId,
    ) -> Result<(), SchwabError> {
        let path = format!("/accounts/{}/orders/{}", hash.as_str(), order_id.0);
        self.send_empty(Method::DELETE, TRADER_BASE, &path).await
    }

    pub async fn user_preference(&self) -> Result<UserPreference, SchwabError> {
        self.get_json(TRADER_BASE, "/userPreference", &[]).await
    }

    // ------------------------------------------------------------------------
    //  MARKET DATA API v1
    // ------------------------------------------------------------------------

    pub async fn quotes(
        &self,
        symbols: &[Symbol],
    ) -> Result<HashMap<String, QuoteEnvelope>, SchwabError> {
        let joined = symbols
            .iter()
            .map(Symbol::as_str)
            .collect::<Vec<_>>()
            .join(",");
        let query = vec![("symbols", joined), ("fields", "quote".to_string())];
        self.get_json(MARKETDATA_BASE, "/quotes", &query).await
    }

    pub async fn quote(&self, symbol: &Symbol) -> Result<QuoteEnvelope, SchwabError> {
        let path = format!("/{}/quotes", symbol.as_str());
        let mut map: HashMap<String, QuoteEnvelope> =
            self.get_json(MARKETDATA_BASE, &path, &[]).await?;
        map.remove(symbol.as_str()).ok_or_else(|| SchwabError::Api {
            status: 404,
            path,
            body: format!("symbol {symbol} not returned by Schwab quotes"),
        })
    }

    pub async fn price_history(
        &self,
        symbol: &Symbol,
        params: &PriceHistoryParams,
    ) -> Result<Vec<Candle>, SchwabError> {
        let query = vec![
            ("symbol", symbol.as_str().to_string()),
            ("periodType", params.period_type.to_string()),
            ("period", params.period.to_string()),
            ("frequencyType", params.frequency_type.to_string()),
            ("frequency", params.frequency.to_string()),
            (
                "needExtendedHoursData",
                params.need_extended_hours.to_string(),
            ),
        ];
        let list: CandleList = self
            .get_json(MARKETDATA_BASE, "/pricehistory", &query)
            .await?;
        Ok(list.candles.into_iter().map(Candle::from).collect())
    }

    pub async fn option_chain(
        &self,
        symbol: &Symbol,
        contract_type: Option<&str>,
        strike_count: Option<u32>,
    ) -> Result<OptionChain, SchwabError> {
        let mut query = vec![("symbol", symbol.as_str().to_string())];
        if let Some(ct) = contract_type {
            query.push(("contractType", ct.to_string()));
        }
        if let Some(sc) = strike_count {
            query.push(("strikeCount", sc.to_string()));
        }
        self.get_json(MARKETDATA_BASE, "/chains", &query).await
    }

    pub async fn expiration_chain(&self, symbol: &Symbol) -> Result<ExpirationChain, SchwabError> {
        let query = vec![("symbol", symbol.as_str().to_string())];
        self.get_json(MARKETDATA_BASE, "/expirationchain", &query)
            .await
    }

    pub async fn movers(&self, index: &str) -> Result<MoversResponse, SchwabError> {
        let path = format!("/movers/{index}");
        self.get_json(MARKETDATA_BASE, &path, &[]).await
    }

    pub async fn markets(&self, markets: &[&str]) -> Result<MarketHoursResponse, SchwabError> {
        let query = vec![("markets", markets.join(","))];
        self.get_json(MARKETDATA_BASE, "/markets", &query).await
    }

    pub async fn market_hours(&self, market: &str) -> Result<MarketHoursResponse, SchwabError> {
        let path = format!("/markets/{market}");
        self.get_json(MARKETDATA_BASE, &path, &[]).await
    }

    pub async fn instruments(
        &self,
        symbol: &str,
        projection: &str,
    ) -> Result<InstrumentResponse, SchwabError> {
        let query = vec![
            ("symbol", symbol.to_string()),
            ("projection", projection.to_string()),
        ];
        self.get_json(MARKETDATA_BASE, "/instruments", &query).await
    }

    pub async fn instrument_by_cusip(&self, cusip_id: &str) -> Result<Vec<Instrument>, SchwabError> {
        let path = format!("/instruments/{cusip_id}");
        self.get_json(MARKETDATA_BASE, &path, &[]).await
    }

    // ------------------------------------------------------------------------
    //  INTERNAL HTTP HELPERS
    // ------------------------------------------------------------------------

    async fn get_json<T: DeserializeOwned>(
        &self,
        base: &str,
        path: &str,
        query: &[(&str, String)],
    ) -> Result<T, SchwabError> {
        let token = self.auth.access_token().await?;
        let resp = self
            .http
            .get(format!("{base}{path}"))
            .bearer_auth(token)
            .query(query)
            .send()
            .await?;
        decode_response(path, resp).await
    }

    async fn post_json<B: serde::Serialize, T: DeserializeOwned>(
        &self,
        base: &str,
        path: &str,
        body: &B,
    ) -> Result<T, SchwabError> {
        let token = self.auth.access_token().await?;
        let resp = self
            .http
            .post(format!("{base}{path}"))
            .bearer_auth(token)
            .json(body)
            .send()
            .await?;
        decode_response(path, resp).await
    }

    async fn send_empty(&self, method: Method, base: &str, path: &str) -> Result<(), SchwabError> {
        let token = self.auth.access_token().await?;
        let resp = self
            .http
            .request(method, format!("{base}{path}"))
            .bearer_auth(token)
            .send()
            .await?;
        let status = resp.status();
        if !status.is_success() {
            return Err(SchwabError::Api {
                status: status.as_u16(),
                path: path.to_string(),
                body: resp.text().await.unwrap_or_default(),
            });
        }
        Ok(())
    }
}

async fn decode_response<T: DeserializeOwned>(
    path: &str,
    resp: reqwest::Response,
) -> Result<T, SchwabError> {
    let status = resp.status();
    let body = resp.text().await?;
    if !status.is_success() {
        return Err(SchwabError::Api {
            status: status.as_u16(),
            path: path.to_string(),
            body,
        });
    }
    serde_json::from_str(&body).map_err(|source| SchwabError::Decode {
        path: path.to_string(),
        source,
    })
}
