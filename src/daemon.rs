//! CSP-style asynchronous trading daemon and broker dispatch.
//!
//! Separates market data ingestion (`mpsc(64)`), single-owner lock-free strategy
//! execution, command control (`mpsc(16)`), and non-blocking telemetry publication
//! (`watch(1)`) so terminal rendering or network hiccups never corrupt trading state.

use std::collections::VecDeque;
use std::time::Duration;

use chrono::Utc;
use tokio::sync::{mpsc, watch};

use crate::backtest::action_to_intent;
use crate::domain::{
    AccountHash, Bps, Candle, ExecutionMode, Fill, OrderId, OrderIntent, Position, Price, Shares,
    Side, Symbol,
};
use crate::indicator::Market;
use crate::risk::{RiskGuard, RiskLimits, RiskSnapshot};
use crate::schwab::{PriceHistoryParams, SchwabClient};
use crate::strategy::Strategy;

const MAX_HISTORY_POINTS: usize = 180;
const MAX_LOG_LINES: usize = 60;

/// Control messages sent from the TUI or OS signal handler to the trading daemon.
#[derive(Debug, Clone, Copy)]
pub enum DaemonCommand {
    TogglePause,
    FlattenNow,
    Shutdown,
}

/// Immutable telemetry snapshot pushed over a `watch` channel to TUI or logger.
#[derive(Debug, Clone)]
pub struct DaemonSnapshot {
    pub symbol: Symbol,
    pub strategy_name: String,
    pub mode: ExecutionMode,
    pub paused: bool,
    pub bar_count: usize,
    pub last_price: Price,
    pub cash: Price,
    pub equity: Price,
    pub realized_pnl: Price,
    pub unrealized_pnl: Price,
    pub position: Position,
    pub risk_limits: RiskLimits,
    pub price_history: Vec<f64>,
    pub equity_history: Vec<f64>,
    pub events: VecDeque<String>,
}

impl DaemonSnapshot {
    fn new(
        symbol: Symbol,
        strategy_name: String,
        mode: ExecutionMode,
        initial_cash: Price,
        risk_limits: RiskLimits,
    ) -> Self {
        Self {
            symbol,
            strategy_name,
            mode,
            paused: false,
            bar_count: 0,
            last_price: Price::ZERO,
            cash: initial_cash,
            equity: initial_cash,
            realized_pnl: Price::ZERO,
            unrealized_pnl: Price::ZERO,
            position: Position::default(),
            risk_limits,
            price_history: Vec::with_capacity(MAX_HISTORY_POINTS),
            equity_history: Vec::with_capacity(MAX_HISTORY_POINTS),
            events: VecDeque::with_capacity(MAX_LOG_LINES),
        }
    }

    fn push_event(&mut self, msg: impl Into<String>, headless_log: bool) {
        if self.events.len() == MAX_LOG_LINES {
            self.events.pop_front();
        }
        let ts = Utc::now().format("%H:%M:%S");
        let line = format!("[{ts}] {}", msg.into());
        if headless_log {
            use std::io::Write;
            let _ = writeln!(
                std::io::stdout(),
                "{line} | px={} eq={} pos={}",
                self.last_price,
                self.equity,
                self.position.qty
            );
        }
        self.events.push_back(line);
    }
}

/// Source of market candles for the CSP daemon.
pub enum FeedSource {
    SchwabQuotes {
        client: SchwabClient,
        symbol: Symbol,
        poll_interval: Duration,
    },
    SyntheticStream {
        candles: Vec<Candle>,
        tick_interval: Duration,
    },
}

/// Idiomatic enum dispatch for order execution (zero trait-object async overhead).
pub enum Broker {
    Paper {
        slippage: Bps,
        next_id: u64,
    },
    SchwabPreview {
        client: SchwabClient,
        account_hash: AccountHash,
    },
    SchwabLive {
        client: SchwabClient,
        account_hash: AccountHash,
    },
}

impl Broker {
    pub fn mode(&self) -> ExecutionMode {
        match self {
            Self::Paper { .. } => ExecutionMode::Paper,
            Self::SchwabPreview { .. } => ExecutionMode::Preview,
            Self::SchwabLive { .. } => ExecutionMode::Live,
        }
    }

