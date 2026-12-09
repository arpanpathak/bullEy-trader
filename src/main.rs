use std::io::{self, Write};
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};

use bulley_trader::backtest::{BacktestConfig, MarketRegime, run_backtest, synthetic_candles};
use bulley_trader::daemon::{
    Broker, DaemonCommand, DaemonConfig, FeedSource, spawn_daemon, systemd_unit_template,
};
use bulley_trader::domain::{Bps, ExecutionMode, Price, Shares, Symbol};
use bulley_trader::report::write_html_tearsheet;
use bulley_trader::risk::RiskLimits;
use bulley_trader::schwab::{PriceHistoryParams, SchwabAuth, SchwabClient};
use bulley_trader::strategy::StrategyPreset;
use bulley_trader::tui::run_workbench;

#[derive(Debug, Parser)]
#[command(
    name = "bullEy",
    version,
    about = "Algorithmic trading daemon, interactive workbench, and backtester for the Charles Schwab Trader API"
)]
struct Cli {
    /// Ticker symbol to open when launching the interactive workbench directly
    #[arg(default_value = "NVDA")]
    symbol: String,

    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Complete Charles Schwab OAuth2 authorisation (SSH-compatible)
    #[command(alias = "auth")]
    Login,
    /// Show linked Schwab accounts, balances, and open positions
    Accounts,
    /// Fetch quotes from Schwab Market Data v1 (e.g. `bullEy quote NVDA AAPL SPY`)
    #[command(alias = "quotes")]
    Quote {
        #[arg(required = true)]
        symbols: Vec<String>,
    },
    /// Run a backtest and optionally write an HTML/SVG tearsheet
    Backtest {
        #[arg(default_value = "NVDA")]
        symbol: String,
        #[arg(short, long, value_enum, default_value_t = StrategyPreset::EmaCross)]
        strategy: StrategyPreset,
        #[arg(long, default_value_t = 40)]
        shares: u64,
        #[arg(long, default_value_t = 25_000.0)]
        cash: f64,
        #[arg(long, default_value_t = 5)]
        slippage_bps: u32,
        /// Fetch 1-year daily candles from Schwab Market Data v1
        #[arg(long)]
        schwab: bool,
        #[arg(long, value_enum, default_value_t = MarketRegime::Mixed)]
        regime: MarketRegime,
        #[arg(long, default_value_t = 260)]
        bars: usize,
        #[arg(short, long)]
        report: Option<PathBuf>,
    },
    /// Run the trading daemon (defaults to paper mode with interactive workbench)
    #[command(alias = "daemon")]
    Run {
        #[arg(default_value = "NVDA")]
        symbol: String,
        #[arg(short, long, value_enum, default_value_t = StrategyPreset::EmaCross)]
        strategy: StrategyPreset,
        #[arg(short, long, value_enum, default_value_t = ExecutionMode::Paper)]
        mode: ExecutionMode,
        /// Required flag to enable order submission in `--mode live`
        #[arg(long)]
        confirm_live: bool,
        /// Poll Schwab Market Data v1 quotes instead of synthetic candles
        #[arg(long)]
        schwab_feed: bool,
        #[arg(long, default_value_t = 20)]
        shares: u64,
        #[arg(long, default_value_t = 25_000.0)]
        cash: f64,
        #[arg(long, default_value_t = 10_000.0)]
        max_order_usd: f64,
        #[arg(long, default_value_t = 1_000.0)]
        max_daily_loss_usd: f64,
        #[arg(long, default_value_t = 150)]
        tick_ms: u64,
        /// Run headless without the terminal UI (for systemd / edge nodes)
        #[arg(long)]
        headless: bool,
    },
    /// Print a hardened systemd user service unit for Linux edge hosts
    Service {
        #[arg(default_value = "NVDA")]
        symbol: String,
        #[arg(short, long, default_value = "ema-cross")]
        strategy: String,
        #[arg(short, long, value_enum, default_value_t = ExecutionMode::Paper)]
        mode: ExecutionMode,
    },
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    match cli.command {
        None => {
            cmd_daemon(
                Symbol::new(cli.symbol),
                StrategyPreset::EmaCross,
                ExecutionMode::Paper,
                false,
                false,
                Shares(20),
                Price::from_dollars(25_000),
                Price::from_dollars(10_000),
                Price::from_dollars(1_000),
                120,
                false,
            )
            .await
        }
        Some(Command::Login) => cmd_auth().await,
        Some(Command::Accounts) => cmd_accounts().await,
        Some(Command::Quote { symbols }) => cmd_quotes(symbols).await,
        Some(Command::Backtest {
            symbol,
            strategy,
            shares,
            cash,
            slippage_bps,
            schwab,
            regime,
            bars,
            report,
        }) => {
            cmd_backtest(
                Symbol::new(symbol),
                strategy,
                Shares(shares),
                Price::from_f64(cash),
                Bps(slippage_bps),
                schwab,
                regime,
                bars,
                report,
            )
            .await
        }
        Some(Command::Run {
            symbol,
            strategy,
            mode,
            confirm_live,
            schwab_feed,
            shares,
            cash,
            max_order_usd,
            max_daily_loss_usd,
            tick_ms,
            headless,
        }) => {
            cmd_daemon(
                Symbol::new(symbol),
                strategy,
                mode,
                confirm_live,
                schwab_feed,
                Shares(shares),
                Price::from_f64(cash),
                Price::from_f64(max_order_usd),
                Price::from_f64(max_daily_loss_usd),
                tick_ms,
                headless,
            )
            .await
        }
        Some(Command::Service {
            symbol,
            strategy,
            mode,
        }) => {
            print!("{}", systemd_unit_template(&Symbol::new(symbol), &strategy, mode));
            Ok(())
        }
    }
}

