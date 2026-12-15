//! A level line the pointer can take hold of: the band that grabs it and the price it lands on.
//!
//! Two kinds of line are dragged this way — the ticket's protection levels, drawn where an unsent
//! order would sit, and a position's own stop and target, drawn from the account. Both are hanging
//! on the chart's price scale, both land on the market's tick, and a landing is a price an order
//! can carry or no drop at all, so the judgement lives here once instead of in each of them.

use super::PriceScale;
use crate::model::PriceFormat;
use crate::service::market::instruments::TradingRules;
use eframe::egui::{self, CursorIcon, Id, Rect, Sense, Ui, pos2};

/// How far from a line the pointer still grabs it. A line is a hairline; a finger is not.
const GRAB: f32 = 6.0;

/// What taking hold of a line at `y` did this frame.
#[derive(Clone, Debug)]
pub(super) struct Grab {
    /// The line as egui saw it: hovered, dragged, and what a screen reader is told about it.
    pub response: egui::Response,
    /// Where the pointer holds the line, on the tick: while it drags, and on the frame it lets go.
    pub price: Option<f64>,
    /// The pointer let go on this frame: `price` is the level's new price.
    pub released: bool,
}

impl Grab {
    /// The pointer is on the line or holding it: the line is drawn heavier.
    pub fn active(&self) -> bool {
        self.response.hovered() || self.response.dragged()
    }
}

/// The line at `y`, and where the pointer has taken it. Only the plate takes hold вЂ” the line itself is
/// the chart's to pan wherever the pointer is not on a plate, so a person can move the chart under a
/// level instead of fighting it.
pub(super) fn grab(
    ui: &mut Ui,
    id: Id,
    plate: Rect,
    scale: &PriceScale,
    tick: f64,
    format: PriceFormat,
) -> Grab {
    // The plate is what a finger aims at; it is given a few pixels of slack on every side, so a
    // press just outside the words still takes hold of them.
    let band = plate.expand(GRAB * 0.5);
    let response = ui.interact(band, id, Sense::click_and_drag());
    if response.hovered() || response.dragged() {
        ui.ctx().set_cursor_icon(CursorIcon::ResizeVertical);
    }
    let price = (response.dragged() || response.drag_stopped())
        .then(|| ui.ctx().pointer_latest_pos())
        .flatten()
        .and_then(|pointer| snap(scale.price(pointer.y), tick, format));
    let released = response.drag_stopped() && price.is_some();
    Grab {
        response,
        price,
        released,
    }
}

/// `price` on the exchange's `tick`, or `None` when the result is not a price an order can carry.
/// The tick's own places are kept, not the chart's display precision: a small tick on a market the
/// chart writes fewer decimals for must still reach the exchange as a price on that tick. With no
/// known tick (an alert, or a market whose rules were not read) the chart's places are used.
pub(super) fn snap(price: f64, tick: f64, format: PriceFormat) -> Option<f64> {
    let stepped = if tick.is_finite() && tick > 0.0 {
        TradingRules {
            tick_size: tick,
            ..TradingRules::default()
        }
        .round_price(price)
    } else {
        format.plain(price).parse::<f64>().ok()?
    };
    (stepped.is_finite() && stepped > 0.0).then_some(stepped)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_price_lands_on_the_tick_and_on_the_places_the_chart_writes() {
        let format = PriceFormat::AUTO;
        assert_eq!(snap(58_273.7, 0.1, format), Some(58_273.7));
        assert_eq!(snap(58_273.74, 1.0, format), Some(58_274.0));
        // Bitunix BTCUSDT trades on a tenth of a dollar: a drag lands there, not at the chart's
        // finer display precision (which the exchange refused with 10002 Parameter error).
        assert_eq!(snap(44_123.456, 0.1, format), Some(44_123.5));
        // A tick finer than the chart's display precision keeps the tick's places.
        assert_eq!(
            snap(0.003_141_59, 0.000_01, format),
            Some(0.003_14),
            "five decimal places survive"
        );
        assert_eq!(snap(-5.0, 1.0, format), None);
        assert_eq!(snap(0.0, 1.0, format), None);
        // A market whose tick is unknown still lands on what the chart can write.
        assert_eq!(snap(58_273.74, 0.0, format), Some(58_273.74));
    }
}
