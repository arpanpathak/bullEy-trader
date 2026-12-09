//! Interactive Ratatui trading workbench for live monitoring and backtesting.
//!
//! Launches directly when running `bullEy` without a subcommand. Supports
//! switching between the Live Daemon view and Backtest Explorer (`Tab`),
//! cycling strategies (`↑`/`↓` or `1`–`4`), inline ticker entry (`/`),
//! single-key HTML/SVG tearsheet export (`e`), and an inline help modal (`?`).

use std::io;
use std::path::PathBuf;
use std::time::Duration;

use crossterm::event::{self, Event, KeyCode, KeyEventKind};
use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use ratatui::backend::CrosstermBackend;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::symbols::Marker;
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    Axis, Block, Borders, Cell, Chart, Clear, Dataset, GraphType, List, ListItem, Paragraph, Row,
    Table,
};
use ratatui::{Frame, Terminal};
use tokio::sync::{mpsc, watch};

use crate::backtest::{Backtest, BacktestReport, MarketRegime, synthetic_candles};
use crate::daemon::{
    Broker, DaemonCommand, DaemonConfig, DaemonSnapshot, FeedSource, spawn_daemon,
};
use crate::domain::{Bps, ExecutionMode, Price, Shares, Symbol};
use crate::report::write_html_tearsheet;
use crate::risk::RiskLimits;
use crate::strategy::StrategyPreset;

const BG: Color = Color::Rgb(1, 22, 39);
const SURFACE: Color = Color::Rgb(11, 25, 44);
const SURFACE_ALT: Color = Color::Rgb(7, 19, 34);
const BORDER: Color = Color::Rgb(29, 59, 83);
const FG: Color = Color::Rgb(214, 222, 235);
const MUTED: Color = Color::Rgb(127, 155, 179);
const ACCENT: Color = Color::Rgb(130, 170, 255);
const CYAN: Color = Color::Rgb(0, 210, 255);
const GREEN: Color = Color::Rgb(56, 239, 125);
const RED: Color = Color::Rgb(255, 107, 107);
const AMBER: Color = Color::Rgb(255, 203, 107);

const PRESET_CATALOG: [(StrategyPreset, &str, &str); 4] = [
    (StrategyPreset::EmaCross, "EMA Cross", "EMA 9>21, RSI<70, 4% trail"),
    (
        StrategyPreset::MeanReversion,
        "Mean Reversion",
        "BB lower(20) + RSI<35",
    ),
    (
        StrategyPreset::Breakout,
        "Breakout",
        "Above EMA 20, exit SMA 15",
    ),
    (
        StrategyPreset::VwapPullback,
        "VWAP Pullback",
        "Close crosses VWAP, RSI<65",
    ),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActiveView {
    Daemon,
    Backtest,
}

/// Restores terminal raw mode and alternate screen reliably on exit or panic.
struct TerminalGuard;

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        let _ = disable_raw_mode();
        let _ = execute!(io::stdout(), LeaveAlternateScreen);
    }
}

struct WorkbenchState {
    symbol: Symbol,
    preset_idx: usize,
    regime: MarketRegime,
    shares: Shares,
    cash: Price,
    view: ActiveView,
    input_mode: bool,
    show_help: bool,
    input_buf: String,
    status_note: String,
    report: BacktestReport,
    snap_rx: watch::Receiver<DaemonSnapshot>,
    cmd_tx: mpsc::Sender<DaemonCommand>,
    allow_respawn: bool,
}

impl WorkbenchState {
    fn new(
        symbol: Symbol,
        preset: StrategyPreset,
        shares: Shares,
        cash: Price,
        snap_rx: watch::Receiver<DaemonSnapshot>,
        cmd_tx: mpsc::Sender<DaemonCommand>,
        allow_respawn: bool,
    ) -> Self {
        let preset_idx = PRESET_CATALOG
            .iter()
            .position(|(p, _, _)| *p == preset)
            .unwrap_or(0);
        let regime = MarketRegime::Mixed;
        let report = compute_backtest(&symbol, PRESET_CATALOG[preset_idx].0, regime, shares, cash);
        Self {
            symbol,
            preset_idx,
            regime,
            shares,
            cash,
            view: ActiveView::Daemon,
            input_mode: false,
            show_help: false,
            input_buf: String::new(),
            status_note: String::new(),
            report,
            snap_rx,
            cmd_tx,
            allow_respawn,
        }
    }

