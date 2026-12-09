//! Strategy interface and built-in CLI presets.
//!
//! Any plain Rust function `fn(&mut Market) -> Action` or closure implements
//! [`Strategy`] automatically, allowing identical execution across backtesting,
//! paper trading, Schwab order preview, and live order routing.

use crate::domain::Action::{Buy, Hold, SellAll};
use crate::domain::{Action, Shares};
use crate::indicator::Market;

/// Core strategy trait implemented by functions, closures, and custom structs.
pub trait Strategy: Send {
    /// Human-readable name displayed in reports and the terminal workbench.
    fn name(&self) -> &str {
        "custom"
    }

    /// Called once per bar after `market` has advanced with the new candle.
    fn on_bar(&mut self, market: &mut Market) -> Action;
}

impl<F> Strategy for F
where
    F: FnMut(&mut Market) -> Action + Send,
{
    fn on_bar(&mut self, market: &mut Market) -> Action {
        (self)(market)
    }
}

/// Attaches a display name to any function or closure strategy.
pub struct NamedStrategy<F> {
    name: String,
    func: F,
}

impl<F> NamedStrategy<F>
where
    F: FnMut(&mut Market) -> Action + Send,
{
    pub fn new(name: impl Into<String>, func: F) -> Self {
        Self {
            name: name.into(),
            func,
        }
    }
}

impl<F> Strategy for NamedStrategy<F>
where
    F: FnMut(&mut Market) -> Action + Send,
{
    fn name(&self) -> &str {
        &self.name
    }

    fn on_bar(&mut self, market: &mut Market) -> Action {
        (self.func)(market)
    }
}

/// Built-in strategies selectable from the command line or terminal workbench.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum StrategyPreset {
    /// 9/21 exponential moving average crossover with RSI filter and 4% trailing stop.
    EmaCross,
    /// 20-bar Bollinger lower band and RSI mean reversion.
    MeanReversion,
    /// Trend momentum above 20-bar EMA with 15-bar SMA and trailing stop exit.
    Breakout,
    /// Price crossing volume-weighted average price with RSI filter.
    VwapPullback,
}

impl StrategyPreset {
    pub fn build(self, qty: Shares) -> Box<dyn Strategy> {
        let shares = qty.0;

        match self {
            Self::EmaCross => {
                Box::new(NamedStrategy::new("ema-cross(9/21)", move |market: &mut Market| {
                    let fast = market.ema(9);
                    let slow = market.ema(21);
                    let rsi = market.rsi(14);

                    let should_enter = fast.crosses_above(slow) && rsi < 70.0;
                    let should_exit = fast.crosses_below(slow)
                        || market.trail_dd() >= 4.0
                        || market.pnl_pct() <= -3.0;

                    match market.holding() {
                        false if should_enter => Buy(shares),
                        true if should_exit => SellAll,
                        _ => Hold,
                    }
                }))
            }

            Self::MeanReversion => Box::new(NamedStrategy::new(
                "mean-reversion(bb20/rsi14)",
                move |market: &mut Market| {
                    let bands = market.bollinger(20, 2.0);
                    let rsi = market.rsi(14);
                    let close = market.close();

                    let should_enter = close < bands.lower && rsi < 35.0;
                    let should_exit = close > bands.mid || rsi > 65.0 || market.pnl_pct() <= -4.0;

                    match market.holding() {
                        false if should_enter => Buy(shares),
                        true if should_exit => SellAll,
                        _ => Hold,
                    }
                },
            )),

            Self::Breakout => Box::new(NamedStrategy::new(
                "breakout(ema20/sma15)",
                move |market: &mut Market| {
                    let trend = market.ema(20);
                    let exit_average = market.sma(15);
                    let rsi = market.rsi(14);
                    let close = market.close();

                    let should_enter = close > trend && rsi > 55.0 && rsi < 78.0;
                    let should_exit = close < exit_average
                        || market.trail_dd() >= 3.5
                        || market.pnl_pct() >= 10.0;

                    match market.holding() {
                        false if should_enter => Buy(shares),
                        true if should_exit => SellAll,
                        _ => Hold,
                    }
                },
            )),

            Self::VwapPullback => {
                Box::new(NamedStrategy::new("vwap-pullback", move |market: &mut Market| {
                    let vwap = market.vwap();
                    let rsi = market.rsi(14);
                    let close = market.close();

                    let should_enter = close.crosses_above(vwap) && rsi < 65.0;
                    let should_exit = close.crosses_below(vwap)
                        || market.pnl_pct() <= -2.5
                        || market.pnl_pct() >= 6.0;

                    match market.holding() {
                        false if should_enter => Buy(shares),
                        true if should_exit => SellAll,
                        _ => Hold,
                    }
                }))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::{Candle, Position, Price};

    fn simple_cross(market: &mut Market) -> Action {
        let fast = market.ema(2);
        let slow = market.ema(4);

        match market.holding() {
            false if fast.crosses_above(slow) => Buy(5),
            _ => Hold,
        }
    }

    #[test]
    fn plain_rust_function_works_as_strategy() {
        let mut strategy = simple_cross;
        let mut market = Market::default();
        let prices = [100.0, 99.0, 98.0, 97.0, 96.0, 102.0, 108.0];

        let actions: Vec<Action> = prices
            .iter()
            .enumerate()
            .map(|(index, &price)| {
                let candle = Candle {
                    timestamp_ms: index as i64 * 60_000,
                    open: Price::from_f64(price),
                    high: Price::from_f64(price),
                    low: Price::from_f64(price),
                    close: Price::from_f64(price),
                    volume: 1_000,
                };

                market.advance(
                    index,
                    &candle,
                    Position::default(),
                    Price::from_dollars(10_000),
                    None,
                );

                strategy.on_bar(&mut market)
            })
            .collect();

        assert!(actions.contains(&Buy(5)));
    }
}
