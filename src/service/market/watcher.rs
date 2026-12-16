//! The watcher: the rule this terminal hands to the daemon that keeps a position honest while the
//! window is closed. The rule is what the trade was opened with — the stop, the plan's trailing step
//! and when the adds are called off — and it goes out once, when the plan's chain has answered.
//!
//! Where the daemon listens and the bearer it wants are the person's own choices, and they live in
//! this Mac's settings rather than in a synced record: a terminal on another machine must not push
//! its rules into a watcher that trades somebody else's account.

use crate::service::market::averaging::CancelAt;
use crate::service::market::deal_plan::DealPlan;
use crate::service::net::http::{self, Retry};

/// The address the watcher answers on, e.g. `http://188.245.1.2:8080`.
pub const URL_SETTING: &str = "bybit.watcherUrl";
/// The bearer the watcher wants back.
pub const TOKEN_SETTING: &str = "bybit.watcherToken";

/// What the entry and the exit cost together, in percent of the price: the stop goes this far past
/// the entry so a break-even trade really breaks even. The taker fee on Bybit is 0.055 % a side.
pub const COST_PERCENT: f64 = 0.13;

/// Where to send a rule, or `None` when this Mac has not been told about a watcher. The settings
/// come first; the environment is the way a developer tries a daemon without writing the store.
pub fn endpoint(store: &crate::store::SharedStore) -> Option<(String, String)> {
    let (url, token) = match store.lock() {
        Ok(store) => (
            store.setting::<String>(URL_SETTING),
            store.setting::<String>(TOKEN_SETTING),
        ),
        Err(_) => (None, None),
    };
    let read = |from_setting: Option<String>, from_env: &str| {
        from_setting
            .filter(|value| !value.trim().is_empty())
            .or_else(|| {
                std::env::var(from_env)
                    .ok()
                    .filter(|value| !value.trim().is_empty())
            })
    };
    let url = read(url, "SVECHKA_WATCHER_URL")?;
    let token = read(token, "SVECHKA_WATCHER_TOKEN")?;
    Some((url.trim_end_matches('/').to_owned(), token))
}

/// The rule a plan hands over, as the watcher reads it: the break-even after the first take, the
/// plan's own trailing step (a rung and the distance behind it), when the adds are called off, and
/// the take ladder — an add that fills leaves the takes covering part of the position, and the
/// watcher rebuilds them from these rungs on a market whose ticket is closed.
/// A plan without a trailing stop leaves the watcher's trailing alone, which by its own rule means
/// the exchange keeps whatever it was given.
pub fn rule(
    plan: &DealPlan,
    symbol: &str,
    timeframe_secs: u64,
    cancel_at: CancelAt,
) -> serde_json::Value {
    rule_with(plan, symbol, timeframe_secs, cancel_at, false)
}

/// The rule for a position that is already open: its trailing stop starts on the next watcher poll
/// rather than waiting for a take or a profit target. A position may have taken its first rungs
/// before the person turned trailing on, and there is no take left to wait for.
pub fn rule_for_position(
    plan: &DealPlan,
    symbol: &str,
    timeframe_secs: u64,
    cancel_at: CancelAt,
) -> serde_json::Value {
    rule_with(plan, symbol, timeframe_secs, cancel_at, true)
}

fn rule_with(
    plan: &DealPlan,
    symbol: &str,
    timeframe_secs: u64,
    cancel_at: CancelAt,
    trailing_now: bool,
) -> serde_json::Value {
    let trailing = plan
        .trail
        .as_ref()
        .and_then(|trail| {
            if trailing_now {
                return (trail.distance_percent > 0.0).then(|| {
                    serde_json::json!({
                        "atPercent": 0.0,
                        "distancePercent": trail.distance_percent,
                        "atOnce": true,
                    })
                });
            }
            let percent = plan
                .rungs
                .get(trail.activation_rung)
                .map(|rung| rung.target_percent)?;
            (percent > 0.0 && trail.distance_percent > 0.0).then(|| {
                serde_json::json!({
                    "atPercent": percent,
                    "distancePercent": trail.distance_percent,
                    // The stop is led by the trailing once the rung it was set on has really
                    // filled: a trailing that starts on a profit of its own takes the trade over
                    // before the plan has paid anything.
                    "atTake": trail.activation_rung + 1,
                })
            })
        })
        .map(|step| vec![step])
        .unwrap_or_default();
    let takes: Vec<serde_json::Value> = plan
        .rungs
        .iter()
        .filter(|rung| rung.target_percent > 0.0 && rung.share_percent > 0.0)
        .map(|rung| {
            serde_json::json!({
                "targetPercent": rung.target_percent,
                "sharePercent": rung.share_percent,
            })
        })
        .collect();
    // The first rung reads as the plain word the watcher always understood; a later rung names
    // itself, because the worker counts the sizes the rungs took off the position. `null` is a plan
    // that keeps its stop where it was put.
    let breakeven = match plan.breakeven {
        None => serde_json::Value::Null,
        Some(1) => serde_json::json!("firstTake"),
        Some(rung) => serde_json::json!({ "atTake": rung }),
    };
    // Two exits on one position are one too many: a plan that trails hands the trade to the trailing
    // stop, and the watcher calls the fixed one off once the exchange follows the price.
    let cancels_stop = !trailing.is_empty();
    serde_json::json!({
        "symbol": symbol,
        "timeframeSecs": timeframe_secs,
        "breakeven": breakeven,
        "costPercent": COST_PERCENT,
        "trailing": trailing,
        "cancelStopOnTrailing": cancels_stop,
        "cancelAddsAt": cancel_at.name(),
        "takes": takes,
    })
}