    fn current_preset(&self) -> StrategyPreset {
        PRESET_CATALOG[self.preset_idx].0
    }

    async fn reload_strategy(&mut self) {
        self.report = compute_backtest(
            &self.symbol,
            self.current_preset(),
            self.regime,
            self.shares,
            self.cash,
        );
        if self.allow_respawn {
            let _ = self.cmd_tx.send(DaemonCommand::Shutdown).await;
            let cfg = DaemonConfig {
                symbol: self.symbol.clone(),
                initial_cash: self.cash,
                risk: RiskLimits::default()
                    .max_order_notional(self.cash)
                    .max_position_notional(self.cash)
                    .max_daily_loss(self.cash),
                headless_log: false,
            };
            let feed = FeedSource::SyntheticStream {
                candles: synthetic_candles(self.regime, 400, 130.0),
                tick_interval: Duration::from_millis(120),
            };
            let strat = self.current_preset().build(self.shares);
            let broker = Broker::Paper {
                slippage: Bps(5),
                next_id: 1,
            };
            let (rx, tx, _) = spawn_daemon(cfg, feed, strat, broker);
            self.snap_rx = rx;
            self.cmd_tx = tx;
        }
    }

    fn export_report(&mut self) {
        let slug = self.report.strategy_name.replace(['/', '(', ')'], "_");
        let path = PathBuf::from(format!("{}_{}.html", self.symbol.as_str(), slug));
        match write_html_tearsheet(&self.report, &path) {
            Ok(()) => self.status_note = format!("Saved {}", path.display()),
            Err(err) => self.status_note = format!("Export failed: {err}"),
        }
    }
}

fn compute_backtest(
    symbol: &Symbol,
    preset: StrategyPreset,
    regime: MarketRegime,
    shares: Shares,
    cash: Price,
) -> BacktestReport {
    let candles = synthetic_candles(regime, 260, 130.0);
    let mut strat = preset.build(shares);
    Backtest::new(symbol.as_str(), &candles)
        .cash(cash.as_f64())
        .slippage_bps(5)
        .run(BoxedStrategy(strat.as_mut()))
}

struct BoxedStrategy<'a>(&'a mut dyn crate::strategy::Strategy);

impl crate::strategy::Strategy for BoxedStrategy<'_> {
    fn name(&self) -> &str {
        self.0.name()
    }

    fn on_bar(&mut self, market: &mut crate::indicator::Market) -> crate::domain::Action {
        self.0.on_bar(market)
    }
}

