//! Deterministic slice-based backtest engine, risk-adjusted metrics, and
//! synthetic OHLCV market regime generator.
//!
//! Replays `&[Candle]` through the exact same [`Market`], [`Strategy`], and
//! [`RiskGuard`] code paths used by the live daemon, applying adverse slippage
//! (`+bps` on buys, `-bps` on sells) to every fill.

use std::path::Path;

use crate::domain::{
    Action, Bps, Candle, Fill, OrderId, OrderIntent, OrderKind, Position, Price, Shares, Side,
    Symbol, TradeRecord,
};
use crate::indicator::Market;
use crate::report::write_html_tearsheet;
use crate::risk::{RiskGuard, RiskLimits, RiskSnapshot};
use crate::strategy::Strategy;

#[derive(Debug, Clone, Copy)]
pub struct BacktestConfig {
    pub initial_cash: Price,
    pub slippage: Bps,
    pub commission: Price,
    pub risk: RiskLimits,
}

impl Default for BacktestConfig {
    fn default() -> Self {
        Self {
            initial_cash: Price::from_dollars(25_000),
            slippage: Bps(5),
            commission: Price::ZERO,
            risk: RiskLimits::default(),
        }
    }
}

impl BacktestConfig {
    pub fn initial_cash(mut self, cash: Price) -> Self {
        self.initial_cash = cash;
        self
    }

    pub fn slippage(mut self, bps: Bps) -> Self {
        self.slippage = bps;
        self
    }

    pub fn risk(mut self, limits: RiskLimits) -> Self {
        self.risk = limits;
        self
    }
}

#[derive(Debug, Clone, Copy)]
pub struct EquityPoint {
    pub timestamp_ms: i64,
    pub equity: Price,
    pub benchmark_equity: Price,
    pub drawdown_pct: f64,
}

#[derive(Debug, Clone)]
pub struct BacktestMetrics {
    pub initial_cash: Price,
    pub final_equity: Price,
    pub total_return_pct: f64,
    pub buy_and_hold_pct: f64,
    pub max_drawdown_pct: f64,
    pub sharpe_ratio: f64,
    pub sortino_ratio: f64,
    pub calmar_ratio: f64,
    pub win_rate_pct: f64,
    pub profit_factor: f64,
    pub total_trades: usize,
    pub avg_trade_pnl: Price,
}

#[derive(Debug, Clone)]
pub struct BacktestReport {
    pub symbol: Symbol,
    pub strategy_name: String,
    pub candles: Vec<Candle>,
    pub equity_curve: Vec<EquityPoint>,
    pub fills: Vec<Fill>,
    pub trades: Vec<TradeRecord>,
    pub rejected_orders: usize,
    pub metrics: BacktestMetrics,
}

impl BacktestReport {
    /// Writes a self-contained HTML report with inline SVG charts to `path`.
    pub fn save_html(&self, path: impl AsRef<Path>) -> std::io::Result<()> {
        write_html_tearsheet(self, path.as_ref())
    }
}

/// Runs a backtest with default settings ($25,000 cash, 5 bps slippage).
pub fn backtest<S: Strategy>(
    symbol: impl Into<Symbol>,
    candles: &[Candle],
    strategy: S,
) -> BacktestReport {
    Backtest::new(symbol, candles).cash(25_000.0).run(strategy)
}

/// Ergonomic backtest runner:
/// `Backtest::new("NVDA", &candles).cash(25_000.0).run(my_strategy)`
pub struct Backtest<'a> {
    symbol: Symbol,
    candles: &'a [Candle],
    config: BacktestConfig,
}

impl<'a> Backtest<'a> {
    pub fn new(symbol: impl Into<Symbol>, candles: &'a [Candle]) -> Self {
        Self {
            symbol: symbol.into(),
            candles,
            config: BacktestConfig::default(),
        }
    }

    pub fn cash(mut self, dollars: f64) -> Self {
        let cash = Price::from_f64(dollars);
        self.config.initial_cash = cash;
        self.config.risk = self
            .config
            .risk
            .max_order_notional(cash)
            .max_position_notional(cash)
            .max_daily_loss(cash);
        self
    }

    pub fn slippage_bps(mut self, bps: u32) -> Self {
        self.config.slippage = Bps(bps);
        self
    }

    pub fn risk(mut self, limits: RiskLimits) -> Self {
        self.config.risk = limits;
        self
    }

    pub fn run<S: Strategy>(self, mut strategy: S) -> BacktestReport {
        run_backtest(&self.symbol, &mut strategy, self.candles, self.config)
    }
}

