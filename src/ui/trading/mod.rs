//! The order ticket as a right-hand panel: the focused market, the side, a limit or a market, the
//! price, the size and the protection, in one column. It draws; it sends nothing. Its owner starts
//! the check and the order from the actions it returns, so no press of the panel's own reaches an
//! exchange.
//!
//! Two steps are kept from the account page's card: the big button only arms the ticket, and a
//! second, warning-signed press sends what the confirmation line spells out.

use crate::i18n::tr;
use crate::service::market::bybit_trading::Kind;
use crate::service::market::instruments::TradingRules;
use crate::service::market::order_form::OrderForm;
use crate::service::market::venue_account::{Network, Side, Venue};
use crate::ui::icons::Icon;
use crate::ui::{kit, theme};

/// What a figure the exchange has not given us shows as.
const DASH: &str = "\u{2014}";
use eframe::egui;

/// What the panel knows about the world it is drawn in.
pub struct TileInput<'a> {
    pub venue: Venue,
    pub network: Network,
    /// The focused market in the exchange's own spelling; `None` when the chart is not a market
    /// the chosen exchange trades.
    pub symbol: Option<&'a str>,
    /// The chart's last price: the ticket's best-price button and its reference for a limit.
    pub last_price: Option<f64>,
    /// The chart's move, shown beside the price like the chart's own strip.
    pub change: Option<f64>,
    pub rules: TradingRules,
    /// What the key's account can spend, in USDT; `None` until the account has been read.
    pub available_usdt: Option<f64>,
    pub key_present: bool,
    pub busy: bool,
    /// The last check or send's answer, and whether it failed.
    pub message: Option<(String, bool)>,
    /// The open position on this market, as the account last described it.
    pub position: Option<PositionRow>,
    /// The leverage this market stands at on the exchange, when the account said so.
    pub leverage: Option<f64>,
}

/// The open position of the ticket's market, as the panel shows it. Labels are ready-made text:
/// the panel formats nothing about a position, it only puts it on screen.
#[derive(Clone, Debug)]
pub struct PositionRow {
    pub side: String,
    /// In the base coin, with the coin's own name for the row.
    pub size: f64,
    pub coin: String,
    pub avg_price: f64,
    pub mark_price: f64,
    pub pnl: f64,
    pub liq_price: f64,
}

/// The ticket's protection levels as prices, for the chart: an empty field has no level, and no
/// level draws no line.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct TicketLevels {
    pub take_profit: Option<f64>,
    pub stop_loss: Option<f64>,
}

impl TicketLevels {
    /// The levels that carry a price, in the order the panel draws them.
    pub fn pairs(self) -> impl Iterator<Item = (ProtectionLevel, f64)> {
        [
            (ProtectionLevel::TakeProfit, self.take_profit),
            (ProtectionLevel::StopLoss, self.stop_loss),
        ]
        .into_iter()
        .filter_map(|(level, price)| price.map(|price| (level, price)))
    }
}

/// Which of the ticket's two levels a line on the chart is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProtectionLevel {
    TakeProfit,
    StopLoss,
}

impl ProtectionLevel {
    /// The short word a line's plate carries, as the account's own levels write theirs.
    pub fn short(self) -> &'static str {
        match self {
            Self::TakeProfit => "TP",
            Self::StopLoss => "SL",
        }
    }
}

/// A level dropped on a new price: the ticket writes the number the chart reports.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ProtectionMove {
    pub level: ProtectionLevel,
    pub price: f64,
}

/// What the panel asks its owner to do.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TileAction {
    /// Ask the exchange whether this key may place this order.
    Check,
    /// Send it: the second press.
    Send,
    /// Close the position on this market at the market, reduce-only.
    ClosePosition,
    /// Set the position's own take profit and stop loss.
    SetStops,
    /// Take `share` of the position off at `price`, as a reduce-only limit of its own.
    PlaceTake {
        index: usize,
    },
    /// Set the market's leverage to the typed number.
    SetLeverage,
    Close,
}