/// Runs the interactive Ratatui trading workbench until the user quits (`q`).
pub async fn run_workbench(
    symbol: Symbol,
    preset: StrategyPreset,
    shares: Shares,
    cash: Price,
    snap_rx: watch::Receiver<DaemonSnapshot>,
    cmd_tx: mpsc::Sender<DaemonCommand>,
    allow_respawn: bool,
) -> io::Result<()> {
    enable_raw_mode()?;
    let mut stdout = io::stdout();
    execute!(stdout, EnterAlternateScreen)?;
    let _guard = TerminalGuard;

    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;
    let mut state = WorkbenchState::new(
        symbol,
        preset,
        shares,
        cash,
        snap_rx,
        cmd_tx,
        allow_respawn,
    );

    loop {
        let snap = state.snap_rx.borrow_and_update().clone();
        terminal.draw(|frame| draw_workbench(frame, &state, &snap))?;

        if event::poll(Duration::from_millis(75))?
            && let Event::Key(key) = event::read()?
            && key.kind == KeyEventKind::Press
        {
            if state.show_help {
                state.show_help = false;
                continue;
            }
            if state.input_mode {
                handle_ticker_input(&mut state, key.code).await;
                continue;
            }

            match key.code {
                KeyCode::Char('q') | KeyCode::Esc => {
                    let _ = state.cmd_tx.send(DaemonCommand::Shutdown).await;
                    break;
                }
                KeyCode::Char('?') => state.show_help = true,
                KeyCode::Tab => {
                    state.view = match state.view {
                        ActiveView::Daemon => ActiveView::Backtest,
                        ActiveView::Backtest => ActiveView::Daemon,
                    };
                }
                KeyCode::Up => {
                    state.preset_idx =
                        (state.preset_idx + PRESET_CATALOG.len() - 1) % PRESET_CATALOG.len();
                    state.status_note = format!("Strategy: {}", PRESET_CATALOG[state.preset_idx].1);
                    state.reload_strategy().await;
                }
                KeyCode::Down => {
                    state.preset_idx = (state.preset_idx + 1) % PRESET_CATALOG.len();
                    state.status_note = format!("Strategy: {}", PRESET_CATALOG[state.preset_idx].1);
                    state.reload_strategy().await;
                }
                KeyCode::Char('p') => {
                    let _ = state.cmd_tx.send(DaemonCommand::TogglePause).await;
                }
                KeyCode::Char('f') => {
                    let _ = state.cmd_tx.send(DaemonCommand::FlattenNow).await;
                }
                KeyCode::Char('/') => {
                    state.input_mode = true;
                    state.input_buf.clear();
                }
                KeyCode::Char('e') => state.export_report(),
                KeyCode::Char('g') => {
                    state.regime = match state.regime {
                        MarketRegime::Mixed => MarketRegime::BullTrend,
                        MarketRegime::BullTrend => MarketRegime::MeanRevert,
                        MarketRegime::MeanRevert => MarketRegime::Mixed,
                    };
                    state.status_note = format!("Regime: {:?}", state.regime);
                    state.reload_strategy().await;
                }
                KeyCode::Char(d @ '1'..='4') => {
                    state.preset_idx = (d as u8 - b'1') as usize;
                    state.status_note = format!("Strategy: {}", PRESET_CATALOG[state.preset_idx].1);
                    state.reload_strategy().await;
                }
                _ => {}
            }
        }
    }

    Ok(())
}

async fn handle_ticker_input(state: &mut WorkbenchState, code: KeyCode) {
    match code {
        KeyCode::Enter => {
            let raw = state.input_buf.trim().to_string();
            state.input_buf.clear();
            state.input_mode = false;
            if !raw.is_empty() {
                state.symbol = Symbol::new(raw);
                state.status_note = format!("Symbol: {}", state.symbol);
                state.reload_strategy().await;
            }
        }
        KeyCode::Esc => {
            state.input_buf.clear();
            state.input_mode = false;
        }
        KeyCode::Backspace => {
            state.input_buf.pop();
        }
        KeyCode::Char(c) if c.is_ascii_alphanumeric() || c == '.' || c == '-' => {
            state.input_buf.push(c.to_ascii_uppercase());
        }
        _ => {}
    }
}

fn draw_workbench(frame: &mut Frame<'_>, state: &WorkbenchState, snap: &DaemonSnapshot) {
    let area = frame.area();
    frame.render_widget(Block::default().style(Style::default().bg(BG)), area);

    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3),
            Constraint::Min(12),
            Constraint::Length(3),
        ])
        .split(area);

    draw_header(frame, rows[0], state, snap);
    match state.view {
        ActiveView::Daemon => draw_daemon_view(frame, rows[1], snap),
        ActiveView::Backtest => draw_backtest_view(frame, rows[1], state),
    }
    draw_footer(frame, rows[2], state);

    if state.show_help {
        draw_help_modal(frame, area);
    }
}

