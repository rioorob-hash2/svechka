//! The Bybit account's lines on a chart: the entry with its unrealised P&L, the liquidation, the
//! stop and the take profit, and the working limits of the market on screen.
//!
//! They are not drawings. Nothing here takes a selection or an id, nothing is saved and nothing is
//! mirrored to another tab: the levels are read from the account every frame and drawn over the
//! plot, on the chart's own price scale, so each stays on its price through zooms and axis drags. A
//! level outside the plot is not drawn at all.
//!
//! Two of them are the person's to move: the stop loss and the take profit of an open position are
//! lines the pointer takes hold of and drops on a new price, and the release is reported for the
//! workspace to ask the exchange. The entry and the liquidation are the market's and nobody's, and
//! an order's own protection belongs to the order: none of those is grabbed.
//!
//! The labels sit in a column at the left of the plot, pushed apart where two levels are close, and
//! clear of the price axis' own tags and the alert tags on the right.

use super::PriceScale;
use super::level_drag;
use crate::i18n::tr;
use crate::model::PriceFormat;
use crate::service::market::account_levels::{
    AccountLevel, LevelKind, LevelMove, OrderMoved, Palette, Stop, StopMoved, movable_order,
};
use crate::ui::theme;
use eframe::egui::{
    Color32, FontId, Id, Painter, Rect, Shape, Stroke, Ui, Vec2, WidgetInfo, WidgetType, pos2, vec2,
};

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
        LevelKind::TrailingStop => palette.stop_loss,
        LevelKind::TakeProfit => palette.take_profit,
        LevelKind::Limit => palette.limit(level.side),
    }
}

/// What a level says: its kind and its price, and an order's size or a position's P&L where there
/// is one. One message per kind, so a language writes the whole label its own way. `price` is the
/// level's own, or where the pointer is holding it.
fn text(level: &AccountLevel, price: f64, format: PriceFormat) -> String {
    let price = format.format(price);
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
        LevelKind::TrailingStop => tr!("Trailing stop {price}", price = price),
        LevelKind::TakeProfit => tr!("TP {price}", price = price),
        LevelKind::Trigger => tr!("Stop order {price}", price = price),
        // The two markets share a symbol, and the chart shows one of them: a limit of the other
        // says so, so two orders at one price stay tellable apart.
        // Our own orders say what they are: a ladder rung names its rung and the share it takes
        // off, an add says it is an add. Anybody else's limit stays a limit.
        LevelKind::Limit if level.client_id.is_some() => match name_of(level) {
            Some(OrderName::Rung(number)) => tr!(
                "TP{number} · {price} · {share}%",
                number = number,
                price = price,
                share = share(level.share)
            ),
            Some(OrderName::Add) => tr!(
                "Add {price} · {qty} {coin}",
                price = price,
                qty = quantity(level.qty),
                coin = level.coin.clone()
            ),
            None => tr!("Limit {price} · {qty} {coin}", price = price, qty = quantity(level.qty), coin = level.coin.clone()),
        },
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

/// What one of our own orders is, read from the name the app gave it: a rung of the take ladder
/// (`…-t2`), an add (`…-avg-…`), or something else of ours.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum OrderName {
    /// The rung, `1`-based, as the ladder numbers it.
    Rung(u32),
    /// An add to the position.
    Add,
}

fn name_of(level: &AccountLevel) -> Option<OrderName> {
    let client_id = level.client_id.as_deref()?;
    if !client_id.starts_with("svechka-") {
        return None;
    }
    if client_id.contains("-avg-") {
        return Some(OrderName::Add);
    }
    client_id
        .rsplit_once("-t")
        .and_then(|(_, rung)| rung.parse::<u32>().ok())
        .map(OrderName::Rung)
}