/// The panel's state between frames.
#[derive(Default)]
pub struct TileState {
    pub form: OrderForm,
    /// The big button was pressed: the confirmation and the send are on show.
    pub confirming: bool,
    /// The check came back well.
    pub checked: bool,
    /// The position's own take profit and stop loss, typed, and whether their block is open.
    pub position_take_profit: String,
    pub position_stop_loss: String,
    pub stops_open: bool,
    /// The close button was pressed once: the market order waits for its second press.
    pub closing: bool,
    /// The shares a position is taken off in: a price and a percent of the size each, three rows
    /// as a person sets them. They are orders of their own when placed, not levels of the position.
    pub takes: [TakeRow; TAKE_ROWS],
    /// The leverage typed for this market; empty until the person sets one.
    pub leverage: String,
}

/// How many take profits a position may be split into.
pub const TAKE_ROWS: usize = 3;

/// One share: a typed price and a typed percent of the position's size.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TakeRow {
    pub price: String,
    pub percent: String,
}

impl TileState {
    /// Every field changed under the confirmation: arm it again before anything is sent. A level
    /// moved by dragging its line on the chart arrives through the same door.
    pub fn disarm(&mut self) {
        self.confirming = false;
        self.checked = false;
    }
}

/// Draws the panel. It reads the form and reports what was asked; nothing leaves the process.
pub fn show(ui: &mut egui::Ui, state: &mut TileState, input: &TileInput) -> Option<TileAction> {
    let mut action = None;
    egui::ScrollArea::vertical()
        .auto_shrink([false, false])
        .show(ui, |ui| {
            if header(ui, input) {
                action = Some(TileAction::Close);
                return;
            }
            ui.add_space(10.0);
            let Some(symbol) = input.symbol else {
                hint(
                    ui,
                    tr!("The chart's market is not one this exchange trades.").to_owned(),
                );
                return;
            };
            action = body(ui, state, input, symbol, action);
        });
    action
}

/// The market, its price and the close button. Returns whether the panel was closed.
fn header(ui: &mut egui::Ui, input: &TileInput) -> bool {
    let mut closed = false;
    ui.horizontal(|ui| {
        ui.label(kit::text(
            input.symbol.unwrap_or("—"),
            kit::size::TITLE2,
            kit::BOLD,
            theme::text_primary(),
        ));
        ui.add_space(6.0);
        kit::status_badge(ui, input.network.label(), kit::Tone::Neutral);
        ui.add_space(4.0);
        kit::status_badge(ui, tr!("Perpetual"), kit::Tone::Neutral);
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if kit::push_button(ui, Some(Icon::Xmark), "", true).clicked() {
                closed = true;
            }
            ui.add_space(6.0);
            ui.label(kit::text(
                tr!("Order"),
                kit::size::CAPTION,
                kit::REGULAR,
                theme::text_tertiary(),
            ));
        });
    });
    ui.horizontal(|ui| {
        ui.label(kit::text(
            input
                .last_price
                .map(crate::format::price)
                .unwrap_or_else(|| "—".to_owned()),
            kit::size::HEADLINE,
            kit::BOLD,
            theme::text_primary(),
        ));
        if let Some(change) = input.change {
            ui.label(kit::text(
                format!("{change:+.2}%"),
                kit::size::CALLOUT,
                kit::REGULAR,
                if change < 0.0 { theme::DOWN } else { theme::UP },
            ));
        }
    });
    ui.add_space(4.0);
    hint(
        ui,
        tr!("The ticket sends to the perpetuals; the chart draws a spot market.").to_owned(),
    );
    if !input.key_present {
        ui.add_space(6.0);
        hint(
            ui,
            tr!(
                "No {venue} key is saved for {network}: add one in Settings ▸ API keys.",
                venue = input.venue.label(),
                network = input.network.label()
            ),
        );
    }
    closed
}

