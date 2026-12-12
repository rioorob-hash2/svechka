//! Adding to a position on purpose: what a second entry does to the average, the risk and the
//! ladder of takes, and when the remaining adds are called off.
//!
//! Averaging changes three numbers nobody else recomputes for us: the position's average (the
//! exchange does), the risk to the stop that stays where it is (this module), and the take ladder,
//! which is reduce-only limits with a size each and would otherwise cover only the size it was
//! built for (this module, through the plan's own arithmetic).
//!
//! Nothing here sends an order. The stop is not in any of these answers: Bybit keeps it on the
//! position itself, at a price, and it closes the whole position whatever its size — so a second
//! entry needs no new stop, only a new ladder.

use crate::i18n::tr;
use crate::service::market::bybit_trading::{Kind, TradeRequest};
use crate::service::market::deal_plan::DealPlan;
use crate::service::market::instruments::TradingRules;
use crate::service::market::venue_account::Side;

/// How many times a position may be added to: three steps of the person's own choosing, then the
/// plan is spent.
pub const MAX_ADDS: usize = 3;

/// One add as the person typed it: a price and a size in the market's base coin.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AddOrder {
    pub price: String,
    pub qty: String,
}

impl AddOrder {
    /// The price and the size as the fields hold them. A comma is the decimal point a Russian
    /// keyboard has — `0,003` is three thousandths, never three — which is the whole reason
    /// [`crate::service::market::numbers`] exists: a size read as a thousand times itself sends an
    /// order the account cannot pay for, and the exchange answers "ab not enough".
    fn numbers(&self) -> (f64, f64) {
        (
            crate::service::market::numbers::read(&self.price).unwrap_or(0.0),
            crate::service::market::numbers::read(&self.qty).unwrap_or(0.0),
        )
    }
}

/// Why an add cannot be placed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// There is no position to add to.
    NoPosition,
    /// The plan is spent: three adds were already used.
    TooMany,
    /// The price and the size have to be numbers above zero.
    Empty,
    /// A long is added to below the market, a short above it: an order the market has already
    /// passed is not a second entry, it is the first one at a worse price.
    WrongSide,
}

impl Refusal {
    pub fn text(self) -> String {
        match self {
            Self::NoPosition => tr!("Averaging needs an open position.").to_owned(),
            Self::TooMany => {
                tr!("The plan has used all {count} adds.", count = MAX_ADDS).to_owned()
            }
            Self::Empty => tr!("An add needs its price and its size.").to_owned(),
            Self::WrongSide => {
                tr!("A long is added to below the market, a short above it.").to_owned()
            }
        }
    }
}

/// What the position becomes once the add fills.
#[derive(Clone, Debug, PartialEq)]
pub struct Addition {
    /// The average the exchange will report: a size-weighted mean of the two entries.
    pub entry: f64,
    pub size: f64,
    /// What the stop costs at the new size: the distance from the new average to the stop that
    /// stays where it is, times the size. A stop already in profit is a negative cost.
    pub risk: f64,
}

/// Whether the add can be placed at all. Pure: no network, no clock.
pub fn refuse(side: Side, last: f64, size: f64, used: usize, add: &AddOrder) -> Option<Refusal> {
    if !(size.is_finite() && size > 0.0) {
        return Some(Refusal::NoPosition);
    }
    if used >= MAX_ADDS {
        return Some(Refusal::TooMany);
    }
    let (price, qty) = add.numbers();
    if !(price.is_finite() && price > 0.0) || !(qty.is_finite() && qty > 0.0) {
        return Some(Refusal::Empty);
    }
    // A price the market has already passed would fill on arrival: that is a market order, not a
    // step of a plan, and the person can send one through the ticket.
    let ahead = match side {
        Side::Buy => price < last,
        Side::Sell => price > last,
    };
    if !(last.is_finite() && last > 0.0) || !ahead {
        return Some(Refusal::WrongSide);
    }
    None
}

/// The position after `add` fills: new average, new size, the risk the stop carries at that size.
pub fn after_add(side: Side, entry: f64, size: f64, stop: f64, add: &AddOrder) -> Addition {
    let (price, qty) = add.numbers();
    let total = size + qty;
    let averaged = if total > 0.0 {
        (entry * size + price * qty) / total
    } else {
        entry
    };
    // The stop is a price on the position: what it costs is how far the new average is from it, on
    // the side the position can lose.
    let distance = match side {
        Side::Buy => averaged - stop,
        Side::Sell => stop - averaged,
    };
    Addition {
        entry: averaged,
        size: total,
        risk: distance * total,
    }
}

