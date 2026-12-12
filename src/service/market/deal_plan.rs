//! A plan for one trade: where the stop goes and where the position is taken off, as percentages
//! of the entry.
//!
//! The person types shares of the price, not prices: "a stop three percent below and targets at two,
//! five and fifteen percent" is how a trade is thought about, and it survives a different entry. The
//! exchange takes prices, so this module does the arithmetic in between and refuses plans that
//! cannot be sent: more than a hundred percent taken off, targets on the losing side, a stop and a
//! target that cross each other.
//!
//! Nothing here sends an order. It answers what a plan comes to at a given entry, for a given side.

use crate::i18n::tr;
use crate::service::market::bybit_trading::{Kind, TradeRequest, TradingStop};
use crate::service::market::instruments::TradingRules;
use crate::service::market::venue_account::Side;

/// How many rungs a plan may have: one target is a plan, eight is a ladder, more is a machine.
pub const MAX_RUNGS: usize = 8;

/// One rung: how far from the entry it takes the position off, and how much of the position it
/// takes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rung {
    /// The distance from the entry, in percent, always on the profit side.
    pub target_percent: f64,
    /// The share of the position this rung closes, in percent of its size.
    pub share_percent: f64,
}

impl Rung {
    /// Whether both numbers are a rung: a distance and a share above zero.
    pub fn is_set(self) -> bool {
        self.target_percent > 0.0 && self.share_percent > 0.0
    }
}

/// A trailing stop after the fixed one: the exchange follows the price, at a distance. It starts
/// following once the price reaches one of the plan's own rungs, which is how a trade is run: the
/// first take pays for the stop, and the rest rides the trailing stop.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Trail {
    /// The rung whose target starts the trailing stop, `0`-based.
    pub activation_rung: usize,
    /// The distance the stop keeps behind the price, in percent of the entry.
    pub distance_percent: f64,
}

/// A plan: the stop and the rungs, as shares of the entry.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DealPlan {
    /// The stop's distance from the entry, in percent; zero means a plan without a stop.
    pub stop_percent: f64,
    /// The rung the stop goes to break-even after, `1`-based: `1` means the first take. `None` is a
    /// plan that leaves the stop where it was put — the switch a person turns off on the template.
    pub breakeven: Option<u8>,
    pub rungs: Vec<Rung>,
    pub trail: Option<Trail>,
}

/// Why a plan cannot be sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// There is no stop: a position without one is the thing every plan exists to avoid.
    NoStop,
    /// No rung is set.
    NoTargets,
    /// The shares add up to more than the position.
    TooMuchTaken,
    /// A rung sits closer to the entry than the previous one, so the ladder goes backwards.
    OutOfOrder,
    /// The trailing stop would start at a rung the plan does not have.
    NoSuchRung,
    /// The trailing distance is not a distance.
    NoTrailDistance,
    /// A rung has a target but takes none of the position off.
    RungWithoutShare,
    /// A rung takes a share off but has no distance to take it at.
    RungWithoutTarget,
    /// A rung's share of this position is smaller than the smallest order the market takes.
    RungTooSmall,
    /// A target is so close to the entry that the market's own tick rounds it onto the entry.
    RungTooClose,
    /// There is no position to take anything off.
    NoSize,
}

impl Refusal {
    /// Why the plan cannot be opened, in words a person reads.
    pub fn text(self) -> String {
        match self {
            Self::NoStop => tr!("A plan needs a stop: that is what it is for."),
            Self::NoTargets => tr!("A plan needs at least one take."),
            Self::TooMuchTaken => {
                tr!("The shares are more than the position: take a hundred percent or less.")
            }
            Self::OutOfOrder => tr!("Each take is further from the entry than the one before it."),
            Self::NoSuchRung => tr!("The trailing stop starts at a take the plan does not have."),
            Self::NoTrailDistance => tr!("The trailing stop needs its distance."),
            Self::RungWithoutShare => tr!("Each take needs its share of the position."),
            Self::RungWithoutTarget => tr!("Each take needs its distance from the entry."),
            Self::RungTooSmall => {
                tr!("A take's share is smaller than the smallest order the market takes.")
            }
            Self::RungTooClose => {
                tr!("A take is closer to the entry than the market's smallest price step.")
            }
            Self::NoSize => tr!("A plan needs a size: fill the size in first."),
        }
        .to_owned()
    }
}