fn body(
    ui: &mut egui::Ui,
    state: &mut TileState,
    input: &TileInput,
    symbol: &str,
    action: Option<TileAction>,
) -> Option<TileAction> {
    let mut action = action;
    if side_row(ui, &mut state.form.side) {
        state.disarm();
    }
    ui.add_space(8.0);
    let before = state.form.kind;
    kit::segmented(
        ui,
        egui::Id::new("tile-kind"),
        &[(Kind::Limit, tr!("Limit")), (Kind::Market, tr!("Market"))],
        &mut state.form.kind,
    );
    if before != state.form.kind {
        // A size a slider picked belongs to the price it was picked at.
        state.form.percent = 0.0;
        state.disarm();
    }
    ui.add_space(10.0);

    let price = price_of(state, input);
    let available = input.available_usdt.unwrap_or(0.0);

    // The limit price, with the chart's own price one press away.
    ui.horizontal(|ui| {
        ui.label(kit::text(
            tr!("Limit price"),
            kit::size::CALLOUT + 1.0,
            kit::SEMIBOLD,
            theme::text_secondary(),
        ));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if kit::push_button(
                ui,
                Some(Icon::Bolt),
                tr!("Last"),
                input.last_price.is_some(),
            )
            .clicked()
                && let Some(last) = input.last_price
            {
                state.form.price = number(last);
                state.form.percent = 0.0;
                state.disarm();
            }
            ui.add_space(6.0);
            ui.label(kit::text(
                tr!(
                    "Last {price}",
                    price = input
                        .last_price
                        .map(crate::format::price)
                        .unwrap_or_else(|| "—".to_owned())
                ),
                kit::size::CAPTION,
                kit::REGULAR,
                theme::text_tertiary(),
            ));
        });
    });
    ui.add_enabled_ui(state.form.kind == Kind::Limit, |ui| {
        kit::field(
            ui,
            "tile-price",
            "",
            None,
            "0.00",
            &mut state.form.price,
            false,
        );
    });

    ui.add_space(8.0);
    let quote = state
        .form
        .total_usdt(&input.rules, available)
        .map(|total| tr!("≈ {total} USDT", total = usdt(total)))
        .unwrap_or_default();
    ui.horizontal(|ui| {
        ui.label(kit::text(
            tr!("Quantity"),
            kit::size::CALLOUT + 1.0,
            kit::SEMIBOLD,
            theme::text_secondary(),
        ));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.label(kit::text(
                quote,
                kit::size::CAPTION,
                kit::REGULAR,
                theme::text_tertiary(),
            ));
        });
    });
    kit::field(
        ui,
        "tile-qty",
        "",
        None,
        tr!("In the base coin, such as 0.001 BTC"),
        &mut state.form.qty,
        false,
    );
    ui.add_space(8.0);
    if percent_row(ui, state, input, price, available) {
        state.disarm();
    }
    leverage_row(ui, state, input, &mut action);
    ui.add_space(10.0);
    summary(ui, state, input, available, price);
    ui.add_space(10.0);
    if protection(ui, state) {
        state.disarm();
    }
    ui.add_space(12.0);
    action_block(ui, state, input, symbol, &mut action);
    position_block(ui, state, input, &mut action);
    ui.add_space(8.0);
    ui.label(kit::text(
        match input.available_usdt {
            Some(available) => tr!("Available {amount} USDT", amount = usdt(available)),
            None => tr!("The account has not been read yet.").to_owned(),
        },
        kit::size::CAPTION,
        kit::REGULAR,
        theme::text_tertiary(),
    ));
    if let Some((message, failed)) = &input.message {
        ui.add_space(6.0);
        ui.label(kit::text(
            message.clone(),
            kit::size::CAPTION + 0.5,
            kit::REGULAR,
            if *failed {
                theme::ORANGE
            } else {
                theme::text_secondary()
            },
        ));
    }
    action
}

/// The price the ticket works with: the typed one, or the chart's while a limit is unpriced.
fn price_of(state: &TileState, input: &TileInput) -> f64 {
    let typed = state.form.price_value(&input.rules);
    if typed > 0.0 {
        typed
    } else {
        input.last_price.unwrap_or(0.0)
    }
}