/// Sends the rule to the watcher. The answer is read as JSON: the watcher says why it refused, and
/// that sentence is what the panel shows — "HTTP 400" alone tells a person nothing.
pub fn push(url: &str, token: &str, rule: &serde_json::Value) -> Result<(), String> {
    let address = format!("{url}/rules");
    let body = rule.to_string();
    let header = format!("Bearer {token}");
    let answer = match http::post_json_keeping_refusal(
        &address,
        &[("authorization", header.as_str())],
        &body,
        Retry::Never,
    ) {
        Ok(answer) => answer,
        Err(http::Error::Refused { body, .. }) => return Err(refusal(&body)),
        // A status the shared agent turned into an error before its body was read: the code is what
        // is left, and it still says the rule did not land.
        Err(http::Error::Status(code)) => return Err(format!("the watcher answered {code}")),
        Err(error) => return Err(error.to_string()),
    };
    match serde_json::from_str::<serde_json::Value>(&answer) {
        Ok(value) if value.get("ok").and_then(serde_json::Value::as_bool) == Some(true) => Ok(()),
        Ok(value) => Err(value
            .get("error")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("the watcher refused the rule")
            .to_owned()),
        Err(_) => Ok(()),
    }
}

/// The watcher's own words for a refusal: the body carries `{"error": "..."}`, and a body that does
/// not is shown as it came, cut to something a panel can hold.
fn refusal(body: &str) -> String {
    let said = serde_json::from_str::<serde_json::Value>(body)
        .ok()
        .and_then(|value| {
            value
                .get("error")
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned)
        })
        .unwrap_or_else(|| body.trim().to_owned());
    if said.is_empty() {
        "the watcher refused the rule".to_owned()
    } else {
        said.chars().take(300).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::service::market::deal_plan::{Rung, Trail};

    fn plan(trail: Option<Trail>) -> DealPlan {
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
            ],
            trail,
        }
    }

    /// The rule carries what the plan was opened with: the first take's break-even, the plan's own
    /// trailing step, the take the adds are called off at, and the chart's timeframe.
    #[test]
    fn the_rule_says_what_the_plan_asked_for() {
        let trail = Trail {
            activation_rung: 1,
            distance_percent: 0.8,
        };
        let value = rule(&plan(Some(trail)), "BTCUSDT", 900, CancelAt::Tp2);
        assert_eq!(value["symbol"], "BTCUSDT");
        assert_eq!(value["timeframeSecs"], 900);
        assert_eq!(value["breakeven"], "firstTake");
        assert_eq!(value["costPercent"], COST_PERCENT);
        assert_eq!(value["cancelAddsAt"], "tp2");
        assert_eq!(value["trailing"][0]["atPercent"], 5.0, "the second rung");
        assert_eq!(value["trailing"][0]["distancePercent"], 0.8);
        // A plan that trails hands the trade to the trailing stop: the fixed stop goes with it.
        assert_eq!(value["cancelStopOnTrailing"], true);
        // The ladder goes with the rule: an add can fill while the window is closed.
        assert_eq!(
            value["takes"],
            serde_json::json!([
                { "targetPercent": 2.0, "sharePercent": 34.0 },
                { "targetPercent": 5.0, "sharePercent": 33.0 },
            ])
        );
    }

    /// A plan without a trailing stop says nothing about trailing: an empty list leaves the
    /// exchange's own setting alone instead of clearing it.
    #[test]
    fn a_plan_without_a_trailing_stop_leaves_it_alone() {
        let value = rule(&plan(None), "BTCUSDT", 60, CancelAt::Tp1);
        assert_eq!(value["trailing"], serde_json::json!([]));
        assert_eq!(value["cancelAddsAt"], "tp1");
        // Nothing trails, so nothing takes the fixed stop away.
        assert_eq!(value["cancelStopOnTrailing"], false);
        // A trailing rung that takes nothing off is not a step either.
        let trail = Trail {
            activation_rung: 9,
            distance_percent: 1.0,
        };
        assert_eq!(
            rule(&plan(Some(trail)), "BTCUSDT", 60, CancelAt::Tp1)["trailing"],
            serde_json::json!([])
        );
    }

    /// An open position's rule starts trailing at once, with no take to wait for: even rungs that
    /// are already gone cannot hold it back.
    #[test]
    fn an_open_position_rule_starts_trailing_at_once() {
        let trail = Trail {
            activation_rung: 2,
            distance_percent: 8.0,
        };
        let value = rule_for_position(&plan(Some(trail)), "BTCUSDT", 14_400, CancelAt::Tp1);
        assert_eq!(
            value["trailing"],
            serde_json::json!([
                { "atPercent": 0.0, "distancePercent": 8.0, "atOnce": true }
            ])
        );
        assert_eq!(value["cancelStopOnTrailing"], true);
        // No trailing asked for is still no trailing, never an empty immediate step.
        let value = rule_for_position(&plan(None), "BTCUSDT", 14_400, CancelAt::Tp1);
        assert_eq!(value["trailing"], serde_json::json!([]));
        assert_eq!(value["cancelStopOnTrailing"], false);
    }

    /// The template's own break-even switch reaches the watcher: off is "no break-even at all", and
    /// later rungs name themselves so the worker counts the takes that paid for the trade.
    #[test]
    fn the_break_even_switch_reaches_the_rule() {
        let mut off = plan(None);
        off.breakeven = None;
        assert_eq!(rule(&off, "BTCUSDT", 60, CancelAt::Tp1)["breakeven"], serde_json::Value::Null);
        let mut third = plan(None);
        third.breakeven = Some(3);
        assert_eq!(
            rule(&third, "BTCUSDT", 60, CancelAt::Tp1)["breakeven"]["atTake"],
            3
        );
    }
}
