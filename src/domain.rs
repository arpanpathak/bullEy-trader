//! Strongly typed financial domain primitives.
//!
//! Money values use fixed-point micro-dollars (`Price(i64)`, `1_000_000` units = `$1.00`)
//! with saturating integer arithmetic so position valuation and P&L never suffer
//! IEEE 754 binary floating-point rounding drift.

use std::fmt;
use std::ops::{Add, Sub};

use serde::{Deserialize, Serialize};

/// Scale factor for fixed-point micro-dollars ($1.00 = 1_000_000 micros).
const MICROS_PER_DOLLAR: f64 = 1_000_000.0;
const MICROS_PER_DOLLAR_I64: i64 = 1_000_000;

/// Normalized uppercase ticker symbol (eliminates raw `String` obsession).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Symbol(String);

impl Symbol {
    pub fn new(raw: impl AsRef<str>) -> Self {
        Self(raw.as_ref().trim().to_ascii_uppercase())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl From<&str> for Symbol {
    fn from(s: &str) -> Self {
        Self::new(s)
    }
}

impl fmt::Display for Symbol {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Encrypted Schwab account hash returned by `/trader/v1/accounts/accountNumbers`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct AccountHash(pub String);

impl AccountHash {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for AccountHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let len = self.0.len();
        let tail = if len > 6 { &self.0[len - 6..] } else { &self.0 };
        write!(f, "…{tail}")
    }
}

/// Broker-assigned order identifier.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct OrderId(pub String);

impl fmt::Display for OrderId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Fixed-point USD price in micro-dollars (exact arithmetic, zero float drift).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct Price(i64);

impl Price {
    pub const ZERO: Self = Self(0);

    pub const fn from_micros(micros: i64) -> Self {
        Self(micros)
    }

    pub const fn from_dollars(dollars: i64) -> Self {
        Self(dollars * MICROS_PER_DOLLAR_I64)
    }

    pub fn from_f64(dollars: f64) -> Self {
        Self((dollars * MICROS_PER_DOLLAR).round() as i64)
    }

    pub const fn micros(self) -> i64 {
        self.0
    }

    pub fn as_f64(self) -> f64 {
        self.0 as f64 / MICROS_PER_DOLLAR
    }

    pub fn notional(self, qty: Shares) -> Self {
        Self(self.0.saturating_mul(qty.0 as i64))
    }

    pub fn apply_bps(self, bps: Bps, side: Side) -> Self {
        let delta = (self.0 as f64) * (bps.0 as f64 / 10_000.0);
        let adjusted = match side {
            Side::Buy => self.0 as f64 + delta,
            Side::Sell => (self.0 as f64 - delta).max(0.0),
        };
        Self(adjusted.round() as i64)
    }
}

impl Add for Price {
    type Output = Self;
    fn add(self, rhs: Self) -> Self {
        Self(self.0.saturating_add(rhs.0))
    }
}

impl Sub for Price {
    type Output = Self;
    fn sub(self, rhs: Self) -> Self {
        Self(self.0.saturating_sub(rhs.0))
    }
}

impl fmt::Display for Price {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "${:.2}", self.as_f64())
    }
}

/// Unsigned whole share quantity.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct Shares(pub u64);

impl Shares {
    pub const ZERO: Self = Self(0);

    pub const fn is_zero(self) -> bool {
        self.0 == 0
    }
}

impl fmt::Display for Shares {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} sh", self.0)
    }
}

/// Basis points (`10 bps` = `0.10%`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct Bps(pub u32);

/// Percentage (`Pct(2.5)` = `2.5%`).
#[derive(Debug, Clone, Copy, Default, PartialEq, PartialOrd)]
pub struct Pct(pub f64);

impl Pct {
    pub fn as_ratio(self) -> f64 {
        self.0 / 100.0
    }
}

/// Trade direction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Side {
    Buy,
    Sell,
}

impl fmt::Display for Side {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Buy => f.write_str("BUY"),
            Self::Sell => f.write_str("SELL"),
        }
    }
}