    async fn execute(&mut self, intent: &OrderIntent) -> Result<Fill, String> {
        match self {
            Self::Paper { slippage, next_id } => {
                let id = OrderId(format!("PAPER-{:05}", *next_id));
                *next_id += 1;
                let price = intent.reference_price.apply_bps(*slippage, intent.side);
                Ok(Fill {
                    order_id: id,
                    symbol: intent.symbol.clone(),
                    side: intent.side,
                    qty: intent.qty,
                    price,
                    fee: Price::ZERO,
                    timestamp_ms: intent.timestamp_ms,
                    reason: intent.reason.clone(),
                })
            }
            Self::SchwabPreview {
                client,
                account_hash,
            } => {
                let preview = client
                    .preview_order(account_hash, intent)
                    .await
                    .map_err(|e| e.to_string())?;
                if let Some(val) = preview.order_validation_result
                    && !val.rejects.is_empty()
                {
                    let reasons = val
                        .rejects
                        .into_iter()
                        .map(|r| r.message)
                        .collect::<Vec<_>>()
                        .join("; ");
                    return Err(format!("Schwab preview rejected: {reasons}"));
                }
                Ok(Fill {
                    order_id: OrderId("PREVIEW-OK".into()),
                    symbol: intent.symbol.clone(),
                    side: intent.side,
                    qty: intent.qty,
                    price: intent.reference_price,
                    fee: Price::ZERO,
                    timestamp_ms: intent.timestamp_ms,
                    reason: format!("preview ok: {}", intent.reason),
                })
            }
            Self::SchwabLive {
                client,
                account_hash,
            } => {
                let order_id = client
                    .place_order(account_hash, intent)
                    .await
                    .map_err(|e| e.to_string())?
                    .unwrap_or_else(|| OrderId("LIVE-ACCEPTED".into()));
                Ok(Fill {
                    order_id,
                    symbol: intent.symbol.clone(),
                    side: intent.side,
                    qty: intent.qty,
                    price: intent.reference_price,
                    fee: Price::ZERO,
                    timestamp_ms: intent.timestamp_ms,
                    reason: intent.reason.clone(),
                })
            }
        }
    }
}

pub struct DaemonConfig {
    pub symbol: Symbol,
    pub initial_cash: Price,
    pub risk: RiskLimits,
    pub headless_log: bool,
}