/// Buy and Sell, as two halves of one row. Returns whether the side changed.
fn side_row(ui: &mut egui::Ui, side: &mut Side) -> bool {
    let before = *side;
    ui.horizontal(|ui| {
        let width = (ui.available_width() - ui.spacing().item_spacing.x) / 2.0;
        for (value, label, tint) in [
            (Side::Buy, tr!("Buy"), theme::UP),
            (Side::Sell, tr!("Sell"), theme::DOWN),
        ] {
            let selected = *side == value;
            let text = egui::RichText::new(label)
                .size(kit::size::HEADLINE)
                .color(if selected { theme::background() } else { tint });
            let button = egui::Button::new(text)
                .fill(if selected { tint } else { theme::surface() })
                .stroke(egui::Stroke::new(1.0, tint));
            if ui.add_sized([width, 30.0], button).clicked() {
                *side = value;
            }
        }
    });
    before != *side
}

/// The share slider: the size as a percent of what the account can spend, dragged rather than
/// picked from a row of steps. Moving it picks a size; a size typed by hand leaves it alone.
fn percent_row(
    ui: &mut egui::Ui,
    state: &mut TileState,
    input: &TileInput,
    price: f64,
    available: f64,
) -> bool {
    // Nothing to take a share of: the slider sits at nothing and does not answer.
    if available <= 0.0 || price <= 0.0 {
        return false;
    }
    let mut percent = state.form.percent;
    let response = ui.add(
        egui::Slider::new(&mut percent, 0.0..=100.0)
            .suffix("%")
            .step_by(1.0)
            .show_value(true),
    );
    if !response.changed() {
        return false;
    }
    state.form.percent = percent;
    state
        .form
        .set_size_from_percent(&input.rules, available, price);
    true
}

/// The market's leverage: what the exchange has now, and a number to change it to. Left empty it
/// keeps whatever the account stands at.
fn leverage_row(
    ui: &mut egui::Ui,
    state: &mut TileState,
    input: &TileInput,
    action: &mut Option<TileAction>,
) {
    let enabled = input.key_present && !input.busy;
    ui.add_space(6.0);
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        ui.label(kit::text(
            tr!("Leverage"),
            kit::size::CALLOUT + 1.0,
            kit::SEMIBOLD,
            theme::text_secondary(),
        ));
        ui.label(kit::text(
            match input.leverage {
                Some(current) => tr!("now {value}×", value = number(current)),
                None => tr!("the account's own").to_owned(),
            },
            kit::size::CAPTION + 0.5,
            kit::REGULAR,
            theme::text_tertiary(),
        ));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if kit::sheet_button(ui, tr!("Apply"), false, enabled).clicked() {
                *action = Some(TileAction::SetLeverage);
            }
            ui.allocate_ui_with_layout(
                egui::vec2(64.0, 0.0),
                egui::Layout::top_down(egui::Align::Min),
                |ui| {
                    kit::field(
                        ui,
                        "tile-leverage",
                        "",
                        None,
                        "10",
                        &mut state.leverage,
                        false,
                    );
                },
            );
        });
    });
}

fn summary(ui: &mut egui::Ui, state: &TileState, input: &TileInput, available: f64, price: f64) {
    kit::card_frame(false).show(ui, |ui| {
        ui.set_width(ui.available_width());
        let size = state.form.qty_value(&input.rules, available, price);
        let value = (size > 0.0 && price > 0.0).then(|| size * price);
        for (label, amount) in [
            (tr!("Order value"), value),
            // The exchange charges it on the fill, not on the ticket.
            (tr!("Commission"), None),
            (tr!("Total"), value),
        ] {
            ui.horizontal(|ui| {
                ui.label(kit::text(
                    label,
                    kit::size::CAPTION + 0.5,
                    kit::REGULAR,
                    theme::text_secondary(),
                ));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(kit::text(
                        match amount {
                            Some(amount) => tr!("{total} USDT", total = usdt(amount)),
                            None => DASH.to_owned(),
                        },
                        kit::size::CAPTION + 0.5,
                        kit::MEDIUM,
                        theme::text_primary(),
                    ));
                });
            });
        }
    });
}

