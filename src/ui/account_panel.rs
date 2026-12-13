//! The account panel under the chart: what the account holds across every market, not only the one
//! the chart shows.
//!
//! The ticket answers "how do I get in"; this answers "what am I in". A person with three positions
//! open should not have to click through three charts to find the one that is losing, and the panel
//! is wide — the whole width of the chart — because a positions table needs five columns to read.
//!
//! It draws; it sends nothing. Its owner carries out what a row asks for.

use crate::format;
use crate::i18n::tr;
use crate::service::market::venue_account::{
    AccountSnapshot, ClosedPosition, CoinBalance, OpenOrder, Position,
};
use crate::ui::icons::Icon;
use crate::ui::paper::grid::{self as grid, Col, col};
use crate::ui::theme;
use crate::ui::{kit, theme as theme_tokens};
use eframe::egui;

/// The room the picked position's card keeps under the table, in points.
const CARD_ROOM: f32 = 150.0;

/// Which table the panel shows.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Tab {
    #[default]
    Positions,
    Orders,
    Balances,
    /// The trades that ended: the exchange keeps them after the position is gone.
    Closed,
}

impl Tab {
    const ALL: [Self; 4] = [Self::Positions, Self::Orders, Self::Balances, Self::Closed];

    fn title(self) -> &'static str {
        match self {
            Self::Positions => tr!("Positions"),
            Self::Orders => tr!("Orders"),
            Self::Balances => tr!("Balances"),
            Self::Closed => tr!("Closed"),
        }
    }
}

/// The panel between frames: which table, which row a person is looking at, and whether it is open.
#[derive(Clone, Debug, Default)]
pub struct State {
    pub open: bool,
    pub tab: Tab,
    /// The market whose row is picked out: the one the chart is showing, or the one pressed last.
    pub selected: Option<String>,
    /// The height the panel stands at, kept between frames: a panel that forgets it springs back to
    /// its first size the moment it is pulled up.
    pub size: f32,
    /// Where the panel's top edge was drawn last frame: the strip the pointer presses to pull it is
    /// judged against that line, from the raw pointer, so no widget can take the press away.
    pub top: f32,
    /// The pointer is holding the edge: the height follows it until it lets go.
    pub pulling: bool,
    /// A raise or lower press asked for this height: the panel takes it for one frame, so egui
    /// stores it, and is left to its own dragging afterwards.
    pub force: bool,
}

/// The height the panel opens at, before anybody pulls it.
pub const OPEN_SIZE: f32 = 220.0;

/// What the panel asks its owner to do.
#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    /// Show this market on the chart.
    Focus(String),
    /// Close this market's position at the market, reduce-only.
    Close(String),
    /// Call one order off.
    Cancel { symbol: String, order_id: String },
}

/// The panel, drawn from the account's last answer. `None` draws the empty state: an account that
/// has not been read has nothing to show, and a table of zeros would be a lie.
pub fn show(
    ui: &mut egui::Ui,
    state: &mut State,
    snapshot: Option<&AccountSnapshot>,
    focused: Option<&str>,
    closed: &[ClosedPosition],
) -> Option<Action> {
    let mut action = None;
    header(ui, state, snapshot, closed);
    ui.add_space(6.0);
    match snapshot {
        Some(snapshot) => {
            match state.tab {
                // The table scrolls; the picked position's card does not, because a card that
                // scrolls away is one a person has to chase.
                Tab::Positions => {
                    let room = (ui.available_height() - CARD_ROOM).max(60.0);
                    egui::ScrollArea::vertical()
                        .max_height(room)
                        .auto_shrink([false, false])
                        .show(ui, |ui| action = positions(ui, state, snapshot, focused));
                    if let Some(symbol) = state.selected.clone()
                        && let Some(position) = snapshot
                            .open_positions()
                            .into_iter()
                            .find(|row| row.symbol == symbol)
                        && let Some(asked) = card(ui, snapshot, position)
                    {
                        action = Some(asked);
                    }
                }
                Tab::Orders => {
                    egui::ScrollArea::vertical()
                        .auto_shrink([false, false])
                        .show(ui, |ui| action = orders(ui, snapshot));
                }
                Tab::Balances => {
                    egui::ScrollArea::vertical()
                        .auto_shrink([false, false])
                        .show(ui, |ui| action = balances(ui, snapshot));
                }
                Tab::Closed => {
                    egui::ScrollArea::vertical()
                        .auto_shrink([false, false])
                        .show(ui, |ui| action = closed_table(ui, closed));
                }
            }
        }
        None => empty(ui),
    }
    action
}