/// A share of the position as the ladder writes it: one decimal, and nothing when there is no
/// position to take a share of.
fn share(share: Option<f64>) -> String {
    match share {
        Some(share) if share.is_finite() => format!("{share:.1}"),
        _ => "-".to_owned(),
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

/// Draws every level that is on the plot, line and label, and nothing else. What a picture of the
/// chart shows: the levels are the account's, not the user's, and a snapshot of the screen has them
/// on it.
pub(in crate::ui) fn paint(
    painter: &Painter,
    plot: Rect,
    scale: &PriceScale,
    levels: &[AccountLevel],
    format: PriceFormat,
    palette: &Palette,
) {
    draw(painter, plot, scale, levels, format, palette, None, None);
}

/// What the pointer can take hold of: the position's two stops, or a resting limit order.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
enum Held {
    Stop(Stop),
    Order { order_id: String },
}

/// What a press on the account's own lines asks for: a level dropped on a new price, or the way out
/// of the position the lines belong to.
#[derive(Clone, Debug, PartialEq)]
pub(in crate::ui) enum LevelAction {
    Move(LevelMove),
    /// Close the whole position at the market, reduce-only.
    Close,
}

impl Held {
    /// The line's own handle, or `None` for a level that cannot be moved: the entry, the
    /// liquidation, and an order whose price is not one the exchange amends.
    fn of(level: &AccountLevel) -> Option<Self> {
        if let Some(stop) = Stop::of(level) {
            return Some(Self::Stop(stop));
        }
        movable_order(level).map(|(order_id, _)| Self::Order {
            order_id: order_id.to_owned(),
        })
    }

    fn moved(&self, level: &AccountLevel, price: f64) -> LevelMove {
        match self {
            Self::Stop(stop) => LevelMove::Stop(StopMoved {
                stop: *stop,
                price,
            }),
            Self::Order { order_id } => LevelMove::Order(OrderMoved {
                order_id: order_id.clone(),
                // The amend keeps the size the line says; the level it was grabbed by has it.
                qty: movable_order(level).map_or(0.0, |(_, qty)| qty),
                price,
            }),
        }
    }
}

/// Draws the levels on the live chart and takes hold of the ones a person may move: a position's
/// stop loss and take profit, and any resting limit order. A line the pointer drags follows it, says
/// the price it would land on, and is reported when it is let go. Nothing is written from here: the
/// workspace asks the exchange, and until it answers the line stays where it was dropped.
#[allow(clippy::too_many_arguments)]
pub(in crate::ui) fn show(
    ui: &mut Ui,
    chart: u64,
    plot: Rect,
    scale: &PriceScale,
    format: PriceFormat,
    tick: f64,
    levels: &[AccountLevel],
    palette: &Palette,
    movable: bool,
    refusal: Option<&str>,
) -> Option<LevelAction> {
    let mut closing = false;
    let mut dragged: Option<LevelMove> = None;
    let mut released = None;
    let mut held: Option<Held> = None;
    // Where each label sits, measured before anything is drawn: the plate a person sees is the
    // plate they can take hold of.
    let resting: Vec<(usize, f32, String, Color32)> = levels
        .iter()
        .enumerate()
        .filter_map(|(index, level)| {
            let y = scale.y(level.price);
            (y.is_finite() && plot.y_range().contains(y))
                .then(|| (index, y, text(level, level.price, format), color(level, palette)))
        })
        .collect();
    let plates: std::collections::HashMap<usize, Rect> = layout_labels(ui.painter(), plot, &resting)
        .into_iter()
        .map(|(index, rect, _)| (index, rect))
        .collect();
    if !movable {
        // Nothing here can be moved: the plates still say why, because a line nobody can take
        // hold of without a word is a line that looks broken.
        if let Some(refusal) = refusal {
            for (index, level) in levels.iter().enumerate() {
                if Stop::of(level).is_none() {
                    continue;
                }
                let Some(plate) = plates.get(&index) else {
                    continue;
                };
                ui.interact(
                    plate.expand(3.0),
                    Id::new(("account-level-hint", chart, index)),
                    eframe::egui::Sense::hover(),
                )
                .on_hover_text(refusal);
            }
        }
    }
    if movable {
        for (index, level) in levels.iter().enumerate() {
            let Some(target) = Held::of(level) else {
                continue;
            };
            let y = scale.y(level.price);
            if !y.is_finite() || !plot.y_range().contains(y) {
                continue;
            }
            // Only a plate takes hold: the line itself is the chart's to pan, so a person can
            // move the chart under a level without dragging the level along.
            let Some(plate) = plates.get(&index) else {
                continue;
            };
            let grab = level_drag::grab(
                ui,
                Id::new(("account-level", chart, &target)),
                *plate,
                scale,
                tick,
                format,
            );
            if grab.active() {
                held = Some(target.clone());
            }
            let moved = grab
                .price
                .filter(|price| *price != level.price)
                .map(|price| target.moved(level, price));
            if moved.is_some() {
                if grab.released {
                    released = moved.clone();
                }
                dragged = moved;
            }
            // A screen reader hears the line as it is drawn, not as the pointer holds it.
            let label = text(level, level.price, format);
            grab.response
                .widget_info(|| WidgetInfo::labeled(WidgetType::Other, ui.is_enabled(), &label));
        }
    }
    draw(
        ui.painter(),
        plot,
        scale,
        levels,
        format,
        palette,
        dragged.as_ref(),
        held.as_ref(),
    );
    // The way out of the position, beside its entry plate: a press closes the whole of it at the
    // market, which is the one press a person looks for on a chart that has a position on it.
    if movable
        && let Some((index, level)) = levels
            .iter()
            .enumerate()
            .find(|(_, level)| level.kind == LevelKind::Entry && level.pnl.is_some())
        && let Some(plate) = plates.get(&index)
    {
        let _ = level;
        let hit = Rect::from_min_size(
            pos2(plate.right() + 4.0, plate.center().y - 8.0),
            vec2(16.0, 16.0),
        );
        let button = ui.interact(
            hit,
            Id::new(("account-level-close", chart)),
            eframe::egui::Sense::click(),
        );
        let hovered = button.hovered();
        if hovered {
            ui.ctx().set_cursor_icon(eframe::egui::CursorIcon::PointingHand);
        }
        ui.painter().rect_filled(
            hit,
            3.0,
            palette
                .stop_loss
                .gamma_multiply(if hovered { 0.95 } else { 0.55 }),
        );
        ui.painter().text(
            hit.center(),
            eframe::egui::Align2::CENTER_CENTER,
            "✕",
            FontId::proportional(LABEL_SIZE),
            Color32::WHITE,
        );
        button
            .clone()
            .on_hover_text(tr!("Close this position at the market"));
        if button.clicked() {
            closing = true;
        }
    }
    if closing {
        return Some(LevelAction::Close);
    }
    released.map(LevelAction::Move)
}

/// Every level that is on the plot, line and label. `dragged` is the line the pointer holds, drawn
/// where it is held and saying the price it lands on; `held` is that line, drawn heavier so the one
/// being taken is tellable from the ones merely read.
#[allow(clippy::too_many_arguments)]
fn draw(
    painter: &Painter,
    plot: Rect,
    scale: &PriceScale,
    levels: &[AccountLevel],
    format: PriceFormat,
    palette: &Palette,
    dragged: Option<&LevelMove>,
    held: Option<&Held>,
) {
    let clip = painter.with_clip_rect(plot);
    let mut labels: Vec<(usize, f32, String, Color32)> = Vec::new();
    for (index, level) in levels.iter().enumerate() {
        let target = Held::of(level);
        let moving = dragged.and_then(|moved| match (moved, target.as_ref()) {
            (LevelMove::Stop(stop), Some(Held::Stop(grabbed))) if stop.stop == *grabbed => {
                Some(stop.price)
            }
            (LevelMove::Order(order), Some(Held::Order { order_id, .. }))
                if *order_id == order.order_id =>
            {
                Some(order.price)
            }
            _ => None,
        });
        let price = moving.unwrap_or(level.price);
        let y = scale.y(price);
        if !y.is_finite() || !plot.y_range().contains(y) {
            continue;
        }
        let tint = color(level, palette);
        let grabbed = held.is_some() && held == target.as_ref();
        let width = if grabbed { 1.75 } else { 1.0 };
        let stroke = Stroke::new(
            theme::pick_value(width, width + 0.25),
            tint.gamma_multiply(0.8),
        );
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
        labels.push((index, y, text(level, price, format), tint));
    }
    paint_labels(&clip, plot, labels);
}

/// The labels, in a column at the left of the plot: pushed apart where levels crowd, and the ones
/// that would run out of room at the bottom of a crowded plot left off rather than piled up.
fn paint_labels(painter: &Painter, plot: Rect, labels: Vec<(usize, f32, String, Color32)>) {
    for (index, rect, morsel) in layout_labels(painter, plot, &labels) {
        let _ = index;
        painter.rect_filled(rect, LABEL_RADIUS, morsel.1);
        painter.galley(rect.min + LABEL_PAD, morsel.0, Color32::WHITE);
    }
}

/// Where each label lands: in a column at the left of the plot, pushed apart where levels crowd,
/// and the ones that would run out of room at the bottom of a crowded plot left off rather than
/// piled up. The caller paints the plates and takes hold of them by these same rects.
fn layout_labels(
    painter: &Painter,
    plot: Rect,
    labels: &[(usize, f32, String, Color32)],
) -> Vec<(usize, Rect, (std::sync::Arc<eframe::egui::Galley>, Color32))> {
    let mut order: Vec<(usize, f32, String, Color32)> = labels.to_vec();
    order.sort_by(|a, b| a.1.total_cmp(&b.1));
    let mut top = plot.top();
    let mut placed = Vec::new();
    for (index, y, said, tint) in order {
        let galley = painter.layout_no_wrap(said, FontId::proportional(LABEL_SIZE), Color32::WHITE);
        let plate = galley.size() + LABEL_PAD * 2.0;
        let plate_top = (y - plate.y / 2.0).max(top);
        if plate_top + plate.y > plot.bottom() {
            continue;
        }
        top = plate_top + plate.y + LABEL_GAP;
        let rect = Rect::from_min_size(
            pos2(plot.left() + LABEL_MARGIN, plate_top),
            vec2(plate.x, plate.y),
        );
        placed.push((index, rect, (galley, tint)));
    }
    placed
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::service::market::account_levels::LevelSide;
    use eframe::egui;

    fn level(kind: LevelKind, price: f64) -> AccountLevel {
        AccountLevel {
            kind,
            price,
            side: LevelSide::Buy,
            qty: 0.0,
            coin: "BTC".to_owned(),
            pnl: None,
            market: None,
            order_id: None,
            client_id: None,
            share: None,
        }
    }

    /// A take of the ladder and an add of ours are both reduce-only limits: the name the app
    /// gave them is what a person reads, and the share says how much of the position it takes.
    #[test]
    fn our_own_orders_say_what_they_are() {
        let format = PriceFormat::AUTO;
        let said = |level: AccountLevel| text(&level, level.price, format);
        assert_eq!(
            said(AccountLevel {
                kind: LevelKind::Limit,
                client_id: Some("svechka-w-1797-t2".to_owned()),
                share: Some(34.0),
                qty: 0.002,
                ..level(LevelKind::Limit, 48_027.0)
            }),
            "TP2 · 48,027 · 34.0%"
        );
        assert_eq!(
            said(AccountLevel {
                kind: LevelKind::Limit,
                client_id: Some("svechka-avg-1797-1".to_owned()),
                qty: 0.003,
                ..level(LevelKind::Limit, 48_396.0)
            }),
            "Add 48,396 · 0.003 BTC"
        );
    }

    #[test]
    fn every_kind_says_what_it_is_at_the_chart_s_price_format() {
        let format = PriceFormat::AUTO;
        let said = |level: &AccountLevel| text(level, level.price, format);
        assert_eq!(said(&level(LevelKind::Entry, 60_000.0)), "Entry 60,000");
        assert_eq!(
            said(&AccountLevel {
                pnl: Some(500.25),
                ..level(LevelKind::Entry, 60_000.0)
            }),
            "Entry 60,000 · +500.25"
        );
        assert_eq!(
            said(&level(LevelKind::Liquidation, 55_000.0)),
            "Liq. 55,000"
        );
        assert_eq!(said(&level(LevelKind::StopLoss, 58_000.0)), "SL 58,000");
        assert_eq!(
            said(&level(LevelKind::TrailingStop, 58_600.0)),
            "Trailing stop 58,600"
        );
        assert_eq!(said(&level(LevelKind::TakeProfit, 62_000.0)), "TP 62,000");
        assert_eq!(said(&level(LevelKind::Trigger, 59_000.0)), "Stop order 59,000");
        assert_eq!(
            said(&AccountLevel {
                qty: 0.5,
                ..level(LevelKind::Limit, 60_500.0)
            }),
            "Limit 60,500 · 0.5 BTC"
        );
        // A level the pointer holds says the price it would land on, not the one it came from.
        let held = level(LevelKind::StopLoss, 58_000.0);
        assert_eq!(text(&held, 59_400.0, format), "SL 59,400");
    }

    /// The live chart with the account's lines, driven by the pointer: what one frame reports.
    fn frame(
        screen: &mut crate::ui::render_tests::Screen,
        events: Vec<egui::Event>,
        plot: Rect,
        scale: &PriceScale,
        levels: &[AccountLevel],
        movable: bool,
    ) -> Option<LevelMove> {
        let mut moved: Option<LevelAction> = None;
        screen.run(events, |ui| {
            moved = show(
                ui,
                1,
                plot,
                scale,
                PriceFormat::AUTO,
                0.1,
                levels,
                &Palette::default(),
                movable,
                None,
            );
        });
        match moved {
            Some(LevelAction::Move(moved)) => Some(moved),
            _ => None,
        }
    }

    fn pointer(at: egui::Pos2, pressed: bool) -> egui::Event {
        egui::Event::PointerButton {
            pos: at,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        }
    }

    /// The chart the drag test works on: 54,000 at the bottom of the plot, 63,000 at the top.
    /// A press on the plate of a level at `y`: the column at the left of the plot, a few pixels in.
    fn plate_at(plot: Rect, inset: f32, y: f32) -> egui::Pos2 {
        pos2(plot.left() + inset, y)
    }

    fn chart() -> (Rect, PriceScale, Vec<AccountLevel>) {
        let plot = Rect::from_min_size(pos2(0.0, 0.0), vec2(600.0, 400.0));
        let scale = PriceScale::linear(54_000.0, 63_000.0, plot.top(), plot.bottom());
        let levels = vec![
            level(LevelKind::TakeProfit, 62_400.0),
            level(LevelKind::Entry, 60_000.0),
            level(LevelKind::StopLoss, 58_600.0),
            level(LevelKind::Liquidation, 55_000.0),
        ];
        (plot, scale, levels)
    }

    /// The line under the pointer belongs to the chart: only a plate takes hold, so a person can
    /// pan the chart under a level without dragging the level along.
    #[test]
    fn a_press_on_the_line_away_from_its_plate_moves_nothing() {
        let (plot, scale, levels) = chart();
        let mut screen = crate::ui::render_tests::Screen::new(vec2(700.0, 500.0));
        let on_the_line = pos2(300.0, scale.y(58_600.0));
        let pulled = pos2(on_the_line.x, on_the_line.y + 40.0);
        assert_eq!(
            frame(&mut screen, vec![egui::Event::PointerMoved(on_the_line)], plot, &scale, &levels, true),
            None
        );
        assert_eq!(
            frame(&mut screen, vec![pointer(on_the_line, true)], plot, &scale, &levels, true),
            None
        );
        assert_eq!(
            frame(&mut screen, vec![egui::Event::PointerMoved(pulled)], plot, &scale, &levels, true),
            None,
            "the chart pans, the level stays"
        );
        assert_eq!(
            frame(&mut screen, vec![pointer(pulled, false)], plot, &scale, &levels, true),
            None,
            "a press on the line is not a level drop"
        );
    }

    #[test]
    fn a_stop_follows_the_pointer_and_is_reported_when_it_is_let_go() {
        let (plot, scale, levels) = chart();
        let mut screen = crate::ui::render_tests::Screen::new(vec2(700.0, 500.0));
        let at = plate_at(plot, 20.0, scale.y(58_600.0));
        let dropped = at.y + 40.0;

        frame(
            &mut screen,
            vec![egui::Event::PointerMoved(at)],
            plot,
            &scale,
            &levels,
            true,
        );
        // Nothing is reported while the pointer is down and moving: only letting go is a level.
        assert_eq!(
            frame(
                &mut screen,
                vec![pointer(at, true)],
                plot,
                &scale,
                &levels,
                true
            ),
            None
        );
        for step in 1..=4 {
            let y = at.y + (dropped - at.y) * step as f32 / 4.0;
            assert_eq!(
                frame(
                    &mut screen,
                    vec![egui::Event::PointerMoved(pos2(at.x, y))],
                    plot,
                    &scale,
                    &levels,
                    true,
                ),
                None,
                "a line still held is not a change"
            );
        }
        let moved = frame(
            &mut screen,
            vec![pointer(pos2(at.x, dropped), false)],
            plot,
            &scale,
            &levels,
            true,
        )
        .expect("the stop let go on a new price is reported");
        let moved = match moved {
            LevelMove::Stop(stop) => stop,
            other => panic!("a stop, not an order: {other:?}"),
        };
        assert_eq!(moved.stop, Stop::StopLoss);
        // It lands on the market's tick, where the pointer let go.
        let expected = (scale.price(dropped) / 0.1).round() * 0.1;
        assert!(
            (moved.price - expected).abs() < 0.05,
            "{moved:?} {expected}"
        );
        assert!(moved.price < 58_600.0, "the line went down: {moved:?}");
    }

    /// A resting limit order is grabbed like a stop and comes back as an amend of that order: its
    /// id, the size the amend keeps, and the price it was let go at.
    #[test]
    fn a_resting_limit_comes_back_as_an_amend_of_its_order() {
        use crate::service::market::venue_account::OrderCategory;
        let plot = Rect::from_min_size(pos2(0.0, 0.0), vec2(600.0, 400.0));
        let scale = PriceScale::linear(54_000.0, 63_000.0, plot.top(), plot.bottom());
        let levels = vec![AccountLevel {
            qty: 0.5,
            order_id: Some("order-7".to_owned()),
            client_id: None,
            share: None,
            market: Some(OrderCategory::Linear),
            ..level(LevelKind::Limit, 60_500.0)
        }];
        let mut screen = crate::ui::render_tests::Screen::new(vec2(700.0, 500.0));
        let at = plate_at(plot, 20.0, scale.y(60_500.0));
        frame(
            &mut screen,
            vec![egui::Event::PointerMoved(at)],
            plot,
            &scale,
            &levels,
            true,
        );
        frame(
            &mut screen,
            vec![pointer(at, true)],
            plot,
            &scale,
            &levels,
            true,
        );
        for step in 1..=4 {
            frame(
                &mut screen,
                vec![egui::Event::PointerMoved(pos2(
                    at.x,
                    at.y - 10.0 * step as f32,
                ))],
                plot,
                &scale,
                &levels,
                true,
            );
        }
        let moved = frame(
            &mut screen,
            vec![pointer(pos2(at.x, at.y - 40.0), false)],
            plot,
            &scale,
            &levels,
            true,
        )
        .expect("the order let go on a new price is reported");
        match moved {
            LevelMove::Order(order) => {
                assert_eq!(order.order_id, "order-7");
                assert_eq!(order.qty, 0.5);
                assert!(order.price > 60_500.0, "{order:?}");
            }
            other => panic!("an amend, not a stop: {other:?}"),
        }
    }

    #[test]
    fn what_is_not_the_position_s_own_stop_is_not_grabbed() {
        let (plot, scale, levels) = chart();
        for price in [60_000.0, 55_000.0] {
            let mut screen = crate::ui::render_tests::Screen::new(vec2(700.0, 500.0));
            let at = plate_at(plot, 20.0, scale.y(price));
            frame(
                &mut screen,
                vec![egui::Event::PointerMoved(at)],
                plot,
                &scale,
                &levels,
                true,
            );
            frame(
                &mut screen,
                vec![pointer(at, true)],
                plot,
                &scale,
                &levels,
                true,
            );
            for step in 1..=4 {
                frame(
                    &mut screen,
                    vec![egui::Event::PointerMoved(pos2(
                        at.x,
                        at.y + 10.0 * step as f32,
                    ))],
                    plot,
                    &scale,
                    &levels,
                    true,
                );
            }
            assert_eq!(
                frame(
                    &mut screen,
                    vec![pointer(pos2(at.x, at.y + 40.0), false)],
                    plot,
                    &scale,
                    &levels,
                    true,
                ),
                None,
                "{price} is read, never moved"
            );
        }
    }

    #[test]
    fn a_key_that_may_not_trade_draws_the_lines_and_moves_none() {
        let (plot, scale, levels) = chart();
        let mut screen = crate::ui::render_tests::Screen::new(vec2(700.0, 500.0));
        let at = plate_at(plot, 20.0, scale.y(58_600.0));
        frame(
            &mut screen,
            vec![egui::Event::PointerMoved(at)],
            plot,
            &scale,
            &levels,
            false,
        );
        frame(
            &mut screen,
            vec![pointer(at, true)],
            plot,
            &scale,
            &levels,
            false,
        );
        frame(
            &mut screen,
            vec![egui::Event::PointerMoved(pos2(at.x, at.y + 20.0))],
            plot,
            &scale,
            &levels,
            false,
        );
        assert_eq!(
            frame(
                &mut screen,
                vec![pointer(pos2(at.x, at.y + 40.0), false)],
                plot,
                &scale,
                &levels,
                false,
            ),
            None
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
            color(&level(LevelKind::TrailingStop, 1.0), &palette),
            palette.stop_loss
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
                order_id: None,
                client_id: None,
                share: None,
            },
            AccountLevel {
                kind: LevelKind::TakeProfit,
                price: 62_000.0,
                side: LevelSide::Buy,
                qty: 0.0,
                coin: "BTC".to_owned(),
                pnl: None,
                market: None,
                order_id: None,
                client_id: None,
                share: None,
            },
            AccountLevel {
                kind: LevelKind::Entry,
                price: 60_000.0,
                side: LevelSide::Buy,
                qty: 0.0,
                coin: "BTC".to_owned(),
                pnl: Some(842.5),
                market: None,
                order_id: None,
                client_id: None,
                share: None,
            },
            AccountLevel {
                kind: LevelKind::StopLoss,
                price: 59_400.0,
                side: LevelSide::Buy,
                qty: 0.0,
                coin: "BTC".to_owned(),
                pnl: None,
                market: None,
                order_id: None,
                client_id: None,
                share: None,
            },
            AccountLevel {
                kind: LevelKind::Limit,
                price: 58_900.0,
                side: LevelSide::Buy,
                qty: 0.5,
                coin: "BTC".to_owned(),
                pnl: None,
                market: None,
                order_id: None,
                client_id: None,
                share: None,
            },
            AccountLevel {
                kind: LevelKind::Liquidation,
                price: 55_100.0,
                side: LevelSide::Buy,
                qty: 0.0,
                coin: "BTC".to_owned(),
                pnl: None,
                market: None,
                order_id: None,
                client_id: None,
                share: None,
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
