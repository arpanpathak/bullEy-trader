//! Incremental online technical indicators and causal lazy state container [`Market`].
//!
//! Calling `market.ema(9)` or `market.rsi(14)` registers the indicator on first use,
//! backfills it strictly causally from the rolling history buffer (`<= 512` bars), and
//! updates it automatically on every subsequent bar in `O(1)` (or `O(window)` for
//! rolling standard deviation).

use std::cmp::Ordering;
use std::collections::{HashMap, VecDeque};

use crate::domain::{Candle, Position, Price};

const BACKFILL_CAPACITY: usize = 512;

/// Latest and previous bar values for an online indicator.
///
/// Implements `PartialOrd<f64>` and `PartialOrd<Reading>` so unready (`None`)
/// indicators evaluate to `false` for `<`, `<=`, `>`, and `>=` without unwrapping.
#[derive(Debug, Clone, Copy, Default)]
pub struct Reading {
    pub curr: Option<f64>,
    pub prev: Option<f64>,
}

impl Reading {
    pub fn value(self) -> Option<f64> {
        self.curr
    }

    pub fn crosses_above(self, other: Reading) -> bool {
        matches!(
            (self.prev, other.prev, self.curr, other.curr),
            (Some(pa), Some(pb), Some(ca), Some(cb)) if pa <= pb && ca > cb
        )
    }

    pub fn crosses_below(self, other: Reading) -> bool {
        matches!(
            (self.prev, other.prev, self.curr, other.curr),
            (Some(pa), Some(pb), Some(ca), Some(cb)) if pa >= pb && ca < cb
        )
    }

    pub fn crossed_above_level(self, level: f64) -> bool {
        matches!((self.prev, self.curr), (Some(p), Some(c)) if p <= level && c > level)
    }

    pub fn crossed_below_level(self, level: f64) -> bool {
        matches!((self.prev, self.curr), (Some(p), Some(c)) if p >= level && c < level)
    }
}

impl PartialEq<f64> for Reading {
    fn eq(&self, other: &f64) -> bool {
        self.curr.is_some_and(|v| v == *other)
    }
}

impl PartialOrd<f64> for Reading {
    fn partial_cmp(&self, other: &f64) -> Option<Ordering> {
        self.curr.and_then(|v| v.partial_cmp(other))
    }
}

impl PartialEq<Reading> for Reading {
    fn eq(&self, other: &Reading) -> bool {
        matches!((self.curr, other.curr), (Some(a), Some(b)) if a == b)
    }
}

impl PartialOrd<Reading> for Reading {
    fn partial_cmp(&self, other: &Reading) -> Option<Ordering> {
        match (self.curr, other.curr) {
            (Some(a), Some(b)) => a.partial_cmp(&b),
            _ => None,
        }
    }
}

/// Bollinger band tuple `(lower, mid, upper)`.
#[derive(Debug, Clone, Copy, Default)]
pub struct Bands {
    pub lower: Reading,
    pub mid: Reading,
    pub upper: Reading,
}

/// Online O(1)-update simple moving average.
#[derive(Debug, Clone)]
pub struct Sma {
    period: usize,
    window: VecDeque<f64>,
    sum: f64,
}

impl Sma {
    pub fn new(period: usize) -> Self {
        let period = period.max(1);
        Self {
            period,
            window: VecDeque::with_capacity(period),
            sum: 0.0,
        }
    }

    pub fn update(&mut self, value: f64) -> Option<f64> {
        if self.window.len() == self.period
            && let Some(oldest) = self.window.pop_front()
        {
            self.sum -= oldest;
        }
        self.window.push_back(value);
        self.sum += value;
        self.value()
    }

    pub fn value(&self) -> Option<f64> {
        (self.window.len() == self.period).then_some(self.sum / self.period as f64)
    }
}

/// Online O(1)-time, O(1)-space exponential moving average.
#[derive(Debug, Clone)]
pub struct Ema {
    period: usize,
    alpha: f64,
    count: usize,
    seed_sum: f64,
    current: Option<f64>,
}

impl Ema {
    pub fn new(period: usize) -> Self {
        let period = period.max(1);
        Self {
            period,
            alpha: 2.0 / (period as f64 + 1.0),
            count: 0,
            seed_sum: 0.0,
            current: None,
        }
    }

    pub fn update(&mut self, value: f64) -> Option<f64> {
        self.count += 1;
        match self.current {
            Some(prev) => self.current = Some(self.alpha * value + (1.0 - self.alpha) * prev),
            None => {
                self.seed_sum += value;
                if self.count == self.period {
                    self.current = Some(self.seed_sum / self.period as f64);
                }
            }
        }
        self.current
    }