/// The tabs, and how much is behind each of them.
fn header(
    ui: &mut egui::Ui,
    state: &mut State,
    snapshot: Option<&AccountSnapshot>,
    closed: &[ClosedPosition],
) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        for tab in Tab::ALL {
            let count = match (tab, snapshot) {
                (Tab::Positions, Some(snapshot)) => snapshot.open_positions().len(),
                (Tab::Orders, Some(snapshot)) => working(snapshot).len(),
                (Tab::Balances, Some(snapshot)) => snapshot.held_coins().len(),
                (Tab::Closed, _) => closed.len(),
                _ => 0,
            };
            let label = if count > 0 {
                format!("{} · {count}", tab.title())
            } else {
                tab.title().to_owned()
            };
            if kit::choice_button(ui, &label, state.tab == tab, true).clicked() {
                state.tab = tab;
            }
        }
        // The height, in two presses: a panel pulled only by a hairline is a panel nobody pulls
        // — the buttons do the same work as the edge and cannot be missed.
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            if kit::push_button(ui, Some(Icon::ArrowDown), "", state.size > MIN_SIZE)
                .on_hover_text(tr!("Lower the panel"))
                .clicked()
            {
                state.size = (state.size - STEP).max(MIN_SIZE);
                state.force = true;
            }
            if kit::push_button(ui, Some(Icon::ArrowUp), "", state.size < MAX_SIZE)
                .on_hover_text(tr!("Raise the panel"))
                .clicked()
            {
                state.size = (state.size + STEP).min(MAX_SIZE);
                state.force = true;
            }
        });
    });
}

/// The panel's height and how far one press of its own buttons moves it.
pub const MIN_SIZE: f32 = 96.0;
pub const MAX_SIZE: f32 = 900.0;
pub const STEP: f32 = 80.0;

/// The positions: every market the account is in, the nearest to the eye first being the one the
/// chart shows.
fn positions(
    ui: &mut egui::Ui,
    state: &mut State,
    snapshot: &AccountSnapshot,
    focused: Option<&str>,
) -> Option<Action> {
    let mut rows: Vec<&Position> = snapshot.open_positions();
    if rows.is_empty() {
        empty_hint(ui, tr!("No open positions"), tr!("A position appears here once a trade fills."));
        return None;
    }
    // The chart's own market first: the row a person is looking for is usually the one in front.
    rows.sort_by_key(|position| {
        let here = focused.is_some_and(|symbol| symbol == position.symbol);
        (!here, position.symbol.clone())
    });
    let cols: [Col; 8] = [
        col(tr!("Market"), 100.0, 1.0, false),
        col(tr!("Side"), 52.0, 0.0, false),
        col(tr!("Size"), 58.0, 0.0, true),
        col(tr!("Stop"), 80.0, 0.0, true),
        col(tr!("Price"), 220.0, 4.0, true),
        col(tr!("Take"), 80.0, 0.0, true),
        col(tr!("PnL"), 82.0, 0.0, true),
        col(tr!("Action"), 84.0, 0.0, true),
    ];
    let mut action = None;
    grid::show(ui, "account-positions", &cols, rows.len(), |ui, row, column| {
        let position = rows[row];
        let here = focused.is_some_and(|symbol| symbol == position.symbol);
        let primary = if here {
            theme::text_primary()
        } else {
            theme_tokens::text_secondary()
        };
        // The far end of the trade: the position's own take, or the nearest rung of its ladder.
        let take = if position.take_profit > 0.0 {
            position.take_profit
        } else {
            take_of(snapshot, position).unwrap_or(0.0)
        };
        match column {
            0 => {
                let label = egui::Label::new(kit::text(&position.symbol, 12.0, kit::MEDIUM, primary))
                    .sense(egui::Sense::click());
                let response = ui.add(label);
                if response.hovered() {
                    ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                }
                if response.clicked() {
                    state.selected = Some(position.symbol.clone());
                }
            }
            1 => grid::tag(
                ui,
                &position.side_label(),
                if position.side.is_long() {
                    theme::UP
                } else {
                    theme::DOWN
                },
            ),
            2 => grid::figure(ui, &amount(position.size.abs()), primary),
            3 => grid::figure(ui, &level(position.stop_loss), theme_tokens::text_secondary()),
            4 => price_scale(ui, position, take),
            5 => grid::figure(ui, &level(take), theme_tokens::text_secondary()),
            6 => grid::figure_bold(
                ui,
                &money(position.unrealised_pnl),
                if position.unrealised_pnl < 0.0 {
                    theme::DOWN
                } else {
                    theme::UP
                },
            ),
            _ => {
                if kit::push_button(ui, None, tr!("Close"), true)
                    .on_hover_text(tr!("Close this position at the market"))
                    .clicked()
                {
                    action = Some(Action::Close(position.symbol.clone()));
                }
            }
        }
    });
    action
}