/// The prices a plan comes to at `entry`, for `side`: the stop first, then the rungs in order.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Priced {
    /// The stop's price, when the plan has one.
    pub stop: Option<f64>,
    /// The rung prices, in the plan's order.
    pub targets: Vec<f64>,
    /// The price the trailing stop starts following at, when the plan trails.
    pub activation: Option<f64>,
}

/// What a plan sends once its entry is filled: the position's own stop (with a trailing stop when
/// the plan has one) and one reduce-only limit per rung, on the market's own tick and lot step.
#[derive(Clone, Debug, PartialEq)]
pub struct Protection {
    pub stop: TradingStop,
    /// The reduce-only limits, in the plan's order, sized from the position the entry filled.
    pub takes: Vec<TradeRequest>,
    /// What the rungs take off in all, in the market's units, after its rounding.
    pub taken: f64,
}

impl DealPlan {
    /// The price `percent` away from `entry` on the side's profit side: a long above its entry, a
    /// short below it. The editor draws a rung with this while the plan is still being typed.
    pub fn level(side: Side, entry: f64, percent: f64) -> f64 {
        let distance = entry * (percent / 100.0);
        match side {
            Side::Buy => entry + distance,
            Side::Sell => entry - distance,
        }
    }

    /// The plan's prices at `entry`. Rungs are `entry ± distance`; a target the wrong way rounds to
    /// the entry itself, and the refusal below is what says so.
    pub fn priced(&self, side: Side, entry: f64) -> Priced {
        let stop = (self.stop_percent > 0.0).then(|| {
            // The stop is the other side of the entry from the targets.
            let distance = entry * (self.stop_percent / 100.0);
            match side {
                Side::Buy => entry - distance,
                Side::Sell => entry + distance,
            }
        });
        let targets = self
            .rungs
            .iter()
            .filter(|rung| rung.target_percent > 0.0)
            .map(|rung| Self::level(side, entry, rung.target_percent))
            .collect();
        let activation = self.trail.as_ref().map(|trail| {
            // A rung the plan does not have cannot start anything: the refusal says so, and until
            // then the activation is the entry itself.
            let percent = self
                .rungs
                .get(trail.activation_rung)
                .map(|rung| rung.target_percent)
                .unwrap_or(0.0);
            Self::level(side, entry, percent)
        });
        Priced {
            stop,
            targets,
            activation,
        }
    }

    /// The shares the rungs take off, added up.
    pub fn taken_percent(&self) -> f64 {
        self.rungs
            .iter()
            .filter(|rung| rung.target_percent > 0.0)
            .map(|rung| rung.share_percent)
            .sum()
    }

    /// The share of the position that stays without a target, in percent. A plan may leave one —
    /// the part a trailing stop is meant to ride — but the shares can never be more than the whole.
    pub fn left_percent(&self) -> f64 {
        100.0 - self.taken_percent()
    }