/// Spawns the CSP trading pipeline (`Feed -> Strategy -> Risk -> Broker`) and returns
/// the watch receiver + command sender so either a TUI or headless runner can drive it.
pub fn spawn_daemon(
    cfg: DaemonConfig,
    feed: FeedSource,
    mut strategy: Box<dyn Strategy>,
    mut broker: Broker,
) -> (
    watch::Receiver<DaemonSnapshot>,
    mpsc::Sender<DaemonCommand>,
    tokio::task::JoinHandle<()>,
) {
    let initial = DaemonSnapshot::new(
        cfg.symbol.clone(),
        strategy.name().to_string(),
        broker.mode(),
        cfg.initial_cash,
        cfg.risk,
    );
    let (snap_tx, snap_rx) = watch::channel(initial.clone());
    let (cmd_tx, mut cmd_rx) = mpsc::channel::<DaemonCommand>(16);
    let (candle_tx, mut candle_rx) = mpsc::channel::<Candle>(64);

    // Stage 1: Market data producer task
    tokio::spawn(async move {
        run_feed_producer(feed, candle_tx).await;
    });

    // Stage 2: Strategy -> Risk -> Broker execution actor
    let handle = tokio::spawn(async move {
        let mut market = Market::default();
        let guard = RiskGuard::new(cfg.risk);
        let mut snap = initial;
        let mut peak_since_entry: Option<Price> = None;
        let mut last_trade_bar: Option<usize> = None;

        snap.push_event(
            format!(
                "daemon started: {} | {} | {}",
                snap.symbol, snap.strategy_name, snap.mode
            ),
            cfg.headless_log,
        );
        let _ = snap_tx.send(snap.clone());

        loop {
            tokio::select! {
                Some(cmd) = cmd_rx.recv() => match cmd {
                    DaemonCommand::TogglePause => {
                        snap.paused = !snap.paused;
                        snap.push_event(
                            if snap.paused { "strategy paused" } else { "strategy resumed" },
                            cfg.headless_log,
                        );
                        let _ = snap_tx.send(snap.clone());
                    }
                    DaemonCommand::FlattenNow => {
                        if !snap.position.is_flat() && snap.last_price.micros() > 0 {
                            let intent = OrderIntent {
                                symbol: snap.symbol.clone(),
                                side: Side::Sell,
                                qty: snap.position.qty,
                                kind: crate::domain::OrderKind::Market,
                                reference_price: snap.last_price,
                                reason: "manual flatten".into(),
                                timestamp_ms: Utc::now().timestamp_millis(),
                            };
                            execute_and_record(&mut broker, &intent, &mut snap, &mut peak_since_entry, cfg.headless_log).await;
                            let _ = snap_tx.send(snap.clone());
                        }
                    }
                    DaemonCommand::Shutdown => {
                        snap.push_event("graceful shutdown complete", cfg.headless_log);
                        let _ = snap_tx.send(snap.clone());
                        break;
                    }
                },
                maybe_candle = candle_rx.recv() => {
                    let Some(candle) = maybe_candle else {
                        snap.push_event("market feed completed", cfg.headless_log);
                        let _ = snap_tx.send(snap.clone());
                        break;
                    };

                    snap.bar_count += 1;
                    snap.last_price = candle.close;
                    if !snap.position.is_flat() {
                        peak_since_entry = Some(peak_since_entry.map_or(candle.close, |p| p.max(candle.close)));
                    }
                    market.advance(
                        snap.bar_count,
                        &candle,
                        snap.position,
                        snap.cash,
                        peak_since_entry,
                    );

                    if !snap.paused {
                        let action = strategy.on_bar(&mut market);
                        if let Some(intent) = action_to_intent(
                            &snap.symbol,
                            action,
                            strategy.name(),
                            snap.position,
                            &candle,
                        ) {
                            let risk_snap = RiskSnapshot {
                                cash: snap.cash,
                                position: snap.position,
                                daily_realized_pnl: snap.realized_pnl,
                                current_bar: snap.bar_count,
                                last_trade_bar,
                            };
                            match guard.evaluate(&intent, &risk_snap) {
                                Ok(()) => {
                                    if execute_and_record(&mut broker, &intent, &mut snap, &mut peak_since_entry, cfg.headless_log).await {
                                        last_trade_bar = Some(snap.bar_count);
                                    }
                                }
                                Err(rej) => snap.push_event(format!("RISK BLOCKED: {rej}"), cfg.headless_log),
                            }
                        }
                    }

                    snap.unrealized_pnl = snap.position.unrealized_pnl(candle.close);
                    snap.equity = snap.cash + snap.position.market_value(candle.close);
                    push_capped(&mut snap.price_history, candle.close.as_f64());
                    push_capped(&mut snap.equity_history, snap.equity.as_f64());
                    let _ = snap_tx.send(snap.clone());
                }
            }
        }
    });

    (snap_rx, cmd_tx, handle)
}

async fn run_feed_producer(feed: FeedSource, tx: mpsc::Sender<Candle>) {
    match feed {
        FeedSource::SyntheticStream {
            candles,
            tick_interval,
        } => {
            for candle in candles {
                if tx.send(candle).await.is_err() {
                    break;
                }
                tokio::time::sleep(tick_interval).await;
            }
        }
        FeedSource::SchwabQuotes {
            client,
            symbol,
            poll_interval,
        } => {
            // Warm up indicators with recent intraday candles before live quote polling.
            if let Ok(history) = client
                .price_history(&symbol, &PriceHistoryParams::intraday_5min_ten_days())
                .await
            {
                let start = history.len().saturating_sub(60);
                for bar in history.into_iter().skip(start) {
                    if tx.send(bar).await.is_err() {
                        return;
                    }
                }
            }

            let mut ticker = tokio::time::interval(poll_interval);
            loop {
                ticker.tick().await;
                let Ok(env) = client.quote(&symbol).await else {
                    continue;
                };
                let px = env.quote.effective_price();
                if px.micros() <= 0 {
                    continue;
                }
                let candle = Candle {
                    timestamp_ms: Utc::now().timestamp_millis(),
                    open: px,
                    high: Price::from_f64(env.quote.high_price.max(px.as_f64())),
                    low: Price::from_f64(if env.quote.low_price > 0.0 {
                        env.quote.low_price.min(px.as_f64())
                    } else {
                        px.as_f64()
                    }),
                    close: px,
                    volume: env.quote.total_volume,
                };
                if tx.send(candle).await.is_err() {
                    break;
                }
            }
        }
    }
}