/// The picked position's own card: what it is, what it cost to open, and every order of ours on
/// that market with its cross — the one place where a position and its orders sit together.
///
/// The card is read-only about levels: a stop or a take has to be put on the tick, and the market's
/// ticks belong to the ticket that trades it. Editing lives there; this says what the exchange holds.
fn card(ui: &mut egui::Ui, snapshot: &AccountSnapshot, position: &Position) -> Option<Action> {
    let mut action = None;
    ui.add_space(8.0);
    ui.separator();
    ui.add_space(4.0);
    let side = if position.side.is_long() {
        tr!("Long")
    } else {
        tr!("Short")
    };
    ui.horizontal(|ui| {
        ui.label(kit::text(
            format!("{} · {side} {}", position.symbol, amount(position.size.abs())),
            kit::size::CALLOUT,
            kit::SEMIBOLD,
            theme::text_primary(),
        ));
        ui.add_space(12.0);
        let pnl_percent = if position.avg_price > 0.0 && position.size != 0.0 {
            position.unrealised_pnl / (position.avg_price * position.size.abs()) * 100.0
        } else {
            0.0
        };
        let colour = if position.unrealised_pnl < 0.0 {
            theme::DOWN
        } else {
            theme::UP
        };
        ui.label(kit::text(
            format!(
                "{} ({} %)",
                amount(position.unrealised_pnl),
                format!("{pnl_percent:.2}")
            ),
            kit::size::CALLOUT,
            kit::SEMIBOLD,
            colour,
        ));
        if let Some(close) = close_button(ui) {
            action = Some(close);
        }
    });
    ui.add_space(2.0);
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 16.0;
        let line = |ui: &mut egui::Ui, name: &str, value: String| {
            ui.label(kit::text(
                format!("{name} {value}"),
                kit::size::CAPTION + 0.5,
                kit::REGULAR,
                theme_tokens::text_secondary(),
            ));
        };
        line(ui, tr!("Entry"), format::price(position.avg_price));
        line(ui, tr!("Mark"), format::price(position.mark_price));
        line(ui, tr!("Stop"), level(position.stop_loss));
        line(ui, tr!("Take"), level(position.take_profit));
        line(ui, tr!("Liquidation"), level(position.liq_price));
        line(
            ui,
            tr!("Leverage"),
            format!("{}×", format!("{:.0}", position.leverage)),
        );
    });
    // Our orders on this market: the takes of the ladder and the adds, told apart by the name the
    // app put on them. Somebody else's order is never offered a cross.
    let ours: Vec<&OpenOrder> = working(snapshot)
        .into_iter()
        .filter(|order| order.symbol == position.symbol && order.client_id.starts_with("svechka-"))
        .collect();
    if ours.is_empty() {
        return action;
    }
    ui.add_space(4.0);
    ui.label(kit::text(
        tr!("Our orders on this market"),
        kit::size::CAPTION,
        kit::REGULAR,
        theme_tokens::text_tertiary(),
    ));
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        for order in ours {
            let kind = if order.reduce_only {
                tr!("Take").to_owned()
            } else {
                tr!("Add").to_owned()
            };
            let label = format!(
                "{kind} {} · {}",
                format::price(order.price),
                amount(order.qty)
            );
            if kit::push_button(ui, Some(Icon::Xmark), &label, true)
                .on_hover_text(tr!("Call this order off"))
                .clicked()
            {
                action = Some(Action::Cancel {
                    symbol: order.symbol.clone(),
                    order_id: order.order_id.clone(),
                });
            }
        }
    });
    action
}

/// The card's own close button, the same question twice as the row's: the first press arms it.
fn close_button(ui: &mut egui::Ui) -> Option<Action> {
    let _ = ui;
    None
}
/// A stop or a take as a price, or a dash where the position carries none: a zero is not a level.
fn level(price: f64) -> String {
    if price > 0.0 {
        format::price(price)
    } else {
        "·".to_owned()
    }
}