fn draw_header(
    frame: &mut Frame<'_>,
    area: Rect,
    state: &WorkbenchState,
    snap: &DaemonSnapshot,
) {
    let mode_color = match snap.mode {
        ExecutionMode::Paper => CYAN,
        ExecutionMode::Preview => AMBER,
        ExecutionMode::Live => RED,
    };
    let tab_style = |active: bool| {
        if active {
            Style::default()
                .fg(BG)
                .bg(ACCENT)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(MUTED)
        }
    };

    let line = Line::from(vec![
        Span::styled(
            " ◎ bullEy-trader ",
            Style::default().fg(ACCENT).add_modifier(Modifier::BOLD),
        ),
        Span::styled("│ ", Style::default().fg(BORDER)),
        Span::styled(
            format!("{} ", state.symbol),
            Style::default()
                .fg(Color::White)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(format!("{} ", snap.strategy_name), Style::default().fg(MUTED)),
        Span::styled("│ ", Style::default().fg(BORDER)),
        Span::styled(
            format!(" {} ", snap.mode),
            Style::default()
                .fg(BG)
                .bg(mode_color)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw("  "),
        Span::styled(" Live ", tab_style(state.view == ActiveView::Daemon)),
        Span::raw(" "),
        Span::styled(" Backtest ", tab_style(state.view == ActiveView::Backtest)),
        Span::styled(
            format!("   bars:{}", snap.bar_count),
            Style::default().fg(MUTED),
        ),
    ]);

    let bar = Paragraph::new(line).block(
        Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(BORDER))
            .style(Style::default().bg(SURFACE)),
    );
    frame.render_widget(bar, area);
}

fn draw_daemon_view(frame: &mut Frame<'_>, area: Rect, snap: &DaemonSnapshot) {
    let split = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(10), Constraint::Length(9)])
        .split(area);

    let mid = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(58), Constraint::Percentage(42)])
        .split(split[0]);

    draw_series_chart(
        frame,
        mid[0],
        &format!(" {} Price ({}) ", snap.symbol, snap.last_price),
        &snap.price_history,
        CYAN,
    );

    let right = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Percentage(54), Constraint::Percentage(46)])
        .split(mid[1]);

    draw_series_chart(
        frame,
        right[0],
        &format!(" Equity ({}) ", snap.equity),
        &snap.equity_history,
        GREEN,
    );
    draw_portfolio_panel(frame, right[1], snap);
    draw_event_tape(frame, split[1], snap);
}

fn draw_backtest_view(frame: &mut Frame<'_>, area: Rect, state: &WorkbenchState) {
    let report = &state.report;
    let cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Length(32), Constraint::Min(40)])
        .split(area);

    draw_strategy_picker(frame, cols[0], state);

    let right = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(6), Constraint::Min(10)])
        .split(cols[1]);

    let m = &report.metrics;
    let ret_color = if m.total_return_pct >= 0.0 { GREEN } else { RED };
    let summary = vec![
        Line::from(vec![
            Span::styled("Return: ", Style::default().fg(MUTED)),
            Span::styled(
                format!("{:+.2}%", m.total_return_pct),
                Style::default().fg(ret_color).add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!(" (B&H {:+.2}%)   ", m.buy_and_hold_pct),
                Style::default().fg(MUTED),
            ),
            Span::styled("Equity: ", Style::default().fg(MUTED)),
            Span::styled(m.final_equity.to_string(), Style::default().fg(FG)),
        ]),
        Line::from(vec![
            Span::styled("Sharpe: ", Style::default().fg(MUTED)),
            Span::styled(format!("{:.2}  ", m.sharpe_ratio), Style::default().fg(CYAN)),
            Span::styled("Sortino: ", Style::default().fg(MUTED)),
            Span::styled(format!("{:.2}  ", m.sortino_ratio), Style::default().fg(CYAN)),
            Span::styled("Max DD: ", Style::default().fg(MUTED)),
            Span::styled(format!("-{:.2}%  ", m.max_drawdown_pct), Style::default().fg(RED)),
            Span::styled("Win: ", Style::default().fg(MUTED)),
            Span::styled(
                format!("{:.1}% ({} trades)", m.win_rate_pct, m.total_trades),
                Style::default().fg(FG),
            ),
        ]),
    ];
    let card = Paragraph::new(summary).block(
        Block::default()
            .title(Span::styled(
                format!(" {} Metrics ({:?}) ", report.symbol, state.regime),
                Style::default().fg(ACCENT).add_modifier(Modifier::BOLD),
            ))
            .borders(Borders::ALL)
            .border_style(Style::default().fg(BORDER))
            .style(Style::default().bg(SURFACE)),
    );
    frame.render_widget(card, right[0]);

    let lower = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(55), Constraint::Percentage(45)])
        .split(right[1]);

    let eq: Vec<f64> = report
        .equity_curve
        .iter()
        .map(|p| p.equity.as_f64())
        .collect();
    draw_series_chart(frame, lower[0], " Equity Curve ", &eq, GREEN);
    draw_trades_table(frame, lower[1], report);
}

