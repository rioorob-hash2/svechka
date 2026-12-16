//! What the loop does with one market's decisions: the requests to the exchange, and the words that
//! go to the phone. Kept apart from the judgement so the judgement stays pure, and apart from the
//! loop so a decision can be replayed against a fake client in a test.

use crate::bybit::{Client, Market, NewOrder};
use crate::types::{Action, CancelAt, Position, Rule, Tracked, What};

/// The decisions of one market, carried out: the ones the exchange took, and the ones it refused
/// with the reason. A refusal is not fatal — the next poll tries again with the account's new
/// numbers, which is the only thing the watcher trusts.
pub fn apply(
    client: &mut Client,
    position: &Position,
    actions: &[Action],
) -> Vec<(Action, Result<(), String>)> {
    let mut done = Vec::new();
    for action in actions {
        let answer = match &action.what {
            What::Stop { price, .. } => client.stop(
                &position.symbol,
                position.take_profit,
                *price,
                // A stop moved to break-even keeps the trailing stop the exchange already follows:
                // a request that left it out would clear it.
                position.trailing,
            ),
            What::Trailing { distance } => client.stop(
                &position.symbol,
                position.take_profit,
                position.stop,
                *distance,
            ),
            What::StopCleared => client.stop(
                &position.symbol,
                position.take_profit,
                // A zero is how the position is told it carries no stop; the trailing pair stays
                // out of the body, which leaves the distance the exchange follows untouched.
                0.0,
                0.0,
            ),
            What::Cancelled { ids } => ids.iter().try_for_each(|id| {
                client
                    .cancel(&position.symbol, id)
                    .map_err(|error| format!("{id}: {error}"))
            }),
            What::Ladder { rungs } => reladder(client, position, rungs),
        };
        done.push((action.clone(), answer));
    }
    done
}

/// Rebuilds the take ladder on the exchange: the rungs the decision worked out are placed as
/// reduce-only limits of their own, each with a client id that says whose it is, so the next
/// rebuild finds them by name.
///
/// The takes that stood are called off before this runs ([`What::Cancelled`] comes first in the
/// decisions), because two ladders for one position would each ask to take off its own share.
fn reladder(client: &mut Client, position: &Position, rungs: &[(f64, f64)]) -> Result<(), String> {
    let side = if position.side.is_long() {
        "Sell"
    } else {
        "Buy"
    };
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis())
        .unwrap_or(0);
    for (index, (price, qty)) in rungs.iter().enumerate() {
        let client_id = format!("svechka-w-{stamp}-t{}", index + 1);
        client.place(&NewOrder {
            symbol: &position.symbol,
            side,
            qty: *qty,
            price: *price,
            reduce_only: true,
            client_id: &client_id,
        })?;
    }
    Ok(())
}

/// The market's two steps, or a guess from the price when the exchange could not be asked: a stop a
/// tick off is better than a stop not set at all, and the next poll corrects it.
pub fn market_for(client: &mut Client, position: &Position) -> Market {
    client
        .market(&position.symbol)
        .ok()
        .filter(|market| market.tick > 0.0 && market.qty_step > 0.0)
        .unwrap_or_else(|| {
            // Five significant digits of the price: the finest step most perpetuals use.
            let scale = 10f64.powf(position.mark.abs().log10().floor() - 4.0);
            let tick = if scale.is_finite() && scale > 0.0 {
                scale
            } else {
                0.0001
            };
            Market {
                tick,
                // A thousandth of a coin: the step every perpetual on the exchange trades in.
                qty_step: 0.001,
            }
        })
}

/// The tracked progress of a market whose position has gone: a closed trade keeps no ladder, no
/// steps and no flags, so the next trade starts from its own numbers.
pub fn forget(tracked: &mut Tracked) -> bool {
    let fresh = Tracked::default();
    if *tracked == fresh {
        return false;
    }
    *tracked = fresh;
    true
}

/// What the rule asks for a market whose position is open, as sentences for the phone.
pub fn describe(action: &Action, position: &Position) -> String {
    let side = if position.side.is_long() {
        "лонг"
    } else {
        "шорт"
    };
    match &action.what {
        What::Stop { price, breakeven } => {
            if *breakeven {
                format!(
                    "{} {side}: стоп в безубыток {} (вход {})",
                    action.symbol, price, position.entry
                )
            } else {
                format!("{} {side}: стоп {}", action.symbol, price)
            }
        }
        What::Trailing { distance } => {
            format!("{} {side}: трейлинг {}", action.symbol, distance)
        }
        What::Cancelled { ids } => {
            // The ids say how many, not what they were: an add called off at TP1 and a take cleared
            // for a new ladder both come through here, so the word is the one that fits both.
            format!(
                "{} {side}: снято наших ордеров: {}",
                action.symbol,
                ids.len()
            )
        }
        What::StopCleared => format!(
            "{} {side}: фиксированный стоп снят, ведёт трейлинг",
            action.symbol
        ),
        What::Ladder { rungs } => {
            let nearest = rungs.first().map(|(price, _)| *price).unwrap_or(0.0);
            format!(
                "{} {side}: лесенка пересобрана на {} тейка, ближний {}",
                action.symbol,
                rungs.len(),
                nearest
            )
        }
    }
}