/// The take ladder the plan comes to at `entry` for a position of `size`: the plan's own
/// percentages and shares, floored to the lot step, the last rung taking what is left. The plans
/// that cannot be priced are `Err` with the reason the plan itself gives.
///
/// The ladder is rebuilt after every add because these are orders with a size each: built for the
/// old position they would cover only part of the new one, and the rest would ride with no target.
pub fn ladder(
    plan: &DealPlan,
    symbol: &str,
    side: Side,
    entry: f64,
    size: f64,
    rules: &TradingRules,
    client_base: &str,
) -> Result<Vec<TradeRequest>, Refusal> {
    plan.protection(symbol, side, entry, size, rules, client_base)
        .map(|protection| protection.takes)
        .map_err(|refusal| match refusal {
            // The ladder is the only part of the plan an add rebuilds: a plan that cannot be
            // priced has nothing to rebuild.
            _ => Refusal::Empty,
        })
}

/// When the adds still standing are called off: at the first take, at the second, or never.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum CancelAt {
    /// The adds stay until they fill or the position closes.
    Never,
    #[default]
    Tp1,
    Tp2,
}

impl CancelAt {
    /// The setting's own word, so the choice outlives the session.
    pub fn name(self) -> &'static str {
        match self {
            Self::Never => "never",
            Self::Tp1 => "tp1",
            Self::Tp2 => "tp2",
        }
    }

    pub fn parse(text: &str) -> Self {
        match text {
            "never" => Self::Never,
            "tp2" => Self::Tp2,
            _ => Self::Tp1,
        }
    }
}

/// Whether the takes filled so far have reached the chosen rung.
///
/// The sizes are the ones this ladder was built with, in the ladder's own order: the shares are
/// rounded to the lot step one by one, so the rung the plan calls "the first" may be a thousandth
/// smaller than its percentage says. Comparing against the real orders is what makes "TP1 filled"
/// exact.
pub fn cancel_after(size_before: f64, size_now: f64, take_sizes: &[f64], at: CancelAt) -> bool {
    if at == CancelAt::Never || !(size_before > 0.0) {
        return false;
    }
    let rungs = match at {
        CancelAt::Tp1 => 1,
        CancelAt::Tp2 => 2,
        CancelAt::Never => return false,
    };
    let Some(threshold) = take_sizes
        .iter()
        .take(rungs)
        .copied()
        .reduce(|sum, size| sum + size)
        .filter(|sum| *sum > 0.0)
    else {
        return false;
    };
    let taken = size_before - size_now;
    // A tick of slack: the sizes come from the exchange, which reports what it filled.
    taken > 0.0 && taken + 1e-9 >= threshold
}

/// What the change in the position's size since its ladder was built asks for.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Step {
    /// Nothing moved far enough to act on.
    Nothing,
    /// The position grew: an add filled, so the ladder has to be rebuilt for the bigger size.
    Rebuild,
    /// The position shrank to the chosen rung: the adds still standing are called off.
    CancelAdds,
}

/// The decision a panel takes from two sizes and the ladder between them. Pure: the sizes come
/// from the exchange, the judgement is here so it can be tested without one.
///
/// The slack is half a lot step: an exchange reports the fill it made, not the one a percentage
/// asked for, and a thousandth of a coin is not a reason to rebuild three orders.
pub fn step(
    ladder_size: f64,
    size_now: f64,
    tick: f64,
    take_sizes: &[f64],
    adds_standing: bool,
    at: CancelAt,
) -> Step {
    if !(ladder_size > 0.0) {
        return Step::Nothing;
    }
    let slack = if tick > 0.0 { tick * 0.5 } else { 1e-9 };
    if size_now > ladder_size + slack {
        return Step::Rebuild;
    }
    if !adds_standing || !(size_now < ladder_size - slack) {
        return Step::Nothing;
    }
    if cancel_after(ladder_size, size_now, take_sizes, at) {
        Step::CancelAdds
    } else {
        Step::Nothing
    }
}

/// The ladder as the panel previews it: the prices the takes will stand at, in the ladder's order.
pub fn ladder_prices(plan: &DealPlan, side: Side, entry: f64, rules: &TradingRules) -> Vec<f64> {
    plan.rungs
        .iter()
        .filter(|rung| rung.target_percent > 0.0)
        .map(|rung| rules.round_price(DealPlan::level(side, entry, rung.target_percent)))
        .collect()
}

