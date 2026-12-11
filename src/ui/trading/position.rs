//! The open position as a table: the exchange's own numbers in the columns a trader reads first —
//! three short lines under one headline instead of a paragraph of labels. A figure the position does
//! not carry (what it is worth at the mark, the margin behind it, how much it stands at the first
//! take) is worked out here, once, from the account's own numbers.

use crate::i18n::tr;
use crate::service::market::venue_account::Side;
use crate::ui::kit;
use crate::ui::theme;
use crate::ui::trading::{PositionRow, number, usdt};
use eframe::egui;

/// The width of a line of columns, as fractions of the panel: the first column names the row, the
/// widest one carries a price to the tick.
const ROW_ONE: [f32; 4] = [0.20, 0.22, 0.28, 0.30];
const ROW_TWO: [f32; 4] = [0.20, 0.26, 0.28, 0.26];
const ROW_THREE: [f32; 3] = [0.28, 0.36, 0.36];

/// How a cell is drawn: the column's own name, the number under it, or a number that is winning or
/// losing and says so in its colour.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Tone {
    Header,
    Value,
    Up,
    Down,
    Quiet,
}

/// What the position is worth at the mark, the margin behind it, its return on that margin, and the
/// take the ladder would hit first. `None` where the account has not said enough to work it out.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Figures {
    /// Size at the mark, in USDT: what the position controls, not what it cost.
    pub notional: f64,
    /// The notional divided by the leverage; `None` while no leverage is known.
    pub margin: Option<f64>,
    /// Percent of the margin made (or lost) so far.
    pub roe: Option<f64>,
    /// The nearest take standing on the profit side, in price.
    pub take: Option<f64>,
}

/// The figures the table prints, from the account's numbers and nothing else.
pub(crate) fn figures(
    position: &PositionRow,
    leverage: Option<f64>,
    takes: &[(f64, f64)],
) -> Figures {
    let notional = position.size * position.mark_price;
    let margin = leverage
        .filter(|value| *value > 0.0 && value.is_finite())
        .map(|value| notional / value);
    let roe = margin
        .filter(|value| *value > 0.0)
        .map(|margin| position.pnl / margin * 100.0);
    // A position can be taken off in several pieces: the first one it meets is the nearest level on
    // the side the position can profit from.
    let take = takes
        .iter()
        .map(|(price, _)| *price)
        .filter(|price| match position.side {
            Side::Buy => *price > position.avg_price,
            Side::Sell => *price < position.avg_price,
        })
        .reduce(|nearest, price| match position.side {
            Side::Buy => nearest.min(price),
            Side::Sell => nearest.max(price),
        });
    Figures {
        notional,
        margin,
        roe,
        take,
    }
}

/// The position as three lines of columns under a headline: what it is, what it is worth, and what
/// stands behind it.
pub(crate) fn table(
    ui: &mut egui::Ui,
    position: &PositionRow,
    takes: &[(f64, f64)],
    leverage: Option<f64>,
) {
    let figures = figures(position, leverage, takes);
    let price = |value: f64| crate::format::price(value);
    let unknown = || "—".to_owned();
    let figure = |value: Option<f64>, write: &dyn Fn(f64) -> String| {
        value.map(write).unwrap_or_else(unknown)
    };

    line(
        ui,
        &ROW_ONE,
        &[
            (tr!("Type").to_owned(), Tone::Header),
            (tr!("Pair").to_owned(), Tone::Header),
            (tr!("Amount").to_owned(), Tone::Header),
            (tr!("SL").to_owned(), Tone::Header),
        ],
    );
    line(
        ui,
        &ROW_ONE,
        &[
            (position.label.clone(), Tone::Value),
            (position.coin.clone(), Tone::Value),
            (number(position.size), Tone::Value),
            (price(position.stop_loss), Tone::Value),
        ],
    );
    ui.add_space(4.0);
    line(
        ui,
        &ROW_TWO,
        &[
            (tr!("Entry").to_owned(), Tone::Header),
            (tr!("TP").to_owned(), Tone::Header),
            (tr!("Sum").to_owned(), Tone::Header),
            (tr!("ROE").to_owned(), Tone::Header),
        ],
    );
    let roe = match figures.roe {
        Some(value) if value < 0.0 => (format!("{value:+.2}%"), Tone::Down),
        Some(value) => (format!("{value:+.2}%"), Tone::Up),
        None => (unknown(), Tone::Quiet),
    };
    line(
        ui,
        &ROW_TWO,
        &[
            (price(position.avg_price), Tone::Value),
            (figure(figures.take, &price), Tone::Value),
            (usdt(figures.notional), Tone::Value),
            roe,
        ],
    );
    ui.add_space(4.0);
    line(
        ui,
        &ROW_THREE,
        &[
            (tr!("Liquidation").to_owned(), Tone::Header),
            (tr!("Margin").to_owned(), Tone::Header),
            (tr!("Leverage").to_owned(), Tone::Header),
        ],
    );
    line(
        ui,
        &ROW_THREE,
        &[
            (price(position.liq_price), Tone::Value),
            (figure(figures.margin, &|value| usdt(value)), Tone::Value),
            (
                leverage
                    .map(|value| format!("{}×", number(value)))
                    .unwrap_or_else(unknown),
                Tone::Value,
            ),
        ],
    );
}

