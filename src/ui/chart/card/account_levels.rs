//! The Bybit account's lines on a chart: the entry with its unrealised P&L, the liquidation, the
//! stop and the take profit, and the working limits of the market on screen.
//!
//! They are not drawings. Nothing here takes a pointer, a selection or an id, nothing is saved and
//! nothing is mirrored to another tab: the levels are read from the account every frame and drawn
//! over the plot, on the chart's own price scale, so each stays on its price through zooms and
//! axis drags. A level outside the plot is not drawn at all.
//!
//! The labels sit in a column at the left of the plot, pushed apart where two levels are close, and
//! clear of the price axis' own tags and the alert tags on the right.

use super::PriceScale;
use crate::i18n::tr;
use crate::model::PriceFormat;
use crate::service::market::account_levels::{AccountLevel, LevelKind, LevelSide, Palette};
use crate::ui::theme;
use eframe::egui::{Color32, FontId, Painter, Rect, Shape, Stroke, Vec2, pos2, vec2};

/// The label's type and padding: the level's own colour fills the plate, so the words are white
/// on it and readable over a candle at a glance.
const LABEL_SIZE: f32 = 12.0;
const LABEL_PAD: Vec2 = Vec2::new(6.0, 3.0);
const LABEL_RADIUS: f32 = 3.0;
/// The gap between the plot's left edge and a label.
const LABEL_MARGIN: f32 = 6.0;
/// The least air between two labels of close levels.
const LABEL_GAP: f32 = 1.0;
/// The dashes of a level: a level is a line to reach, not a border of the market, so every one but
/// the liquidation is broken. The liquidation stays solid: it is the one nobody asked for.
const LEVEL_DASH: (f32, f32) = (5.0, 4.0);

/// What colour a level is drawn in: the palette's for the levels a person aims at (they picked
/// those colours), the theme's for the entry — the market's own ink — and the liquidation, which is
/// the exchange's warning and nobody's choice.
fn color(level: &AccountLevel, palette: &Palette) -> Color32 {
    match level.kind {
        LevelKind::Entry => theme::text_secondary(),
        LevelKind::Liquidation => theme::DOWN,
        LevelKind::StopLoss | LevelKind::Trigger => palette.stop_loss,
        LevelKind::TakeProfit => palette.take_profit,
        LevelKind::Limit => palette.limit(level.side),
    }
}

/// What a level says: its kind and its price, and an order's size or a position's P&L where there
/// is one. One message per kind, so a language writes the whole label its own way.
fn text(level: &AccountLevel, format: PriceFormat) -> String {
    let price = format.format(level.price);
    match level.kind {
        LevelKind::Entry => match level.pnl {
            Some(pnl) if pnl.is_finite() => tr!(
                "Entry {price} · {pnl}",
                price = price,
                pnl = format!("{pnl:+.2}")
            ),
            _ => tr!("Entry {price}", price = price),
        },
        LevelKind::Liquidation => tr!("Liq. {price}", price = price),
        LevelKind::StopLoss => tr!("SL {price}", price = price),
        LevelKind::TakeProfit => tr!("TP {price}", price = price),
        LevelKind::Trigger => tr!("Stop {price}", price = price),
        // The two markets share a symbol, and the chart shows one of them: a limit of the other
        // says so, so two orders at one price stay tellable apart.
        LevelKind::Limit => match level.market {
            Some(crate::service::market::venue_account::OrderCategory::Linear) => tr!(
                "Perp limit {price} · {qty} {coin}",
                price = price,
                qty = quantity(level.qty),
                coin = level.coin.clone()
            ),
            _ => tr!(
                "Limit {price} · {qty} {coin}",
                price = price,
                qty = quantity(level.qty),
                coin = level.coin.clone()
            ),
        },
    }
}

/// An order's size as Bybit writes it: no trailing zeros, no thousands.
fn quantity(qty: f64) -> String {
    if qty.is_finite() && qty > 0.0 {
        qty.to_string()
    } else {
        String::new()
    }
}