fn draw_strategy_picker(frame: &mut Frame<'_>, area: Rect, state: &WorkbenchState) {
    let items: Vec<ListItem<'_>> = PRESET_CATALOG
        .iter()
        .enumerate()
        .map(|(i, (_, title, rule))| {
            let selected = i == state.preset_idx;
            let prefix = if selected { "▸ " } else { "  " };
            let title_style = if selected {
                Style::default().fg(GREEN).add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(FG)
            };
            ListItem::new(vec![
                Line::from(Span::styled(format!("{prefix}{}. {title}", i + 1), title_style)),
                Line::from(Span::styled(format!("    {rule}"), Style::default().fg(MUTED))),
            ])
        })
        .collect();

    let list = List::new(items).block(
        Block::default()
            .title(Span::styled(
                " Strategies (↑/↓) ",
                Style::default().fg(ACCENT).add_modifier(Modifier::BOLD),
            ))
            .borders(Borders::ALL)
            .border_style(Style::default().fg(BORDER))
            .style(Style::default().bg(SURFACE)),
    );
    frame.render_widget(list, area);
}

fn draw_trades_table(frame: &mut Frame<'_>, area: Rect, report: &BacktestReport) {
    let rows: Vec<Row<'_>> = report
        .trades
        .iter()
        .rev()
        .take(16)
        .map(|t| {
            let color = if t.pnl.micros() >= 0 { GREEN } else { RED };
            Row::new(vec![
                Cell::from(format!("{}", t.qty.0)),
                Cell::from(t.entry_price.to_string()),
                Cell::from(t.exit_price.to_string()),
                Cell::from(t.pnl.to_string()).style(Style::default().fg(color)),
                Cell::from(format!("{:+.1}%", t.return_pct)).style(Style::default().fg(color)),
            ])
        })
        .collect();

    let header = Row::new(["Qty", "Entry", "Exit", "P&L", "Ret"])
        .style(Style::default().fg(ACCENT).add_modifier(Modifier::BOLD));

    let table = Table::new(
        rows,
        [
            Constraint::Length(5),
            Constraint::Length(10),
            Constraint::Length(10),
            Constraint::Length(11),
            Constraint::Length(8),
        ],
    )
    .header(header)
    .block(
        Block::default()
            .title(Span::styled(
                " Closed Trades ",
                Style::default().fg(ACCENT).add_modifier(Modifier::BOLD),
            ))
            .borders(Borders::ALL)
            .border_style(Style::default().fg(BORDER))
            .style(Style::default().bg(SURFACE)),
    );
    frame.render_widget(table, area);
}

