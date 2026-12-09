//! `bullEy-trader` is a cross-platform algorithmic trading library, interactive
//! terminal workbench, and daemon for the Charles Schwab Trader and Market Data APIs.
//!
//! # Architecture
//!
//! - [`domain`]: Fixed-point USD pricing (`Price(i64)` in micro-dollars) and strongly
//!   typed identifiers (`Symbol`, `AccountHash`, `OrderId`, `Shares`, `Bps`, `Pct`).
//! - [`indicator`]: Online incremental indicators (`Sma`, `Ema`, `Rsi`, `Atr`,
//!   `Bollinger`, `Vwap`) managed lazily through [`indicator::Market`].
//! - [`strategy`]: Single-method [`strategy::Strategy`] trait implemented automatically
//!   by any Rust function or closure `FnMut(&mut Market) -> Action`.
//! - [`risk`]: Stateless [`risk::RiskGuard`] enforcing notional caps, cash/share
//!   balances, daily realised loss circuit breaker, and bar cooldowns.
//! - [`backtest`] & [`report`]: Deterministic slice backtester and offline HTML/SVG
//!   tearsheet renderer.
//! - [`schwab`]: Pure-`rustls` async client for Schwab OAuth 2.0, Trader v1, and
//!   Market Data v1.
//! - [`daemon`] & [`tui`]: CSP Tokio actor pipeline and interactive Ratatui workbench.

pub mod backtest;
pub mod daemon;
pub mod domain;
pub mod indicator;
pub mod report;
pub mod risk;
pub mod schwab;
pub mod strategy;
pub mod tui;

/// Ergonomic imports for writing strategies and running backtests.
pub mod prelude {
    pub use crate::backtest::{
        Backtest, BacktestConfig, BacktestMetrics, BacktestReport, MarketRegime, backtest,
        run_backtest, synthetic_candles,
    };
    pub use crate::domain::Action::{self, Buy, Hold, Sell, SellAll};
    pub use crate::domain::{
        AccountHash, Bps, Candle, ExecutionMode, Fill, OrderId, OrderIntent, OrderKind, Pct,
        Position, Price, Shares, Side, Symbol, TradeRecord,
    };
    pub use crate::indicator::{Bands, Market, Reading};
    pub use crate::report::{render_html_tearsheet, write_html_tearsheet};
    pub use crate::risk::{RiskGuard, RiskLimits, RiskRejection};
    pub use crate::schwab::{PriceHistoryParams, SchwabClient};
    pub use crate::strategy::{NamedStrategy, Strategy, StrategyPreset};
}