async fn cmd_auth() -> Result<()> {
    let client = SchwabClient::from_env()
        .context("set SCHWAB_APP_KEY and SCHWAB_APP_SECRET environment variables first")?;
    let url = client.auth().authorize_url()?;
    println!("1. Open this URL in any browser and approve access:\n\n   {url}\n");
    print!("2. Paste the full redirected URL here: ");
    io::stdout().flush()?;

    let mut line = String::new();
    io::stdin().read_line(&mut line)?;
    let code = SchwabAuth::extract_code(&line)?;
    let bundle = client.auth().exchange_code(&code).await?;
    println!(
        "\nSaved Schwab OAuth token (chmod 0600) to {}\nAccess expires:  {}\nRefresh expires: {}",
        client.auth().token_path().display(),
        bundle.expires_at,
        bundle.refresh_expires_at
    );
    Ok(())
}

async fn cmd_accounts() -> Result<()> {
    let client = SchwabClient::from_env()?;
    let hashes = client.account_numbers().await?;
    let accounts = client.accounts(true).await?;

    println!("Linked Schwab Accounts ({}):", accounts.len());
    for env in &accounts {
        let acct = &env.securities_account;
        let hash_display = hashes
            .iter()
            .find(|h| h.account_number == acct.account_number)
            .map(|h| h.hash_value.to_string())
            .unwrap_or_else(|| "n/a".into());
        let bal = acct.current_balances.clone().unwrap_or_default();
        println!(
            "  {} [{}] hash={}  equity=${:.2}  cash=${:.2}  buying_power=${:.2}",
            mask_account(&acct.account_number),
            acct.account_type,
            hash_display,
            bal.liquidation_value,
            bal.cash_balance,
            bal.buying_power
        );
        for pos in &acct.positions {
            println!(
                "    • {:<6} qty={:<6.0} avg=${:<8.2} mkt=${:<10.2} day_pnl=${:+.2}",
                pos.instrument.symbol,
                pos.long_quantity - pos.short_quantity,
                pos.average_price,
                pos.market_value,
                pos.current_day_profit_loss
            );
        }
    }
    Ok(())
}

