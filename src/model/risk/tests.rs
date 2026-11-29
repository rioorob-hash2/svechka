//! The cases of the bot's `tests/test_calc.py`, on the same numbers. Both work in decimal, so the
//! assertions compare values exactly; the bot's `pytest.approx` masked that its `Decimal` numbers
//! are already exact.

use super::*;
use rust_decimal::Decimal;

fn dec(text: &str) -> Decimal {
    text.parse().expect("a decimal literal")
}

/// Eight decimals, rounded the way Python's `:.8f` rounds (the formatter alone would cut).
fn fixed8(value: Decimal) -> String {
    format!(
        "{:.8}",
        value.round_dp_with_strategy(8, rust_decimal::RoundingStrategy::MidpointNearestEven)
    )
}

/// The bot's `_base`: a futures trade of $1000 at 1% risk, 100 → 95, 10x.
fn base() -> TradeInput {
    TradeInput {
        deposit: dec("1000"),
        risk_pct: dec("1"),
        entry: dec("100"),
        stop: dec("95"),
        leverage: 10,
        instrument: Instrument::Futures,
        ..TradeInput::default()
    }
}

// ─────────────────────────── parsing ───────────────────────────

#[test]
fn a_number_may_be_written_with_a_dot_or_a_comma() {
    assert_eq!(parse_decimal("12.5"), Ok(dec("12.5")));
    assert_eq!(parse_decimal("12,5"), Ok(dec("12.5")));
    assert_eq!(parse_decimal("  1 2.5 "), Ok(dec("12.5")));
    assert_eq!(parse_decimal("-3"), Ok(dec("-3")));
}

#[test]
fn anything_but_a_plain_number_is_refused() {
    for text in ["abc", "", ".5", "1.", "1e5", "+1", "1,2,3", "1.2.3"] {
        assert_eq!(parse_decimal(text), Err(RiskError::NotANumber), "{text:?}");
    }
}

#[test]
fn an_integer_reads_whole_numbers_only() {
    assert_eq!(parse_int("10"), Ok(10));
    assert_eq!(parse_int("10.0"), Ok(10));
    assert_eq!(parse_int("10.5"), Err(RiskError::NotAnInteger));
    assert_eq!(parse_int("abc"), Err(RiskError::NotANumber));
}

// ─────────────────────────── spot and futures ───────────────────────────

#[test]
fn the_spot_example_from_the_spec() {
    // Deposit 800 at 1% risk is $8. Entry 100, stop 95 is 5%: 8 / 5 * 100 = $160.
    let result = calculate_trade(&TradeInput {
        deposit: dec("800"),
        risk_pct: dec("1"),
        entry: dec("100"),
        stop: dec("95"),
        leverage: 1,
        instrument: Instrument::Spot,
        ..TradeInput::default()
    })
    .expect("a valid spot trade");
    assert_eq!(result.direction, Direction::Long);
    assert_eq!(result.max_loss_usd, dec("8"));
    assert_eq!(result.stop_distance_pct, dec("5"));
    assert_eq!(result.position_size_usd, dec("160"));
    assert_eq!(result.position_size_coins, dec("1.6"));
    assert_eq!(result.margin_required, dec("160"));
}

#[test]
fn the_futures_example_from_the_spec() {
    // Deposit 800 at 1.5% risk is $12. Entry 60000, stop 58200 is 3%: 12 / 3 * 100 = $400,
    // and 10x leaves $40 of margin.
    let result = calculate_trade(&TradeInput {
        deposit: dec("800"),
        risk_pct: dec("1.5"),
        entry: dec("60000"),
        stop: dec("58200"),
        leverage: 10,
        instrument: Instrument::Futures,
        ..TradeInput::default()
    })
    .expect("a valid futures trade");
    assert_eq!(result.direction, Direction::Long);
    assert_eq!(result.max_loss_usd, dec("12"));
    assert_eq!(result.stop_distance_pct, dec("3"));
    assert_eq!(result.position_size_usd, dec("400"));
    assert_eq!(result.margin_required, dec("40"));
}