    pub fn value(&self) -> Option<f64> {
        self.current
    }
}

/// Wilder's Relative Strength Index (0..=100), O(1) time and space.
#[derive(Debug, Clone)]
pub struct Rsi {
    period: usize,
    prev_close: Option<f64>,
    count: usize,
    gain_sum: f64,
    loss_sum: f64,
    avg_gain: Option<f64>,
    avg_loss: Option<f64>,
}

impl Rsi {
    pub fn new(period: usize) -> Self {
        Self {
            period: period.max(1),
            prev_close: None,
            count: 0,
            gain_sum: 0.0,
            loss_sum: 0.0,
            avg_gain: None,
            avg_loss: None,
        }
    }

    pub fn update(&mut self, close: f64) -> Option<f64> {
        let prev = self.prev_close.replace(close)?;
        let delta = close - prev;
        let gain = delta.max(0.0);
        let loss = (-delta).max(0.0);
        self.count += 1;

        match (self.avg_gain, self.avg_loss) {
            (Some(ag), Some(al)) => {
                let p = self.period as f64;
                self.avg_gain = Some((ag * (p - 1.0) + gain) / p);
                self.avg_loss = Some((al * (p - 1.0) + loss) / p);
            }
            _ => {
                self.gain_sum += gain;
                self.loss_sum += loss;
                if self.count == self.period {
                    self.avg_gain = Some(self.gain_sum / self.period as f64);
                    self.avg_loss = Some(self.loss_sum / self.period as f64);
                }
            }
        }
        self.value()
    }

    pub fn value(&self) -> Option<f64> {
        let (ag, al) = (self.avg_gain?, self.avg_loss?);
        if al == 0.0 {
            return Some(if ag == 0.0 { 50.0 } else { 100.0 });
        }
        let rs = ag / al;
        Some(100.0 - (100.0 / (1.0 + rs)))
    }
}

/// Wilder's Average True Range, O(1) time and space.
#[derive(Debug, Clone)]
pub struct Atr {
    ema: Ema,
    prev_close: Option<f64>,
}

impl Atr {
    pub fn new(period: usize) -> Self {
        Self {
            ema: Ema::new(period),
            prev_close: None,
        }
    }

    pub fn update(&mut self, candle: &Candle) -> Option<f64> {
        let high = candle.high.as_f64();
        let low = candle.low.as_f64();
        let close = candle.close.as_f64();
        let tr = match self.prev_close.replace(close) {
            Some(prev) => (high - low).max((high - prev).abs()).max((low - prev).abs()),
            None => high - low,
        };
        self.ema.update(tr)
    }

    pub fn value(&self) -> Option<f64> {
        self.ema.value()
    }
}

/// Rolling Bollinger Bands `(lower, mid, upper)`.
#[derive(Debug, Clone)]
pub struct Bollinger {
    period: usize,
    k: f64,
    window: VecDeque<f64>,
}

impl Bollinger {
    pub fn new(period: usize, std_devs: f64) -> Self {
        let period = period.max(2);
        Self {
            period,
            k: std_devs,
            window: VecDeque::with_capacity(period),
        }
    }

    pub fn update(&mut self, value: f64) -> Option<(f64, f64, f64)> {
        if self.window.len() == self.period {
            self.window.pop_front();
        }
        self.window.push_back(value);
        self.value()
    }

    pub fn value(&self) -> Option<(f64, f64, f64)> {
        if self.window.len() < self.period {
            return None;
        }
        let n = self.window.len() as f64;
        let mean = self.window.iter().sum::<f64>() / n;
        let var = self.window.iter().map(|x| (x - mean).powi(2)).sum::<f64>() / n;
        let sigma = var.sqrt();
        Some((mean - self.k * sigma, mean, mean + self.k * sigma))
    }
}

/// Cumulative Volume-Weighted Average Price.
#[derive(Debug, Clone, Default)]
pub struct Vwap {
    pv_sum: f64,
    vol_sum: f64,
}

impl Vwap {
    pub fn update(&mut self, candle: &Candle) -> Option<f64> {
        let vol = candle.volume as f64;
        self.pv_sum += candle.typical_price() * vol;
        self.vol_sum += vol;
        self.value()
    }