/// The request that places one add: a plain limit on the position's side, not reduce-only, so
/// filling it makes the position bigger.
pub fn add_request(
    symbol: &str,
    side: Side,
    rules: &TradingRules,
    add: &AddOrder,
    client_id: &str,
) -> TradeRequest {
    let (price, qty) = add.numbers();
    TradeRequest {
        symbol: symbol.to_owned(),
        side,
        kind: Kind::Limit,
        qty: rules.round_qty(qty),
        price: rules.round_price(price),
        trigger_price: 0.0,
        take_profit: 0.0,
        stop_loss: 0.0,
        reduce_only: false,
        post_only: false,
        client_id: client_id.to_owned(),
    }
}

/// The prefix our own orders carry, so a rebuild cancels the ladder it placed and nothing else.
pub const CLIENT_PREFIX: &str = "svechka-avg-";

#[cfg(test)]
mod tests {
    use super::*;
    use crate::service::market::deal_plan::{Rung, Trail};

    fn btc() -> TradingRules {
        TradingRules {
            tick_size: 0.1,
            qty_step: 0.001,
            min_qty: 0.001,
            max_qty: 100.0,
        }
    }

    fn plan() -> DealPlan {
        DealPlan {
            stop_percent: 3.0,
            breakeven: Some(1),
            rungs: vec![
                Rung {
                    target_percent: 2.0,
                    share_percent: 34.0,
                },
                Rung {
                    target_percent: 5.0,
                    share_percent: 33.0,
                },
                Rung {
                    target_percent: 15.0,
                    share_percent: 33.0,
                },
            ],
            trail: None::<Trail>,
        }
    }

    fn add(price: &str, qty: &str) -> AddOrder {
        AddOrder {
            price: price.to_owned(),
            qty: qty.to_owned(),
        }
    }

    #[test]
    fn a_second_entry_moves_the_average_and_the_risk_the_stop_carries() {
        // 0.006 @ 47 363 plus 0.006 @ 46 000: the average is the mean of the two, and the stop
        // that stays at 45 942 costs 0.012 × 739.5.
        let addition = after_add(
            Side::Buy,
            47_363.0,
            0.006,
            45_942.0,
            &add("46 000", "0.006"),
        );
        assert!((addition.entry - 46_681.5).abs() < 1e-9, "{addition:?}");
        assert!((addition.size - 0.012).abs() < 1e-12);
        assert!(
            (addition.risk - 8.874).abs() < 1e-9,
            "risk {:?}",
            addition.risk
        );
        // A short is averaged above its entry and its stop sits above the new average: 4 of the
        // coin at an average of 1 025, with the stop at 1 030, costs 20.
        let short = after_add(Side::Sell, 1_000.0, 2.0, 1_030.0, &add("1 050", "2.0"));
        assert!((short.entry - 1_025.0).abs() < 1e-9);
        assert!((short.risk - 20.0).abs() < 1e-9, "{short:?}");
    }

    #[test]
    fn a_shorts_add_belongs_above_the_market() {
        // A short is made bigger by selling more, and a sell limit below the market would fill on
        // arrival: the add belongs above it.
        assert_eq!(
            refuse(Side::Sell, 47_000.0, 0.006, 0, &add("46 900", "0.006")),
            Some(Refusal::WrongSide)
        );
        assert_eq!(
            refuse(Side::Sell, 47_000.0, 0.006, 0, &add("47 400", "0.006")),
            None
        );
    }

    #[test]
    fn an_add_is_refused_without_a_position_or_past_the_third() {
        let long = Side::Buy;
        assert_eq!(
            refuse(long, 47_000.0, 0.0, 0, &add("46 000", "0.006")),
            Some(Refusal::NoPosition)
        );
        assert_eq!(
            refuse(long, 47_000.0, 0.006, MAX_ADDS, &add("46 000", "0.006")),
            Some(Refusal::TooMany)
        );
        assert_eq!(
            refuse(long, 47_000.0, 0.006, 0, &add("", "0.006")),
            Some(Refusal::Empty)
        );
        assert_eq!(
            refuse(long, 47_000.0, 0.006, 0, &add("46 000", "0")),
            Some(Refusal::Empty)
        );
        // A price the market has already passed would fill on arrival.
        assert_eq!(
            refuse(long, 47_000.0, 0.006, 0, &add("47 100", "0.006")),
            Some(Refusal::WrongSide)
        );
        assert_eq!(
            refuse(Side::Sell, 47_000.0, 0.006, 0, &add("46 900", "0.006")),
            Some(Refusal::WrongSide)
        );
        assert_eq!(
            refuse(long, 47_000.0, 0.006, 0, &add("46 000", "0.006")),
            None
        );
        // Thousands separators are what the panel prints, and what a person pastes.
        assert!(refuse(long, 47_000.0, 0.006, 0, &add("46,000", "0.006")).is_none());
    }