async fn cmd_quotes(raw_symbols: Vec<String>) -> Result<()> {
    let client = SchwabClient::from_env()?;
    let symbols: Vec<Symbol> = raw_symbols
        .into_iter()
        .flat_map(|s| {
            s.split(',')
                .map(Symbol::new)
                .filter(|sym| !sym.as_str().is_empty())
                .collect::<Vec<_>>()
        })
        .collect();
    let quotes = client.quotes(&symbols).await?;
    for sym in &symbols {
        match quotes.get(sym.as_str()) {
            Some(env) => {
                let q = &env.quote;
                println!(
                    "{:<6} last=${:<9.2} bid=${:<9.2} ask=${:<9.2} chg={:+.2}%  vol={}",
                    sym,
                    q.effective_price().as_f64(),
                    q.bid_price,
                    q.ask_price,
                    q.net_percent_change,
                    q.total_volume
                );
            }
            None => println!("{sym:<6} (not found)"),
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn cmd_backtest(
    symbol: Symbol,
    preset: StrategyPreset,
    shares: Shares,
    cash: Price,
    slippage: Bps,
    use_schwab: bool,
    regime: MarketRegime,
    bars: usize,
    report_path: Option<PathBuf>,
) -> Result<()> {
    let candles = if use_schwab {
        let client = SchwabClient::from_env()?;
        client
            .price_history(&symbol, &PriceHistoryParams::daily_one_year())
            .await?
    } else {
        synthetic_candles(regime, bars, 130.0)
    };

    let mut strat = preset.build(shares);
    let cfg = BacktestConfig::default()
        .initial_cash(cash)
        .slippage(slippage)
        .risk(
            RiskLimits::default()
                .max_order_notional(cash)
                .max_position_notional(cash)
                .max_daily_loss(cash),
        );
    let report = run_backtest(&symbol, strat.as_mut(), &candles, cfg);
    let m = &report.metrics;

    println!("bullEy-trader backtest · {} · {}", report.symbol, report.strategy_name);
    println!("────────────────────────────────────────────────────────");
    println!(
        "Bars:           {} ({} fills, {} trades)",
        report.candles.len(),
        report.fills.len(),
        m.total_trades
    );
    println!("Initial Cash:   {}", m.initial_cash);
    println!(
        "Final Equity:   {} ({:+.2}% vs B&H {:+.2}%)",
        m.final_equity, m.total_return_pct, m.buy_and_hold_pct
    );
    println!(
        "Sharpe/Sortino: {:.2} / {:.2} (Calmar {:.2})",
        m.sharpe_ratio, m.sortino_ratio, m.calmar_ratio
    );
    println!("Max Drawdown:   -{:.2}%", m.max_drawdown_pct);
    println!(
        "Win Rate / PF:  {:.1}% / {:.2} (avg {})",
        m.win_rate_pct, m.profit_factor, m.avg_trade_pnl
    );

    if let Some(path) = report_path {
        write_html_tearsheet(&report, &path)?;
        println!("Tearsheet:      {}", path.display());
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn cmd_daemon(
    symbol: Symbol,
    preset: StrategyPreset,
    mode: ExecutionMode,
    confirm_live: bool,
    schwab_feed: bool,
    shares: Shares,
    cash: Price,
    max_order: Price,
    max_daily_loss: Price,
    tick_ms: u64,
    headless: bool,
) -> Result<()> {
    if mode == ExecutionMode::Live && !confirm_live {
        bail!("refusing to start in LIVE mode without explicit `--confirm-live` safety flag");
    }

    let strategy = preset.build(shares);
    let risk = RiskLimits::default()
        .max_order_notional(max_order)
        .max_position_notional(cash)
        .max_daily_loss(max_daily_loss);

    let needs_schwab = schwab_feed || mode != ExecutionMode::Paper;
    let schwab_client = if needs_schwab {
        Some(SchwabClient::from_env()?)
    } else {
        None
    };

    let broker = match mode {
        ExecutionMode::Paper => Broker::Paper {
            slippage: Bps(5),
            next_id: 1,
        },
        ExecutionMode::Preview => {
            let client = schwab_client
                .clone()
                .context("Schwab credentials are required for preview mode")?;
            let hash = primary_account_hash(&client).await?;

            Broker::SchwabPreview {
                client,
                account_hash: hash,
            }
        }
        ExecutionMode::Live => {
            let client = schwab_client
                .clone()
                .context("Schwab credentials are required for live mode")?;
            let hash = primary_account_hash(&client).await?;

            Broker::SchwabLive {
                client,
                account_hash: hash,
            }
        }
    };

    let feed = if schwab_feed {
        let client = schwab_client.context("Schwab credentials are required for --schwab-feed")?;

        FeedSource::SchwabQuotes {
            client,
            symbol: symbol.clone(),
            poll_interval: Duration::from_millis(tick_ms.max(1_000)),
        }
    } else {
        FeedSource::SyntheticStream {
            candles: synthetic_candles(MarketRegime::Mixed, 400, 130.0),
            tick_interval: Duration::from_millis(tick_ms.max(20)),
        }
    };

    let cfg = DaemonConfig {
        symbol: symbol.clone(),
        initial_cash: cash,
        risk,
        headless_log: headless,
    };
    let (snap_rx, cmd_tx, handle) = spawn_daemon(cfg, feed, strategy, broker);

    if headless {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {
                let _ = cmd_tx.send(DaemonCommand::Shutdown).await;
            }
            _ = handle => return Ok(()),
        }
        return Ok(());
    }

    let allow_respawn = !schwab_feed && mode == ExecutionMode::Paper;
    run_workbench(symbol, preset, shares, cash, snap_rx, cmd_tx, allow_respawn).await?;
    let _ = handle.await;
    Ok(())
}

async fn primary_account_hash(
    client: &SchwabClient,
) -> Result<bulley_trader::domain::AccountHash> {
    let hashes = client.account_numbers().await?;
    hashes
        .into_iter()
        .next()
        .map(|a| a.hash_value)
        .context("no Schwab accounts returned by /accounts/accountNumbers")
}

fn mask_account(raw: &str) -> String {
    let tail = raw.len().saturating_sub(4);
    format!("…{}", &raw[tail..])
}
