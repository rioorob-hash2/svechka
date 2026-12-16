//! The judgement: a rule, the position the exchange describes, the orders still standing, and what
//! the watcher should do next. Pure — no network, no clock, no store — so every decision can be
//! tested without an exchange, which is the only way to be sure a stop will not walk the wrong way.

use crate::bybit::Market;
use crate::types::{Action, Breakeven, CancelAt, Order, Position, Rule, Tracked, What};

/// The stop goes to the entry, past it by what entering and leaving cost: a break-even trade that
/// ignores the fees loses the fees.
pub fn break_even_price(position: &Position, cost_percent: f64) -> f64 {
    let sign = if position.side.is_long() { 1.0 } else { -1.0 };
    position.entry * (1.0 + sign * cost_percent / 100.0)
}

/// The price `percent` into profit, on the side the position profits from.
pub fn level_price(position: &Position, percent: f64) -> f64 {
    let sign = if position.side.is_long() { 1.0 } else { -1.0 };
    position.entry * (1.0 + sign * percent / 100.0)
}

/// A price on the market's step: a stop the exchange can keep where it was asked to.
///
/// The product of a step count and a tick is a float sum — `47 736 × 0.01` comes out as
/// `477.40000000000003` — and that is not a price the exchange reads. The result is snapped to the
/// tick's own decimals, so the request carries the number a person would type.
pub fn round_to_tick(price: f64, tick: f64) -> f64 {
    if tick <= 0.0 || !price.is_finite() || !tick.is_finite() {
        return price;
    }
    let steps = (price / tick).round();
    snap(steps * tick, decimals_of(tick))
}

/// How many decimals a tick's own text has: `0.1` is one, `0.00001` five, `5` none.
fn decimals_of(tick: f64) -> u32 {
    let text = format!("{tick}");
    match text.split_once('.') {
        Some((_, fraction)) => fraction.trim_end_matches('0').len() as u32,
        None => 0,
    }
}

/// The number rounded to that many decimals, as the decimal a person would write.
fn snap(value: f64, decimals: u32) -> f64 {
    let factor = 10_f64.powi(decimals.min(12) as i32);
    if !factor.is_finite() || factor <= 0.0 {
        return value;
    }
    (value * factor).round() / factor
}

/// `value` as the largest number of lot steps it covers: a size rounded up would ask the exchange to
/// take off more of the position than the plan says, and a reduce-only order for more than the
/// position is refused outright.
fn round_qty_down(value: f64, step: f64) -> f64 {
    if !(step.is_finite() && step > 0.0) || !value.is_finite() {
        return value;
    }
    snap((value / step).floor() * step, decimals_of(step))
}

/// Whether an order is one the app or the watcher sent: both name theirs `svechka-…`, and an order
/// without that name belongs to the person and is never touched.
fn is_ours(client_id: &str) -> bool {
    client_id.starts_with("svechka-")
}

/// The take ladder for the position as it stands now: each rung of the template priced at the
/// position's own average, its share of the position floored to the lot step, the last rung taking
/// what rounding left over when the template takes the whole position.
pub fn ladder_of(rule: &Rule, position: &Position, market: Market) -> Vec<(f64, f64)> {
    let step = market.qty_step;
    if !(step.is_finite() && step > 0.0) {
        return Vec::new();
    }
    let shares: f64 = rule.takes.iter().map(|take| take.share_percent).sum();
    let whole = (shares - 100.0).abs() < 1e-9;
    let mut rungs = Vec::with_capacity(rule.takes.len());
    let mut taken = 0.0;
    for (index, take) in rule.takes.iter().enumerate() {
        if !(take.target_percent > 0.0) || !(take.share_percent > 0.0) {
            continue;
        }
        let last = index + 1 == rule.takes.len();
        let mut qty = round_qty_down(position.size * take.share_percent / 100.0, step);
        if last && whole {
            let rest = round_qty_down(position.size - taken, step);
            if rest > 0.0 {
                qty = rest;
            }
        }
        if !(qty > 0.0) {
            continue;
        }
        taken += qty;
        rungs.push((
            round_to_tick(level_price(position, take.target_percent), market.tick),
            qty,
        ));
    }
    rungs
}

