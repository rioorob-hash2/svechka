//! The watcher's vocabulary: what a rule asks for, what the account holds, and what the watcher
//! tells the exchange to do. Everything here is plain data — the judgement lives in [`crate::engine`]
//! and the requests live in [`crate::bybit`], so a rule can be read, stored, sent and tested without
//! a network in sight.

use serde::{Deserialize, Serialize};

/// Which way a position is.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Side {
    Buy,
    Sell,
}

impl Side {
    pub fn is_long(self) -> bool {
        matches!(self, Self::Buy)
    }

    /// Whether a price is on the side the position profits from: above the entry for a long, below
    /// it for a short.
    pub fn profits(self, entry: f64, price: f64) -> bool {
        if self.is_long() {
            price > entry
        } else {
            price < entry
        }
    }
}

/// When the stop goes to the entry, covering the costs of getting in and out.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Breakeven {
    /// As soon as the first take fills: the position is already paid for, and the rest rides free.
    FirstTake,
    /// As soon as the `n`-th take fills: the person names the rung, because the first one may be a
    /// small slice and only the second or third pays enough to make the stop worth moving.
    AtTake(u8),
    /// As soon as the position is `percent` in profit.
    AtPercent(f64),
}

/// One step of the trailing stop: from `at_percent` of profit, the exchange follows the price
/// `distance_percent` behind it.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Step {
    /// The profit, in per cent, the step starts at. Used when no take is named.
    #[serde(default)]
    pub at_percent: f64,
    pub distance_percent: f64,
    /// The take this step starts after, `1`-based. A step that names one waits for that take to
    /// fill instead of for a profit: the plan's first rung is often far away, and a trailing
    /// that starts on a profit of its own takes the trade over before the plan ever paid.
    #[serde(default)]
    pub at_take: Option<u8>,
    /// Start following the price on the next poll, whatever the profit and whatever takes are
    /// still standing. This is how the ticket's stop tab arms the trailing stop of a position that
    /// is already open: there is no take to wait for.
    #[serde(default)]
    pub at_once: bool,
}

/// When the adds still standing are called off: at the first take, at the second, or never.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CancelAt {
    #[default]
    Tp1,
    Tp2,
    Never,
}

/// What the terminal pushes: how this market's position is protected after it is opened.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Rule {
    pub symbol: String,
    /// The chart's timeframe in seconds: it decides how often a digest of small moves is worth
    /// sending.
    #[serde(default)]
    pub timeframe_secs: u64,
    /// The stop goes to the entry once this happens; `None` keeps the stop where it was put.
    #[serde(default)]
    pub breakeven: Option<Breakeven>,
    /// What the entry and the exit cost together, in percent of the price: the stop goes this far
    /// past the entry so a break-even trade really breaks even.
    #[serde(default = "default_cost_percent")]
    pub cost_percent: f64,
    /// The trailing steps, in the order they are reached. Empty leaves the trailing stop alone.
    #[serde(default)]
    pub trailing: Vec<Step>,
    /// The fixed stop is called off once the exchange follows the price: a position with both a stop
    /// and a trailing stop has two exits, and the person asked for the trailing one to be the one
    /// that stays.
    #[serde(default)]
    pub cancel_stop_on_trailing: bool,
    /// When the adds still standing are called off.
    #[serde(default)]
    pub cancel_adds_at: CancelAt,
    /// The template's take ladder: a target and a share of the position per rung. An add that fills
    /// leaves the ladder covering part of the position, and this is what it is rebuilt from.
    #[serde(default)]
    pub takes: Vec<Take>,
}

/// One rung of a template: how far into profit it takes the position off, and how much of it.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Take {
    pub target_percent: f64,
    pub share_percent: f64,
}

fn default_cost_percent() -> f64 {
    0.13
}