/// The take-profit/stop-loss toggle and its two fields. Returns whether anything changed.
fn protection(ui: &mut egui::Ui, state: &mut TileState) -> bool {
    let mut changed = false;
    ui.horizontal(|ui| {
        let mut on = state.form.protection;
        if kit::switch(ui, &mut on, tr!("Take profit / stop loss")).clicked() {
            state.form.protection = on;
            changed = true;
        }
        ui.label(kit::text(
            tr!("Take profit / stop loss"),
            kit::size::CALLOUT + 1.0,
            kit::REGULAR,
            theme::text_secondary(),
        ));
    });
    if !state.form.protection {
        return changed;
    }
    // One field under the other and read at the app's own size: two narrow columns of 10-point
    // labels were the small print nobody could read.
    ui.add_space(8.0);
    for (label, id, value) in [
        (tr!("Take profit"), "tile-tp", &mut state.form.take_profit),
        (tr!("Stop loss"), "tile-sl", &mut state.form.stop_loss),
    ] {
        ui.label(kit::text(
            label,
            kit::size::CALLOUT + 1.0,
            kit::SEMIBOLD,
            theme::text_primary(),
        ));
        ui.add_space(4.0);
        if kit::field(ui, id, "", None, "0.00", value, false).changed() {
            changed = true;
        }
        ui.add_space(8.0);
    }
    changed
}