    /// Whether the plan can be sent, and why not.
    pub fn refuse(&self) -> Option<Refusal> {
        if self.stop_percent <= 0.0 {
            return Some(Refusal::NoStop);
        }
        let set: Vec<Rung> = self
            .rungs
            .iter()
            .copied()
            .filter(|rung| rung.target_percent > 0.0)
            .collect();
        if set.is_empty() {
            return Some(Refusal::NoTargets);
        }
        // A row of the plan is a rung: one with a distance and no share, or a share and no
        // distance, is a rung still being written — and it is never silently dropped, which would
        // send less than the plan the person sees.
        for rung in &self.rungs {
            let has_distance = rung.target_percent.is_finite() && rung.target_percent > 0.0;
            let has_share = rung.share_percent.is_finite() && rung.share_percent > 0.0;
            match (has_distance, has_share) {
                (false, true) => return Some(Refusal::RungWithoutTarget),
                (true, false) => return Some(Refusal::RungWithoutShare),
                _ => {}
            }
        }
        if let Some(trail) = &self.trail {
            // The rung the trailing stop starts at is one of the plan's own, and a row that is
            // still empty is not a rung: an activation at "the empty row" would start the trailing
            // stop on the entry itself.
            let start = self.rungs.get(trail.activation_rung);
            if !start.is_some_and(|rung| rung.target_percent > 0.0) {
                return Some(Refusal::NoSuchRung);
            }
            if trail.distance_percent <= 0.0 {
                return Some(Refusal::NoTrailDistance);
            }
        }
        // The shares are shares of one position, and no plan takes more than the position off.
        if self.taken_percent() > 100.0 + 1e-9 {
            return Some(Refusal::TooMuchTaken);
        }
        // The ladder climbs away from the entry, so every rung is further than the one before it and
        // the stop sits on the other side of all of them.
        let mut previous = 0.0;
        for rung in &set {
            if rung.target_percent <= previous {
                return Some(Refusal::OutOfOrder);
            }
            previous = rung.target_percent;
        }
        None
    }

    /// Whether the plan can be sent at all.
    pub fn is_ready(&self) -> bool {
        self.refuse().is_none()
    }

    /// The market order that opens the trade: `qty` of the base coin at the market, with no
    /// protection of its own, because the stop is set on the position once the fill is known.
    pub fn entry(&self, symbol: &str, side: Side, qty: f64, client_id: &str) -> TradeRequest {
        TradeRequest {
            symbol: symbol.to_owned(),
            side,
            kind: Kind::Market,
            qty,
            price: 0.0,
            trigger_price: 0.0,
            take_profit: 0.0,
            stop_loss: 0.0,
            reduce_only: false,
            post_only: false,
            client_id: client_id.to_owned(),
        }
    }