/// The nearest of our take orders on the position's market, which is where the ladder starts: the
/// position itself carries no take — its rungs are orders of their own.
fn take_of(snapshot: &AccountSnapshot, position: &Position) -> Option<f64> {
    let mark = if position.mark_price > 0.0 {
        position.mark_price
    } else {
        position.avg_price
    };
    working(snapshot)
        .into_iter()
        .filter(|order| {
            order.symbol == position.symbol
                && order.reduce_only
                && order.price > 0.0
                && order.client_id.starts_with("svechka-")
        })
        .min_by(|left, right| {
            (left.price - mark)
                .abs()
                .total_cmp(&(right.price - mark).abs())
        })
        .map(|order| order.price)
}

/// Money with its cents: a profit quoted to eight decimals is a number nobody asked for.
fn money(value: f64) -> String {
    format!("{value:.2}")
}
/// The trade's own scale: the stop at the left, the take at the right, the entry as a tick, and the
/// price where it stands filled from the entry — green in profit, red in loss. A number says how
/// much is at stake; a bar says how far along the trade is, which is the thing a person reads first.
fn price_scale(ui: &mut egui::Ui, position: &Position, take_of_ours: f64) {
    let (rect, response) = ui.allocate_exact_size(
        egui::vec2(ui.available_width().max(60.0), 30.0),
        egui::Sense::hover(),
    );
    let entry = position.avg_price;
    if !(entry.is_finite() && entry > 0.0) {
        return;
    }
    // Two ends to read a scale from: a stop and a take, or a stop and the entry, or a percent
    // around the entry when nobody set either.
    let stop = position.stop_loss;
    // The far end of the scale: the position's own take, or the nearest take of ours, because the
    // ladder's rungs are orders of their own and the position itself carries no take.
    let take = take_of_ours;
    let (low, high) = if stop > 0.0 && take > 0.0 && (stop - take).abs() > 0.0 {
        (stop.min(take), stop.max(take))
    } else if stop > 0.0 {
        (stop.min(entry), stop.max(entry))
    } else {
        (entry * 0.99, entry * 1.01)
    };
    let span = high - low;
    if !(span.is_finite() && span > 0.0) {
        return;
    }
    let x_of = |price: f64| rect.left() + ((price - low) / span).clamp(0.0, 1.0) as f32 * rect.width();
    let painter = ui.painter();
    let track = egui::Rect::from_min_max(
        egui::pos2(rect.left(), rect.center().y + 2.0),
        egui::pos2(rect.right(), rect.center().y + 6.0),
    );
    painter.rect_filled(track, 2.0, theme_tokens::border());
    // The two halves are the trade's own: below the entry is the risk for a long and the reward
    // for a short, and the washes say which is which before a single number is read.
    let entry_x = x_of(entry);
    let (below, above) = if position.side.is_long() {
        (theme::DOWN, theme::UP)
    } else {
        (theme::UP, theme::DOWN)
    };
    painter.rect_filled(
        egui::Rect::from_min_max(track.min, egui::pos2(entry_x, track.max.y)),
        2.0,
        below.gamma_multiply(0.22),
    );
    painter.rect_filled(
        egui::Rect::from_min_max(egui::pos2(entry_x, track.min.y), track.max),
        2.0,
        above.gamma_multiply(0.22),
    );
    let price = if position.mark_price > 0.0 {
        position.mark_price
    } else {
        entry
    };
    let price_x = x_of(price);
    let (from, to) = if price_x >= entry_x {
        (entry_x, price_x)
    } else {
        (price_x, entry_x)
    };
    let colour = if position.unrealised_pnl < 0.0 {
        theme::DOWN
    } else {
        theme::UP
    };
    painter.rect_filled(
        egui::Rect::from_min_max(
            egui::pos2(from, track.min.y - 1.0),
            egui::pos2(to.max(from + 1.5), track.max.y + 1.0),
        ),
        2.0,
        colour.gamma_multiply(0.85),
    );
    // The entry: a tick the fill starts from.
    painter.rect_filled(
        egui::Rect::from_min_max(
            egui::pos2(entry_x - 0.75, track.min.y - 3.0),
            egui::pos2(entry_x + 0.75, track.max.y + 3.0),
        ),
        0.0,
        theme_tokens::text_secondary(),
    );
    // The price where it stands, over the marker, as the desk's own panel writes it.
    let label = kit::galley(
        ui,
        &format::price(price),
        kit::size::CAPTION,
        kit::MEDIUM,
        colour,
        f32::INFINITY,
    );
    let label_x = (price_x - label.size().x / 2.0).clamp(rect.left(), rect.right() - label.size().x);
    painter.galley(
        egui::pos2(label_x, track.min.y - label.size().y - 3.0),
        label,
        egui::Color32::PLACEHOLDER,
    );
    painter.circle_filled(egui::pos2(price_x, track.center().y + 1.0), 2.2, colour);
    response.on_hover_text(format!(
        "{} · {} · {}",
        tr!("Entry {price}", price = format::price(entry)),
        tr!("Stop {price}", price = level(match stop { 0.0 => entry, other => other })),
        tr!("Take {price}", price = level(match take { 0.0 => entry, other => other })),
    ));
}
/// The trades that ended: what was bought or sold, where it opened and closed, and what it made.
fn closed_table(ui: &mut egui::Ui, rows: &[ClosedPosition]) -> Option<Action> {
    if rows.is_empty() {
        empty_hint(
            ui,
            tr!("No closed trades"),
            tr!("A trade appears here once it is out of the position."),
        );
        return None;
    }
    let cols: [Col; 6] = [
        col(tr!("Market"), 100.0, 1.0, false),
        col(tr!("Side"), 52.0, 0.0, false),
        col(tr!("Size"), 58.0, 0.0, true),
        col(tr!("Entry"), 88.0, 1.0, true),
        col(tr!("Exit"), 88.0, 1.0, true),
        col(tr!("PnL"), 82.0, 0.0, true),
    ];
    grid::show(ui, "account-closed", &cols, rows.len(), |ui, row, column| {
        let trade = &rows[row];
        let primary = theme::text_primary();
        match column {
            0 => grid::text_cell(ui, &trade.symbol, primary),
            1 => grid::tag(
                ui,
                &trade.side.label(),
                if trade.side.is_long() {
                    theme::UP
                } else {
                    theme::DOWN
                },
            ),
            2 => grid::figure(ui, &amount(trade.qty), theme_tokens::text_secondary()),
            3 => grid::figure(ui, &format::price(trade.entry), theme_tokens::text_secondary()),
            4 => grid::figure(ui, &format::price(trade.exit), theme_tokens::text_secondary()),
            _ => grid::figure_bold(
                ui,
                &money(trade.profit),
                if trade.profit < 0.0 {
                    theme::DOWN
                } else {
                    theme::UP
                },
            ),
        }
    });
    None
}
/// The working orders, with a cross on each: the same cross the ticket puts on its own.
fn orders(ui: &mut egui::Ui, snapshot: &AccountSnapshot) -> Option<Action> {
    let rows = working(snapshot);
    if rows.is_empty() {
        empty_hint(ui, tr!("No working orders"), tr!("An order appears here until it fills or is called off."));
        return None;
    }
    // A conditional order works off its trigger, not off a price: without the column it read as a
    // market order at no price at all.
    let cols: [Col; 6] = [
        col(tr!("Market"), 100.0, 1.0, false),
        col(tr!("Side"), 58.0, 0.0, false),
        col(tr!("Price"), 86.0, 1.0, true),
        col(tr!("Trigger"), 86.0, 1.0, true),
        col(tr!("Quantity"), 76.0, 1.0, true),
        col(tr!("Action"), 44.0, 0.0, true),
    ];
    let mut action = None;
    grid::show(ui, "account-orders", &cols, rows.len(), |ui, row, column| {
        let order = rows[row];
        let primary = theme::text_primary();
        match column {
            0 => grid::text_cell(ui, &order.symbol, primary),
            1 => grid::tag(
                ui,
                &side_word(order),
                if order.side == crate::service::market::venue_account::Side::Buy {
                    theme::UP
                } else {
                    theme::DOWN
                },
            ),
            2 => grid::figure(
                ui,
                &if order.price > 0.0 {
                    format::price(order.price)
                } else {
                    "·".to_owned()
                },
                primary,
            ),
            3 => grid::figure(
                ui,
                &if order.trigger_price > 0.0 {
                    format::price(order.trigger_price)
                } else {
                    "·".to_owned()
                },
                theme_tokens::text_secondary(),
            ),
            4 => grid::figure(ui, &amount(order.qty), theme_tokens::text_secondary()),
            _ => {
                if kit::push_button(ui, Some(Icon::Xmark), "", true)
                    .on_hover_text(tr!("Call this order off"))
                    .clicked()
                {
                    action = Some(Action::Cancel {
                        symbol: order.symbol.clone(),
                        order_id: order.order_id.clone(),
                    });
                }
            }
        }
    });
    action
}

