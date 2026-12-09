use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use crate::domain::{AccountHash, Candle, OrderIntent, OrderKind, Price, Side};

// ============================================================================
//  TRADER API v1 SCHEMAS (https://api.schwabapi.com/trader/v1)
// ============================================================================

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountNumberHash {
    pub account_number: String,
    pub hash_value: AccountHash,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountEnvelope {
    pub securities_account: SecuritiesAccount,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SecuritiesAccount {
    #[serde(rename = "type")]
    pub account_type: String,
    pub account_number: String,
    #[serde(default)]
    pub is_day_trader: bool,
    #[serde(default)]
    pub positions: Vec<BrokerPosition>,
    #[serde(default)]
    pub current_balances: Option<AccountBalances>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountBalances {
    #[serde(default)]
    pub cash_balance: f64,
    #[serde(default)]
    pub liquidation_value: f64,
    #[serde(default)]
    pub buying_power: f64,
    #[serde(default)]
    pub equity: f64,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BrokerPosition {
    #[serde(default)]
    pub long_quantity: f64,
    #[serde(default)]
    pub short_quantity: f64,
    #[serde(default)]
    pub average_price: f64,
    #[serde(default)]
    pub market_value: f64,
    #[serde(default)]
    pub current_day_profit_loss: f64,
    pub instrument: PositionInstrument,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PositionInstrument {
    pub symbol: String,
    #[serde(default)]
    pub asset_type: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum Session {
    Normal,
    Am,
    Pm,
    Seamless,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum Duration {
    Day,
    GoodTillCancel,
    FillOrKill,
    ImmediateOrCancel,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum SchwabOrderType {
    Market,
    Limit,
    Stop,
    StopLimit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum OrderStrategyType {
    Single,
    Trigger,
    Oco,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum Instruction {
    Buy,
    Sell,
    BuyToCover,
    SellShort,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum AssetType {
    Equity,
    Option,
    Index,
    MutualFund,
    CashEquivalent,
    FixedIncome,
    Currency,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OrderRequest {
    pub order_type: SchwabOrderType,
    pub session: Session,
    pub duration: Duration,
    pub order_strategy_type: OrderStrategyType,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub price: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stop_price: Option<String>,
    pub order_leg_collection: Vec<OrderLegRequest>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OrderLegRequest {
    pub instruction: Instruction,
    pub quantity: u64,
    pub instrument: OrderInstrumentRequest,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OrderInstrumentRequest {
    pub symbol: String,
    pub asset_type: AssetType,
}

impl From<&OrderIntent> for OrderRequest {
    fn from(intent: &OrderIntent) -> Self {
        let (order_type, price, stop_price) = match intent.kind {
            OrderKind::Market => (SchwabOrderType::Market, None, None),
            OrderKind::Limit(p) => (
                SchwabOrderType::Limit,
                Some(format!("{:.2}", p.as_f64())),
                None,
            ),
            OrderKind::Stop(p) => (
                SchwabOrderType::Stop,
                None,
                Some(format!("{:.2}", p.as_f64())),
            ),
        };
        let instruction = match intent.side {
            Side::Buy => Instruction::Buy,
            Side::Sell => Instruction::Sell,
        };
        Self {
            order_type,
            session: Session::Normal,
            duration: Duration::Day,
            order_strategy_type: OrderStrategyType::Single,
            price,
            stop_price,
            order_leg_collection: vec![OrderLegRequest {
                instruction,
                quantity: intent.qty.0,
                instrument: OrderInstrumentRequest {
                    symbol: intent.symbol.as_str().to_string(),
                    asset_type: AssetType::Equity,
                },
            }],
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OrderSummary {
    pub order_id: i64,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub order_type: String,
    #[serde(default)]
    pub quantity: f64,
    #[serde(default)]
    pub filled_quantity: f64,
    #[serde(default)]
    pub price: Option<f64>,
    #[serde(default)]
    pub entered_time: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PreviewOrderResponse {
    #[serde(default)]
    pub order_strategy: Option<serde_json::Value>,
    #[serde(default)]
    pub order_validation_result: Option<OrderValidationResult>,
    #[serde(default)]
    pub commission_and_fee: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OrderValidationResult {
    #[serde(default)]
    pub alerts: Vec<ValidationMessage>,
    #[serde(default)]
    pub warns: Vec<ValidationMessage>,
    #[serde(default)]
    pub rejects: Vec<ValidationMessage>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ValidationMessage {
    #[serde(default)]
    pub message: String,
    #[serde(default)]
    pub validation_rule_name: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UserPreference {
    #[serde(default)]
    pub accounts: Vec<serde_json::Value>,
    #[serde(default)]
    pub streamer_info: Vec<StreamerInfo>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StreamerInfo {
    #[serde(default)]
    pub streamer_socket_url: String,
    #[serde(default)]
    pub schwab_client_customer_id: String,
    #[serde(default)]
    pub schwab_client_correl_id: String,
}

// ============================================================================
//  MARKET DATA API v1 SCHEMAS (https://api.schwabapi.com/marketdata/v1)
// ============================================================================

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QuoteEnvelope {
    pub symbol: String,
    #[serde(default)]
    pub asset_main_type: String,
    #[serde(default)]
    pub quote: QuoteData,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QuoteData {
    #[serde(default)]
    pub bid_price: f64,
    #[serde(default)]
    pub ask_price: f64,
    #[serde(default)]
    pub last_price: f64,
    #[serde(default)]
    pub mark: f64,
    #[serde(default)]
    pub open_price: f64,
    #[serde(default)]
    pub high_price: f64,
    #[serde(default)]
    pub low_price: f64,
    #[serde(default)]
    pub close_price: f64,
    #[serde(default)]
    pub total_volume: u64,
    #[serde(default)]
    pub net_change: f64,
    #[serde(default)]
    pub net_percent_change: f64,
    #[serde(default)]
    pub quote_time: i64,
}

impl QuoteData {
    pub fn effective_price(&self) -> Price {
        let px = if self.last_price > 0.0 {
            self.last_price
        } else if self.mark > 0.0 {
            self.mark
        } else {
            self.close_price
        };
        Price::from_f64(px)
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CandleList {
    pub symbol: String,
    #[serde(default)]
    pub empty: bool,
    #[serde(default)]
    pub candles: Vec<SchwabCandle>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SchwabCandle {
    pub open: f64,
    pub high: f64,
    pub low: f64,
    pub close: f64,
    pub volume: u64,
    pub datetime: i64,
}

impl From<SchwabCandle> for Candle {
    fn from(c: SchwabCandle) -> Self {
        Self {
            timestamp_ms: c.datetime,
            open: Price::from_f64(c.open),
            high: Price::from_f64(c.high),
            low: Price::from_f64(c.low),
            close: Price::from_f64(c.close),
            volume: c.volume,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct MoversResponse {
    #[serde(default)]
    pub screeners: Vec<ScreenerMover>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScreenerMover {
    pub symbol: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub last_price: f64,
    #[serde(default)]
    pub net_percent_change: f64,
    #[serde(default)]
    pub volume: u64,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MarketHoursEntry {
    #[serde(default)]
    pub date: String,
    #[serde(default)]
    pub market_type: String,
    #[serde(default)]
    pub is_open: bool,
}

pub type MarketHoursResponse = HashMap<String, HashMap<String, MarketHoursEntry>>;

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OptionChain {
    pub symbol: String,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub underlying_price: f64,
    #[serde(default)]
    pub volatility: f64,
    #[serde(default)]
    pub number_of_contracts: u64,
    #[serde(default)]
    pub call_exp_date_map: HashMap<String, HashMap<String, Vec<OptionContract>>>,
    #[serde(default)]
    pub put_exp_date_map: HashMap<String, HashMap<String, Vec<OptionContract>>>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OptionContract {
    #[serde(default)]
    pub put_call: String,
    #[serde(default)]
    pub symbol: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub bid: f64,
    #[serde(default)]
    pub ask: f64,
    #[serde(default)]
    pub last: f64,
    #[serde(default)]
    pub mark: f64,
    #[serde(default)]
    pub strike_price: f64,
    #[serde(default)]
    pub delta: f64,
    #[serde(default)]
    pub gamma: f64,
    #[serde(default)]
    pub theta: f64,
    #[serde(default)]
    pub vega: f64,
    #[serde(default)]
    pub volatility: f64,
    #[serde(default)]
    pub open_interest: u64,
    #[serde(default)]
    pub total_volume: u64,
    #[serde(default)]
    pub days_to_expiration: i32,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExpirationChain {
    #[serde(default)]
    pub expiration_list: Vec<ExpirationEntry>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExpirationEntry {
    pub expiration_date: String,
    #[serde(default)]
    pub days_to_expiration: i32,
    #[serde(default)]
    pub expiration_type: String,
    #[serde(default)]
    pub standard: bool,
}

#[derive(Debug, Clone, Deserialize)]
pub struct InstrumentResponse {
    #[serde(default)]
    pub instruments: Vec<Instrument>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Instrument {
    pub symbol: String,
    #[serde(default)]
    pub cusip: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub exchange: String,
    #[serde(default)]
    pub asset_type: String,
}