    /// What the position needs once the entry filled at `entry`, holding `size`: its stop (and the
    /// trailing stop, when the plan has one) and the reduce-only limits of the rungs.
    ///
    /// The prices are the plan's percentages of the price the position actually filled at, on the
    /// market's tick; the sizes are its shares of the size that actually filled, on the lot step.
    /// The last rung takes what the rounding left, so a plan that asks for the whole position takes
    /// the whole position off rather than leaving dust behind.
    pub fn protection(
        &self,
        symbol: &str,
        side: Side,
        entry: f64,
        size: f64,
        rules: &TradingRules,
        client_id: &str,
    ) -> Result<Protection, Refusal> {
        if let Some(refusal) = self.refuse() {
            return Err(refusal);
        }
        if !(entry.is_finite() && entry > 0.0) || !(size.is_finite() && size > 0.0) {
            return Err(Refusal::NoSize);
        }
        let priced = self.priced(side, entry);
        let stop_loss = priced
            .stop
            .map(|stop| rules.round_price(stop))
            .ok_or(Refusal::NoStop)?;
        let (trailing_stop, active_price) = match (&self.trail, priced.activation) {
            (Some(trail), Some(activation)) => {
                let distance = rules.round_price(entry * trail.distance_percent / 100.0);
                if !(distance > 0.0) {
                    return Err(Refusal::NoTrailDistance);
                }
                (distance, rules.round_price(activation))
            }
            _ => (0.0, 0.0),
        };
        let rungs: Vec<&Rung> = self
            .rungs
            .iter()
            .filter(|rung| rung.target_percent > 0.0)
            .collect();
        let closes_from = match side {
            Side::Buy => Side::Sell,
            Side::Sell => Side::Buy,
        };
        // A plan that asks for the whole position has its last rung take the rest of it: the
        // shares are rounded to the lot step one by one, and the rounding would otherwise leave a
        // sliver of the position with no target at all.
        let whole = (self.taken_percent() - 100.0).abs() < 1e-9;
        let mut takes = Vec::with_capacity(rungs.len());
        let mut taken = 0.0;
        for (index, (rung, price)) in rungs.iter().zip(&priced.targets).enumerate() {
            let last = index + 1 == rungs.len();
            // A share is rounded *down*: rounding it up would ask the exchange to take more of the
            // position off than the plan says, and a reduce-only order for more than the position
            // is refused outright.
            let mut qty = rules.round_qty_down(size * (rung.share_percent / 100.0));
            if last && whole {
                let rest = rules.round_qty(size - taken);
                if rest > 0.0 {
                    qty = rest;
                }
            }
            if !(qty > 0.0) || !rules.is_tradable_qty(qty) {
                return Err(Refusal::RungTooSmall);
            }
            let price = rules.round_price(*price);
            // A target the market's own tick rounds back onto the entry is not a take: it would
            // close at the entry the moment it was placed.
            let profitable = match side {
                Side::Buy => price > entry,
                Side::Sell => price < entry,
            };
            if !profitable {
                return Err(Refusal::RungTooClose);
            }
            takes.push(TradeRequest {
                symbol: symbol.to_owned(),
                side: closes_from,
                kind: Kind::Limit,
                qty,
                price,
                trigger_price: 0.0,
                take_profit: 0.0,
                stop_loss: 0.0,
                reduce_only: true,
                post_only: false,
                client_id: format!("{client_id}-t{}", index + 1),
            });
            taken += qty;
        }
        Ok(Protection {
            stop: TradingStop {
                symbol: symbol.to_owned(),
                take_profit: 0.0,
                stop_loss,
                trailing_stop,
                active_price,
            },
            takes,
            taken,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rung(target: f64, share: f64) -> Rung {
        Rung {
            target_percent: target,
            share_percent: share,
        }
    }

    fn make(stop: f64, rungs: &[Rung]) -> DealPlan {
        DealPlan {
            stop_percent: stop,
            breakeven: Some(1),
            rungs: rungs.to_vec(),
            trail: None,
        }
    }

    #[test]
    fn a_longs_stop_is_below_its_entry_and_its_targets_above() {
        let plan = make(3.0, &[rung(2.0, 50.0), rung(5.0, 50.0)]);
        let priced = plan.priced(Side::Buy, 1000.0);
        assert_eq!(priced.stop, Some(970.0));
        assert_eq!(priced.targets, vec![1020.0, 1050.0]);
    }

    #[test]
    fn a_shorts_stop_is_above_its_entry_and_its_targets_below() {
        let plan = make(3.0, &[rung(2.0, 50.0), rung(5.0, 50.0)]);
        let priced = plan.priced(Side::Sell, 1000.0);
        assert_eq!(priced.stop, Some(1030.0));
        assert_eq!(priced.targets, vec![980.0, 950.0]);
    }

    #[test]
    fn a_distance_is_priced_on_its_own_side_of_the_entry() {
        assert_eq!(DealPlan::level(Side::Buy, 1000.0, 5.0), 1050.0);
        assert_eq!(DealPlan::level(Side::Sell, 1000.0, 5.0), 950.0);
        assert_eq!(DealPlan::level(Side::Buy, 1000.0, 0.0), 1000.0);
    }

    #[test]
    fn the_shares_a_plan_takes_off_are_counted_together() {
        let plan = make(3.0, &[rung(2.0, 50.0), rung(5.0, 30.0)]);
        assert!((plan.taken_percent() - 80.0).abs() < 1e-9);
        assert!((plan.left_percent() - 20.0).abs() < 1e-9);
    }

    #[test]
    fn a_plan_without_a_stop_is_refused() {
        let plan = make(0.0, &[rung(2.0, 100.0)]);
        assert_eq!(plan.refuse(), Some(Refusal::NoStop));
        assert!(!plan.is_ready());
    }

    #[test]
    fn a_plan_without_targets_is_refused() {
        assert_eq!(make(3.0, &[]).refuse(), Some(Refusal::NoTargets));
        assert_eq!(
            make(3.0, &[rung(0.0, 100.0)]).refuse(),
            Some(Refusal::NoTargets)
        );
    }

    #[test]
    fn shares_that_take_more_than_the_position_are_refused() {
        let plan = make(3.0, &[rung(2.0, 60.0), rung(5.0, 60.0)]);
        assert_eq!(plan.refuse(), Some(Refusal::TooMuchTaken));
        // A hundred exactly takes the position off whole, and that is a plan.
        assert!(make(3.0, &[rung(2.0, 60.0), rung(5.0, 40.0)]).is_ready());
    }

    #[test]
    fn a_ladder_that_does_not_climb_is_refused() {
        let plan = make(3.0, &[rung(5.0, 50.0), rung(2.0, 50.0)]);
        assert_eq!(plan.refuse(), Some(Refusal::OutOfOrder));
        let twice = make(3.0, &[rung(5.0, 50.0), rung(5.0, 50.0)]);
        assert_eq!(twice.refuse(), Some(Refusal::OutOfOrder));
    }

    #[test]
    fn a_trailing_stop_starts_at_the_rung_it_names() {
        let mut plan = make(3.0, &[rung(2.0, 50.0), rung(5.0, 50.0)]);
        plan.trail = Some(Trail {
            activation_rung: 1,
            distance_percent: 1.0,
        });
        assert!(plan.is_ready());
        assert_eq!(plan.priced(Side::Buy, 1000.0).activation, Some(1050.0));
        assert_eq!(plan.priced(Side::Sell, 1000.0).activation, Some(950.0));
        // A rung that is not there cannot start anything.
        plan.trail = Some(Trail {
            activation_rung: 5,
            distance_percent: 1.0,
        });
        assert_eq!(plan.refuse(), Some(Refusal::NoSuchRung));
        // A trailing stop without a distance is not a trailing stop.
        plan.trail = Some(Trail {
            activation_rung: 0,
            distance_percent: 0.0,
        });
        assert_eq!(plan.refuse(), Some(Refusal::NoTrailDistance));
    }

    #[test]
    fn a_take_with_no_share_is_refused_before_it_is_priced() {
        let plan = make(3.0, &[rung(2.0, 0.0), rung(5.0, 100.0)]);
        assert_eq!(plan.refuse(), Some(Refusal::RungWithoutShare));
        assert!(!plan.is_ready());
    }

    /// A row with a share and no distance is a take still being written, not a take to drop: the
    /// plan refuses rather than send less than the person sees.
    #[test]
    fn a_take_with_no_distance_is_refused_rather_than_dropped() {
        let plan = make(3.0, &[rung(0.0, 40.0), rung(5.0, 60.0)]);
        assert_eq!(plan.refuse(), Some(Refusal::RungWithoutTarget));
        assert!(!plan.is_ready());
        // A row nobody touched is not a rung at all, and does not stand in the way of the plan.
        let untouched = make(3.0, &[rung(2.0, 60.0), rung(5.0, 40.0), rung(0.0, 0.0)]);
        assert_eq!(untouched.refuse(), None);
        assert_eq!(
            untouched
                .protection("BTCUSDT", Side::Buy, 90_000.0, 0.01, &btc(), "s")
                .expect("a plan that can be sent")
                .takes
                .len(),
            2
        );
    }

    /// BTCUSDT's own numbers: a tenth of a dollar on a price, a thousandth of a coin on a size.
    fn btc() -> TradingRules {
        TradingRules {
            tick_size: 0.1,
            qty_step: 0.001,
            min_qty: 0.001,
            max_qty: 100.0,
        }
    }

    #[test]
    fn the_orders_a_plan_sends_read_off_the_price_it_actually_filled_at() {
        let mut plan = make(3.0, &[rung(2.0, 34.0), rung(5.0, 33.0), rung(15.0, 33.0)]);
        plan.trail = Some(Trail {
            activation_rung: 0,
            distance_percent: 1.0,
        });
        let protection = plan
            .protection("BTCUSDT", Side::Buy, 90_000.0, 0.01, &btc(), "svechka-1")
            .expect("a plan that can be sent");
        // The stop three percent under the fill, on the tick.
        assert_eq!(protection.stop.stop_loss, 87_300.0);
        assert!(
            protection.stop.take_profit == 0.0,
            "the rungs are the takes"
        );
        // The trailing stop follows a price's own distance behind, and starts at the first rung.
        assert_eq!(protection.stop.trailing_stop, 900.0);
        assert_eq!(protection.stop.active_price, 91_800.0);
        // Three reduce-only limits, the last one taking what the lot step left.
        assert_eq!(protection.takes.len(), 3);
        let takes: Vec<(f64, f64)> = protection
            .takes
            .iter()
            .map(|take| (take.price, take.qty))
            .collect();
        assert_eq!(
            takes,
            vec![(91_800.0, 0.003), (94_500.0, 0.003), (103_500.0, 0.004)]
        );
        assert!((protection.taken - 0.01).abs() < 1e-12);
        for take in &protection.takes {
            assert_eq!(take.side, Side::Sell, "a long is closed by selling");
            assert_eq!(take.kind, Kind::Limit);
            assert!(take.reduce_only, "a take closes, it never opens");
            assert_ne!(take.client_id, "svechka-1");
        }
    }

    #[test]
    fn a_shorts_plan_buys_its_takes_back_and_its_stop_sits_above() {
        let plan = make(3.0, &[rung(2.0, 50.0), rung(5.0, 50.0)]);
        let protection = plan
            .protection("ETHUSDT", Side::Sell, 1_000.0, 2.0, &btc(), "svechka-2")
            .expect("a plan that can be sent");
        assert_eq!(protection.stop.stop_loss, 1_030.0);
        assert_eq!(protection.stop.trailing_stop, 0.0);
        assert_eq!(protection.stop.active_price, 0.0);
        let takes: Vec<(f64, f64)> = protection
            .takes
            .iter()
            .map(|take| (take.price, take.qty))
            .collect();
        assert_eq!(takes, vec![(980.0, 1.0), (950.0, 1.0)]);
        assert!(protection.takes.iter().all(|take| take.side == Side::Buy));
    }

    #[test]
    fn shares_that_do_not_add_to_a_whole_leave_the_rest_with_no_target() {
        let plan = make(3.0, &[rung(2.0, 50.0), rung(5.0, 30.0)]);
        let protection = plan
            .protection("BTCUSDT", Side::Buy, 100_000.0, 0.01, &btc(), "svechka-3")
            .expect("a plan that can be sent");
        // Eighty percent of the position, rounded; the fifth of it left is nobody's rung and stays
        // where it is, which is what the plan says.
        assert!((protection.taken - 0.008).abs() < 1e-12);
        assert_eq!(protection.takes.len(), 2);
    }

    #[test]
    fn a_share_below_the_market_s_smallest_order_is_refused() {
        let plan = make(3.0, &[rung(2.0, 34.0), rung(5.0, 33.0), rung(15.0, 33.0)]);
        // A thousandth of a coin split three ways is under the thousandth the market takes.
        assert_eq!(
            plan.protection("BTCUSDT", Side::Buy, 90_000.0, 0.001, &btc(), "svechka-4"),
            Err(Refusal::RungTooSmall)
        );
        // And a plan with no position under it has nothing to take off.
        assert_eq!(
            plan.protection("BTCUSDT", Side::Buy, 90_000.0, 0.0, &btc(), "svechka-4"),
            Err(Refusal::NoSize)
        );
    }

    #[test]
    fn every_refusal_says_what_is_wrong_in_words() {
        for refusal in [
            Refusal::NoStop,
            Refusal::NoTargets,
            Refusal::TooMuchTaken,
            Refusal::OutOfOrder,
            Refusal::NoSuchRung,
            Refusal::NoTrailDistance,
            Refusal::RungWithoutShare,
            Refusal::RungWithoutTarget,
            Refusal::RungTooSmall,
            Refusal::NoSize,
        ] {
            let text = refusal.text();
            assert!(text.len() > 10, "{refusal:?} says {text:?}");
        }
    }
}