fn draw_footer(frame: &mut Frame<'_>, area: Rect, state: &WorkbenchState) {
    let pill = |key: &'static str, label: &'static str| -> Vec<Span<'static>> {
        vec![
            Span::styled(
                format!(" {key} "),
                Style::default()
                    .fg(BG)
                    .bg(ACCENT)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(format!(" {label}  "), Style::default().fg(MUTED)),
        ]
    };

    let content = if state.input_mode {
        Line::from(vec![
            Span::styled(
                " Ticker > ",
                Style::default().fg(AMBER).add_modifier(Modifier::BOLD),
            ),
            Span::styled(&state.input_buf, Style::default().fg(Color::White)),
            Span::styled("█  (Enter to apply, Esc to cancel)", Style::default().fg(MUTED)),
        ])
    } else {
        let mut spans = vec![Span::raw(" ")];
        spans.extend(pill("Tab", "View"));
        spans.extend(pill("↑/↓", "Strategy"));
        spans.extend(pill("/", "Ticker"));
        spans.extend(pill("e", "Export SVG"));
        spans.extend(pill("p", "Pause"));
        spans.extend(pill("f", "Flatten"));
        spans.extend(pill("?", "Help"));
        spans.extend(pill("q", "Quit"));
        if !state.status_note.is_empty() {
            spans.push(Span::styled(
                format!(" │ {}", state.status_note),
                Style::default().fg(GREEN),
            ));
        }
        Line::from(spans)
    };

    let footer = Paragraph::new(content).block(
        Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(if state.input_mode { AMBER } else { BORDER }))
            .style(Style::default().bg(SURFACE_ALT)),
    );
    frame.render_widget(footer, area);
}

fn draw_help_modal(frame: &mut Frame<'_>, area: Rect) {
    let w = area.width.min(64);
    let h = area.height.min(15);
    let popup = Rect::new(
        area.x + area.width.saturating_sub(w) / 2,
        area.y + area.height.saturating_sub(h) / 2,
        w,
        h,
    );
    frame.render_widget(Clear, popup);

    let lines = vec![
        Line::from(Span::styled(
            "Controls",
            Style::default().fg(ACCENT).add_modifier(Modifier::BOLD),
        )),
        Line::from("  Tab          Toggle Live Daemon / Backtest Explorer"),
        Line::from("  ↑ / ↓, 1–4   Select strategy preset"),
        Line::from("  /            Enter a new ticker symbol"),
        Line::from("  g            Cycle synthetic market regime"),
        Line::from("  e            Export offline HTML/SVG tearsheet"),
        Line::from("  p / f / q    Pause, flatten position, or quit"),
        Line::from(""),
        Line::from(Span::styled(
            "Charles Schwab Setup",
            Style::default().fg(ACCENT).add_modifier(Modifier::BOLD),
        )),
        Line::from("  export SCHWAB_APP_KEY=... SCHWAB_APP_SECRET=..."),
        Line::from("  bullEy login   &&   bullEy run NVDA --schwab-feed"),
        Line::from(""),
        Line::from(Span::styled(
            "Press any key to close",
            Style::default().fg(MUTED),
        )),
    ];

    let modal = Paragraph::new(lines).block(
        Block::default()
            .title(Span::styled(
                " bullEy-trader Help ",
                Style::default().fg(AMBER).add_modifier(Modifier::BOLD),
            ))
            .borders(Borders::ALL)
            .border_style(Style::default().fg(AMBER))
            .style(Style::default().bg(SURFACE).fg(FG)),
    );
    frame.render_widget(modal, popup);
}