/// Draws every level that is on the plot, line and label. What a picture of the chart shows too:
/// the levels are the account's, not the user's, and a snapshot of the screen has them on it.
pub(in crate::ui) fn paint(
    painter: &Painter,
    plot: Rect,
    scale: &PriceScale,
    levels: &[AccountLevel],
    format: PriceFormat,
    palette: &Palette,
) {
    let clip = painter.with_clip_rect(plot);
    let mut labels: Vec<(f32, String, Color32)> = Vec::new();
    for level in levels {
        let y = scale.y(level.price);
        if !y.is_finite() || !plot.y_range().contains(y) {
            continue;
        }
        let tint = color(level, palette);
        let stroke = Stroke::new(theme::pick_value(1.0, 1.25), tint.gamma_multiply(0.8));
        let ends = [pos2(plot.left(), y), pos2(plot.right(), y)];
        if level.kind == LevelKind::Liquidation {
            clip.line_segment(ends, stroke);
        } else {
            clip.extend(Shape::dashed_line(
                &ends,
                stroke,
                LEVEL_DASH.0,
                LEVEL_DASH.1,
            ));
        }
        labels.push((y, text(level, format), tint));
    }
    paint_labels(&clip, plot, labels);
}

/// The labels, in a column at the left of the plot: pushed apart where levels crowd, and the ones
/// that would run out of room at the bottom of a crowded plot left off rather than piled up.
fn paint_labels(painter: &Painter, plot: Rect, mut labels: Vec<(f32, String, Color32)>) {
    labels.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut top = plot.top();
    for (y, text, tint) in labels {
        let galley = painter.layout_no_wrap(text, FontId::proportional(LABEL_SIZE), Color32::WHITE);
        let plate = galley.size() + LABEL_PAD * 2.0;
        let half = plate.y / 2.0;
        let plate_top = (y - half).max(top);
        if plate_top + plate.y > plot.bottom() {
            continue;
        }
        top = plate_top + plate.y + LABEL_GAP;
        let rect = Rect::from_min_size(
            pos2(plot.left() + LABEL_MARGIN, plate_top),
            vec2(plate.x, plate.y),
        );
        painter.rect_filled(rect, LABEL_RADIUS, tint);
        painter.galley(rect.min + LABEL_PAD, galley, Color32::WHITE);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::service::market::account_levels::LevelSide;

    fn level(kind: LevelKind, price: f64) -> AccountLevel {
        AccountLevel {
            kind,
            price,
            side: LevelSide::Buy,
            qty: 0.0,
            coin: "BTC".to_owned(),
            pnl: None,
            market: None,
        }
    }

    #[test]
    fn every_kind_says_what_it_is_at_the_chart_s_price_format() {
        let format = PriceFormat::AUTO;
        assert_eq!(
            text(&level(LevelKind::Entry, 60_000.0), format),
            "Entry 60,000"
        );
        assert_eq!(
            text(
                &AccountLevel {
                    pnl: Some(500.25),
                    ..level(LevelKind::Entry, 60_000.0)
                },
                format
            ),
            "Entry 60,000 · +500.25"
        );
        assert_eq!(
            text(&level(LevelKind::Liquidation, 55_000.0), format),
            "Liq. 55,000"
        );
        assert_eq!(
            text(&level(LevelKind::StopLoss, 58_000.0), format),
            "SL 58,000"
        );
        assert_eq!(
            text(&level(LevelKind::TakeProfit, 62_000.0), format),
            "TP 62,000"
        );
        assert_eq!(
            text(&level(LevelKind::Trigger, 59_000.0), format),
            "Stop 59,000"
        );
        assert_eq!(
            text(
                &AccountLevel {
                    qty: 0.5,
                    ..level(LevelKind::Limit, 60_500.0)
                },
                format
            ),
            "Limit 60,500 · 0.5 BTC"
        );
    }

    #[test]
    fn a_side_colours_its_limit_and_a_stop_stays_darker_than_a_liquidation() {
        let _restore = theme::RestoreDefaultTheme;
        let palette = Palette::default();
        assert_ne!(
            palette.limit(LevelSide::Buy),
            palette.limit(LevelSide::Sell)
        );
        assert_eq!(
            color(&level(LevelKind::Liquidation, 1.0), &palette),
            theme::DOWN
        );
        assert_ne!(
            color(&level(LevelKind::StopLoss, 1.0), &palette),
            theme::DOWN
        );
        assert_eq!(
            color(&level(LevelKind::TakeProfit, 1.0), &palette),
            palette.take_profit
        );
        assert_eq!(
            color(&level(LevelKind::Entry, 1.0), &palette),
            theme::text_secondary()
        );
        // A picked colour is the one drawn.
        let picked = Palette {
            limit_buy: Color32::from_rgb(1, 2, 3),
            limit_sell: Color32::from_rgb(4, 5, 6),
            take_profit: Color32::from_rgb(7, 8, 9),
            stop_loss: Color32::from_rgb(10, 11, 12),
        };
        assert_eq!(
            color(&level(LevelKind::Limit, 1.0), &picked),
            Color32::from_rgb(1, 2, 3)
        );
        assert_eq!(
            color(&level(LevelKind::StopLoss, 1.0), &picked),
            Color32::from_rgb(10, 11, 12)
        );
    }

    /// Written by hand: `DEGENVIEW_GALLERY_DIR=<dir> cargo test --lib
    /// account_levels::tests::gallery -- --ignored`.
    #[test]
    #[ignore = "writes pictures"]
    fn gallery_of_the_account_levels() {
        use crate::ui::render_tests::Screen;
        let levels = vec![
            AccountLevel {
                kind: LevelKind::Limit,
                price: 61_200.0,
                side: LevelSide::Sell,
                qty: 0.25,
                coin: "BTC".to_owned(),
                pnl: None,
                market: None,
            },
            AccountLevel {
                kind: LevelKind::TakeProfit,
                price: 62_000.0,
                side: LevelSide::Buy,
                qty: 0.0,
                coin: "BTC".to_owned(),
                pnl: None,
                market: None,
            },
            AccountLevel {
                kind: LevelKind::Entry,
                price: 60_000.0,
                side: LevelSide::Buy,
                qty: 0.0,
                coin: "BTC".to_owned(),
                pnl: Some(842.5),
                market: None,
            },
            AccountLevel {
                kind: LevelKind::StopLoss,
                price: 59_400.0,
                side: LevelSide::Buy,
                qty: 0.0,
                coin: "BTC".to_owned(),
                pnl: None,
                market: None,
            },
            AccountLevel {
                kind: LevelKind::Limit,
                price: 58_900.0,
                side: LevelSide::Buy,
                qty: 0.5,
                coin: "BTC".to_owned(),
                pnl: None,
                market: None,
            },
            AccountLevel {
                kind: LevelKind::Liquidation,
                price: 55_100.0,
                side: LevelSide::Buy,
                qty: 0.0,
                coin: "BTC".to_owned(),
                pnl: None,
                market: None,
            },
        ];
        let plot = Rect::from_min_size(pos2(0.0, 0.0), vec2(600.0, 400.0));
        // 54,000 at the bottom of the plot, 63,000 at the top.
        let scale = PriceScale::linear(54_000.0, 63_000.0, 0.0, 400.0);
        for (name, light) in [("account-levels", false), ("account-levels-light", true)] {
            let mut screen = Screen::new(vec2(600.0, 400.0));
            if light {
                screen.ctx.set_theme(eframe::egui::ThemePreference::Light);
            }
            let mut last = None;
            for _ in 0..4 {
                last = Some(screen.run(Vec::new(), |ui| {
                    theme::sync(ui.ctx());
                    ui.painter().rect_filled(plot, 0.0, theme::background());
                    for index in 0..30 {
                        let x = 30.0 + index as f32 * 18.0;
                        let wave = (index as f32 * 0.6).sin() * 40.0;
                        ui.painter().rect_filled(
                            Rect::from_center_size(pos2(x, 190.0 + wave), vec2(9.0, 54.0)),
                            1.0,
                            if index % 3 == 0 {
                                theme::DOWN
                            } else {
                                theme::UP
                            },
                        );
                    }
                    paint(
                        ui.painter(),
                        plot,
                        &scale,
                        &levels,
                        PriceFormat::AUTO,
                        &Palette::default(),
                    );
                }));
            }
            screen.save(name, last.expect("a frame"));
        }
    }
}