async fn execute_and_record(
    broker: &mut Broker,
    intent: &OrderIntent,
    snap: &mut DaemonSnapshot,
    peak_since_entry: &mut Option<Price>,
    headless_log: bool,
) -> bool {
    match broker.execute(intent).await {
        Ok(fill) => {
            apply_fill_to_snapshot(&fill, snap, peak_since_entry);
            snap.equity = snap.cash + snap.position.market_value(fill.price);
            snap.push_event(
                format!(
                    "{} {} {} @ {} ({}) [{}]",
                    fill.side, fill.qty, fill.symbol, fill.price, fill.reason, fill.order_id
                ),
                headless_log,
            );
            true
        }
        Err(err) => {
            snap.push_event(format!("BROKER ERROR: {err}"), headless_log);
            false
        }
    }
}

fn apply_fill_to_snapshot(
    fill: &Fill,
    snap: &mut DaemonSnapshot,
    peak_since_entry: &mut Option<Price>,
) {
    match fill.side {
        Side::Buy => {
            snap.cash = snap.cash - fill.price.notional(fill.qty) - fill.fee;
            let prev_notional = snap.position.avg_entry.notional(snap.position.qty);
            let new_qty = snap.position.qty.0 + fill.qty.0;
            let avg = (prev_notional.micros() + fill.price.notional(fill.qty).micros())
                / new_qty.max(1) as i64;
            snap.position = Position {
                qty: Shares(new_qty),
                avg_entry: Price::from_micros(avg),
            };
            *peak_since_entry = Some(fill.price);
        }
        Side::Sell => {
            let sold = Shares(fill.qty.0.min(snap.position.qty.0));
            let pnl = (fill.price - snap.position.avg_entry).notional(sold) - fill.fee;
            snap.cash = snap.cash + fill.price.notional(sold) - fill.fee;
            snap.realized_pnl = snap.realized_pnl + pnl;
            let rem = snap.position.qty.0.saturating_sub(sold.0);
            if rem == 0 {
                snap.position = Position::default();
                *peak_since_entry = None;
            } else {
                snap.position.qty = Shares(rem);
            }
        }
    }
}

fn push_capped(buf: &mut Vec<f64>, val: f64) {
    if buf.len() >= MAX_HISTORY_POINTS {
        buf.remove(0);
    }
    buf.push(val);
}

/// Generates a hardened systemd service unit for headless ARM64/x86_64 edge nodes
/// (Raspberry Pi, Orange Pi, Jetson Orin, Jetson Thor).
pub fn systemd_unit_template(symbol: &Symbol, strategy: &str, mode: ExecutionMode) -> String {
    format!(
        r#"[Unit]
Description=bullEy-trader algorithmic trading daemon ({symbol} / {strategy})
After=network-online.target
Wants=network-online.target

[Service]
Type=simple
ExecStart=/usr/local/bin/bullEy daemon {symbol} --strategy {strategy} --mode {mode_lower} --headless
Restart=on-failure
RestartSec=10
EnvironmentFile=%h/.config/bullEy-trader.env
NoNewPrivileges=true
PrivateTmp=true
MemoryMax=128M

[Install]
WantedBy=default.target
"#,
        mode_lower = match mode {
            ExecutionMode::Paper => "paper",
            ExecutionMode::Preview => "preview",
            ExecutionMode::Live => "live --confirm-live",
        }
    )
}