#[test]
fn the_leverage_changes_the_margin_and_not_the_risk() {
    let at_10 = calculate_trade(&TradeInput {
        leverage: 10,
        ..base()
    })
    .expect("10x");
    let at_20 = calculate_trade(&TradeInput {
        leverage: 20,
        ..base()
    })
    .expect("20x");
    assert_eq!(at_10.max_loss_usd, dec("10"));
    assert_eq!(at_20.max_loss_usd, dec("10"));
    assert_eq!(at_10.position_size_usd, dec("200"));
    assert_eq!(at_20.position_size_usd, dec("200"));
    assert_eq!(at_10.margin_required, dec("20"));
    assert_eq!(at_20.margin_required, dec("10"));
}

#[test]
fn a_short_is_read_from_the_stop_above_the_entry() {
    let result = calculate_trade(&TradeInput {
        deposit: dec("1000"),
        risk_pct: dec("2"),
        entry: dec("100"),
        stop: dec("105"),
        leverage: 20,
        instrument: Instrument::Futures,
        ..TradeInput::default()
    })
    .expect("a valid short");
    assert_eq!(result.direction, Direction::Short);
    assert_eq!(result.max_loss_usd, dec("20"));
    assert_eq!(result.position_size_usd, dec("400"));
    assert_eq!(result.margin_required, dec("20"));
}

// ─────────────────────────── refusals ───────────────────────────

#[test]
fn an_entry_equal_to_the_stop_is_refused() {
    assert_eq!(
        calculate_trade(&TradeInput {
            entry: dec("100"),
            stop: dec("100"),
            ..base()
        }),
        Err(RiskError::EntryEqualsStop)
    );
}

#[test]
fn a_stop_closer_than_a_hundredth_of_a_percent_is_refused() {
    assert_eq!(
        calculate_trade(&TradeInput {
            stop: dec("100.001"),
            ..base()
        }),
        Err(RiskError::StopTooClose)
    );
}

#[test]
fn a_leverage_outside_one_to_a_hundred_and_twenty_five_is_refused() {
    for leverage in [0, 126] {
        assert_eq!(
            calculate_trade(&TradeInput { leverage, ..base() }),
            Err(RiskError::LeverageOutOfRange),
            "{leverage}x"
        );
    }
}

#[test]
fn every_bot_validation_keeps_its_rule() {
    let cases = [
        (
            TradeInput {
                deposit: dec("0"),
                ..base()
            },
            RiskError::DepositNotPositive,
        ),
        (
            TradeInput {
                risk_pct: dec("0"),
                ..base()
            },
            RiskError::RiskOutOfRange,
        ),
        (
            TradeInput {
                risk_pct: dec("-1"),
                ..base()
            },
            RiskError::RiskOutOfRange,
        ),
        (
            TradeInput {
                risk_pct: dec("100.1"),
                ..base()
            },
            RiskError::RiskOutOfRange,
        ),
        (
            TradeInput {
                entry: dec("0"),
                ..base()
            },
            RiskError::PriceNotPositive,
        ),
        (
            TradeInput {
                entry: dec("-1"),
                ..base()
            },
            RiskError::PriceNotPositive,
        ),
        (
            TradeInput {
                stop: dec("0"),
                ..base()
            },
            RiskError::PriceNotPositive,
        ),
        (
            TradeInput {
                stop: dec("-1"),
                ..base()
            },
            RiskError::PriceNotPositive,
        ),
        (
            TradeInput {
                instrument: Instrument::Spot,
                leverage: 0,
                ..base()
            },
            RiskError::LeverageOutOfRange,
        ),
        (
            TradeInput {
                deposit: Decimal::MAX,
                risk_pct: dec("100"),
                ..base()
            },
            RiskError::OutOfRange,
        ),
        (
            TradeInput {
                mmr_pct: dec("100"),
                ..base()
            },
            RiskError::MmrOutOfRange,
        ),
        (
            TradeInput {
                mmr_pct: dec("-0.1"),
                ..base()
            },
            RiskError::MmrOutOfRange,
        ),
    ];
    for (input, expected) in cases {
        assert_eq!(calculate_trade(&input), Err(expected), "{input:?}");
    }
}

// ─────────────────────────── liquidation ───────────────────────────