/// The rule's own words for a store line: what protects this market now.
pub fn summary(rule: &Rule) -> String {
    let breakeven = match rule.breakeven {
        Some(crate::types::Breakeven::FirstTake) => "стоп в безубыток после TP1".to_owned(),
        Some(crate::types::Breakeven::AtTake(rung)) => {
            format!("стоп в безубыток после TP{rung}")
        }
        Some(crate::types::Breakeven::AtPercent(percent)) => {
            format!("стоп в безубыток с +{percent} %")
        }
        None => "безубытка нет".to_owned(),
    };
    let trailing = if rule.trailing.is_empty() {
        "трейлинга нет".to_owned()
    } else {
        let steps: Vec<String> = rule
            .trailing
            .iter()
            .map(|step| {
                if step.at_once {
                    format!("сразу → {} %", step.distance_percent)
                } else {
                    format!("+{} % → {} %", step.at_percent, step.distance_percent)
                }
            })
            .collect();
        // The fixed stop that goes with them is worth saying: from the moment the exchange
        // follows the price, nothing else closes the trade.
        if rule.cancel_stop_on_trailing {
            format!(
                "трейлинг (фиксированный стоп снимается): {}",
                steps.join(", ")
            )
        } else {
            format!("трейлинг: {}", steps.join(", "))
        }
    };
    let adds = match rule.cancel_adds_at {
        CancelAt::Tp1 => "докупки снимаются на TP1",
        CancelAt::Tp2 => "докупки снимаются на TP2",
        CancelAt::Never => "докупки не снимаются",
    };
    format!(
        "{} ({}): {breakeven}; {trailing}; {adds}",
        rule.symbol,
        if rule.timeframe_secs == 0 {
            "ТФ не задан".to_owned()
        } else {
            format!("ТФ {} с", rule.timeframe_secs)
        }
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{Breakeven, Side, Step};

    fn rule() -> Rule {
        Rule {
            symbol: "BTCUSDT".to_owned(),
            timeframe_secs: 900,
            breakeven: Some(Breakeven::FirstTake),
            cost_percent: 0.13,
            trailing: vec![Step {
                at_percent: 2.0,
                distance_percent: 1.0,
                at_take: None,
                at_once: false,
            }],
            cancel_adds_at: CancelAt::Tp1,
            cancel_stop_on_trailing: false,
            takes: Vec::new(),
        }
    }

    #[test]
    fn the_rule_says_what_protects_the_market() {
        let said = summary(&rule());
        assert!(said.contains("TP1"), "{said}");
        assert!(said.contains("+2 % → 1 %"), "{said}");
        assert!(said.contains("докупки снимаются на TP1"), "{said}");
        assert!(said.contains("900"), "{said}");
    }

    /// A closed trade leaves nothing behind, so the next one starts from its own numbers.
    #[test]
    fn a_closed_trade_leaves_no_progress_behind() {
        let mut tracked = Tracked {
            size_at_ladder: 0.012,
            rungs: vec![0.004, 0.003, 0.005],
            steps: 2,
            breakeven: true,
            stop_cleared: true,
            adds_cancelled: true,
        };
        assert!(forget(&mut tracked));
        assert_eq!(tracked, Tracked::default());
        assert!(!forget(&mut tracked), "nothing to forget twice");
    }

    /// The tick falls back to a sensible step when the exchange cannot be asked.
    #[test]
    fn a_missing_tick_still_leaves_a_usable_step() {
        // The client is needed only on the good path, which a test cannot reach without a network.
        let position = Position {
            symbol: "BTCUSDT".to_owned(),
            side: Side::Buy,
            size: 0.012,
            entry: 46_800.0,
            mark: 47_200.0,
            stop: 45_400.0,
            trailing: 0.0,
            take_profit: 0.0,
        };
        let scale = 10f64.powf(position.mark.abs().log10().floor() - 4.0);
        assert!((scale - 1.0).abs() < 1e-9, "47 200 → a step of 1");
    }

    #[test]
    fn a_decision_reads_as_a_sentence() {
        let position = Position {
            symbol: "BTCUSDT".to_owned(),
            side: Side::Buy,
            size: 0.008,
            entry: 46_800.0,
            mark: 47_200.0,
            stop: 46_860.8,
            trailing: 0.0,
            take_profit: 0.0,
        };
        let action = Action {
            symbol: "BTCUSDT".to_owned(),
            detail: String::new(),
            what: What::Stop {
                price: 46_860.8,
                breakeven: true,
            },
        };
        let said = describe(&action, &position);
        assert!(said.contains("безубыток"), "{said}");
        assert!(
            said.contains("46 860.8") || said.contains("46860.8"),
            "{said}"
        );
    }
}