/// The position this market holds, under the order ticket: what it is, one button that closes it,
/// and the two levels the exchange keeps for it. Drawn only when there is a position: an empty
/// space says nothing, and a ticket is not a position panel.
fn position_block(
    ui: &mut egui::Ui,
    state: &mut TileState,
    input: &TileInput,
    action: &mut Option<TileAction>,
) {
    let Some(position) = input.position.as_ref() else {
        return;
    };
    ui.add_space(10.0);
    ui.separator();
    ui.add_space(6.0);
    ui.label(kit::text(
        tr!("Position"),
        kit::size::HEADLINE,
        kit::SEMIBOLD,
        theme::text_primary(),
    ));
    ui.add_space(6.0);
    ui.label(kit::text(
        format!(
            "{} {} {}",
            position.side,
            crate::format::price(position.size),
            position.coin
        ),
        kit::size::CALLOUT + 1.0,
        kit::SEMIBOLD,
        theme::text_primary(),
    ));
    ui.add_space(6.0);
    for (label, value, tint) in [
        (
            tr!("Entry"),
            crate::format::price(position.avg_price),
            theme::text_secondary(),
        ),
        (
            tr!("Mark"),
            crate::format::price(position.mark_price),
            theme::text_secondary(),
        ),
        (
            tr!("Unrealised P&L"),
            format!("{:+}", position.pnl),
            if position.pnl < 0.0 {
                theme::DOWN
            } else {
                theme::UP
            },
        ),
        (
            tr!("Liquidation"),
            crate::format::price(position.liq_price),
            theme::text_secondary(),
        ),
    ] {
        ui.horizontal(|ui| {
            ui.label(kit::text(
                label,
                kit::size::CALLOUT,
                kit::REGULAR,
                theme::text_secondary(),
            ));
            ui.label(kit::text(value, kit::size::CALLOUT, kit::SEMIBOLD, tint));
        });
    }
    ui.add_space(8.0);
    let enabled = input.key_present && !input.busy;
    ui.horizontal(|ui| {
        let label = if state.closing {
            tr!("Close at the market")
        } else {
            tr!("Close the position")
        };
        if kit::destructive_sheet_button(ui, Icon::Triangle, label).clicked() && enabled {
            if state.closing {
                *action = Some(TileAction::ClosePosition);
                state.closing = false;
            } else {
                state.closing = true;
            }
        }
        if state.closing && kit::sheet_button(ui, tr!("Cancel"), false, true).clicked() {
            state.closing = false;
        }
    });
    ui.add_space(8.0);
    let mut open = state.stops_open;
    if kit::switch(
        ui,
        &mut open,
        tr!("Take profit / stop loss of the position"),
    )
    .clicked()
    {
        state.stops_open = open;
    }
    ui.label(kit::text(
        tr!("Take profit / stop loss of the position"),
        kit::size::CALLOUT + 1.0,
        kit::REGULAR,
        theme::text_secondary(),
    ));
    if !state.stops_open {
        return;
    }
    // Two numbers and the press that sends them on one line: this is a panel of numbers, not a form.
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        for (label, id, value) in [
            (
                tr!("Take profit"),
                "position-tp",
                &mut state.position_take_profit,
            ),
            (
                tr!("Stop loss"),
                "position-sl",
                &mut state.position_stop_loss,
            ),
        ] {
            let width = (ui.available_width() * 0.42).max(64.0);
            ui.vertical(|ui| {
                ui.label(kit::text(
                    label,
                    kit::size::CAPTION + 0.5,
                    kit::SEMIBOLD,
                    theme::text_secondary(),
                ));
                ui.allocate_ui_with_layout(
                    egui::vec2(width, 0.0),
                    egui::Layout::top_down(egui::Align::Min),
                    |ui| kit::field(ui, id, "", None, "0.00", value, false),
                );
            });
        }
        if kit::sheet_button(ui, tr!("Apply"), false, enabled).clicked() {
            *action = Some(TileAction::SetStops);
        }
    });
    ui.add_space(8.0);
    ui.label(kit::text(
        tr!("Split take profits"),
        kit::size::CALLOUT + 1.0,
        kit::SEMIBOLD,
        theme::text_primary(),
    ));
    for index in 0..TAKE_ROWS {
        let row = &mut state.takes[index];
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            ui.label(kit::text(
                tr!("Take {number}", number = index + 1),
                kit::size::CAPTION + 0.5,
                kit::SEMIBOLD,
                theme::text_secondary(),
            ));
            let price_width = (ui.available_width() * 0.5).max(70.0);
            ui.allocate_ui_with_layout(
                egui::vec2(price_width, 0.0),
                egui::Layout::top_down(egui::Align::Min),
                |ui| {
                    kit::field(
                        ui,
                        &format!("take-price-{index}"),
                        "",
                        None,
                        "0.00",
                        &mut row.price,
                        false,
                    );
                },
            );
            ui.allocate_ui_with_layout(
                egui::vec2(52.0, 0.0),
                egui::Layout::top_down(egui::Align::Min),
                |ui| {
                    kit::field(
                        ui,
                        &format!("take-percent-{index}"),
                        "",
                        None,
                        "33",
                        &mut row.percent,
                        false,
                    );
                },
            );
            if kit::sheet_button(ui, tr!("Place"), false, enabled).clicked() {
                *action = Some(TileAction::PlaceTake { index });
            }
        });
    }
}

fn action_block(
    ui: &mut egui::Ui,
    state: &mut TileState,
    input: &TileInput,
    symbol: &str,
    action: &mut Option<TileAction>,
) {
    let enabled = input.key_present && !input.busy;
    if !state.confirming {
        let label = match state.form.side {
            Side::Buy => tr!("Buy {coin}", coin = coin_of(symbol)),
            Side::Sell => tr!("Sell {coin}", coin = coin_of(symbol)),
        };
        if kit::large_prominent_button(ui, &label, enabled, ui.available_width()).clicked()
            && enabled
        {
            // The check goes with the press: one press arms the ticket, and the exchange's own
            // verdict decides whether the sending button ever appears.
            state.confirming = true;
            state.checked = false;
            *action = Some(TileAction::Check);
        }
        return;
    }
    let summary = confirmation(state, input, symbol);
    kit::notice_card(
        ui,
        Icon::InfoCircle,
        theme::text_secondary(),
        &summary,
        Some(tr!("Nothing has been sent yet.")),
        None,
    );
    ui.add_space(8.0);
    ui.horizontal(|ui| {
        if state.checked {
            if kit::destructive_sheet_button(ui, Icon::Triangle, tr!("Send the order")).clicked()
                && enabled
            {
                *action = Some(TileAction::Send);
                state.confirming = false;
            }
        } else {
            ui.label(kit::text(
                tr!("Checking the order…"),
                kit::size::CAPTION + 0.5,
                kit::REGULAR,
                theme::text_secondary(),
            ));
        }
        if kit::sheet_button(ui, tr!("Check"), false, enabled && !state.checked).clicked() {
            *action = Some(TileAction::Check);
        }
        if kit::sheet_button(ui, tr!("Cancel"), false, true).clicked() {
            state.disarm();
        }
    });
    if state.checked {
        ui.add_space(4.0);
        ui.label(kit::text(
            tr!("The order checks out."),
            kit::size::CAPTION,
            kit::REGULAR,
            theme::text_secondary(),
        ));
    }
}

