//! Stateless pre-trade risk gate shared by backtesting and the live daemon.
//!
//! Every [`crate::domain::OrderIntent`] must pass [`RiskGuard::evaluate`] before
//! reaching any broker backend. All rejections are modelled exhaustively in
//! [`RiskRejection`] and fail closed.

use thiserror::Error;

use crate::domain::{OrderIntent, Position, Price, Side};

/// Programmatic risk guardrails (fluent builder — zero YAML/TOML).
#[derive(Debug, Clone, Copy)]
pub struct RiskLimits {
    pub max_order_notional: Price,
    pub max_position_notional: Price,
    pub max_daily_loss: Price,
    pub cooldown_bars: usize,
}

impl Default for RiskLimits {
    fn default() -> Self {
        Self {
            max_order_notional: Price::from_dollars(10_000),
            max_position_notional: Price::from_dollars(25_000),
            max_daily_loss: Price::from_dollars(1_000),
            cooldown_bars: 1,
        }
    }
}

impl RiskLimits {
    pub fn max_order_notional(mut self, limit: Price) -> Self {
        self.max_order_notional = limit;
        self
    }

    pub fn max_position_notional(mut self, limit: Price) -> Self {
        self.max_position_notional = limit;
        self
    }

    pub fn max_daily_loss(mut self, limit: Price) -> Self {
        self.max_daily_loss = limit;
        self
    }

    pub fn cooldown_bars(mut self, bars: usize) -> Self {
        self.cooldown_bars = bars;
        self
    }
}

/// Snapshot of account state checked before any order reaches a broker.
#[derive(Debug, Clone, Copy)]
pub struct RiskSnapshot {
    pub cash: Price,
    pub position: Position,
    pub daily_realized_pnl: Price,
    pub current_bar: usize,
    pub last_trade_bar: Option<usize>,
}

/// Exhaustive reasons a `RiskGuard` can block an order.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum RiskRejection {
    #[error("order quantity is zero")]
    ZeroQuantity,
    #[error("daily loss circuit breaker tripped (pnl {daily_pnl}, max loss -{limit})")]
    DailyLossCircuitBreaker { daily_pnl: Price, limit: Price },
    #[error("cooldown active ({remaining_bars} bars remaining)")]
    CooldownActive { remaining_bars: usize },
    #[error("order notional {requested} exceeds limit {limit}")]
    ExceedsOrderNotional { requested: Price, limit: Price },
    #[error("projected position notional {projected} exceeds limit {limit}")]
    ExceedsPositionNotional { projected: Price, limit: Price },
    #[error("insufficient cash (required {required}, available {available})")]
    InsufficientCash { required: Price, available: Price },
    #[error("cannot sell while flat (requested {requested} sh, held {held} sh)")]
    InsufficientShares { requested: u64, held: u64 },
}

/// Pure, stateless risk gate applied identically in backtest, paper, preview, and live modes.
#[derive(Debug, Clone, Copy)]
pub struct RiskGuard {
    limits: RiskLimits,
}

impl RiskGuard {
    pub const fn new(limits: RiskLimits) -> Self {
        Self { limits }
    }

    pub const fn limits(&self) -> RiskLimits {
        self.limits
    }

    pub fn evaluate(&self, intent: &OrderIntent, snap: &RiskSnapshot) -> Result<(), RiskRejection> {
        if intent.qty.is_zero() {
            return Err(RiskRejection::ZeroQuantity);
        }
        if snap.daily_realized_pnl.micros() <= -self.limits.max_daily_loss.micros() {
            return Err(RiskRejection::DailyLossCircuitBreaker {
                daily_pnl: snap.daily_realized_pnl,
                limit: self.limits.max_daily_loss,
            });
        }
        if let Some(last) = snap.last_trade_bar {
            let elapsed = snap.current_bar.saturating_sub(last);
            if elapsed < self.limits.cooldown_bars {
                return Err(RiskRejection::CooldownActive {
                    remaining_bars: self.limits.cooldown_bars - elapsed,
                });
            }
        }

        let order_notional = intent.reference_price.notional(intent.qty);
        match intent.side {
            Side::Buy => self.check_buy(order_notional, intent, snap),
            Side::Sell => self.check_sell(intent, snap),
        }
    }

    fn check_buy(
        &self,
        order_notional: Price,
        intent: &OrderIntent,
        snap: &RiskSnapshot,
    ) -> Result<(), RiskRejection> {
        if order_notional > self.limits.max_order_notional {
            return Err(RiskRejection::ExceedsOrderNotional {
                requested: order_notional,
                limit: self.limits.max_order_notional,
            });
        }
        let projected = snap.position.market_value(intent.reference_price) + order_notional;
        if projected > self.limits.max_position_notional {
            return Err(RiskRejection::ExceedsPositionNotional {
                projected,
                limit: self.limits.max_position_notional,
            });
        }
        if order_notional > snap.cash {
            return Err(RiskRejection::InsufficientCash {
                required: order_notional,
                available: snap.cash,
            });
        }
        Ok(())
    }

    fn check_sell(&self, intent: &OrderIntent, snap: &RiskSnapshot) -> Result<(), RiskRejection> {
        if intent.qty > snap.position.qty {
            return Err(RiskRejection::InsufficientShares {
                requested: intent.qty.0,
                held: snap.position.qty.0,
            });
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::{OrderKind, Shares, Symbol};

    fn sample_intent(side: Side, qty: u64, px: i64) -> OrderIntent {
        OrderIntent {
            symbol: Symbol::new("NVDA"),
            side,
            qty: Shares(qty),
            kind: OrderKind::Market,
            reference_price: Price::from_dollars(px),
            reason: "test".into(),
            timestamp_ms: 0,
        }
    }

    #[test]
    fn blocks_when_daily_loss_breaker_tripped() {
        let guard = RiskGuard::new(RiskLimits::default().max_daily_loss(Price::from_dollars(500)));
        let snap = RiskSnapshot {
            cash: Price::from_dollars(50_000),
            position: Position::default(),
            daily_realized_pnl: Price::from_dollars(-500),
            current_bar: 10,
            last_trade_bar: None,
        };
        let res = guard.evaluate(&sample_intent(Side::Buy, 5, 100), &snap);
        assert!(matches!(res, Err(RiskRejection::DailyLossCircuitBreaker { .. })));
    }

    #[test]
    fn approves_valid_buy_and_blocks_oversized_buy() {
        let guard = RiskGuard::new(
            RiskLimits::default()
                .max_order_notional(Price::from_dollars(2_000))
                .max_position_notional(Price::from_dollars(5_000)),
        );
        let snap = RiskSnapshot {
            cash: Price::from_dollars(10_000),
            position: Position::default(),
            daily_realized_pnl: Price::ZERO,
            current_bar: 5,
            last_trade_bar: None,
        };
        assert!(guard.evaluate(&sample_intent(Side::Buy, 10, 150), &snap).is_ok());
        assert!(matches!(
            guard.evaluate(&sample_intent(Side::Buy, 20, 150), &snap),
            Err(RiskRejection::ExceedsOrderNotional { .. })
        ));
    }
}