impl Rule {
    /// The rule for one market, checked before it is kept: a rule whose numbers make no sense would
    /// send a stop to a price nobody asked for.
    pub fn checked(&self) -> Result<(), String> {
        if self.symbol.trim().is_empty() {
            return Err("the rule has no market".to_owned());
        }
        if !(self.cost_percent.is_finite() && (0.0..5.0).contains(&self.cost_percent)) {
            return Err(format!(
                "{}: the costs are a percent from 0 to 5",
                self.symbol
            ));
        }
        if let Some(Breakeven::AtPercent(percent)) = self.breakeven
            && !(percent.is_finite() && percent > 0.0)
        {
            return Err(format!(
                "{}: the break-even trigger is a percent above zero",
                self.symbol
            ));
        }
        for step in &self.trailing {
            // A distance of half the price or more is a typo, not a trailing stop: the exchange
            // would follow so far behind that the step means nothing. The distance is a percent of
            // the price, so it is bounded on its own, never against the step it is reached at.
            let trigger_sane = step.at_once
                || (step.at_percent.is_finite()
                    && step.at_percent > 0.0
                    && step.at_percent < 1_000.0);
            let sane = trigger_sane
                && step.distance_percent.is_finite()
                && step.distance_percent > 0.0
                && step.distance_percent < 50.0;
            if !sane {
                return Err(format!(
                    "{}: a trailing step of {}/{} makes no sense",
                    self.symbol, step.at_percent, step.distance_percent
                ));
            }
        }
        Ok(())
    }
}

/// The position as the exchange describes it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Position {
    pub symbol: String,
    pub side: Side,
    /// Always positive: the side says which way.
    pub size: f64,
    pub entry: f64,
    pub mark: f64,
    /// The stop the position carries, in price; zero for none.
    pub stop: f64,
    /// The trailing distance the exchange follows, in price; zero for none.
    pub trailing: f64,
    /// The take profit the position carries, in price; zero for none.
    pub take_profit: f64,
}

impl Position {
    /// How far into profit the position is, in percent of its entry. Negative underwater.
    pub fn profit_percent(&self) -> f64 {
        if self.entry <= 0.0 || !self.mark.is_finite() {
            return 0.0;
        }
        let move_ = if self.side.is_long() {
            self.mark - self.entry
        } else {
            self.entry - self.mark
        };
        move_ / self.entry * 100.0
    }
}

/// One of our own resting orders, as the exchange reports it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Order {
    pub order_id: String,
    /// The name this app put on the order; an order without one is the person's and is never touched.
    pub client_id: String,
    pub price: f64,
    pub qty: f64,
    pub reduce_only: bool,
}

/// What the watcher knows about a market between polls: the position's size when its take ladder was
/// built and what it has already done, so a step is taken once and not every fifteen seconds.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Tracked {
    /// The size the ladder was built for; zero until the watcher has seen the market.
    pub size_at_ladder: f64,
    /// The sizes of the ladder's rungs, in the ladder's order.
    pub rungs: Vec<f64>,
    /// How many trailing steps have been taken.
    pub steps: usize,
    /// The stop was moved to the entry: the trade cannot lose now.
    pub breakeven: bool,
    /// The fixed stop was called off once the trailing stop followed the price, once.
    #[serde(default)]
    pub stop_cleared: bool,
    /// The adds were called off, once.
    pub adds_cancelled: bool,
}

/// One thing the watcher did, as the digest and the log say it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Action {
    pub symbol: String,
    pub what: What,
    /// The numbers the action came to, for a person reading it later.
    pub detail: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum What {
    /// The position's stop moved, in price.
    Stop { price: f64, breakeven: bool },
    /// The trailing stop was set: a distance behind the price, following from the moment the
    /// exchange takes it. Bybit's position does not report an activation price, so the watcher
    /// never leaves a trailing stop waiting for one: a step it asks for starts at once.
    Trailing { distance: f64 },
    /// The position's own stop was called off: the trailing stop is what closes the trade now.
    StopCleared,
    /// Our adds were called off.
    Cancelled { ids: Vec<String> },
    /// The take ladder was rebuilt for the position the adds left: every rung as a price and a size,
    /// nearest first.
    Ladder { rungs: Vec<(f64, f64)> },
}

impl What {
    /// Whether this is worth a message of its own rather than a line in the digest: a stop that
    /// cannot be lost, and a stop that is gone because the trailing one follows the price, are news
    /// at once — either way the trade is protected by something else from now on.
    pub fn is_urgent(&self) -> bool {
        matches!(
            self,
            Self::Stop {
                breakeven: true,
                ..
            } | Self::StopCleared
        )
    }
}
