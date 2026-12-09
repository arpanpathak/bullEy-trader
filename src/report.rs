//! Zero-dependency offline HTML and inline SVG backtest tearsheet renderer.
//!
//! Emits a self-contained `.html` file with price action and fill markers,
//! equity curve against buy-and-hold, underwater drawdown, KPI summary cards,
//! and the closed round-trip trade ledger.

use std::fmt::Write;
use std::path::Path;

use chrono::{DateTime, Utc};

use crate::backtest::{BacktestReport, EquityPoint};
use crate::domain::{Candle, Fill, Side};

/// Renders a zero-dependency, self-contained Night-Owl / Material Dark HTML + inline SVG tearsheet.
pub fn render_html_tearsheet(report: &BacktestReport) -> String {
    let m = &report.metrics;
    let price_svg = build_price_svg(&report.candles, &report.fills);
    let equity_svg = build_equity_svg(&report.equity_curve);
    let dd_svg = build_drawdown_svg(&report.equity_curve);
    let trades_rows = build_trade_rows(report);

    let ret_class = if m.total_return_pct >= 0.0 { "pos" } else { "neg" };
    let bnh_class = if m.buy_and_hold_pct >= 0.0 { "pos" } else { "neg" };

    format!(
        r##"<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<title>bullEy-trader · {symbol} · {strat}</title>
<style>
  :root {{
    --bg: #011627;
    --surface: #0b192c;
    --surface-2: #071322;
    --border: #1d3b53;
    --fg: #d6deeb;
    --muted: #7f9bb3;
    --accent: #82aaff;
    --green: #38ef7d;
    --cyan: #00d2ff;
    --red: #ff6b6b;
    --amber: #ffcb6b;
  }}
  * {{ box-sizing: border-box; }}
  body {{
    margin: 0; padding: 32px 24px 64px;
    background: var(--bg); color: var(--fg);
    font: 14px/1.55 ui-sans-serif, -apple-system, BlinkMacSystemFont, "Segoe UI", Roboto, sans-serif;
  }}
  .wrap {{ max-width: 1120px; margin: 0 auto; }}
  header {{
    display: flex; flex-wrap: wrap; align-items: center; justify-content: space-between;
    gap: 16px; padding: 20px 24px; border-radius: 16px;
    background: linear-gradient(135deg, #0b192c 0%, #071322 100%);
    border: 1px solid var(--border); margin-bottom: 24px;
  }}
  .brand {{ display: flex; align-items: center; gap: 14px; }}
  .badge {{
    display: inline-flex; align-items: center; padding: 4px 10px; border-radius: 999px;
    background: rgba(130, 170, 255, 0.14); color: var(--accent);
    border: 1px solid rgba(130, 170, 255, 0.35); font-size: 12px; font-weight: 600;
  }}
  h1 {{ margin: 0; font-size: 22px; letter-spacing: -0.02em; color: #fff; }}
  .sub {{ color: var(--muted); font-size: 13px; margin-top: 2px; }}
  .grid {{
    display: grid; grid-template-columns: repeat(auto-fit, minmax(210px, 1fr));
    gap: 14px; margin-bottom: 24px;
  }}
  .card {{
    background: var(--surface); border: 1px solid var(--border);
    border-radius: 14px; padding: 16px 18px;
  }}
  .kpi-label {{ color: var(--muted); font-size: 11px; text-transform: uppercase; letter-spacing: 0.08em; }}
  .kpi-val {{ font-size: 24px; font-weight: 700; margin-top: 6px; font-variant-numeric: tabular-nums; }}
  .kpi-sub {{ color: var(--muted); font-size: 12px; margin-top: 4px; }}
  .pos {{ color: var(--green); }}
  .neg {{ color: var(--red); }}
  .panel {{
    background: var(--surface); border: 1px solid var(--border);
    border-radius: 16px; padding: 18px 20px; margin-bottom: 20px;
  }}
  .panel-title {{
    display: flex; justify-content: space-between; align-items: center;
    margin: 0 0 12px; font-size: 14px; font-weight: 600; color: var(--accent);
  }}
  .legend {{ display: flex; gap: 16px; font-size: 12px; color: var(--muted); }}
  .dot {{ display: inline-block; width: 9px; height: 9px; border-radius: 50%; margin-right: 6px; }}
  svg.chart {{ width: 100%; height: auto; display: block; }}
  table {{ width: 100%; border-collapse: collapse; font-variant-numeric: tabular-nums; }}
  th, td {{ padding: 10px 12px; text-align: left; border-bottom: 1px solid var(--border); }}
  th {{ color: var(--muted); font-size: 11px; text-transform: uppercase; letter-spacing: 0.06em; }}
  tr:hover td {{ background: rgba(130, 170, 255, 0.05); }}
  footer {{ text-align: center; color: var(--muted); font-size: 12px; margin-top: 28px; }}
</style>
</head>
<body>
<div class="wrap">
  <header>
    <div class="brand">
      <div>
        <h1>bullEy-trader &middot; {symbol}</h1>
        <div class="sub">Strategy: <strong>{strat}</strong> &middot; {bars} bars &middot; {fills} fills &middot; {rejected} risk-blocked</div>
      </div>
    </div>
    <span class="badge">BACKTEST TEARSHEET</span>
  </header>

  <section class="grid">
    <div class="card">
      <div class="kpi-label">Total Return</div>
      <div class="kpi-val {ret_class}">{ret:+.2}%</div>
      <div class="kpi-sub">Buy &amp; Hold: <span class="{bnh_class}">{bnh:+.2}%</span></div>
    </div>
    <div class="card">
      <div class="kpi-label">Final Equity</div>
      <div class="kpi-val">{final_eq}</div>
      <div class="kpi-sub">Start: {init_cash}</div>
    </div>
    <div class="card">
      <div class="kpi-label">Sharpe / Sortino</div>
      <div class="kpi-val">{sharpe:.2} <span style="color:var(--muted);font-size:15px">/ {sortino:.2}</span></div>
      <div class="kpi-sub">Calmar: {calmar:.2}</div>
    </div>
    <div class="card">
      <div class="kpi-label">Max Drawdown</div>
      <div class="kpi-val neg">-{mdd:.2}%</div>
      <div class="kpi-sub">Peak-to-trough equity</div>
    </div>
    <div class="card">
      <div class="kpi-label">Win Rate</div>
      <div class="kpi-val">{win_rate:.1}%</div>
      <div class="kpi-sub">{trades} closed round-trips</div>
    </div>
    <div class="card">
      <div class="kpi-label">Profit Factor</div>
      <div class="kpi-val">{pf:.2}</div>
      <div class="kpi-sub">Avg trade: {avg_pnl}</div>
    </div>
  </section>

  <section class="panel">
    <div class="panel-title">
      <span>Price Action &amp; Executed Signals</span>
      <div class="legend">
        <span><i class="dot" style="background:var(--cyan)"></i>Close</span>
        <span><i class="dot" style="background:var(--green)"></i>Buy Fill</span>
        <span><i class="dot" style="background:var(--red)"></i>Sell Fill</span>
      </div>
    </div>
    {price_svg}
  </section>

  <section class="panel">
    <div class="panel-title">
      <span>Equity Curve vs Buy &amp; Hold</span>
      <div class="legend">
        <span><i class="dot" style="background:var(--green)"></i>Strategy Equity</span>
        <span><i class="dot" style="background:var(--accent)"></i>Buy &amp; Hold</span>
      </div>
    </div>
    {equity_svg}
  </section>

  <section class="panel">
    <div class="panel-title">
      <span>Underwater Drawdown</span>
      <div class="legend"><span><i class="dot" style="background:var(--red)"></i>Drawdown %</span></div>
    </div>
    {dd_svg}
  </section>

  <section class="panel">
    <div class="panel-title"><span>Closed Trade Ledger</span></div>
    <table>
      <thead>
        <tr>
          <th>Entry</th><th>Exit</th><th>Qty</th><th>Entry Px</th><th>Exit Px</th><th>P&amp;L</th><th>Return</th><th>Reasons</th>
        </tr>
      </thead>
      <tbody>
        {trades_rows}
      </tbody>
    </table>
  </section>

  <footer>Generated by bullEy-trader &middot; zero external JS &middot; single-file SVG report</footer>
</div>
</body>
</html>
"##,
        symbol = report.symbol,
        strat = escape_html(&report.strategy_name),
        bars = report.candles.len(),
        fills = report.fills.len(),
        rejected = report.rejected_orders,
        ret_class = ret_class,
        bnh_class = bnh_class,
        ret = m.total_return_pct,
        bnh = m.buy_and_hold_pct,
        final_eq = m.final_equity,
        init_cash = m.initial_cash,
        sharpe = m.sharpe_ratio,
        sortino = m.sortino_ratio,
        calmar = m.calmar_ratio,
        mdd = m.max_drawdown_pct,
        win_rate = m.win_rate_pct,
        trades = m.total_trades,
        pf = m.profit_factor,
        avg_pnl = m.avg_trade_pnl,
        price_svg = price_svg,
        equity_svg = equity_svg,
        dd_svg = dd_svg,
        trades_rows = trades_rows,
    )
}

pub fn write_html_tearsheet(report: &BacktestReport, path: &Path) -> std::io::Result<()> {
    let html = render_html_tearsheet(report);
    std::fs::write(path, html)
}

fn build_price_svg(candles: &[Candle], fills: &[Fill]) -> String {
    if candles.is_empty() {
        return String::new();
    }
    let (w, h, pad) = (1000.0_f64, 280.0_f64, 24.0_f64);
    let min_p = candles
        .iter()
        .map(|c| c.low.as_f64())
        .fold(f64::INFINITY, f64::min);
    let max_p = candles
        .iter()
        .map(|c| c.high.as_f64())
        .fold(f64::NEG_INFINITY, f64::max);
    let span = (max_p - min_p).max(1e-6);

    let x_of = |i: usize| -> f64 {
        let denom = (candles.len().saturating_sub(1)).max(1) as f64;
        pad + (i as f64 / denom) * (w - 2.0 * pad)
    };
    let y_of = |p: f64| -> f64 { (h - pad) - ((p - min_p) / span) * (h - 2.0 * pad) };

    let mut path = String::new();
    for (i, c) in candles.iter().enumerate() {
        let cmd = if i == 0 { "M" } else { "L" };
        let _ = write!(path, "{cmd}{:.1},{:.1} ", x_of(i), y_of(c.close.as_f64()));
    }

    let mut markers = String::new();
    for fill in fills {
        if let Some(idx) = candles
            .iter()
            .position(|c| c.timestamp_ms == fill.timestamp_ms)
        {
            let x = x_of(idx);
            let y = y_of(fill.price.as_f64());
            match fill.side {
                Side::Buy => {
                    let _ = write!(
                        markers,
                        r##"<polygon points="{x:.1},{y1:.1} {x1:.1},{y2:.1} {x2:.1},{y2:.1}" fill="#38ef7d"/>"##,
                        y1 = y - 6.0,
                        x1 = x - 5.5,
                        x2 = x + 5.5,
                        y2 = y + 5.0
                    );
                }
                Side::Sell => {
                    let _ = write!(
                        markers,
                        r##"<polygon points="{x:.1},{y2:.1} {x1:.1},{y1:.1} {x2:.1},{y1:.1}" fill="#ff6b6b"/>"##,
                        y1 = y - 5.0,
                        x1 = x - 5.5,
                        x2 = x + 5.5,
                        y2 = y + 6.0
                    );
                }
            }
        }
    }

    format!(
        r##"<svg class="chart" viewBox="0 0 {w} {h}" xmlns="http://www.w3.org/2000/svg">
  <rect width="{w}" height="{h}" rx="10" fill="#071322"/>
  <line x1="{pad}" y1="{pad}" x2="{xend}" y2="{pad}" stroke="#1d3b53" stroke-dasharray="3 4"/>
  <line x1="{pad}" y1="{ymid}" x2="{xend}" y2="{ymid}" stroke="#1d3b53" stroke-dasharray="3 4"/>
  <line x1="{pad}" y1="{ybot}" x2="{xend}" y2="{ybot}" stroke="#1d3b53"/>
  <text x="{pad}" y="{t1}" fill="#7f9bb3" font-size="11">${max_p:.2}</text>
  <text x="{pad}" y="{t2}" fill="#7f9bb3" font-size="11">${min_p:.2}</text>
  <path d="{path}" fill="none" stroke="#00d2ff" stroke-width="2" stroke-linejoin="round"/>
  {markers}
</svg>"##,
        xend = w - pad,
        ymid = h / 2.0,
        ybot = h - pad,
        t1 = pad - 6.0,
        t2 = h - 6.0,
    )
}

fn build_equity_svg(curve: &[EquityPoint]) -> String {
    if curve.is_empty() {
        return String::new();
    }
    let (w, h, pad) = (1000.0_f64, 240.0_f64, 24.0_f64);
    let min_v = curve
        .iter()
        .flat_map(|p| [p.equity.as_f64(), p.benchmark_equity.as_f64()])
        .fold(f64::INFINITY, f64::min);
    let max_v = curve
        .iter()
        .flat_map(|p| [p.equity.as_f64(), p.benchmark_equity.as_f64()])
        .fold(f64::NEG_INFINITY, f64::max);
    let span = (max_v - min_v).max(1.0);

    let x_of = |i: usize| -> f64 {
        let denom = (curve.len().saturating_sub(1)).max(1) as f64;
        pad + (i as f64 / denom) * (w - 2.0 * pad)
    };
    let y_of = |v: f64| -> f64 { (h - pad) - ((v - min_v) / span) * (h - 2.0 * pad) };

    let mut eq_path = String::new();
    let mut bm_path = String::new();
    for (i, p) in curve.iter().enumerate() {
        let cmd = if i == 0 { "M" } else { "L" };
        let _ = write!(eq_path, "{cmd}{:.1},{:.1} ", x_of(i), y_of(p.equity.as_f64()));
        let _ = write!(
            bm_path,
            "{cmd}{:.1},{:.1} ",
            x_of(i),
            y_of(p.benchmark_equity.as_f64())
        );
    }

    format!(
        r##"<svg class="chart" viewBox="0 0 {w} {h}" xmlns="http://www.w3.org/2000/svg">
  <rect width="{w}" height="{h}" rx="10" fill="#071322"/>
  <line x1="{pad}" y1="{ybot}" x2="{xend}" y2="{ybot}" stroke="#1d3b53"/>
  <text x="{pad}" y="{t1}" fill="#7f9bb3" font-size="11">${max_v:.0}</text>
  <text x="{pad}" y="{t2}" fill="#7f9bb3" font-size="11">${min_v:.0}</text>
  <path d="{bm_path}" fill="none" stroke="#82aaff" stroke-width="1.6" stroke-dasharray="5 4" opacity="0.8"/>
  <path d="{eq_path}" fill="none" stroke="#38ef7d" stroke-width="2.4" stroke-linejoin="round"/>
</svg>"##,
        xend = w - pad,
        ybot = h - pad,
        t1 = pad - 6.0,
        t2 = h - 6.0,
    )
}

fn build_drawdown_svg(curve: &[EquityPoint]) -> String {
    if curve.is_empty() {
        return String::new();
    }
    let (w, h, pad) = (1000.0_f64, 140.0_f64, 20.0_f64);
    let min_dd = curve
        .iter()
        .map(|p| p.drawdown_pct)
        .fold(0.0_f64, f64::min)
        .min(-1.0);

    let x_of = |i: usize| -> f64 {
        let denom = (curve.len().saturating_sub(1)).max(1) as f64;
        pad + (i as f64 / denom) * (w - 2.0 * pad)
    };
    let y_of = |dd: f64| -> f64 { pad + (dd / min_dd) * (h - 2.0 * pad) };

    let mut area = format!("M{pad:.1},{pad:.1} ");
    for (i, p) in curve.iter().enumerate() {
        let _ = write!(area, "L{:.1},{:.1} ", x_of(i), y_of(p.drawdown_pct));
    }
    let _ = write!(area, "L{:.1},{pad:.1} Z", w - pad);

    format!(
        r##"<svg class="chart" viewBox="0 0 {w} {h}" xmlns="http://www.w3.org/2000/svg">
  <rect width="{w}" height="{h}" rx="10" fill="#071322"/>
  <line x1="{pad}" y1="{pad}" x2="{xend}" y2="{pad}" stroke="#1d3b53"/>
  <path d="{area}" fill="rgba(255,107,107,0.22)" stroke="#ff6b6b" stroke-width="1.6"/>
  <text x="{pad}" y="{t2}" fill="#7f9bb3" font-size="11">{min_dd:.1}%</text>
</svg>"##,
        xend = w - pad,
        t2 = h - 5.0,
    )
}

fn build_trade_rows(report: &BacktestReport) -> String {
    if report.trades.is_empty() {
        return r#"<tr><td colspan="8" style="color:#7f9bb3;text-align:center">No closed trades in this run.</td></tr>"#
            .to_string();
    }
    let mut rows = String::new();
    for t in &report.trades {
        let cls = if t.pnl.micros() >= 0 { "pos" } else { "neg" };
        let _ = write!(
            rows,
            r#"<tr><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td class="{cls}">{}</td><td class="{cls}">{:+.2}%</td><td style="color:#7f9bb3">{} &rarr; {}</td></tr>"#,
            format_date(t.entry_ts),
            format_date(t.exit_ts),
            t.qty.0,
            t.entry_price,
            t.exit_price,
            t.pnl,
            t.return_pct,
            escape_html(&t.entry_reason),
            escape_html(&t.exit_reason),
        );
    }
    rows
}

fn format_date(ts_ms: i64) -> String {
    DateTime::<Utc>::from_timestamp_millis(ts_ms)
        .map_or_else(|| ts_ms.to_string(), |dt| dt.format("%Y-%m-%d").to_string())
}

fn escape_html(input: &str) -> String {
    input
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}