/// Pure, deterministic slice-based backtest engine.
pub fn run_backtest(
    symbol: &Symbol,
    strategy: &mut dyn Strategy,
    candles: &[Candle],
    config: BacktestConfig,
) -> BacktestReport {
    let mut market = Market::default();
    let guard = RiskGuard::new(config.risk);
    let mut state = SimState::new(config.initial_cash);
    let first_close = candles.first().map(|c| c.close.as_f64()).unwrap_or(1.0);
    let mut equity_curve = Vec::with_capacity(candles.len());

    for (bar_idx, candle) in candles.iter().enumerate() {
        state.update_peak(candle.close);
        market.advance(
            bar_idx,
            candle,
            state.position,
            state.cash,
            state.peak_price_since_entry,
        );

        let action = strategy.on_bar(&mut market);

        if let Some(intent) = action_to_intent(symbol, action, strategy.name(), state.position, candle) {
            let snap = RiskSnapshot {
                cash: state.cash,
                position: state.position,
                daily_realized_pnl: state.realized_pnl,
                current_bar: bar_idx,
                last_trade_bar: state.last_trade_bar,
            };
            match guard.evaluate(&intent, &snap) {
                Ok(()) => state.execute_fill(&intent, config, bar_idx),
                Err(_) => state.rejected_orders += 1,
            }
        }

        let equity = state.equity(candle.close);
        state.peak_equity = state.peak_equity.max(equity);
        let drawdown_pct = drawdown_from_peak(equity, state.peak_equity);
        let bench_ratio = if first_close > 0.0 {
            candle.close.as_f64() / first_close
        } else {
            1.0
        };
        let benchmark_equity = Price::from_f64(config.initial_cash.as_f64() * bench_ratio);
        equity_curve.push(EquityPoint {
            timestamp_ms: candle.timestamp_ms,
            equity,
            benchmark_equity,
            drawdown_pct,
        });
    }

    let metrics = compute_metrics(config.initial_cash, &equity_curve, &state.trades);

    BacktestReport {
        symbol: symbol.clone(),
        strategy_name: strategy.name().to_string(),
        candles: candles.to_vec(),
        equity_curve,
        fills: state.fills,
        trades: state.trades,
        rejected_orders: state.rejected_orders,
        metrics,
    }
}

/// Converts a strategy `Action` into a concrete `OrderIntent` given current position.
pub fn action_to_intent(
    symbol: &Symbol,
    action: Action,
    strategy_name: &str,
    position: Position,
    candle: &Candle,
) -> Option<OrderIntent> {
    let (side, qty, reason) = match action {
        Action::Buy(q) if q > 0 => (Side::Buy, Shares(q), format!("{strategy_name} buy")),
        Action::Sell(q) if q > 0 => (Side::Sell, Shares(q), format!("{strategy_name} sell")),
        Action::SellAll if !position.is_flat() => {
            (Side::Sell, position.qty, format!("{strategy_name} exit"))
        }
        _ => return None,
    };

    Some(OrderIntent {
        symbol: symbol.clone(),
        side,
        qty,
        kind: OrderKind::Market,
        reference_price: candle.close,
        reason,
        timestamp_ms: candle.timestamp_ms,
    })
}

struct OpenTradeMeta {
    entry_ts: i64,
    entry_reason: String,
}

struct SimState {
    cash: Price,
    position: Position,
    realized_pnl: Price,
    peak_equity: Price,
    peak_price_since_entry: Option<Price>,
    last_trade_bar: Option<usize>,
    open_meta: Option<OpenTradeMeta>,
    fills: Vec<Fill>,
    trades: Vec<TradeRecord>,
    rejected_orders: usize,
    next_id: u64,
}

impl SimState {
    fn new(initial_cash: Price) -> Self {
        Self {
            cash: initial_cash,
            position: Position::default(),
            realized_pnl: Price::ZERO,
            peak_equity: initial_cash,
            peak_price_since_entry: None,
            last_trade_bar: None,
            open_meta: None,
            fills: Vec::new(),
            trades: Vec::new(),
            rejected_orders: 0,
            next_id: 1,
        }
    }

    fn update_peak(&mut self, mark: Price) {
        if self.position.is_flat() {
            self.peak_price_since_entry = None;
        } else {
            self.peak_price_since_entry = Some(
                self.peak_price_since_entry
                    .map_or(mark, |prev| prev.max(mark)),
            );
        }
    }

    fn equity(&self, mark: Price) -> Price {
        self.cash + self.position.market_value(mark)
    }

    fn execute_fill(&mut self, intent: &OrderIntent, cfg: BacktestConfig, bar_idx: usize) {
        let exec_price = intent.reference_price.apply_bps(cfg.slippage, intent.side);
        let fill_id = OrderId(format!("SIM-{:05}", self.next_id));
        self.next_id += 1;

        match intent.side {
            Side::Buy => self.apply_buy(intent, exec_price, cfg.commission),
            Side::Sell => self.apply_sell(intent, exec_price, cfg.commission),
        }

        self.last_trade_bar = Some(bar_idx);
        self.fills.push(Fill {
            order_id: fill_id,
            symbol: intent.symbol.clone(),
            side: intent.side,
            qty: intent.qty,
            price: exec_price,
            fee: cfg.commission,
            timestamp_ms: intent.timestamp_ms,
            reason: intent.reason.clone(),
        });
    }