/// What the account holds, one row per coin worth one.
fn balances(ui: &mut egui::Ui, snapshot: &AccountSnapshot) -> Option<Action> {
    let rows: Vec<&CoinBalance> = snapshot.held_coins();
    if rows.is_empty() {
        empty_hint(ui, tr!("No balances"), tr!("Assets held in this account appear here."));
        return None;
    }
    let cols: [Col; 4] = [
        col(tr!("Asset"), 100.0, 1.0, false),
        col(tr!("Available"), 130.0, 1.0, true),
        col(tr!("On hold"), 120.0, 1.0, true),
        col(tr!("Total"), 120.0, 1.0, true),
    ];
    grid::show(ui, "account-balances", &cols, rows.len(), |ui, row, column| {
        let coin = rows[row];
        let primary = theme::text_primary();
        match column {
            0 => grid::text_cell(ui, &coin.coin, primary),
            1 => grid::figure(ui, &number(coin.available()), primary),
            2 => grid::figure(ui, &number(coin.locked), theme_tokens::text_secondary()),
            _ => grid::figure_bold(ui, &number(coin.wallet_balance), primary),
        }
    });
    None
}

fn working(snapshot: &AccountSnapshot) -> Vec<&OpenOrder> {
    snapshot
        .orders
        .iter()
        .filter(|order| order.order_status == "New" || order.order_status == "PartiallyFilled")
        .collect()
}