#[test]
fn the_long_liquidation_price_follows_the_bot_formula() {
    // LONG 10x: 100 * (1 - 1/10 + 0.5%) = 90.5.
    let result = calculate_trade(&TradeInput {
        deposit: dec("800"),
        risk_pct: dec("1.5"),
        entry: dec("100"),
        stop: dec("95"),
        leverage: 10,
        instrument: Instrument::Futures,
        ..TradeInput::default()
    })
    .expect("a valid trade");
    assert_eq!(result.liq_price, Some(dec("90.5")));
    assert_eq!(result.liq_distance_pct, Some(dec("9.5")));
    assert!(!result.stop_beyond_liq);
}

#[test]
fn the_short_liquidation_price_follows_the_bot_formula() {
    // SHORT 20x: 100 * (1 + 1/20 - 0.5%) = 104.5.
    let result = calculate_trade(&TradeInput {
        deposit: dec("1000"),
        risk_pct: dec("2"),
        entry: dec("100"),
        stop: dec("103"),
        leverage: 20,
        instrument: Instrument::Futures,
        ..TradeInput::default()
    })
    .expect("a valid short");
    assert_eq!(result.direction, Direction::Short);
    assert_eq!(result.liq_price, Some(dec("104.5")));
    assert_eq!(result.liq_distance_pct, Some(dec("4.5")));
    assert!(!result.stop_beyond_liq);
}

#[test]
fn a_long_stop_below_the_liquidation_price_is_reported() {
    let result = calculate_trade(&TradeInput {
        deposit: dec("800"),
        risk_pct: dec("3"),
        entry: dec("100"),
        stop: dec("80"),
        leverage: 10,
        instrument: Instrument::Futures,
        ..TradeInput::default()
    })
    .expect("a valid trade");
    assert_eq!(result.liq_price, Some(dec("90.5")));
    assert!(result.stop <= result.liq_price.expect("a liquidation"));
    assert!(result.stop_beyond_liq);
}

#[test]
fn a_short_stop_above_the_liquidation_price_is_reported() {
    let result = calculate_trade(&TradeInput {
        deposit: dec("1000"),
        risk_pct: dec("2"),
        entry: dec("100"),
        stop: dec("110"),
        leverage: 20,
        instrument: Instrument::Futures,
        ..TradeInput::default()
    })
    .expect("a valid short");
    assert_eq!(result.liq_price, Some(dec("104.5")));
    assert!(result.stop >= result.liq_price.expect("a liquidation"));
    assert!(result.stop_beyond_liq);
}

#[test]
fn spot_has_no_liquidation() {
    let result = calculate_trade(&TradeInput {
        deposit: dec("800"),
        risk_pct: dec("1"),
        entry: dec("100"),
        stop: dec("95"),
        instrument: Instrument::Spot,
        ..TradeInput::default()
    })
    .expect("a valid spot trade");
    assert_eq!(result.liq_price, None);
    assert_eq!(result.liq_distance_pct, None);
    assert!(!result.stop_beyond_liq);
}

#[test]
fn a_bigger_leverage_puts_the_liquidation_price_closer_to_the_entry() {
    let distances: Vec<Decimal> = [2u32, 10, 50]
        .into_iter()
        .map(|leverage| {
            let liq =
                estimate_liquidation_price(dec("100"), leverage, Direction::Long, DEFAULT_MMR_PCT)
                    .expect("an estimate");
            (dec("100") - liq).abs()
        })
        .collect();
    assert!(distances[0] > distances[1] && distances[1] > distances[2]);
}

#[test]
fn a_bigger_maintenance_rate_moves_the_liquidation_price_further_away() {
    // LONG 10x with no rate is 90; with 2% the exchange keeps more, so 92.
    let no_rate = estimate_liquidation_price(dec("100"), 10, Direction::Long, Decimal::ZERO)
        .expect("an estimate");
    let two_percent =
        estimate_liquidation_price(dec("100"), 10, Direction::Long, dec("2")).expect("an estimate");
    assert_eq!(no_rate, dec("90"));
    assert_eq!(two_percent, dec("92"));
    assert_eq!(DEFAULT_MMR_PCT, dec("0.5"));
}

#[test]
fn the_liquidation_estimate_refuses_a_price_of_zero() {
    assert_eq!(
        estimate_liquidation_price(Decimal::ZERO, 10, Direction::Long, DEFAULT_MMR_PCT),
        Err(RiskError::PriceNotPositive)
    );
    assert_eq!(
        estimate_liquidation_price(dec("100"), 0, Direction::Long, DEFAULT_MMR_PCT),
        Err(RiskError::LeverageOutOfRange)
    );
}