    fn apply_buy(&mut self, intent: &OrderIntent, exec_price: Price, fee: Price) {
        let cost = exec_price.notional(intent.qty) + fee;
        self.cash = self.cash - cost;
        let old_notional = self.position.avg_entry.notional(self.position.qty);
        let new_qty = self.position.qty.0 + intent.qty.0;
        let avg_micros = (old_notional.micros() + exec_price.notional(intent.qty).micros())
            / new_qty.max(1) as i64;
        if self.position.is_flat() {
            self.open_meta = Some(OpenTradeMeta {
                entry_ts: intent.timestamp_ms,
                entry_reason: intent.reason.clone(),
            });
            self.peak_price_since_entry = Some(exec_price);
        }
        self.position = Position {
            qty: Shares(new_qty),
            avg_entry: Price::from_micros(avg_micros),
        };
    }

    fn apply_sell(&mut self, intent: &OrderIntent, exec_price: Price, fee: Price) {
        let qty = Shares(intent.qty.0.min(self.position.qty.0));
        let proceeds = exec_price.notional(qty) - fee;
        let pnl = (exec_price - self.position.avg_entry).notional(qty) - fee;
        self.cash = self.cash + proceeds;
        self.realized_pnl = self.realized_pnl + pnl;

        let entry_price = self.position.avg_entry;
        let return_pct = if entry_price.micros() > 0 {
            ((exec_price.as_f64() - entry_price.as_f64()) / entry_price.as_f64()) * 100.0
        } else {
            0.0
        };
        let meta = self.open_meta.as_ref();
        self.trades.push(TradeRecord {
            symbol: intent.symbol.clone(),
            entry_ts: meta.map_or(intent.timestamp_ms, |m| m.entry_ts),
            exit_ts: intent.timestamp_ms,
            qty,
            entry_price,
            exit_price: exec_price,
            pnl,
            return_pct,
            entry_reason: meta.map_or_else(|| "entry".into(), |m| m.entry_reason.clone()),
            exit_reason: intent.reason.clone(),
        });

        let remaining = self.position.qty.0.saturating_sub(qty.0);
        if remaining == 0 {
            self.position = Position::default();
            self.open_meta = None;
            self.peak_price_since_entry = None;
        } else {
            self.position.qty = Shares(remaining);
        }
    }
}

fn drawdown_from_peak(equity: Price, peak: Price) -> f64 {
    if peak.micros() <= 0 {
        return 0.0;
    }
    ((equity.as_f64() - peak.as_f64()) / peak.as_f64()) * 100.0
}

fn compute_metrics(
    initial_cash: Price,
    curve: &[EquityPoint],
    trades: &[TradeRecord],
) -> BacktestMetrics {
    let final_equity = curve.last().map_or(initial_cash, |p| p.equity);
    let init = initial_cash.as_f64().max(1.0);
    let total_return_pct = ((final_equity.as_f64() - init) / init) * 100.0;
    let buy_and_hold_pct = curve
        .last()
        .map_or(0.0, |p| ((p.benchmark_equity.as_f64() - init) / init) * 100.0);
    let max_drawdown_pct = curve
        .iter()
        .map(|p| p.drawdown_pct)
        .fold(0.0_f64, f64::min)
        .abs();

    let bar_returns: Vec<f64> = curve
        .windows(2)
        .filter_map(|w| {
            let prev = w[0].equity.as_f64();
            (prev > 0.0).then_some((w[1].equity.as_f64() - prev) / prev)
        })
        .collect();

    let (sharpe_ratio, sortino_ratio) = risk_adjusted_ratios(&bar_returns);
    let calmar_ratio = if max_drawdown_pct > 1e-6 {
        total_return_pct / max_drawdown_pct
    } else {
        0.0
    };

    let total_trades = trades.len();
    let wins = trades.iter().filter(|t| t.pnl.micros() > 0).count();
    let win_rate_pct = if total_trades > 0 {
        (wins as f64 / total_trades as f64) * 100.0
    } else {
        0.0
    };

    let gross_profit: f64 = trades
        .iter()
        .filter(|t| t.pnl.micros() > 0)
        .map(|t| t.pnl.as_f64())
        .sum();
    let gross_loss: f64 = trades
        .iter()
        .filter(|t| t.pnl.micros() < 0)
        .map(|t| t.pnl.as_f64().abs())
        .sum();
    let profit_factor = if gross_loss > 1e-9 {
        gross_profit / gross_loss
    } else if gross_profit > 0.0 {
        99.9
    } else {
        0.0
    };

    let total_trade_pnl: i64 = trades.iter().map(|t| t.pnl.micros()).sum();
    let avg_trade_pnl = if total_trades > 0 {
        Price::from_micros(total_trade_pnl / total_trades as i64)
    } else {
        Price::ZERO
    };

    BacktestMetrics {
        initial_cash,
        final_equity,
        total_return_pct,
        buy_and_hold_pct,
        max_drawdown_pct,
        sharpe_ratio,
        sortino_ratio,
        calmar_ratio,
        win_rate_pct,
        profit_factor,
        total_trades,
        avg_trade_pnl,
    }
}