/// The line that spells out what will be sent: the same words the account page's card uses.
fn confirmation(state: &TileState, input: &TileInput, symbol: &str) -> String {
    let size = state.form.qty_value(
        &input.rules,
        input.available_usdt.unwrap_or(0.0),
        price_of(state, input),
    );
    let amount = format!("{size} {symbol}", size = number(size));
    match state.form.kind {
        Kind::Limit => tr!(
            "{side} {amount} at {price} · limit · {network}",
            side = state.form.side.label(),
            amount = amount,
            price = number(state.form.price_value(&input.rules)),
            network = input.network.label()
        ),
        Kind::Market => tr!(
            "{side} {amount} at the market · {network}",
            side = state.form.side.label(),
            amount = amount,
            network = input.network.label()
        ),
    }
}

fn hint(ui: &mut egui::Ui, text: String) {
    ui.label(kit::text(
        text,
        kit::size::CAPTION + 0.5,
        kit::REGULAR,
        theme::text_secondary(),
    ));
}

/// An amount of USDT as the ticket's small print shows it: two decimals, grouped by three.
fn usdt(amount: f64) -> String {
    let whole = amount.trunc().abs() as i64;
    let cents = ((amount.abs() - whole as f64) * 100.0).round() as i64;
    let sign = if amount < 0.0 { "-" } else { "" };
    let grouped: String = whole
        .to_string()
        .as_bytes()
        .rchunks(3)
        .map(|chunk| String::from_utf8_lossy(chunk).to_string())
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect::<Vec<_>>()
        .join(" ");
    format!("{sign}{grouped}.{cents:02}")
}

/// A number as a field takes it: the shortest text that reads back as the same value.
fn number(value: f64) -> String {
    let text = format!("{value}");
    if text.contains(['e', 'E']) {
        format!("{value:.8}")
    } else {
        text
    }
}

/// `BTCUSDT` reads as `BTC` in a button: the coin's own name is what a person buys or sells.
fn coin_of(symbol: &str) -> String {
    // The dashed spelling first: `BTC-USDT` also ends in `USDT`.
    symbol
        .strip_suffix("-USDT")
        .or_else(|| symbol.strip_suffix("USDT"))
        .unwrap_or(symbol)
        .to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_coin_is_named_for_the_button() {
        assert_eq!(coin_of("BTCUSDT"), "BTC");
        assert_eq!(coin_of("BTC-USDT"), "BTC");
        assert_eq!(coin_of("1000PEPEUSDT"), "1000PEPE");
        assert_eq!(coin_of("ETHUSD"), "ETHUSD");
    }

    #[test]
    fn a_usdt_amount_is_grouped_and_keeps_its_cents() {
        assert_eq!(usdt(0.0), "0.00");
        assert_eq!(usdt(5.5), "5.50");
        assert_eq!(usdt(89_998.1), "89 998.10");
        assert_eq!(usdt(1_234_567.891), "1 234 567.89");
    }

    #[test]
    fn a_number_reads_back_as_the_same_number() {
        assert_eq!(number(0.001), "0.001");
        assert_eq!(number(60_000.0), "60000");
        assert_eq!(number(60_623.9), "60623.9");
        assert_eq!(number(1e-9), "0.000000001");
    }
}