#[test]
fn a_stop_exactly_on_the_liquidation_price_is_behind_it() {
    // The exchange liquidates at the price, so a stop that only fires there fires too late.
    let result = calculate_trade(&TradeInput {
        deposit: dec("800"),
        risk_pct: dec("1"),
        entry: dec("100"),
        stop: dec("90.5"),
        leverage: 10,
        instrument: Instrument::Futures,
        ..TradeInput::default()
    })
    .expect("a valid trade");
    assert_eq!(result.stop, result.liq_price.expect("a liquidation"));
    assert!(result.stop_beyond_liq);
}

// ─────────────────────────── take-profits ───────────────────────────

#[test]
fn a_longs_take_profits_give_their_pnl_and_rr() {
    let result = calculate_trade(&TradeInput {
        tps: vec![dec("110"), dec("120")],
        ..base()
    })
    .expect("a valid trade with two take-profits");
    assert_eq!(result.direction, Direction::Long);
    assert_eq!(result.tps.len(), 2);
    let first = result.tps[0];
    let second = result.tps[1];
    assert_eq!(first.price, dec("110"));
    assert_eq!(first.pnl_pct, dec("10"));
    // $200 of position over 2 coins is a 10% move: $20, which is 2R of the $10 risk.
    assert_eq!(first.pnl_usd, dec("20"));
    assert_eq!(first.rr, dec("2"));
    assert_eq!(second.price, dec("120"));
    assert_eq!(second.pnl_usd, dec("40"));
    assert_eq!(second.pnl_pct, dec("20"));
    assert_eq!(second.rr, dec("4"));
}

#[test]
fn a_shorts_take_profit_is_counted_below_the_entry() {
    let result = calculate_trade(&TradeInput {
        entry: dec("100"),
        stop: dec("105"),
        tps: vec![dec("90")],
        ..base()
    })
    .expect("a valid short");
    assert_eq!(result.direction, Direction::Short);
    assert_eq!(result.tps[0].price, dec("90"));
    assert_eq!(result.tps[0].pnl_usd, dec("20"));
    assert_eq!(result.tps[0].rr, dec("2"));
}

#[test]
fn a_trade_without_take_profits_has_none() {
    assert!(base_result().tps.is_empty());
}

#[test]
fn a_take_profit_on_the_wrong_side_is_refused() {
    assert_eq!(
        calculate_trade(&TradeInput {
            tps: vec![dec("90")],
            ..base()
        }),
        Err(RiskError::TakeProfitWrongSide),
        "a long's take-profit below the entry"
    );
    assert_eq!(
        calculate_trade(&TradeInput {
            stop: dec("105"),
            tps: vec![dec("110")],
            ..base()
        }),
        Err(RiskError::TakeProfitWrongSide),
        "a short's take-profit above the entry"
    );
}

#[test]
fn a_take_profit_equal_to_the_entry_is_refused() {
    assert_eq!(
        calculate_trade(&TradeInput {
            tps: vec![dec("100")],
            ..base()
        }),
        Err(RiskError::TakeProfitEqualsEntry)
    );
}

#[test]
fn a_take_profit_of_zero_or_below_is_refused() {
    for price in [dec("0"), dec("-10")] {
        assert_eq!(
            calculate_trade(&TradeInput {
                tps: vec![price],
                ..base()
            }),
            Err(RiskError::TakeProfitNotPositive),
            "{price}"
        );
    }
}

fn base_result() -> TradeResult {
    calculate_trade(&base()).expect("the base trade")
}