    pub fn value(&self) -> Option<f64> {
        (self.vol_sum > 0.0).then_some(self.pv_sum / self.vol_sum)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Key {
    Sma(usize),
    Ema(usize),
    Rsi(usize),
    Atr(usize),
    Vwap,
    Bollinger { period: usize, tenths_sigma: u16 },
}

#[derive(Debug, Clone)]
enum Slot {
    Scalar {
        state: ScalarState,
        prev: Option<f64>,
        curr: Option<f64>,
    },
    Bands {
        state: Bollinger,
        prev: Option<(f64, f64, f64)>,
        curr: Option<(f64, f64, f64)>,
    },
}

#[derive(Debug, Clone)]
enum ScalarState {
    Sma(Sma),
    Ema(Ema),
    Rsi(Rsi),
    Atr(Atr),
    Vwap(Vwap),
}

impl Slot {
    fn from_key(key: Key) -> Self {
        match key {
            Key::Sma(p) => Self::Scalar {
                state: ScalarState::Sma(Sma::new(p)),
                prev: None,
                curr: None,
            },
            Key::Ema(p) => Self::Scalar {
                state: ScalarState::Ema(Ema::new(p)),
                prev: None,
                curr: None,
            },
            Key::Rsi(p) => Self::Scalar {
                state: ScalarState::Rsi(Rsi::new(p)),
                prev: None,
                curr: None,
            },
            Key::Atr(p) => Self::Scalar {
                state: ScalarState::Atr(Atr::new(p)),
                prev: None,
                curr: None,
            },
            Key::Vwap => Self::Scalar {
                state: ScalarState::Vwap(Vwap::default()),
                prev: None,
                curr: None,
            },
            Key::Bollinger {
                period,
                tenths_sigma,
            } => Self::Bands {
                state: Bollinger::new(period, f64::from(tenths_sigma) / 10.0),
                prev: None,
                curr: None,
            },
        }
    }

    fn step(&mut self, candle: &Candle) {
        let close = candle.close.as_f64();
        match self {
            Self::Scalar { state, prev, curr } => {
                *prev = *curr;
                *curr = match state {
                    ScalarState::Sma(s) => s.update(close),
                    ScalarState::Ema(e) => e.update(close),
                    ScalarState::Rsi(r) => r.update(close),
                    ScalarState::Atr(a) => a.update(candle),
                    ScalarState::Vwap(v) => v.update(candle),
                };
            }
            Self::Bands { state, prev, curr } => {
                *prev = *curr;
                *curr = state.update(close);
            }
        }
    }

    fn as_reading(&self) -> Reading {
        match self {
            Self::Scalar { prev, curr, .. } => Reading {
                curr: *curr,
                prev: *prev,
            },
            Self::Bands { prev, curr, .. } => Reading {
                curr: curr.map(|(_, m, _)| m),
                prev: prev.map(|(_, m, _)| m),
            },
        }
    }

    fn as_bands(&self) -> Bands {
        match self {
            Self::Bands { prev, curr, .. } => Bands {
                lower: Reading {
                    curr: curr.map(|(l, _, _)| l),
                    prev: prev.map(|(l, _, _)| l),
                },
                mid: Reading {
                    curr: curr.map(|(_, m, _)| m),
                    prev: prev.map(|(_, m, _)| m),
                },
                upper: Reading {
                    curr: curr.map(|(_, _, u)| u),
                    prev: prev.map(|(_, _, u)| u),
                },
            },
            Self::Scalar { .. } => Bands::default(),
        }
    }
}

/// Live per-bar market state passed to every strategy.
///
/// Indicators are initialised lazily on first query, backfilled from recent bars,
/// and updated automatically on every subsequent bar.
#[derive(Debug, Default, Clone)]
pub struct Market {
    history: VecDeque<Candle>,
    slots: HashMap<Key, Slot>,
    bar_index: usize,
    position: Position,
    cash: Price,
    peak_since_entry: Option<Price>,
    prev_close: Option<f64>,
    curr_close: Option<f64>,
}

impl Market {
    pub fn advance(
        &mut self,
        bar_index: usize,
        candle: &Candle,
        position: Position,
        cash: Price,
        peak_since_entry: Option<Price>,
    ) {
        self.bar_index = bar_index;
        self.position = position;
        self.cash = cash;
        self.peak_since_entry = peak_since_entry;
        self.prev_close = self.curr_close;
        self.curr_close = Some(candle.close.as_f64());

        if self.history.len() == BACKFILL_CAPACITY {
            self.history.pop_front();
        }
        self.history.push_back(*candle);

        for slot in self.slots.values_mut() {
            slot.step(candle);
        }
    }

    pub fn bar_index(&self) -> usize {
        self.bar_index
    }

    /// Returns the current bar's close price.
    pub fn price(&self) -> Price {
        self.history.back().map_or(Price::ZERO, |c| c.close)
    }

    /// Returns the most recent OHLCV candle.
    pub fn candle(&self) -> Option<&Candle> {
        self.history.back()
    }

    pub fn position(&self) -> Position {
        self.position
    }

    /// Returns `true` when no shares are held.
    pub fn is_flat(&self) -> bool {
        self.position.is_flat()
    }

    /// Returns `true` when an open position is held.
    pub fn holding(&self) -> bool {
        !self.position.is_flat()
    }

    pub fn cash(&self) -> Price {
        self.cash
    }

    /// Current and previous close as a `Reading` for direct comparisons.
    pub fn close(&self) -> Reading {
        Reading {
            curr: self.curr_close,
            prev: self.prev_close,
        }
    }

    /// Unrealised return percentage of the open position at the latest bar close.
    pub fn pnl_pct(&self) -> f64 {
        self.position.unrealized_pct(self.price())
    }

    /// Percentage pullback from the highest price observed since entry.
    pub fn trail_dd(&self) -> f64 {
        let mark = self.price();
        match self.peak_since_entry {
            Some(peak) if self.holding() && peak.micros() > 0 => {
                ((peak.as_f64() - mark.as_f64()) / peak.as_f64()).max(0.0) * 100.0
            }
            _ => 0.0,
        }
    }

    pub fn sma(&mut self, period: usize) -> Reading {
        self.ensure(Key::Sma(period)).as_reading()
    }

    pub fn ema(&mut self, period: usize) -> Reading {
        self.ensure(Key::Ema(period)).as_reading()
    }

    pub fn rsi(&mut self, period: usize) -> Reading {
        self.ensure(Key::Rsi(period)).as_reading()
    }

    pub fn atr(&mut self, period: usize) -> Reading {
        self.ensure(Key::Atr(period)).as_reading()
    }

    pub fn vwap(&mut self) -> Reading {
        self.ensure(Key::Vwap).as_reading()
    }

    pub fn bollinger(&mut self, period: usize, std_devs: f64) -> Bands {
        let key = Key::Bollinger {
            period,
            tenths_sigma: (std_devs * 10.0).round() as u16,
        };
        self.ensure(key).as_bands()
    }

    fn ensure(&mut self, key: Key) -> &Slot {
        if !self.slots.contains_key(&key) {
            let mut slot = Slot::from_key(key);
            for candle in &self.history {
                slot.step(candle);
            }
            self.slots.insert(key, slot);
        }
        &self.slots[&key]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sma_and_ema_converge_on_constant_series() {
        let mut sma = Sma::new(3);
        let mut ema = Ema::new(3);

        for _ in 0..5 {
            sma.update(42.0);
            ema.update(42.0);
        }

        assert!(sma.value().is_some_and(|val| (val - 42.0).abs() < 1e-9));
        assert!(ema.value().is_some_and(|val| (val - 42.0).abs() < 1e-9));
    }

    #[test]
    fn rsi_bounds_monotonic_rally() {
        let mut rsi = Rsi::new(5);

        for step in 1..=10 {
            rsi.update(100.0 + step as f64);
        }

        assert!(rsi.value().is_some_and(|val| (val - 100.0).abs() < 1e-9));
    }

    #[test]
    fn vwap_weights_by_volume() {
        let mut vwap = Vwap::default();

        let first = Candle {
            timestamp_ms: 0,
            open: Price::from_dollars(10),
            high: Price::from_dollars(10),
            low: Price::from_dollars(10),
            close: Price::from_dollars(10),
            volume: 100,
        };

        let second = Candle {
            timestamp_ms: 1,
            open: Price::from_dollars(20),
            high: Price::from_dollars(20),
            low: Price::from_dollars(20),
            close: Price::from_dollars(20),
            volume: 300,
        };

        vwap.update(&first);
        assert!(vwap.update(&second).is_some_and(|val| (val - 17.5).abs() < 1e-9));
    }

    #[test]
    fn lazy_market_backfills_indicator_on_first_query() {
        let mut m = Market::default();
        for i in 0..6 {
            let c = Candle {
                timestamp_ms: i * 60_000,
                open: Price::from_dollars(100 + i),
                high: Price::from_dollars(100 + i),
                low: Price::from_dollars(100 + i),
                close: Price::from_dollars(100 + i),
                volume: 1_000,
            };
            m.advance(i as usize, &c, Position::default(), Price::from_dollars(10_000), None);
        }
        let ema3 = m.ema(3);
        assert!(ema3 > 103.0);
        assert!(Reading::default().partial_cmp(&50.0).is_none());
    }
}