fn risk_adjusted_ratios(returns: &[f64]) -> (f64, f64) {
    if returns.len() < 2 {
        return (0.0, 0.0);
    }
    let n = returns.len() as f64;
    let mean = returns.iter().sum::<f64>() / n;
    let var = returns.iter().map(|r| (r - mean).powi(2)).sum::<f64>() / (n - 1.0);
    let std = var.sqrt();
    let downside_var = returns
        .iter()
        .filter(|&&r| r < 0.0)
        .map(|r| r.powi(2))
        .sum::<f64>()
        / n;
    let downside_std = downside_var.sqrt();
    let annual = 252.0_f64.sqrt();
    let sharpe = if std > 1e-12 { (mean / std) * annual } else { 0.0 };
    let sortino = if downside_std > 1e-12 {
        (mean / downside_std) * annual
    } else {
        0.0
    };
    (sharpe, sortino)
}

// ============================================================================
//  DETERMINISTIC SYNTHETIC MARKET GENERATOR (ZERO-NETWORK BACKTESTING)
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum MarketRegime {
    /// Trending bull market with healthy pullbacks.
    BullTrend,
    /// Oscillating range-bound market ideal for mean reversion.
    MeanRevert,
    /// Multi-regime market: rally, sharp drawdown, and V-shaped recovery.
    Mixed,
}

/// Generates deterministic, realistic OHLCV bars without external RNG crates.
pub fn synthetic_candles(regime: MarketRegime, bars: usize, start_price: f64) -> Vec<Candle> {
    let mut state: u64 = 0x5EED_B011_5E7E_u64;
    let mut price = start_price.max(1.0);
    let start_ts_ms: i64 = 1_735_689_600_000; // 2025-01-01T00:00:00Z
    let day_ms: i64 = 86_400_000;

    (0..bars)
        .map(|i| {
            let u = lcg_unit(&mut state) - 0.5;
            let phase = i as f64 / bars.max(1) as f64;
            let drift = match regime {
                MarketRegime::BullTrend => 0.0014 + 0.006 * (i as f64 * 0.14).sin(),
                MarketRegime::MeanRevert => {
                    let pull = (start_price - price) / start_price * 0.18;
                    pull + 0.012 * (i as f64 * 0.35).sin()
                }
                MarketRegime::Mixed => match phase {
                    p if p < 0.38 => 0.0032 + 0.005 * (i as f64 * 0.18).sin(),
                    p if p < 0.62 => -0.0045 + 0.004 * (i as f64 * 0.25).cos(),
                    _ => 0.0038 + 0.005 * (i as f64 * 0.16).sin(),
                },
            };
            let shock = u * 0.028;
            let open = price;
            let close = (open * (1.0 + drift + shock)).max(1.0);
            let spread = (open - close).abs() + open * (0.004 + lcg_unit(&mut state) * 0.01);
            let high = open.max(close) + spread * 0.5;
            let low = (open.min(close) - spread * 0.5).max(0.5);
            let volume = 800_000 + (lcg_unit(&mut state) * 2_400_000.0) as u64;
            price = close;

            Candle {
                timestamp_ms: start_ts_ms + (i as i64) * day_ms,
                open: Price::from_f64(open),
                high: Price::from_f64(high),
                low: Price::from_f64(low),
                close: Price::from_f64(close),
                volume,
            }
        })
        .collect()
}

fn lcg_unit(state: &mut u64) -> f64 {
    *state = state
        .wrapping_mul(6_364_136_223_846_793_005)
        .wrapping_add(1_442_695_040_888_963_407);
    ((*state >> 11) as f64) / ((1_u64 << 53) as f64)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::strategy::StrategyPreset;

    #[test]
    fn backtest_runs_deterministically_and_produces_metrics() {
        let candles = synthetic_candles(MarketRegime::Mixed, 250, 120.0);
        let mut strat = StrategyPreset::EmaCross.build(Shares(40));
        let report = run_backtest(
            &Symbol::new("NVDA"),
            strat.as_mut(),
            &candles,
            BacktestConfig::default(),
        );
        assert_eq!(report.equity_curve.len(), 250);
        assert!(report.metrics.total_trades >= 1);
    }
}
