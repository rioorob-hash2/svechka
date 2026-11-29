use super::*;
use crate::model::risk::DEFAULT_MMR_PCT;
use crate::store::Store;
use std::sync::{Arc, Mutex};

fn tab() -> RiskTab {
    let store: SharedStore = Arc::new(Mutex::new(Store::open_in_memory().expect("a store")));
    let mut tab = RiskTab::new(1, store, ChartLink::default());
    tab.entry = "100".to_owned();
    tab.stop = "95".to_owned();
    tab
}

#[test]
fn the_defaults_calculate_the_bots_base_case() {
    let tab = tab();
    let result = tab.calculate().expect("a valid trade");
    assert_eq!(result.direction, Direction::Long);
    assert_eq!(result.max_loss_usd, "10".parse().unwrap());
    assert_eq!(result.position_size_usd, "200".parse().unwrap());
    assert_eq!(result.margin_required, "20".parse().unwrap());
}

#[test]
fn spot_ignores_the_leverage_field_entirely() {
    let mut tab = tab();
    tab.instrument = Instrument::Spot;
    tab.leverage = "not a number".to_owned();
    let result = tab.calculate().expect("a valid spot trade");
    assert_eq!(result.leverage, 1);
    assert_eq!(result.margin_required, result.position_size_usd);
    assert_eq!(result.liq_price, None);
}

#[test]
fn an_empty_risk_percentage_is_not_an_error_while_the_form_is_empty() {
    let mut tab = tab();
    tab.risk_pct.clear();
    assert!(tab.is_incomplete(), "an empty risk still asks for a value");
}

#[test]
fn an_empty_take_profit_field_is_not_a_take_profit() {
    let mut tab = tab();
    tab.tps = ["110".to_owned(), "  ".to_owned(), String::new()];
    let result = tab.calculate().expect("one take-profit");
    assert_eq!(result.tps.len(), 1);
    assert_eq!(result.tps[0].price, "110".parse().unwrap());
}

#[test]
fn every_refusal_has_its_own_message() {
    let mut messages = Vec::new();
    for error in [
        RiskError::NotANumber,
        RiskError::NotAnInteger,
        RiskError::DepositNotPositive,
        RiskError::RiskOutOfRange,
        RiskError::PriceNotPositive,
        RiskError::EntryEqualsStop,
        RiskError::LeverageOutOfRange,
        RiskError::MmrOutOfRange,
        RiskError::StopTooClose,
        RiskError::TakeProfitNotPositive,
        RiskError::TakeProfitEqualsEntry,
        RiskError::TakeProfitWrongSide,
        RiskError::OutOfRange,
    ] {
        let message = message(error);
        assert!(!message.is_empty(), "{error:?}");
        messages.push(message);
    }
    messages.sort_unstable();
    messages.dedup();
    assert_eq!(messages.len(), 13, "one message per rule");
}

#[test]
fn the_quick_buttons_are_the_bots_risk_percentages() {
    assert_eq!(
        RiskPreset::ALL.map(|(preset, _)| preset.value()),
        ["0.5", "1", "2", "5"]
    );
    for (_, label) in RiskPreset::ALL {
        assert!(!label.is_empty());
    }
    for preset in RiskPreset::ALL.map(|(preset, _)| preset) {
        assert!(risk::parse_decimal(preset.value()).is_ok());
    }
    assert_eq!(
        RiskPreset::of("0.5".parse().unwrap()),
        Some(RiskPreset::Half)
    );
    assert_eq!(RiskPreset::of("1".parse().unwrap()), Some(RiskPreset::One));
    assert_eq!(RiskPreset::of("1.5".parse().unwrap()), None);
}

#[test]
fn a_chart_price_loses_its_trailing_zeros_and_never_uses_an_exponent() {
    assert_eq!(number_text(64_303.3), "64303.3");
    assert_eq!(number_text(100.0), "100");
    assert_eq!(number_text(0.000_000_123_4), "0.0000001234");
    assert_eq!(number_text(0.5), "0.5");
}

#[test]
fn values_are_written_as_the_bot_writes_them() {
    assert_eq!(money("160".parse().unwrap()), "$160.00");
    assert_eq!(coins("1.6".parse().unwrap()), "1.60000000");
    assert_eq!(price_text("90.500".parse().unwrap()), "90.5");
    assert_eq!(percent("9.500".parse().unwrap()), "9.50%");
    assert_eq!(DEFAULT_MMR_PCT, "0.5".parse().unwrap());
}

/// Pictures of the page in both themes, to look at before shipping it.
#[test]
#[ignore = "writes images for a person to look at"]
fn gallery_of_the_risk_calculator() {
    use crate::model::watchlist::quote::WatchlistQuote;
    use crate::ui::render_tests::{Screen, gallery_dir};
    use crate::ui::theme;
    use eframe::egui;
    use std::collections::HashMap;

    if gallery_dir().is_none() {
        return;
    }
    let _theme = theme::RestoreDefaultTheme;
    let book = WatchlistQuoteBook::default();
    let instrument = crate::model::InstrumentId::new(crate::model::DataSource::Bybit, "BTCUSDT");
    book.apply(HashMap::from([(
        instrument.key(),
        WatchlistQuote {
            last: Some(60_000.0),
            ..WatchlistQuote::default()
        },
    )]));
    for (name, app_theme) in [
        ("dark", theme::AppTheme::Dark),
        ("light", theme::AppTheme::Light),
    ] {
        let mut screen = Screen::new(egui::vec2(1100.0, 1000.0));
        theme::apply(&screen.ctx, app_theme);
        let mut tab = tab();
        tab.chart.set(Some(instrument.clone()));
        tab.deposit = "800".to_owned();
        tab.risk_pct = "1.5".to_owned();
        tab.leverage = "10".to_owned();
        tab.tps[0] = "110".to_owned();
        tab.tps[1] = "120".to_owned();
        let mut last = None;
        for _ in 0..4 {
            last = Some(screen.run(Vec::new(), |ui| tab.ui(ui, &book)));
        }
        screen.save(&format!("risk-calculator-{name}"), last.expect("a frame"));
    }
}