/// Whether a new stop is an improvement: a stop only ever moves toward profit, never away from it,
/// and never to a price the market has already passed — a stop behind the market would close the
/// position the moment it was set.
fn improves(position: &Position, price: f64) -> bool {
    let ahead = if position.side.is_long() {
        price < position.mark
    } else {
        price > position.mark
    };
    if !ahead {
        return false;
    }
    let current = position.stop;
    if current <= 0.0 {
        return true;
    }
    if position.side.is_long() {
        price > current
    } else {
        price < current
    }
}

/// What to do about this market now. `tick` is the market's price step, so a stop lands where the
/// exchange can keep it; `tracked` is what has already been done and is updated as the decisions are
/// made, so the same step is not taken twice.
pub fn decide(
    rule: &Rule,
    position: &Position,
    orders: &[Order],
    tracked: &mut Tracked,
    market: Market,
) -> Vec<Action> {
    let mut actions = Vec::new();
    if position.size <= 0.0 || position.entry <= 0.0 {
        return actions;
    }
    let tick = if market.tick > 0.0 {
        market.tick
    } else {
        0.0001
    };
    let symbol = position.symbol.clone();

    // The ladder: the first look records the size the takes were built for, because a take filling
    // is only visible against the size the ladder was placed for.
    if tracked.size_at_ladder <= 0.0 {
        tracked.size_at_ladder = position.size;
        // The ladder as the position meets it, not as the exchange happens to list it: the first
        // take is the nearest one to the entry, and a list ordered by creation time would make
        // "the first take filled" mean whichever order was sent first.
        let mut rungs: Vec<(f64, f64)> = orders
            .iter()
            .filter(|order| order.reduce_only && order.price > 0.0)
            .map(|order| (order.price, order.qty))
            .collect();
        rungs.sort_by(|left, right| {
            if position.side.is_long() {
                left.0.total_cmp(&right.0)
            } else {
                right.0.total_cmp(&left.0)
            }
        });
        tracked.rungs = rungs.into_iter().map(|(_, qty)| qty).collect();
    }
    let taken = (tracked.size_at_ladder - position.size).max(0.0);
    let first_rung = tracked.rungs.first().copied().unwrap_or(0.0);
    let first_take_filled = first_rung > 0.0 && taken + 1e-9 >= first_rung;
    // How many rungs are behind the position: a person may name the second or the third as the one
    // that pays for the trade.
    let takes_filled = tracked
        .rungs
        .iter()
        .map(|qty| qty.max(0.0))
        .scan(0.0, |sum, qty| {
            *sum += qty;
            Some(*sum)
        })
        .filter(|sum| taken + 1e-9 >= *sum)
        .count();

    // The ladder an add left: the takes that stand were built for the size the position had before
    // it, so they cover part of the position and the rest rides with no target at all. It is
    // rebuilt for the size the position has now, from the template the rule carries — the same
    // rungs, re-priced at the new average, which is exactly what the ticket does for an add placed
    // by hand. An order of anybody's own is left alone; only what the app and the watcher sent is
    // called off.
    let growth = position.size - tracked.size_at_ladder;
    if growth > market.qty_step / 2.0 && !rule.takes.is_empty() {
        let rungs = ladder_of(rule, position, market);
        if !rungs.is_empty() {
            let ids: Vec<String> = orders
                .iter()
                .filter(|order| order.reduce_only && order.price > 0.0 && is_ours(&order.client_id))
                .map(|order| order.order_id.clone())
                .collect();
            if !ids.is_empty() {
                actions.push(Action {
                    symbol: symbol.clone(),
                    detail: format!("снято тейков: {}", ids.len()),
                    what: What::Cancelled { ids },
                });
            }
            tracked.size_at_ladder = position.size;
            tracked.rungs = rungs.iter().map(|(_, qty)| *qty).collect();
            actions.push(Action {
                symbol: symbol.clone(),
                detail: format!("лесенка пересобрана на {}", position.size),
                what: What::Ladder { rungs },
            });
        }
    }

    // 1. Break-even: the trade cannot lose from here. A trade the trailing stop already leads has no
    // stop of its own to move — putting one back would hand it a second exit the person did not ask
    // for.
    // Bybit does not report an activation price on a position, so the watcher never creates a
    // trailing stop that waits for one: a step it asked the exchange to take is following at once.
    // A trailing distance is the watcher's exit only once the watcher itself has taken a step;
    // a distance found on a market whose steps were never reached is somebody else's stop.
    let led_by_trailing = tracked.steps > 0 && position.trailing > 0.0;
    let stop_goes_with_trailing = rule.cancel_stop_on_trailing && led_by_trailing;
    let profit = position.profit_percent();
    let reached = rule
        .trailing
        .iter()
        .enumerate()
        // A step that starts at once is following from the next poll: the ticket's stop tab uses
        // it for a position already open, where there is no take to wait for and the profit may be
        // anything. A step that names a take waits for it; otherwise the profit starts the step.
        .filter(|(_, step)| {
            if step.at_once {
                return true;
            }
            match step.at_take {
                Some(rung) => takes_filled >= usize::from(rung),
                None => profit >= step.at_percent,
            }
        })
        .map(|(index, _)| index)
        .next_back();
    let trailing_leads_now = reached.is_some_and(|index| index + 1 > tracked.steps);
    if !tracked.breakeven
        && !stop_goes_with_trailing
        && !trailing_leads_now
        && let Some(trigger) = rule.breakeven
    {
        let reached = match trigger {
            Breakeven::FirstTake => first_take_filled,
            Breakeven::AtTake(rung) => takes_filled >= usize::from(rung),
            Breakeven::AtPercent(percent) => position.profit_percent() >= percent,
        };
        if reached {
            let price = round_to_tick(break_even_price(position, rule.cost_percent), tick);
            if improves(position, price) {
                tracked.breakeven = true;
                actions.push(Action {
                    symbol: symbol.clone(),
                    detail: format!(
                        "стоп в безубыток: {price} (вход {} + {:.2} % на комиссии)",
                        position.entry, rule.cost_percent
                    ),
                    what: What::Stop {
                        price,
                        breakeven: true,
                    },
                });
            }
        }
    }

    // 2. Trailing: from each step's profit, the exchange follows the price by that step's distance.
    if let Some(index) = reached
        && index + 1 > tracked.steps
    {
        let step = rule.trailing[index];
        // The step's condition is met, so the trailing stop starts now. Bybit takes the distance
        // from the price it is set at; an activation price is not sent because the position never
        // reports it back, and a trailing stop left waiting would keep the fixed stop forever.
        let distance = round_to_tick(position.mark * step.distance_percent / 100.0, tick);
        if distance > 0.0 {
            tracked.steps = index + 1;
            actions.push(Action {
                symbol: symbol.clone(),
                detail: if step.at_once {
                    format!("трейлинг {distance} (сразу)")
                } else {
                    format!("трейлинг {distance} (шаг {} % прибыли)", step.at_percent)
                },
                what: What::Trailing { distance },
            });
        }
    }

    // 2b. The fixed stop and the trailing stop are two exits on one position, and the trailing one
    // was asked for: once the exchange reports a distance it follows at, the fixed stop is called
    // off and the trailing stop is the only thing that can close the trade. The request waits for
    // that reported distance, so a trailing stop the exchange refused never leaves the position
    // with no stop at all.
    // Only a step the watcher took can lead the trade: the distance the exchange reports is the
    // confirmation that the step reached it, and the watcher never sets one to wait for a price.
    if stop_goes_with_trailing && !tracked.stop_cleared && position.stop > 0.0 {
        tracked.stop_cleared = true;
        actions.push(Action {
            symbol: symbol.clone(),
            detail: "фиксированный стоп снят: ведёт трейлинг".to_owned(),
            what: What::StopCleared,
        });
    }

    // 3. The adds still standing, called off at the take the rule names.
    if !tracked.adds_cancelled && rule.cancel_adds_at != CancelAt::Never && first_take_filled {
        let wanted = match rule.cancel_adds_at {
            CancelAt::Tp1 => 1,
            CancelAt::Tp2 => 2,
            CancelAt::Never => 0,
        };
        let threshold: f64 = tracked.rungs.iter().take(wanted).sum();
        if threshold > 0.0 && taken + 1e-9 >= threshold {
            let ids: Vec<String> = orders
                .iter()
                .filter(|order| !order.reduce_only && order.client_id.starts_with("svechka-"))
                .map(|order| order.order_id.clone())
                .collect();
            if !ids.is_empty() {
                tracked.adds_cancelled = true;
                actions.push(Action {
                    symbol: symbol.clone(),
                    detail: format!("снято докупок: {}", ids.len()),
                    what: What::Cancelled { ids },
                });
            }
        }
    }

    actions
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::Take;
    use crate::types::{Side, Step};

    fn long() -> Position {
        Position {
            symbol: "BTCUSDT".to_owned(),
            side: Side::Buy,
            size: 0.012,
            entry: 46_800.0,
            mark: 47_200.0,
            stop: 45_400.0,
            trailing: 0.0,
            take_profit: 0.0,
        }
    }

    fn ladder() -> Vec<Order> {
        vec![
            Order {
                order_id: "t1".to_owned(),
                client_id: "svechka-1-t1".to_owned(),
                price: 47_736.0,
                qty: 0.004,
                reduce_only: true,
            },
            Order {
                order_id: "t2".to_owned(),
                client_id: "svechka-1-t2".to_owned(),
                price: 49_140.0,
                qty: 0.003,
                reduce_only: true,
            },
            Order {
                order_id: "t3".to_owned(),
                client_id: "svechka-1-t3".to_owned(),
                price: 53_820.0,
                qty: 0.005,
                reduce_only: true,
            },
            Order {
                order_id: "a1".to_owned(),
                client_id: "svechka-avg-77".to_owned(),
                price: 45_900.0,
                qty: 0.006,
                reduce_only: false,
            },
        ]
    }

    fn rule() -> Rule {
        Rule {
            symbol: "BTCUSDT".to_owned(),
            timeframe_secs: 900,
            breakeven: Some(Breakeven::FirstTake),
            cost_percent: 0.13,
            trailing: vec![
                Step {
                    at_percent: 2.0,
                    distance_percent: 1.0,
                    at_take: None,
                    at_once: false,
                },
                Step {
                    at_percent: 5.0,
                    distance_percent: 0.5,
                    at_take: None,
                    at_once: false,
                },
            ],
            cancel_adds_at: CancelAt::Tp1,
            cancel_stop_on_trailing: false,
            takes: Vec::new(),
        }
    }

    /// The trailing distance of a set of actions, if there is one.
    fn trailing_of(actions: &[Action]) -> Option<f64> {
        actions.iter().find_map(|action| match action.what {
            What::Trailing { distance } => Some(distance),
            _ => None,
        })
    }

    /// The ladder an add leaves is rebuilt for the size the position has now: the rungs of the
    /// template at the new average, floored to the lot step one by one, the last taking what the
    /// rounding left so the whole position has a target.
    #[test]
    fn an_added_position_gets_its_ladder_rebuilt() {
        let mut rule = rule();
        rule.takes = vec![
            Take {
                target_percent: 2.0,
                share_percent: 34.0,
            },
            Take {
                target_percent: 5.0,
                share_percent: 33.0,
            },
            Take {
                target_percent: 15.0,
                share_percent: 33.0,
            },
        ];
        let mut position = long();
        position.entry = 46_796.0;
        position.size = 0.012;
        position.mark = 46_796.0;
        // The ladder that stands was built for 0.006: the add is the growth.
        let mut state = tracked();
        state.size_at_ladder = 0.006;
        state.rungs = vec![0.002, 0.002, 0.002];
        let actions = decide(&rule, &position, &ladder(), &mut state, market());
        // What stood is called off first, and only what the app or the watcher sent.
        let cancelled = actions
            .iter()
            .find_map(|action| match &action.what {
                What::Cancelled { ids } => Some(ids.clone()),
                _ => None,
            })
            .expect("the old takes are called off");
        assert_eq!(
            cancelled,
            vec!["t1", "t2", "t3"],
            "the person's orders stay"
        );
        let rungs = actions
            .iter()
            .find_map(|action| match &action.what {
                What::Ladder { rungs } => Some(rungs.clone()),
                _ => None,
            })
            .expect("the new ladder");
        assert_eq!(
            rungs,
            vec![(47_731.9, 0.004), (49_135.8, 0.003), (53_815.4, 0.005),],
            "a percent, five and fifteen of the new average"
        );
        assert_eq!(state.size_at_ladder, 0.012);
        assert_eq!(state.rungs, vec![0.004, 0.003, 0.005]);
    }

    /// Only a position that grew has a ladder to rebuild: the first look records what stands, and a
    /// take filling shrinks the position rather than growing it.
    #[test]
    fn a_ladder_is_rebuilt_only_when_the_position_grew() {
        let mut rule = rule();
        rule.takes = vec![Take {
            target_percent: 2.0,
            share_percent: 100.0,
        }];
        // The first look: nothing has grown, so nothing is rebuilt.
        let mut position = long();
        position.size = 0.006;
        let mut state = tracked();
        let actions = decide(&rule, &position, &ladder(), &mut state, market());
        assert!(
            actions
                .iter()
                .all(|action| !matches!(action.what, What::Ladder { .. }))
        );
        // A take filled: the position is smaller, and its ladder is not rebuilt either.
        position.size = 0.004;
        let actions = decide(&rule, &position, &ladder(), &mut state, market());
        assert!(
            actions
                .iter()
                .all(|action| !matches!(action.what, What::Ladder { .. }))
        );
        // A rule with no template has no ladder to rebuild, whatever the position does.
        rule.takes.clear();
        position.size = 0.012;
        let actions = decide(&rule, &position, &ladder(), &mut state, market());
        assert!(
            actions
                .iter()
                .all(|action| !matches!(action.what, What::Ladder { .. }))
        );
    }

    /// The ladder as the exchange lists it out of order, and the trade it belongs to.
    /// The first take is the nearest level, so the rungs are ordered by price: a list in creation
    /// order would make "TP1 filled" mean whichever order was sent first.
    #[test]
    fn the_ladder_is_read_in_the_order_the_position_meets_it() {
        let mut position = long();
        position.size = 0.006;
        position.mark = 47_600.0;
        let orders = vec![
            Order {
                order_id: "t3".to_owned(),
                client_id: "svechka-1-t3".to_owned(),
                price: 53_820.0,
                qty: 0.003,
                reduce_only: true,
            },
            Order {
                order_id: "t2".to_owned(),
                client_id: "svechka-1-t2".to_owned(),
                price: 49_140.0,
                qty: 0.001,
                reduce_only: true,
            },
            Order {
                order_id: "t1".to_owned(),
                client_id: "svechka-1-t1".to_owned(),
                price: 47_736.0,
                qty: 0.002,
                reduce_only: true,
            },
        ];
        let mut state = Tracked::default();
        decide(&rule(), &position, &orders, &mut state, market());
        assert_eq!(state.rungs, vec![0.002, 0.001, 0.003], "nearest first");
    }

    /// The market the tests trade on: a tenth of a price step and a thousandth of a coin.
    fn market() -> Market {
        Market {
            tick: 0.1,
            qty_step: 0.001,
        }
    }

    fn tracked() -> Tracked {
        Tracked {
            size_at_ladder: 0.012,
            rungs: vec![0.004, 0.003, 0.005],
            steps: 0,
            breakeven: false,
            stop_cleared: false,
            adds_cancelled: false,
        }
    }

    /// The first take filling is what pays for the trade: the stop goes to the entry plus the fees,
    /// rounded to the market's step, and the position can no longer lose.
    #[test]
    fn the_first_take_moves_the_stop_to_the_entry() {
        let mut position = long();
        position.size = 0.008;
        let mut state = tracked();
        let actions = decide(&rule(), &position, &ladder(), &mut state, market());
        let stop = actions
            .iter()
            .find_map(|action| match action.what {
                What::Stop { price, breakeven } => Some((price, breakeven)),
                _ => None,
            })
            .expect("a stop");
        assert_eq!(stop.0, 46_860.8, "46 800 + 0.13 % on the tick");
        assert!(stop.1, "a break-even stop is news");
        assert!(state.breakeven);
    }

    /// A step is taken once: the next poll with the same numbers asks for nothing.
    #[test]
    fn a_step_is_never_taken_twice() {
        let mut state = tracked();
        decide(&rule(), &long(), &ladder(), &mut state, market());
        let again = decide(&rule(), &long(), &ladder(), &mut state, market());
        assert!(again.is_empty(), "{again:?}");
    }

    /// Two percent of profit starts the trailing stop at the first step's distance, as a price; five
    /// percent moves it to the second, tighter one. Both start from the market at once: a reached
    /// step is not left waiting for an activation price the exchange would not report back.
    #[test]
    fn the_trailing_steps_follow_the_profit() {
        let mut position = long();
        position.mark = 47_970.0; // +2.5 %
        let mut state = tracked();
        let trailing = trailing_of(&decide(&rule(), &position, &ladder(), &mut state, market()))
            .expect("the first step, taken at once");
        assert_eq!(trailing, 479.7, "a percent of the market");
        // The second step follows the profit the same way.
        position.mark = 49_200.0; // +5.1 %
        let trailing = trailing_of(&decide(&rule(), &position, &ladder(), &mut state, market()))
            .expect("the second step");
        assert_eq!(trailing, 246.0, "half a percent of the market");
        assert_eq!(state.steps, 2);
        // Below the step again, nothing moves back.
        position.mark = 47_000.0;
        assert!(decide(&rule(), &position, &ladder(), &mut state, market()).is_empty());
        assert_eq!(state.steps, 2);
    }

    /// A step marked `atOnce` starts on the next poll even underwater and even after the first take
    /// has already filled and left the ladder, and no break-even fixed stop is written beside it:
    /// the trailing stop is the one exit the ticket asked for.
    #[test]
    fn an_immediate_trailing_step_starts_without_waiting_for_a_take_or_profit() {
        let mut asked = rule();
        asked.breakeven = Some(Breakeven::FirstTake);
        asked.cancel_stop_on_trailing = true;
        asked.trailing = vec![Step {
            at_percent: 0.0,
            distance_percent: 8.0,
            at_take: None,
            at_once: true,
        }];
        assert!(asked.checked().is_ok(), "atOnce needs no profit threshold");
        let mut position = long();
        position.size = 0.008; // 0.004 was taken by the first rung
        position.mark = 44_000.0; // underwater: profit is negative
        let mut state = Tracked {
            size_at_ladder: 0.012,
            rungs: vec![0.004, 0.003, 0.005],
            ..Tracked::default()
        };
        let actions = decide(&asked, &position, &[], &mut state, market());
        let trailing = trailing_of(&actions).expect("the immediate step is taken at once");
        assert_eq!(trailing, 3520.0, "eight percent of the mark");
        assert_eq!(state.steps, 1);
        assert!(
            !actions
                .iter()
                .any(|action| matches!(action.what, What::Stop { .. })),
            "the trailing stop replaces the fixed stop rather than writing break-even: {actions:?}"
        );
        assert!(
            !state.breakeven,
            "break-even is not recorded beside a trailing exit"
        );
        let again = decide(&asked, &position, &[], &mut state, market());
        assert!(
            trailing_of(&again).is_none(),
            "an immediate step is still taken only once: {again:?}"
        );
    }

    /// A trailing distance on a market where the watcher never took a step is not its exit: the
    /// fixed stop stays. The exchange reports only the distance, so the watcher's own steps are
    /// what says the trailing stop is following.
    #[test]
    fn a_trailing_distance_the_watcher_did_not_set_keeps_the_fixed_stop() {
        let mut asked = rule();
        asked.cancel_stop_on_trailing = true;
        asked.breakeven = None;
        let mut position = long();
        position.trailing = 480.0;
        let mut state = tracked();
        let actions = decide(&asked, &position, &[], &mut state, market());
        assert!(
            !actions
                .iter()
                .any(|action| action.what == What::StopCleared),
            "{actions:?}"
        );
        assert!(!state.stop_cleared);
    }

    /// The fixed stop goes only on the poll after the exchange reports the trailing distance the
    /// watcher asked for: a trailing stop the exchange refused never leaves the position with no
    /// stop at all, and the fixed stop stays until the distance comes back on the position.
    #[test]
    fn the_fixed_stop_is_called_off_once_the_trailing_follows() {
        let mut asked = rule();
        asked.cancel_stop_on_trailing = true;
        asked.breakeven = None;
        let mut position = long();
        position.mark = 47_970.0; // the first step is reached
        let mut state = tracked();
        let actions = decide(&asked, &position, &ladder(), &mut state, market());
        let distance = trailing_of(&actions).expect("the first step asks for a trailing stop");
        assert!(!actions.iter().any(|a| a.what == What::StopCleared));
        assert!(!state.stop_cleared, "the exchange has not answered yet");
        // The exchange took the distance and reports it back on the position.
        position.trailing = distance;
        let actions = decide(&asked, &position, &ladder(), &mut state, market());
        assert!(
            actions
                .iter()
                .any(|action| action.what == What::StopCleared),
            "{actions:?}"
        );
        assert!(state.stop_cleared, "a stop is called off once");
        let again = decide(&asked, &position, &[], &mut state, market());
        assert!(!again.iter().any(|a| a.what == What::StopCleared));
        // Nothing follows the price yet, so the position keeps the stop it has.
        let mut state = tracked();
        state.steps = 1;
        let mut unprotected = long();
        unprotected.trailing = 0.0;
        let actions = decide(&asked, &unprotected, &[], &mut state, market());
        assert!(!actions.iter().any(|a| a.what == What::StopCleared));
        assert!(!state.stop_cleared);
        // A rule that does not ask for it leaves the stop where it is.
        let mut state = tracked();
        state.steps = 1;
        position.trailing = 480.0;
        let actions = decide(&rule(), &position, &[], &mut state, market());
        assert!(!actions.iter().any(|a| a.what == What::StopCleared));
    }

    /// A trade whose trailing stop already follows has no stop of its own to move: the break-even a
    /// later take asks for is not the fixed stop coming back.
    #[test]
    fn a_trade_led_by_its_trailing_stop_sets_no_break_even() {
        let mut asked = rule();
        asked.cancel_stop_on_trailing = true;
        asked.breakeven = Some(Breakeven::AtTake(2));
        let mut position = long();
        position.mark = 48_400.0; // +3.4 %
        position.size = 0.005; // the first two rungs are behind it
        position.trailing = 480.0;
        position.stop = 0.0;
        let mut state = tracked();
        state.steps = 1;
        state.stop_cleared = true;
        let actions = decide(&asked, &position, &ladder(), &mut state, market());
        assert!(
            !actions
                .iter()
                .any(|action| matches!(action.what, What::Stop { .. })),
            "{actions:?}"
        );
        assert!(!state.breakeven);
    }

    /// A short mirrors both: the stop goes down to the entry minus the fees, and the steps count
    /// down from the entry.
    #[test]
    fn a_short_moves_the_stop_down_to_its_entry() {
        let mut position = long();
        position.side = Side::Sell;
        position.entry = 47_000.0;
        position.mark = 46_500.0;
        position.stop = 48_400.0;
        position.size = 0.008;
        let mut state = tracked();
        let actions = decide(&rule(), &position, &ladder(), &mut state, market());
        let stop = actions
            .iter()
            .find_map(|action| match action.what {
                What::Stop { price, .. } => Some(price),
                _ => None,
            })
            .expect("a stop");
        assert_eq!(stop, 46_938.9, "47 000 − 0.13 % on the tick");
        assert!(stop < position.stop);
    }

    /// A stop never walks away from profit, and never lands behind the market where it would close
    /// the position on the spot.
    #[test]
    fn a_stop_only_ever_moves_toward_profit() {
        let mut position = long();
        // The stop is already above the break-even price.
        position.stop = 47_000.0;
        position.size = 0.008;
        let mut state = tracked();
        let actions = decide(&rule(), &position, &ladder(), &mut state, market());
        assert!(
            !actions
                .iter()
                .any(|action| matches!(action.what, What::Stop { .. })),
            "{actions:?}"
        );
        // Underwater: the break-even price is behind the market, so nothing is set.
        let mut position = long();
        position.mark = 46_500.0;
        position.size = 0.008;
        let mut state = tracked();
        assert!(
            !decide(&rule(), &position, &ladder(), &mut state, market())
                .iter()
                .any(|action| matches!(action.what, What::Stop { .. }))
        );
    }

    /// The adds are called off at the first take the rule names, once, and only ours.
    #[test]
    fn the_adds_are_called_off_at_the_chosen_take() {
        let mut position = long();
        position.size = 0.008;
        let mut state = tracked();
        let actions = decide(&rule(), &position, &ladder(), &mut state, market());
        let ids = actions
            .iter()
            .find_map(|action| match &action.what {
                What::Cancelled { ids } => Some(ids.clone()),
                _ => None,
            })
            .expect("the adds");
        assert_eq!(ids, vec!["a1".to_owned()], "our add, not the takes");
        assert!(state.adds_cancelled);
        let again = decide(&rule(), &position, &ladder(), &mut state, market());
        assert!(
            !again
                .iter()
                .any(|a| matches!(a.what, What::Cancelled { .. }))
        );
        // At the second take the first fill is not enough.
        let mut rule = rule();
        rule.cancel_adds_at = CancelAt::Tp2;
        let mut state = tracked();
        let actions = decide(&rule, &position, &ladder(), &mut state, market());
        assert!(
            !actions
                .iter()
                .any(|a| matches!(a.what, What::Cancelled { .. }))
        );
        position.size = 0.005; // the second rung filled
        let actions = decide(&rule, &position, &ladder(), &mut state, market());
        assert!(
            actions
                .iter()
                .any(|a| matches!(a.what, What::Cancelled { .. }))
        );
    }

    /// The person's own orders are never touched: an add without the app's name is theirs.
    #[test]
    fn a_manual_add_is_left_alone() {
        let mut position = long();
        position.size = 0.008;
        let mut orders = ladder();
        orders[3].client_id.clear();
        let mut state = tracked();
        let actions = decide(&rule(), &position, &orders, &mut state, market());
        assert!(
            !actions
                .iter()
                .any(|a| matches!(a.what, What::Cancelled { .. }))
        );
        assert!(!state.adds_cancelled);
    }

    /// No position, no decisions; and a rule whose numbers make no sense is refused before it is
    /// kept, so a stop is never sent to a price nobody asked for.
    #[test]
    fn nothing_is_decided_without_a_position_and_a_bad_rule_is_refused() {
        let mut position = long();
        position.size = 0.0;
        let mut state = tracked();
        assert!(decide(&rule(), &position, &ladder(), &mut state, market()).is_empty());
        assert!(rule().checked().is_ok());
        let mut bad = rule();
        bad.cost_percent = 9.0;
        assert!(bad.checked().is_err(), "costs: {bad:?}");
        let mut bad = rule();
        bad.trailing[0].distance_percent = 0.0;
        assert!(bad.checked().is_err(), "trailing: {bad:?}");
        let mut bad = rule();
        bad.symbol = "  ".to_owned();
        assert!(bad.checked().is_err(), "symbol: {bad:?}");
    }
}
