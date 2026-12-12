//! The order ticket's protection levels on the chart: the take profit and the stop loss of an
//! order that has not been sent yet, drawn where they would sit on the price axis and draggable.
//!
//! These are not the account's levels and not drawings: nothing here is saved, nothing is mirrored
//! to another tab, and the exchange knows nothing about them. The ticket holds two numbers; the
//! chart shows them as two lines so a person can aim with the pointer instead of typing, and a drag
//! reports the new price back to the ticket, which stays the only owner of the value.
//!
//! A line is drawn on the chart's own price scale, so it keeps its price through zooms and axis
//! drags, and a drag lands on the instrument's tick and on the places the chart can write.

use super::PriceScale;
use super::level_drag;
use crate::i18n::tr;
use crate::model::PriceFormat;
use crate::ui::theme;
pub(crate) use crate::ui::trading::{
    ProtectionLevel as Level, ProtectionMove as Moved, TicketLevels,
};
use eframe::egui::{self, Color32, Id, Rect, Shape, Stroke, Ui, pos2, vec2};

/// The plate's type and padding: the same as the account's levels, so the two read as one family.
const LABEL_SIZE: f32 = 10.0;
const LABEL_PAD: egui::Vec2 = egui::Vec2::new(5.0, 2.0);
const LABEL_RADIUS: f32 = 3.0;
const LABEL_MARGIN: f32 = 6.0;

/// A take profit is the chart's gain colour and a stop its loss colour, as the account's own
/// levels are drawn.
fn color(level: Level) -> Color32 {
    match level {
        Level::TakeProfit => theme::UP,
        Level::StopLoss => theme::DOWN,
    }
}

/// A plate's text: the short word and the price, at the chart's format.
fn text(level: Level, price: f64, format: PriceFormat) -> String {
    tr!(
        "Ticket {kind} {price}",
        kind = level.short(),
        price = format.format(price)
    )
}

/// Draws the ticket's levels and reports the ones the pointer dropped on a new price.
pub(in crate::ui) fn show(
    ui: &mut Ui,
    chart: u64,
    plot: Rect,
    scale: &PriceScale,
    format: PriceFormat,
    tick: f64,
    levels: TicketLevels,
) -> Vec<Moved> {
    let mut moved = Vec::new();
    let painter = ui.painter().with_clip_rect(plot);
    for (level, price) in levels.pairs() {
        let y = scale.y(price);
        if !y.is_finite() || !plot.y_range().contains(y) {
            continue;
        }
        // The plate is both what is drawn and what is taken hold of: its size is measured here,
        // once, so the words a person sees are the words they can grab.
        let label = text(level, price, format);
        let galley = ui.painter().layout_no_wrap(
            label.clone(),
            egui::FontId::proportional(LABEL_SIZE),
            color(level),
        );
        let size = galley.size() + LABEL_PAD * 2.0;
        let plate = Rect::from_min_size(
            pos2(plot.right() - size.x - LABEL_MARGIN, y - size.y / 2.0),
            size,
        );
        let grab = level_drag::grab(
            ui,
            Id::new(("ticket-level", chart, level.short())),
            plate,
            scale,
            tick,
            format,
        );
        if let Some(dropped) = grab.price.filter(|dropped| *dropped != price) {
            moved.push(Moved {
                level,
                price: dropped,
            });
        }
        let tint = color(level);
        let active = grab.active();
        let width = if active { 1.75 } else { 1.0 };
        painter.line_segment(
            [pos2(plot.left(), y), pos2(plot.right(), y)],
            Stroke::new(
                theme::pick_value(width, width + 0.25),
                tint.gamma_multiply(0.85),
            ),
        );
        // The plate sits at the right edge, where the account's own levels keep the left free.
        let rect = plate;
        if plot.contains_rect(rect) {
            painter.rect_filled(
                rect,
                LABEL_RADIUS,
                theme::with_alpha(theme::surface(), 0.88),
            );
            painter.galley(rect.min + LABEL_PAD, galley, tint);
        }
        if active {
            // A tick on the plate's left edge says the level can be taken hold of.
            painter.extend(Shape::dashed_line(
                &[pos2(rect.left() - 3.0, y), pos2(rect.left() - 3.0, y)],
                Stroke::new(1.0, tint),
                1.0,
                1.0,
            ));
        }
        grab.response.widget_info(|| {
            egui::WidgetInfo::labeled(egui::WidgetType::Other, ui.is_enabled(), &label)
        });
    }
    moved
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_plate_says_which_level_it_is_and_where() {
        let format = PriceFormat::AUTO;
        assert_eq!(
            text(Level::TakeProfit, 62_000.0, format),
            "Ticket TP 62,000"
        );
        assert_eq!(text(Level::StopLoss, 59_400.0, format), "Ticket SL 59,400");
        assert_eq!(color(Level::TakeProfit), theme::UP);
        assert_eq!(color(Level::StopLoss), theme::DOWN);
    }

    #[test]
    fn an_empty_field_draws_nothing_and_a_filled_one_draws_its_line() {
        let none = TicketLevels::default();
        assert_eq!(none.pairs().count(), 0);
        let both = TicketLevels {
            take_profit: Some(62_000.0),
            stop_loss: Some(59_400.0),
        };
        assert_eq!(
            both.pairs().collect::<Vec<_>>(),
            vec![(Level::TakeProfit, 62_000.0), (Level::StopLoss, 59_400.0)]
        );
        let one = TicketLevels {
            take_profit: None,
            stop_loss: Some(59_400.0),
        };
        assert_eq!(
            one.pairs().collect::<Vec<_>>(),
            vec![(Level::StopLoss, 59_400.0)]
        );
    }
}