    #[test]
    fn the_ladder_is_rebuilt_for_the_bigger_position() {
        let takes = ladder(
            &plan(),
            "BTCUSDT",
            Side::Buy,
            46_681.5,
            0.012,
            &btc(),
            "svechka-1",
        )
        .expect("a plan that can be priced");
        let prices: Vec<(f64, f64)> = takes.iter().map(|take| (take.price, take.qty)).collect();
        // 46 681.5 + 2 % = 47 615.13 → 47 615.1 on the tick; the shares are floored and the last
        // rung takes the rest of the new size.
        assert_eq!(
            prices,
            vec![(47_615.1, 0.004), (49_015.6, 0.003), (53_683.7, 0.005),],
            "{prices:?}"
        );
        let total: f64 = takes.iter().map(|take| take.qty).sum();
        assert!(
            (total - 0.012).abs() < 1e-12,
            "the whole position is taken off"
        );
        assert!(takes.iter().all(|take| take.reduce_only));
        assert!(takes.iter().all(|take| take.side == Side::Sell));
        // The stop is not among them: it stays on the position, at its price.
        assert!(takes.iter().all(|take| take.stop_loss == 0.0));
    }

    #[test]
    fn the_preview_names_the_prices_the_takes_will_stand_at() {
        let prices = ladder_prices(&plan(), Side::Buy, 46_681.5, &btc());
        assert_eq!(prices, vec![47_615.1, 49_015.6, 53_683.7]);
        let short = ladder_prices(&plan(), Side::Sell, 1_000.0, &btc());
        assert_eq!(short, vec![980.0, 950.0, 850.0]);
    }

    #[test]
    fn the_adds_are_called_off_at_the_take_the_person_chose() {
        // The ladder built for 0.012: 0.004, 0.003, 0.005.
        let sizes = [0.004, 0.003, 0.005];
        assert!(
            !cancel_after(0.012, 0.012, &sizes, CancelAt::Tp1),
            "nothing filled"
        );
        assert!(
            cancel_after(0.012, 0.008, &sizes, CancelAt::Tp1),
            "the first rung filled"
        );
        assert!(
            !cancel_after(0.012, 0.008, &sizes, CancelAt::Tp2),
            "the second rung did not"
        );
        assert!(cancel_after(0.012, 0.005, &sizes, CancelAt::Tp2));
        assert!(!cancel_after(0.012, 0.005, &sizes, CancelAt::Never));
        // A part of the first rung is not the rung.
        assert!(!cancel_after(0.012, 0.009, &sizes, CancelAt::Tp1));
        // Nothing known about the ladder means nothing to call off.
        assert!(!cancel_after(0.012, 0.005, &[], CancelAt::Tp1));
    }

    #[test]
    fn the_panel_acts_only_on_a_change_it_can_name() {
        let sizes = [0.004, 0.003, 0.005];
        let tick = 0.001;
        // Nothing moved: nothing to do.
        assert_eq!(
            step(0.012, 0.012, tick, &sizes, true, CancelAt::Tp1),
            Step::Nothing
        );
        // An add filled: the ladder is rebuilt for the bigger position.
        assert_eq!(
            step(0.012, 0.018, tick, &sizes, true, CancelAt::Tp1),
            Step::Rebuild
        );
        // A take filled down to its rung, with adds standing: they are called off.
        assert_eq!(
            step(0.012, 0.008, tick, &sizes, true, CancelAt::Tp1),
            Step::CancelAdds
        );
        // The same fall with nothing standing to call off is no event at all.
        assert_eq!(
            step(0.012, 0.008, tick, &sizes, false, CancelAt::Tp1),
            Step::Nothing
        );
        // A part of a rung is not the rung.
        assert_eq!(
            step(0.012, 0.010, tick, &sizes, true, CancelAt::Tp1),
            Step::Nothing
        );
        // A ladder nobody knows the size of cannot be rebuilt from.
        assert_eq!(
            step(0.0, 0.012, tick, &sizes, true, CancelAt::Tp1),
            Step::Nothing
        );
    }

    #[test]
    fn an_add_is_a_plain_limit_on_the_positions_own_side() {
        let request = add_request(
            "BTCUSDT",
            Side::Buy,
            &btc(),
            &add("46,000", "0.006"),
            "svechka-avg-1",
        );
        assert_eq!(request.side, Side::Buy);
        assert_eq!(request.kind, Kind::Limit);
        assert!(!request.reduce_only, "an add makes the position bigger");
        assert_eq!(request.price, 46_000.0);
        assert_eq!(request.qty, 0.006);
        assert!(request.client_id.starts_with(CLIENT_PREFIX));
    }
}
