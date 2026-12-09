<div align="center">

<img src="assets/logo.svg" alt="bullEy-trader logo" width="156">

# bullEy-trader

An algorithmic trading daemon, interactive terminal workbench, and backtester for the Charles Schwab Trader API, written in Rust.

[![Rust 2024](https://img.shields.io/badge/Rust-2024%20edition-ce422b?style=for-the-badge&logo=rust&logoColor=white)](https://doc.rust-lang.org/edition-guide/rust-2024/)
[![Linux ARM64 | x86_64](https://img.shields.io/badge/Linux-ARM64%20%7C%20x86__64-fcc624?style=for-the-badge&logo=linux&logoColor=black)](#edge-deployment)
[![macOS Apple Silicon | Intel](https://img.shields.io/badge/macOS-Apple%20Silicon%20%7C%20Intel-000000?style=for-the-badge&logo=apple&logoColor=white)](#building-from-source)
[![TLS: rustls](https://img.shields.io/badge/TLS-rustls-38ef7d?style=for-the-badge&logo=letsencrypt&logoColor=black)](#measured-footprint-and-throughput)
[![License: MIT](https://img.shields.io/badge/License-MIT-82aaff?style=for-the-badge)](LICENSE)

</div>

## Overview

`bullEy-trader` compiles algorithmic trading strategies into a single native binary for Linux (`x86_64` and `aarch64`, including Raspberry Pi, Orange Pi, NVIDIA Jetson, and Jetson Thor) and macOS (Apple silicon and Intel). When you run `bullEy` with no arguments, it opens an interactive terminal user interface (TUI) with live price charts, an integrated backtest explorer, a strategy picker, inline ticker switching, and single-key HTML report export. That same binary runs headless as a background service on low-power edge boards.

You write strategies as ordinary Rust functions or structs. Risk limits, slippage, and starting capital live in Rust code or command-line options. Broker credentials are read from environment variables, and authentication tokens are saved outside the repository with `0600` file permissions so only your user account can read them.

## Architecture

An algorithmic trading process performs four distinct jobs at different speeds. Network code polls market data over HTTPS. Strategy code computes indicators and decides whether to trade. Broker code submits orders. User-interface code redraws charts over a terminal or Secure Shell (SSH) session.

If all four jobs share one mutable state behind a mutex, a slow terminal redraw or network timeout stalls order evaluation. To avoid lock contention, `bullEy-trader` uses Communicating Sequential Processes (CSP), a concurrency model in which independent tasks own their private state and exchange messages over bounded queues.

<p align="center">
  <img src="assets/fig-architecture.svg" alt="bullEy-trader system architecture" width="100%">
</p>

Four asynchronous tasks cooperate as shown in the architecture diagram above:

- A producer task (`run_feed_producer`) loads recent historical bars from Charles Schwab Market Data v1 to warm up indicators, then polls live quotes or streams synthetic test bars. It sends each bar through a bounded multi-producer, single-consumer (`mpsc`) channel with capacity 64. If downstream work slows down, the full queue applies backpressure and prevents unbounded memory growth.
- A single execution actor (`spawn_daemon`) owns the indicator state, active strategy, cash balance, open position, and broker handle. Because one task has exclusive ownership of trading state, bar processing runs sequentially without locks or data races.
- After every bar, the actor publishes an immutable `DaemonSnapshot` through a single-slot `watch` channel. The terminal workbench always reads the newest snapshot. When an SSH connection lags, older frames are overwritten cleanly and strategy evaluation continues uninterrupted.

- Interactive keystrokes (`p` to pause, `f` to close an open position, `q` to quit) and shutdown signals travel back to the actor on a separate `mpsc` control channel of capacity 16.

## From bar to fill

A common bug in trading software occurs when backtesting and live trading run separate code paths. In `bullEy-trader`, every market bar passes through one shared pipeline across historical backtesting, simulated paper trading, Charles Schwab order preview (`/previewOrder`), and live order routing (`/orders`).

<p align="center">
  <img src="assets/fig-order-flow.svg" alt="Per-bar evaluation and risk gate flow" width="100%">
</p>

Each market bar is represented as an open-high-low-close-volume (OHLCV) `Candle`, recording the opening price, highest price, lowest price, closing price, and traded share count for one time interval. On each bar, the engine updates active indicators, calls your strategy function to obtain an `Action`, and validates any resulting order through the stateless `RiskGuard` before dispatching it to a broker backend.

### Writing a strategy as a plain Rust function

Any Rust function or closure with signature `fn(&mut Market) -> Action` implements the `Strategy` trait automatically. You request technical indicators directly on `market`. When your strategy requests an indicator for the first time, `Market` initializes it, replays up to 512 prior bars from its rolling ring buffer, and updates it automatically on every subsequent bar.

The function below implements a trend-following strategy using two exponential moving averages (EMA) and the relative strength index (RSI). An EMA weights recent prices more heavily than older prices, while RSI is an oscillator from 0 to 100 that compares recent upward and downward price movement.

```rust
use bulley_trader::prelude::*;

/// Enter long on a 9/21 EMA upward crossover when RSI is below 68.
/// Exit on a downward crossover, a 4% trailing pullback, or a 3% stop loss.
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

// Run a backtest with default $25,000 cash and 5 basis points of slippage.
let bars = synthetic_candles(MarketRegime::Mixed, 260, 130.0);
let report = backtest("NVDA", &bars, momentum_crossover);

// Export a self-contained HTML report with inline vector charts.
report.save_html("nvda_tearsheet.html")?;
```

Every indicator query returns a `Reading` containing the current and previous bar values as `Option<f64>`. While an indicator is still warming up, its `PartialOrd` implementation returns `None`. In Rust, comparisons against `None` evaluate to `false`, so expressions such as `rsi < 68.0` and `fast_average.crosses_above(slow_average)` suppress warm-up signals cleanly without unwrapping options.

### Writing a stateful struct strategy

When a strategy needs configurable parameters or custom state across bars, implement the single-method `Strategy` trait on a struct. The example below uses Bollinger bands, which place an upper and lower envelope two standard deviations around a 20-bar moving average to identify unusually stretched prices.

```rust
use bulley_trader::prelude::*;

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

        // Buy when price closes below the lower band in oversold territory.
        let should_enter = rsi < self.oversold_rsi && close < bands.lower;

        // Exit after price recovers or when unrealized loss reaches 4%.
        let should_exit = rsi > self.overbought_rsi || market.pnl_pct() <= -4.0;

        match market.holding() {
            false if should_enter => Buy(self.shares),
            true if should_exit => SellAll,
            _ => Hold,
        }
    }
}
```

Run both strategies side-by-side and generate an HTML report using the bundled example:

```sh
cargo run --example custom_algo
```

## Engineering design and trade-offs

This section explains the numerical representation, safety invariants, failure behavior, and intentional scope boundaries of the current release.

### Fixed-point pricing

Binary floating-point numbers (`f64`) cannot represent many decimal dollar amounts exactly; for example, `0.1 + 0.2` produces `0.30000000000000004`. Over thousands of partial fills, commissions, and balance updates, tiny rounding errors accumulate into reconciliation mismatches.

`bullEy-trader` stores all monetary values (prices, cash balances, order notional values, and realized profit and loss, abbreviated P&L) as `Price(i64)` scaled in micro-dollars, where `1_000_000` units equal `$1.00`. Integer addition, subtraction, and multiplication use saturating arithmetic, fit in a single 64-bit CPU register, cover values up to `$9.22 × 10^12`, and require zero external decimal crates. Statistical indicators convert prices to `f64` where smoothing ratios and square roots are needed.

Domain identifiers and quantities are wrapped in distinct newtypes in [`src/domain.rs`](src/domain.rs): `Symbol` for normalized uppercase tickers, `AccountHash` for Charles Schwab's encrypted account identifier, `OrderId`, `Shares(u64)`, `Bps(u32)` for basis points (where 1 basis point equals 0.01%), and `Pct(f64)`. Mixing a ticker symbol with an account hash fails at compile time.

### Causal indicator warm-up and backtest realism

A subtle error in backtesting is look-ahead bias, where a strategy accidentally reads future prices when computing an indicator. Inside `Market`, lazy backfill only replays bars from index `0` up to the current bar. Historical backtesting and live execution call the exact same `Market::advance`, `Strategy::on_bar`, and `RiskGuard::evaluate` functions.

Simulated fills apply adverse slippage to model the bid-ask spread and market impact. Buy orders fill above the bar close at `price * (1 + bps / 10_000)`, and sell orders fill below the bar close at `price * (1 - bps / 10_000)`.

### Failure behavior and safety interlocks

- Pre-trade risk checks fail closed. Before any order reaches a broker backend, `RiskGuard::evaluate` verifies positive quantity, daily realized loss circuit breaker, bar cooldown, maximum order notional, maximum position notional, and available cash or held shares. Any failure returns an exhaustive `RiskRejection` enum and blocks the order.
- Transient quote failures are isolated. If `GET /{symbol}/quotes` times out or returns a zero price, the producer skips that polling tick and retries on the next interval without modifying position state.
- Live order execution is gated by an explicit interlock. The daemon defaults to `paper` mode, supports dry-run broker validation via Charles Schwab's `/previewOrder` endpoint (`--mode preview`), and refuses to start in `live` mode unless `--confirm-live` is passed.
- Open Authorization 2.0 (OAuth 2.0) tokens are managed automatically. `SchwabAuth` refreshes the 30-minute bearer access token when fewer than 90 seconds remain and writes the token bundle to `$XDG_CACHE_HOME/bullEy-trader/schwab-token.json` with `0600` permissions. Charles Schwab refresh tokens expire after 7 days; once expired, API calls return `AuthError::TokenRequestFailed` until you run `bullEy login` again.
- Account numbers printed by `bullEy accounts` are masked to their final four digits.

### Portability without OpenSSL

Linking system OpenSSL across ARM64 Linux distributions (Raspberry Pi OS, Armbian on Orange Pi, and JetPack on NVIDIA Jetson) often breaks across `libssl` versions. `bullEy-trader` compiles `reqwest` with `rustls-tls`, a pure-Rust Transport Layer Security (TLS) implementation. As verified by `ldd`, the release binary links solely against `libc`, `libm`, and `libgcc_s`.

### Current scope and known limitations

- Market data polling uses Charles Schwab's Representational State Transfer (REST) `/quotes` endpoint after seeding from `/pricehistory`. Real-time WebSocket streaming through Schwab's `streamerInfo` socket endpoint is planned for a subsequent release.
- Each daemon instance manages one symbol. Running a multi-symbol watchlist today uses one lightweight `systemd` unit per symbol.
- Paper and live session fills are stored in memory and logged to standard output or the `systemd` journal. After a host reboot with an open live position, you should reconcile against `bullEy accounts` because a local write-ahead ledger is not yet persisted on disk.

## Online indicator complexity

Every indicator in [`src/indicator.rs`](src/indicator.rs) updates incrementally per bar without rescanning the full price history after initialization.

| Indicator | Full name | Update time | Space |
|---|---|---|---|
| `Ema(n)` | Exponential moving average | $O(1)$ | $O(1)$ |
| `Rsi(n)` | Wilder's relative strength index | $O(1)$ | $O(1)$ |
| `Atr(n)` | Wilder's average true range | $O(1)$ | $O(1)$ |
| `Vwap` | Volume-weighted average price | $O(1)$ | $O(1)$ |
| `Sma(n)` | Simple moving average (ring buffer) | $O(1)$ | $O(n)$ |
| `Bollinger(n, k)` | Rolling mean and $k$-sigma envelopes | $O(n)$ | $O(n)$ |

## Measured footprint and throughput

The measurements below were collected on an NVIDIA Jetson (`Linux 5.15.148-tegra aarch64`) running Rust 1.96 nightly with `--release` (thin link-time optimization, or LTO, and stripped symbols). Resident set size (RSS) reports the peak physical RAM allocated by the operating system during each run.

| Measurement | Result | Command |
|---|---|---|
| Stripped release binary size | `4.2 MB` | `ls -lh target/release/bullEy` |
| Shared library links | `libc`, `libm`, `libgcc_s` | `ldd target/release/bullEy` |
| 10,000-bar backtest (EMA 9/21 + RSI 14) | `8.74 ms` wall, `8.65 MB` peak RSS | `bullEy backtest NVDA --bars 10000` |
| 100,000-bar backtest (EMA 9/21 + RSI 14) | `40.17 ms` wall, `18.1 MB` peak RSS | `bullEy backtest NVDA --bars 100000` |

Backtest wall times include process startup, synthetic OHLCV bar generation, indicator updates, `RiskGuard` validation, and annualized Sharpe, Sortino, Calmar, and drawdown calculations.

## Charles Schwab API coverage

The asynchronous HTTP client in [`src/schwab/client.rs`](src/schwab/client.rs) targets the Charles Schwab Trader API Individual OpenAPI 3 (OAS3) specifications.

| API Product | Base URL | Implemented Endpoints |
|---|---|---|
| OAuth 2.0 | `https://api.schwabapi.com/v1/oauth` | `/authorize`, `/token` |
| Trader v1 | `https://api.schwabapi.com/trader/v1` | `/accounts/accountNumbers`, `/accounts`, `/accounts/{accountNumber}`, `/accounts/{accountNumber}/orders`, `/accounts/{accountNumber}/previewOrder`, `DELETE /accounts/{accountNumber}/orders/{orderId}`, `/userPreference` |
| Market Data v1 | `https://api.schwabapi.com/marketdata/v1` | `/quotes`, `/{symbol_id}/quotes`, `/chains`, `/expirationchain`, `/pricehistory`, `/movers/{symbol_id}`, `/markets`, `/markets/{market_id}`, `/instruments`, `/instruments/{cusip_id}` |

## Building from source

Install a Rust toolchain supporting the 2024 edition through [rustup](https://rustup.rs), then compile the release binary:

```sh
cargo build --release
```

Cargo writes the compiled executable to `target/release/bullEy`.

## Usage

### Interactive terminal workbench

Start the workbench directly without flags, or pass a ticker symbol such as `bullEy AAPL`:

```sh
cargo run --release
```

Every action is shown on the bottom bar of the terminal:

| Key | Action |
|---|---|
| `Tab` | Switch between Live Daemon view and Backtest Explorer |
| `↑` / `↓` or `1`–`4` | Select a strategy preset and inspect its rule summary |
| `/` | Enter a ticker symbol inline |
| `g` | Cycle synthetic market regimes (`Mixed`, `BullTrend`, `MeanRevert`) |
| `e` | Export the current backtest to a single-file HTML report with Scalable Vector Graphics (SVG) charts |
| `p` / `f` | Pause strategy evaluation or close the open position at market |
| `?` | Open the inline Controls and Charles Schwab setup modal |
| `q` | Graceful shutdown |

### Command-line subcommands

```sh
# Offline backtest and single-file HTML/SVG tearsheet
bullEy backtest NVDA --strategy ema-cross --report nvda_tearsheet.html

# Charles Schwab OAuth 2.0 login (prints URL and reads redirect URL from stdin)
export SCHWAB_APP_KEY="your-app-key"
export SCHWAB_APP_SECRET="your-app-secret"
export SCHWAB_CALLBACK_URL="https://127.0.0.1"
bullEy login

# Accounts, live quotes, and 1-year Charles Schwab daily historical backtest
bullEy accounts
bullEy quote NVDA AAPL SPY
bullEy backtest NVDA --schwab --report nvda_real.html

# Validate orders against Charles Schwab /previewOrder without executing
bullEy run NVDA --schwab-feed --mode preview

# Live execution (requires explicit interlock flag)
bullEy run NVDA --schwab-feed --mode live --confirm-live
```

## Edge deployment

<p align="center">
  <img src="assets/fig-deployment.svg" alt="bullEy-trader edge deployment" width="100%">
</p>

On Linux ARM64 or `x86_64` hosts, generate a hardened user `systemd` service unit configured with `NoNewPrivileges=true`, `PrivateTmp=true`, and `MemoryMax=128M`:

```sh
bullEy service NVDA --strategy ema-cross --mode preview \
  > ~/.config/systemd/user/bullEy-nvda.service

systemctl --user daemon-reload
systemctl --user enable --now bullEy-nvda.service
```

Store `SCHWAB_APP_KEY`, `SCHWAB_APP_SECRET`, and `SCHWAB_CALLBACK_URL` in `~/.config/bullEy-trader.env` with `chmod 600`.

## Disclaimer

This software is provided under the MIT license for research and engineering use. Algorithmic trading carries financial risk. Validate strategy behavior in `backtest`, `paper`, and Charles Schwab's `preview` mode before enabling `--mode live --confirm-live`.