/// Order pricing instruction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum OrderKind {
    Market,
    Limit(Price),
    Stop(Price),
}

impl fmt::Display for OrderKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Market => f.write_str("MKT"),
            Self::Limit(p) => write!(f, "LMT {p}"),
            Self::Stop(p) => write!(f, "STP {p}"),
        }
    }
}

/// Runtime execution safety tier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum ExecutionMode {
    /// Simulated fills in memory — never touches Schwab order endpoints.
    Paper,
    /// Sends orders to Schwab `/previewOrder` to validate margin & fees without executing.
    Preview,
    /// Places real orders via Schwab `/orders`. Requires explicit `--confirm-live`.
    Live,
}

impl fmt::Display for ExecutionMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Paper => f.write_str("PAPER"),
            Self::Preview => f.write_str("PREVIEW"),
            Self::Live => f.write_str("LIVE"),
        }
    }
}

/// Single OHLCV bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Candle {
    pub timestamp_ms: i64,
    pub open: Price,
    pub high: Price,
    pub low: Price,
    pub close: Price,
    pub volume: u64,
}

impl Candle {
    pub fn typical_price(&self) -> f64 {
        (self.high.as_f64() + self.low.as_f64() + self.close.as_f64()) / 3.0
    }
}

/// Decision returned by a strategy on each bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// Buy `u64` shares at market.
    Buy(u64),
    /// Sell `u64` shares at market.
    Sell(u64),
    /// Close the entire open position at market.
    SellAll,
    /// Take no action on this bar.
    Hold,
}

/// Concrete order request produced after interpreting a `Signal` against a `Position`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrderIntent {
    pub symbol: Symbol,
    pub side: Side,
    pub qty: Shares,
    pub kind: OrderKind,
    pub reference_price: Price,
    pub reason: String,
    pub timestamp_ms: i64,
}

/// Executed fill returned by a broker or backtest simulator.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fill {
    pub order_id: OrderId,
    pub symbol: Symbol,
    pub side: Side,
    pub qty: Shares,
    pub price: Price,
    pub fee: Price,
    pub timestamp_ms: i64,
    pub reason: String,
}

/// Open long equity position for a single symbol.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Position {
    pub qty: Shares,
    pub avg_entry: Price,
}

impl Position {
    pub fn is_flat(&self) -> bool {
        self.qty.is_zero()
    }

    pub fn market_value(&self, mark: Price) -> Price {
        mark.notional(self.qty)
    }

    pub fn unrealized_pnl(&self, mark: Price) -> Price {
        if self.is_flat() {
            return Price::ZERO;
        }
        (mark - self.avg_entry).notional(self.qty)
    }

    pub fn unrealized_pct(&self, mark: Price) -> f64 {
        if self.is_flat() || self.avg_entry.micros() == 0 {
            return 0.0;
        }
        ((mark.as_f64() - self.avg_entry.as_f64()) / self.avg_entry.as_f64()) * 100.0
    }
}

/// Closed round-trip trade captured for backtest & tearsheet analytics.
#[derive(Debug, Clone, PartialEq)]
pub struct TradeRecord {
    pub symbol: Symbol,
    pub entry_ts: i64,
    pub exit_ts: i64,
    pub qty: Shares,
    pub entry_price: Price,
    pub exit_price: Price,
    pub pnl: Price,
    pub return_pct: f64,
    pub entry_reason: String,
    pub exit_reason: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn price_arithmetic_is_exact() {
        let p = Price::from_f64(142.35);
        assert_eq!(p.micros(), 142_350_000);
        assert_eq!(p.notional(Shares(10)), Price::from_f64(1423.50));
    }

    #[test]
    fn slippage_moves_against_trader() {
        let p = Price::from_dollars(100);
        assert_eq!(p.apply_bps(Bps(10), Side::Buy), Price::from_f64(100.10));
        assert_eq!(p.apply_bps(Bps(10), Side::Sell), Price::from_f64(99.90));
    }
}