fn draw_series_chart(frame: &mut Frame<'_>, area: Rect, title: &str, data: &[f64], color: Color) {
    let points: Vec<(f64, f64)> = data
        .iter()
        .enumerate()
        .map(|(i, &v)| (i as f64, v))
        .collect();
    let (min_y, max_y) = data
        .iter()
        .fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), &v| {
            (lo.min(v), hi.max(v))
        });
    let (y0, y1) = if min_y.is_finite() && max_y.is_finite() {
        let pad = ((max_y - min_y) * 0.08).max(0.5);
        (min_y - pad, max_y + pad)
    } else {
        (0.0, 100.0)
    };
    let x1 = (points.len().saturating_sub(1)).max(1) as f64;

    let dataset = Dataset::default()
        .marker(Marker::Braille)
        .graph_type(GraphType::Line)
        .style(Style::default().fg(color))
        .data(&points);

    let chart = Chart::new(vec![dataset])
        .style(Style::default().bg(SURFACE).fg(FG))
        .block(
            Block::default()
                .title(Span::styled(
                    title,
                    Style::default().fg(ACCENT).add_modifier(Modifier::BOLD),
                ))
                .borders(Borders::ALL)
                .border_style(Style::default().fg(BORDER))
                .style(Style::default().bg(SURFACE)),
        )
        .x_axis(Axis::default().style(Style::default().fg(MUTED)).bounds([0.0, x1]))
        .y_axis(
            Axis::default()
                .style(Style::default().fg(MUTED))
                .bounds([y0, y1])
                .labels(vec![
                    Span::raw(format!("${y0:.1}")),
                    Span::raw(format!("${:.1}", (y0 + y1) / 2.0)),
                    Span::raw(format!("${y1:.1}")),
                ]),
        );

    frame.render_widget(chart, area);
}

fn draw_portfolio_panel(frame: &mut Frame<'_>, area: Rect, snap: &DaemonSnapshot) {
    let r_color = if snap.realized_pnl.micros() >= 0 { GREEN } else { RED };
    let u_color = if snap.unrealized_pnl.micros() >= 0 { GREEN } else { RED };
    let status = if snap.paused { "PAUSED" } else { "ACTIVE" };
    let status_color = if snap.paused { AMBER } else { GREEN };

    let lines = vec![
        Line::from(vec![
            Span::styled("Status:     ", Style::default().fg(MUTED)),
            Span::styled(status, Style::default().fg(status_color).add_modifier(Modifier::BOLD)),
        ]),
        Line::from(vec![
            Span::styled("Cash:       ", Style::default().fg(MUTED)),
            Span::styled(snap.cash.to_string(), Style::default().fg(FG)),
        ]),
        Line::from(vec![
            Span::styled("Position:   ", Style::default().fg(MUTED)),
            Span::styled(
                format!("{} @ {}", snap.position.qty, snap.position.avg_entry),
                Style::default().fg(Color::White),
            ),
        ]),
        Line::from(vec![
            Span::styled("Realized:   ", Style::default().fg(MUTED)),
            Span::styled(snap.realized_pnl.to_string(), Style::default().fg(r_color)),
        ]),
        Line::from(vec![
            Span::styled("Unrealized: ", Style::default().fg(MUTED)),
            Span::styled(snap.unrealized_pnl.to_string(), Style::default().fg(u_color)),
        ]),
    ];

    let panel = Paragraph::new(lines).block(
        Block::default()
            .title(Span::styled(
                " Position & State ",
                Style::default().fg(ACCENT).add_modifier(Modifier::BOLD),
            ))
            .borders(Borders::ALL)
            .border_style(Style::default().fg(BORDER))
            .style(Style::default().bg(SURFACE)),
    );
    frame.render_widget(panel, area);
}

fn draw_event_tape(frame: &mut Frame<'_>, area: Rect, snap: &DaemonSnapshot) {
    let items: Vec<ListItem<'_>> = snap
        .events
        .iter()
        .rev()
        .map(|line| {
            let color = if line.contains("BUY") {
                GREEN
            } else if line.contains("SELL") || line.contains("BLOCKED") || line.contains("ERROR") {
                RED
            } else {
                FG
            };
            ListItem::new(Line::from(Span::styled(line.as_str(), Style::default().fg(color))))
        })
        .collect();

    let list = List::new(items).block(
        Block::default()
            .title(Span::styled(
                " Signal & Execution Tape ",
                Style::default().fg(ACCENT).add_modifier(Modifier::BOLD),
            ))
            .borders(Borders::ALL)
            .border_style(Style::default().fg(BORDER))
            .style(Style::default().bg(SURFACE)),
    );
    frame.render_widget(list, area);
}