/// One line of the table: the texts laid out on the fractions each is given, a marked cell drawn as
/// a label of the panel's own quiet voice. The gap between the columns is taken out of the shares, so
/// the line ends where the panel does whatever the numbers come to.
fn line(ui: &mut egui::Ui, fractions: &[f32], cells: &[(String, Tone)]) {
    const GAP: f32 = 8.0;
    let gaps = GAP * cells.len().saturating_sub(1) as f32;
    let usable = (ui.available_width() - gaps).max(0.0);
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        for (index, (text, tone)) in cells.iter().enumerate() {
            let width = usable * fractions.get(index).copied().unwrap_or(0.0);
            let size = match tone {
                Tone::Header => kit::size::CAPTION + 0.5,
                _ => kit::size::CALLOUT,
            };
            let weight = match tone {
                Tone::Header | Tone::Quiet => kit::REGULAR,
                _ => kit::SEMIBOLD,
            };
            let tint = match tone {
                Tone::Header => theme::text_tertiary(),
                Tone::Value => theme::text_primary(),
                Tone::Quiet => theme::text_secondary(),
                Tone::Up => theme::UP,
                Tone::Down => theme::DOWN,
            };
            ui.allocate_ui_with_layout(
                egui::vec2(width, 18.0),
                egui::Layout::left_to_right(egui::Align::Center),
                |ui| {
                    ui.label(kit::text(text.clone(), size, weight, tint));
                },
            );
            if index + 1 < cells.len() {
                ui.add_space(GAP);
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn long() -> PositionRow {
        PositionRow {
            label: "Long".to_owned(),
            side: Side::Buy,
            size: 0.006,
            coin: "BTC".to_owned(),
            avg_price: 46_695.1,
            mark_price: 46_738.5,
            pnl: 0.13,
            liq_price: 42_164.8,
            stop_loss: 45_294.2,
            trailing_stop: 0.0,
        }
    }

    /// The sum is the size at the mark, the margin is that divided by the leverage, and the return
    /// is what was made against the margin — the exchange's own three numbers, written down.
    #[test]
    fn the_table_works_out_what_the_position_controls_and_what_it_earned() {
        let takes = [(47_629.0, 0.002), (49_029.9, 0.001), (53_699.4, 0.003)];
        let work = figures(&long(), Some(10.0), &takes);
        assert!((work.notional - 280.431).abs() < 1e-6, "{work:?}");
        assert!((work.margin.expect("a margin") - 28.0431).abs() < 1e-6);
        assert!((work.roe.expect("a return") - 0.4636).abs() < 1e-3);
        assert_eq!(
            work.take,
            Some(47_629.0),
            "the nearest take above the entry"
        );
        // A short's first take is the nearest one below its entry.
        let short = PositionRow {
            side: Side::Sell,
            avg_price: 47_000.0,
            ..long()
        };
        let below = [(45_000.0, 0.002), (46_500.0, 0.001)];
        assert_eq!(figures(&short, Some(10.0), &below).take, Some(46_500.0));
    }

    /// Without a leverage nothing is known about the margin, and the return on it is not invented.
    #[test]
    fn without_a_leverage_the_margin_and_the_return_stay_unknown() {
        let work = figures(&long(), None, &[]);
        assert!((work.notional - 280.431).abs() < 1e-6);
        assert_eq!(work.margin, None);
        assert_eq!(work.roe, None);
        assert_eq!(work.take, None, "no take stands on the profit side");
        // A take already on the losing side is not the one the position meets first.
        let crossed = [(46_000.0, 0.002)];
        assert_eq!(figures(&long(), Some(10.0), &crossed).take, None);
    }

    /// The table as the panel draws it, on a position like the demo's, for the two themes.
    #[test]
    #[ignore = "a picture, drawn on request with DEGENVIEW_GALLERY_DIR"]
    fn gallery_of_the_position_table() {
        use crate::ui::render_tests::{Screen, gallery_dir};
        use crate::ui::theme::AppTheme;
        if gallery_dir().is_none() {
            return;
        }
        let _restore = theme::RestoreDefaultTheme;
        for (suffix, app_theme) in [("dark", AppTheme::Dark), ("light", AppTheme::Light)] {
            let mut screen = Screen::new(egui::vec2(360.0, 250.0));
            theme::apply(&screen.ctx, app_theme);
            let position = long();
            let takes = [(47_629.0, 0.002), (49_029.9, 0.001), (53_699.4, 0.003)];
            let mut last = None;
            for frame in 0..2 {
                let output = screen.run(Vec::new(), |ui| {
                    ui.painter()
                        .rect_filled(ui.max_rect(), 0.0, theme::background());
                    egui::Frame::new().inner_margin(12.0).show(ui, |ui| {
                        ui.label(kit::text(
                            tr!("Position"),
                            kit::size::HEADLINE,
                            kit::SEMIBOLD,
                            theme::text_primary(),
                        ));
                        ui.add_space(6.0);
                        table(ui, &position, &takes, Some(10.0));
                    });
                });
                if frame == 1 {
                    last = Some(output);
                }
            }
            if let Some(output) = last {
                screen.save(&format!("position-table-{suffix}"), output);
            }
        }
    }
}