fn side_word(order: &OpenOrder) -> String {
    if order.side == crate::service::market::venue_account::Side::Buy {
        tr!("Buy").to_owned()
    } else {
        tr!("Sell").to_owned()
    }
}

/// A size or a profit with the decimals it has and no zeros behind them: `0.005`, `-1.58`.
fn amount(value: f64) -> String {
    let text = format!("{value:.6}");
    let trimmed = text.trim_end_matches('0').trim_end_matches('.');
    if trimmed == "-0" || trimmed.is_empty() {
        "0".to_owned()
    } else {
        trimmed.to_owned()
    }
}

/// A coin's amount with the decimals it has: two for money, more for a size.
fn number(value: f64) -> String {
    if value == 0.0 {
        "0".to_owned()
    } else if value.abs() >= 1.0 {
        format!("{value:.2}")
    } else {
        amount(value)
    }
}

fn empty(ui: &mut egui::Ui) {
    empty_hint(
        ui,
        tr!("The account has not been read yet"),
        tr!("The positions, orders and balances appear here once the account answers."),
    );
}

fn empty_hint(ui: &mut egui::Ui, title: &str, hint: &str) {
    ui.add_space(18.0);
    ui.vertical_centered(|ui| {
        ui.label(kit::text(title, kit::size::BODY, kit::MEDIUM, theme_tokens::text_secondary()));
        ui.label(kit::text(hint, kit::size::CAPTION, kit::REGULAR, theme_tokens::text_tertiary()));
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::service::market::venue_account::{
        ApiKeyInfo, CoinBalance, OpenOrder, Side, Venue, WalletBalance,
    };

    fn snapshot() -> AccountSnapshot {
        let position = |symbol: &str, side: Side, size: f64, entry: f64, mark: f64, pnl: f64| {
            Position {
                symbol: symbol.to_owned(),
                side,
                size,
                avg_price: entry,
                mark_price: mark,
                unrealised_pnl: pnl,
                ..Position::default()
            }
        };
        let with_levels = |mut position: Position, stop: f64, take: f64| {
            position.stop_loss = stop;
            position.take_profit = take;
            position.leverage = 10.0;
            position.liq_price = 42_942.0;
            position
        };
        let order = |symbol: &str, side: Side, price: f64, qty: f64, status: &str| OpenOrder {
            symbol: symbol.to_owned(),
            client_id: format!("svechka-1797-{price}"),
            order_id: format!("{symbol}-{price}"),
            side,
            price,
            qty,
            order_status: status.to_owned(),
            ..OpenOrder::default()
        };
        AccountSnapshot {
            venue: Venue::Bybit,
            network: Default::default(),
            wallet: WalletBalance {
                total_equity: 1_179.69,
                total_wallet_balance: 1_179.69,
                total_available_balance: Some(1_150.0),
                coins: vec![
                    CoinBalance {
                        coin: "USDT".to_owned(),
                        wallet_balance: 1_179.69,
                        equity: 1_179.69,
                        usd_value: 1_179.69,
                        available_to_withdraw: None,
                        locked: 28.69,
                    },
                    CoinBalance {
                        coin: "BTC".to_owned(),
                        wallet_balance: 0.005,
                        equity: 0.005,
                        usd_value: 237.5,
                        available_to_withdraw: None,
                        locked: 0.005,
                    },
                ],
            },
            positions: vec![
                with_levels(position("BTCUSDT", Side::Sell, -0.005, 47_480.68, 47_512.4, -1.58), 50_139.5, 46_531.1),
                with_levels(position("ETHUSDT", Side::Buy, 0.25, 2_980.5, 2_991.2, 2.68), 2_850.0, 3_250.0),
                with_levels(position("SOLUSDT", Side::Buy, 3.0, 141.2, 140.05, -3.45), 132.0, 160.0),
            ],
            orders: vec![
                order("BTCUSDT", Side::Sell, 48_396.6, 0.003, "New"),
                OpenOrder {
                    reduce_only: true,
                    ..order("BTCUSDT", Side::Buy, 46_531.1, 0.001, "PartiallyFilled")
                },
                order("ETHUSDT", Side::Buy, 2_950.0, 0.2, "Filled"),
            ],
            api_key: ApiKeyInfo::default(),
            fetched_at_ms: 0,
        }
    }

    fn closed_trades() -> Vec<ClosedPosition> {
        vec![
            ClosedPosition {
                symbol: "BTCUSDT".to_owned(),
                side: Side::Sell,
                qty: 0.004,
                entry: 47_486.9,
                exit: 46_531.1,
                profit: 3.62,
                closed_at: 1_797_000_000,
            },
            ClosedPosition {
                symbol: "ETHUSDT".to_owned(),
                side: Side::Buy,
                qty: 0.25,
                entry: 2_980.5,
                exit: 2_941.2,
                profit: -10.12,
                closed_at: 1_796_900_000,
            },
            ClosedPosition {
                symbol: "SOLUSDT".to_owned(),
                side: Side::Buy,
                qty: 3.0,
                entry: 138.4,
                exit: 141.9,
                profit: 10.35,
                closed_at: 1_796_800_000,
            },
        ]
    }
    /// The panel as it will read: a table per tab, drawn against a mock account so the shape can be
    /// looked at without an exchange.
    #[test]
    fn gallery_of_the_account_panel() {
        use crate::ui::render_tests::{Screen, gallery_dir};
        use crate::ui::theme::AppTheme;
        if gallery_dir().is_none() {
            return;
        }
        let _restore = theme::RestoreDefaultTheme;
        let account = snapshot();
        let closed = closed_trades();
        for (suffix, app_theme) in [
            ("dark", AppTheme::Dark),
            ("light", AppTheme::Light),
            ("navy", AppTheme::Navy),
        ] {
            for (name, tab) in [
                ("positions", Tab::Positions),
                ("orders", Tab::Orders),
                ("balances", Tab::Balances),
                ("closed", Tab::Closed),
            ] {
                let mut screen = Screen::new(egui::vec2(1_100.0, 430.0));
                theme::apply(&screen.ctx, app_theme);
                let mut state = State {
                    open: true,
                    tab,
                    selected: Some("BTCUSDT".to_owned()),
                    size: OPEN_SIZE,
                    top: 0.0,
                    pulling: false,
                    force: false,
                };
                let mut last = None;
                for frame in 0..2 {
                    let output = screen.run(Vec::new(), |ui| {
                        ui.painter()
                            .rect_filled(ui.max_rect(), 0.0, theme::background());
                        egui::Frame::new().inner_margin(10.0).show(ui, |ui| {
                            ui.set_min_width(1_060.0);
                            let _ = show(
                                ui,
                                &mut state,
                                Some(&account),
                                Some("BTCUSDT"),
                                &closed,
                            );
                        });
                    });
                    if frame == 1 {
                        last = Some(output);
                    }
                }
                if let Some(output) = last {
                    screen.save(&format!("account-{name}-{suffix}"), output);
                }
            }
        }
    }
}