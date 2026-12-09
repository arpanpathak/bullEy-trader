//! Demonstrates writing trading strategies as a plain Rust function and as a
//! stateful struct, running backtests, and saving an offline HTML report.

use bulley_trader::prelude::*;

/// Enters long on a 9/21 exponential moving average crossover when momentum is
/// not overbought, and exits on a downward crossover or risk stop.
fn momentum_crossover(market: &mut Market) -> Action {
    // Query online indicators; warm-up bars evaluate comparisons to false.
    let fast_average = market.ema(9);
    let slow_average = market.ema(21);
    let rsi = market.rsi(14);

    let should_enter = fast_average.crosses_above(slow_average) && rsi < 68.0;

    let should_exit = fast_average.crosses_below(slow_average)
        || market.trail_dd() >= 4.0
        || market.pnl_pct() <= -3.0;

    match market.holding() {
        false if should_enter => Buy(40),
        true if should_exit => SellAll,
        _ => Hold,
    }
}

/// Mean-reversion strategy with configurable entry and exit thresholds.
struct MeanReversion {
    shares: u64,
    oversold_rsi: f64,
    overbought_rsi: f64,
}

impl Strategy for MeanReversion {
    fn name(&self) -> &str {
        "mean-reversion"
    }

    fn on_bar(&mut self, market: &mut Market) -> Action {
        let rsi = market.rsi(14);
        let bands = market.bollinger(20, 2.0);
        let close = market.close();

        // Buy when price closes below the lower Bollinger band in oversold territory.
        let should_enter = rsi < self.oversold_rsi && close < bands.lower;

        // Exit after price recovers or when unrealized loss reaches 4 percent.
        let should_exit = rsi > self.overbought_rsi || market.pnl_pct() <= -4.0;

        match market.holding() {
            false if should_enter => Buy(self.shares),
            true if should_exit => SellAll,
            _ => Hold,
        }
    }
}

fn main() -> std::io::Result<()> {
    // Generate 260 synthetic daily bars covering rally, drawdown, and recovery phases.
    let bars = synthetic_candles(MarketRegime::Mixed, 260, 130.0);

    let momentum_report = backtest(
        "NVDA",
        &bars,
        NamedStrategy::new("momentum-crossover", momentum_crossover),
    );

    let reversion_report = backtest(
        "NVDA",
        &bars,
        MeanReversion {
            shares: 40,
            oversold_rsi: 35.0,
            overbought_rsi: 66.0,
        },
    );

    for report in [&momentum_report, &reversion_report] {
        println!(
            "{:<20} | return {:+6.2}% | sharpe {:5.2} | maxDD -{:5.2}% | trades {:2} | win {:5.1}%",
            report.strategy_name,
            report.metrics.total_return_pct,
            report.metrics.sharpe_ratio,
            report.metrics.max_drawdown_pct,
            report.metrics.total_trades,
            report.metrics.win_rate_pct,
        );
    }

    // Write a single-file offline HTML report containing inline SVG charts.
    momentum_report.save_html("nvda_tearsheet.html")?;
    println!("Wrote nvda_tearsheet.html");

    Ok(())
}