/// The five cases the bot was run on for the migration report, with its own numbers. A quotient
/// that never terminates is compared at eight decimals, the precision the coins are shown with;
/// `rust_decimal` holds 28 decimal places where Python's context holds 28 significant digits, so
/// the digits past that are theirs alone.
#[test]
fn the_report_cases_agree_with_the_bot() {
    let spot = calculate_trade(&TradeInput {
        deposit: dec("800"),
        risk_pct: dec("1"),
        entry: dec("100"),
        stop: dec("95"),
        leverage: 1,
        instrument: Instrument::Spot,
        ..TradeInput::default()
    })
    .expect("the spot case");
    assert_eq!(spot.direction, Direction::Long);
    assert_eq!(spot.max_loss_usd, dec("8"));
    assert_eq!(spot.stop_distance_pct, dec("5.00"));
    assert_eq!(spot.position_size_usd, dec("160.0"));
    assert_eq!(spot.position_size_coins, dec("1.6"));
    assert_eq!(spot.margin_required, dec("160.0"));
    assert_eq!(spot.liq_price, None);

    let futures = calculate_trade(&TradeInput {
        deposit: dec("800"),
        risk_pct: dec("1.5"),
        entry: dec("60000"),
        stop: dec("58200"),
        leverage: 10,
        instrument: Instrument::Futures,
        ..TradeInput::default()
    })
    .expect("the futures case");
    assert_eq!(futures.max_loss_usd, dec("12.0"));
    assert_eq!(futures.stop_distance_pct, dec("3.00"));
    assert_eq!(futures.position_size_usd, dec("400"));
    assert_eq!(futures.margin_required, dec("40"));
    assert_eq!(futures.liq_price, Some(dec("54300.000")));
    assert_eq!(futures.liq_distance_pct, Some(dec("9.500")));
    assert_eq!(fixed8(futures.position_size_coins), "0.00666667");

    let short = calculate_trade(&TradeInput {
        deposit: dec("1000"),
        risk_pct: dec("2"),
        entry: dec("100"),
        stop: dec("103"),
        leverage: 20,
        instrument: Instrument::Futures,
        tps: vec![dec("90")],
        ..TradeInput::default()
    })
    .expect("the short case");
    assert_eq!(short.max_loss_usd, dec("20"));
    assert_eq!(short.stop_distance_pct, dec("3.00"));
    assert_eq!(fixed8(short.position_size_usd), "666.66666667");
    assert_eq!(fixed8(short.position_size_coins), "6.66666667");
    assert_eq!(fixed8(short.margin_required), "33.33333333");
    assert_eq!(short.liq_price, Some(dec("104.500")));
    assert_eq!(short.liq_distance_pct, Some(dec("4.500")));
    assert_eq!(short.tps[0].pnl_pct, dec("10.0"));
    assert_eq!(fixed8(short.tps[0].pnl_usd), "66.66666667");
    assert_eq!(fixed8(short.tps[0].rr), "3.33333333");

    let beyond = calculate_trade(&TradeInput {
        deposit: dec("800"),
        risk_pct: dec("3"),
        entry: dec("100"),
        stop: dec("80"),
        leverage: 10,
        instrument: Instrument::Futures,
        tps: vec![dec("120"), dec("150")],
        ..TradeInput::default()
    })
    .expect("the stop-beyond-liquidation case");
    assert_eq!(beyond.max_loss_usd, dec("24"));
    assert_eq!(beyond.stop_distance_pct, dec("20.0"));
    assert_eq!(beyond.position_size_usd, dec("120.0"));
    assert_eq!(beyond.position_size_coins, dec("1.2"));
    assert_eq!(beyond.margin_required, dec("12.0"));
    assert_eq!(beyond.liq_price, Some(dec("90.500")));
    assert_eq!(beyond.liq_distance_pct, Some(dec("9.500")));
    assert!(beyond.stop_beyond_liq);
    assert_eq!(beyond.tps[0].pnl_usd, dec("24.0"));
    assert_eq!(beyond.tps[0].rr, dec("1.0"));
    assert_eq!(beyond.tps[1].pnl_usd, dec("60.0"));
    assert_eq!(beyond.tps[1].rr, dec("2.5"));

    let three = calculate_trade(&TradeInput {
        tps: vec![dec("110"), dec("120"), dec("130")],
        ..base()
    })
    .expect("the three take-profits case");
    assert_eq!(three.tps.len(), 3);
    assert_eq!(three.tps[0].pnl_usd, dec("20"));
    assert_eq!(three.tps[0].rr, dec("2"));
    assert_eq!(three.tps[1].pnl_usd, dec("40"));
    assert_eq!(three.tps[1].rr, dec("4"));
    assert_eq!(three.tps[2].pnl_usd, dec("60"));
    assert_eq!(three.tps[2].rr, dec("6"));
}
