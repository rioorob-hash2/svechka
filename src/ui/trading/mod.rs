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
use crate::service::market::order_form::{Budget, OrderForm};
use crate::service::market::venue_account::{Network, Side, Venue};
use crate::ui::icons::Icon;
use crate::ui::{kit, theme};

pub mod avg;
pub mod plan;
pub mod position;

/// What a figure the exchange has not given us shows as.
const DASH: &str = "\u{2014}";
use eframe::egui;

/// The narrowest a field on a row is drawn: below this the number inside is longer than the box.
pub const MIN_FIELD_WIDTH: f32 = 64.0;

/// The room the share slider needs beside the size's own field; less and it is left out rather than
/// drawn as a stub.
const SLIDER_MIN_WIDTH: f32 = 84.0;

/// What the slider's own percent takes beside its track: the widest it prints, "100%".
const SLIDER_VALUE_WIDTH: f32 = 44.0;

/// The leverage's own field: a number from 1 to 100, and no wider than that needs.
const LEVERAGE_FIELD_WIDTH: f32 = 56.0;

/// The width of a take's percent field, beside its price.
const TAKE_SHARE_WIDTH: f32 = 48.0;
/// What a rung comes to in size, and what its price earns: two read-outs a rung carries.
const TAKE_QTY_WIDTH: f32 = 64.0;
const TAKE_PERCENT_WIDTH: f32 = 56.0;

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
    /// The take profits already standing on this market as a position's own: reduce-only limits, as
    /// a price and the size they take off. Drawn so a rung is not placed twice.
    pub takes_placed: Vec<(f64, f64)>,
    /// Our own resting orders on this market, with the id the app put on each: the ladder the panel
    /// placed and the adds it was told to place, tellable from the person's manual orders.
    pub carried: Vec<CarriedOrder>,
    /// What the ticket may spend: the free money and the leverage it is spent with. Worked out by
    /// the owner once a frame, so the size drawn and the size sent are the same number.
    pub budget: Budget,
}

/// One of our own resting orders, as the account last reported it.
#[derive(Clone, Debug, PartialEq)]
pub struct CarriedOrder {
    /// The exchange's id, for cancelling it.
    pub order_id: String,
    /// The client's own name for the order; empty for an order the app did not place.
    pub client_id: String,
    pub price: f64,
    pub qty: f64,
    pub reduce_only: bool,
}

impl CarriedOrder {
    /// Whether this is one of the ladder's takes: a reduce-only limit this app placed, named after
    /// a plan or a step of it (`svechka-…`, never the adds' own `svechka-avg-…`).
    pub fn is_take(&self) -> bool {
        self.reduce_only
            && self.price > 0.0
            && self.client_id.starts_with("svechka-")
            && !self
                .client_id
                .starts_with(crate::service::market::averaging::CLIENT_PREFIX)
    }

    /// Whether this is an add placed by the averaging block.
    pub fn is_add(&self) -> bool {
        self.client_id
            .starts_with(crate::service::market::averaging::CLIENT_PREFIX)
    }
}

/// The open position of the ticket's market, as the panel shows it. Labels are ready-made text:
/// the panel formats nothing about a position, it only puts it on screen.
#[derive(Clone, Debug)]
pub struct PositionRow {
    /// `Long` or `Short`, ready for the screen.
    pub label: String,
    /// The same side as the exchange's own word, for the arithmetic.
    pub side: Side,
    /// In the base coin, with the coin's own name for the row.
    pub size: f64,
    pub coin: String,
    pub avg_price: f64,
    pub mark_price: f64,
    pub pnl: f64,
    pub liq_price: f64,
    /// The stop the position carries, in price; zero for none. The averaging preview needs it: the
    /// stop stays where it is, and what it costs is what changes.
    pub stop_loss: f64,
    /// How far behind the price the exchange follows a trailing stop, in price; zero for none.
    pub trailing_stop: f64,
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
#[derive(Clone, Debug, PartialEq)]
pub enum TileAction {
    /// Ask the exchange whether this key may place this order.
    Check,
    /// Send it: the second press.
    Send,
    /// Close the position on this market at the market, reduce-only.
    ClosePosition,
    /// Set the position's own take profit and stop loss.
    SetStops,
    /// Take the position off in `price`/`share` rungs: every ladder order this app placed on the
    /// market is called off first, then the rungs are placed, so the set is the one on screen.
    ReplaceTakes(Vec<(f64, f64)>),
    /// Set the market's leverage to the typed number.
    SetLeverage,
    /// Hand the plan to the watcher again, for a position that is already open: the trailing and
    /// the break-even are what change while the trade runs.
    PushRule(crate::service::market::deal_plan::DealPlan),
    /// Take the exchange's trailing stop off the position, leaving its stop and its take standing.
    ClearTrailing,
    /// Open a whole trade by its plan: a market entry, then the plan's own stop and takes.
    OpenDeal(crate::service::market::deal_plan::DealPlan),
    /// Place one add of the averaging plan: a plain limit that makes the position bigger.
    PlaceAveraging {
        price: f64,
        qty: f64,
    },
    /// Call off the adds still standing on the exchange, by their ids.
    CancelOrders {
        ids: Vec<String>,
    },
    Close,
}

/// What the ticket does to a position that is already open: add to it, set its levels, or shape its
/// ladder. Each has a tab of its own.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum PositionPart {
    #[default]
    Adds,
    Stops,
    Takes,
}

/// What part of the ticket is on show: the order, the stop (with the trailing and the break-even
/// that move it), the takes, or the template that opens the whole trade.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum TileTab {
    #[default]
    Order,
    Stop,
    Takes,
    Template,
}

impl TileTab {
    const ALL: [Self; 4] = [Self::Order, Self::Stop, Self::Takes, Self::Template];

    fn title(self) -> &'static str {
        match self {
            Self::Order => tr!("Order"),
            Self::Stop => tr!("Stop"),
            Self::Takes => tr!("TP"),
            Self::Template => tr!("Template"),
        }
    }
}

/// The panel's state between frames.
#[derive(Default)]
pub struct TileState {
    /// Which part of the ticket is on show.
    pub tab: TileTab,
    /// Sizing by a sum the person is willing to lose, not by a size they type.
    pub risk_by_amount: bool,
    /// That sum, in the account's own money.
    pub risk_amount: String,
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
    /// The shares a position is taken off in: a price and a percent of the size each, as many rows
    /// as the person sets. They are orders of their own when placed, not levels of the position.
    pub takes: Vec<TakeRow>,
    /// The leverage typed for this market; empty until the person sets one.
    pub leverage: String,
    /// The plan this ticket opens a trade by: a stop and a ladder of takes, as percentages.
    pub plan: plan::PlanState,
    /// Adding to the position on purpose: up to three limits, and when the rest are called off.
    pub avg: avg::AvgState,
    /// The position size the standing ladder was built for, and the sizes of its rungs. An add that
    /// grows the position, and a take that fills one of them, are measured against these.
    pub ladder_size: f64,
    pub ladder_takes: Vec<f64>,
    /// The market the ladder was built on: switching charts must not carry another market's numbers
    /// into this one's arithmetic.
    pub ladder_symbol: String,
    /// The standing adds were called off once for this position: the rule does not fire twice.
    pub adds_cancelled: bool,
    /// An add is on its way: the step it costs is counted when the exchange takes it, not when the
    /// button is pressed.
    pub avg_pending: bool,
}

/// How many rows a position's ladder starts with: a shape a person can edit, not a limit.
pub const TAKE_ROWS: usize = 5;

/// The most rungs one position may be taken off in: as many as the plan itself allows.
pub const MAX_TAKE_ROWS: usize = crate::service::market::deal_plan::MAX_RUNGS;

/// One share: a typed price and a typed percent of the position's size.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TakeRow {
    pub price: String,
    pub percent: String,
}

impl TakeRow {
    /// The row as the ladder reads it: an empty or unreadable field is not a number, and a rung
    /// without both numbers takes nothing off.
    pub fn step(&self) -> crate::service::market::take_ladder::Step {
        let read = |text: &str| text.trim().parse::<f64>().ok().filter(|v| v.is_finite());
        crate::service::market::take_ladder::Step {
            price: read(&self.price).unwrap_or(0.0),
            share: read(&self.percent).unwrap_or(0.0),
        }
    }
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
            action = body(ui, state, input, symbol, action.take());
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
    if tab_row(ui, &mut state.tab) {
        state.disarm();
    }
    ui.add_space(6.0);
    let price = price_of(state, input);
    let budget = input.budget;
    let plan_size = state.form.qty_value(&input.rules);
    let enabled = input.key_present && !input.busy;
    let position_open = input.position.is_some();
    match state.tab {
        TileTab::Order => {
            if side_row(ui, &mut state.form.side) {
                state.disarm();
            }
            ui.add_space(6.0);
            // What the order is and whether it carries protection: two choices about one order, so
            // they share a row and the ticket keeps its height.
            if kind_row(ui, state) {
                state.disarm();
            }
            ui.add_space(6.0);
            if price_row(ui, state, input) {
                state.disarm();
            }
            ui.add_space(6.0);
            if quantity_row(ui, state, input, price, budget) {
                state.disarm();
            }
            ui.add_space(6.0);
            leverage_row(ui, state, input, &mut action);
            balance_row(ui, input);
            ui.add_space(8.0);
            summary(ui, state, input, budget, price);
            if protection_fields(ui, state) {
                state.disarm();
            }
            // A saved shape of trade is picked here, where the order is placed: pressing one
            // fills the stop, the ladder and the trailing, turns the protection on and leaves the
            // size to the person. It stands here whether the switch is on or off — a template is
            // what turns it on, and a chip behind the switch is a chip nobody finds.
            if plan::template_row(ui, &mut state.plan) {
                state.form.protection = true;
                state.disarm();
            }
            ui.add_space(10.0);
            action_block(ui, state, input, symbol, &mut action);
            position_block(ui, state, input, &mut action, PositionPart::Adds);
        }
        TileTab::Stop => {
            plan_section(ui, state, price, plan_size, enabled, position_open, plan::Section::Stop, &mut action);
            let stop_percent = state.plan.plan().stop_percent;
            let side = state.form.side;
            if risk_row(ui, state, price, side, stop_percent) {
                state.disarm();
            }
            // The trailing stop and the break-even belong here: they move the stop, and a stop that
            // moves is the same decision as a stop that stands. One tab, one job.
            ui.add_space(8.0);
            plan_section(ui, state, price, plan_size, enabled, position_open, plan::Section::Trailing, &mut action);
            // A trade that is already open is led by the watcher, so what a person changes here is
            // the trailing and the break-even — and the sentence says what the change will do
            // before it is handed over.
            if position_open {
                for line in rule_sentence(state, input) {
                    hint(ui, line);
                }
                ui.add_space(6.0);
                if kit::accent_button(ui, None, tr!("Send the rule to the watcher"), enabled).clicked() {
                    action = Some(TileAction::PushRule(state.plan.plan()));
                }
                // The exchange's own trailing stop may be following already; the person can take it
                // off without touching the stop the rule keeps.
                if input
                    .position
                    .as_ref()
                    .is_some_and(|position| position.trailing_stop > 0.0)
                    && kit::sheet_button(ui, tr!("Take the trailing stop off the exchange"), false, enabled)
                        .clicked()
                {
                    action = Some(TileAction::ClearTrailing);
                }
            }
            ui.add_space(8.0);
            position_block(ui, state, input, &mut action, PositionPart::Stops);
        }
        TileTab::Takes => {
            plan_section(ui, state, price, plan_size, enabled, position_open, plan::Section::Takes, &mut action);
            position_block(ui, state, input, &mut action, PositionPart::Takes);
        }
        TileTab::Template => {
            // The editor only: a shape of trade is written down here and opened from the order.
            plan_section(ui, state, price, plan_size, enabled, position_open, plan::Section::Saved, &mut action);
        }
    }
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

/// The template editor on one tab: the stop, the takes, the trailing step, or the press that opens
/// the trade. The header is drawn with every part, so the tab always says what the plan comes to.
fn plan_section(
    ui: &mut egui::Ui,
    state: &mut TileState,
    price: f64,
    size: f64,
    enabled: bool,
    position_open: bool,
    section: plan::Section,
    action: &mut Option<TileAction>,
) {
    let pressed = plan::block(
        ui,
        &mut state.plan,
        state.form.side,
        price,
        size,
        crate::model::PriceFormat::AUTO,
        enabled,
        position_open,
        Some(section),
    );
    if let Some(plan) = pressed.plan {
        *action = Some(TileAction::OpenDeal(plan));
    }
}
/// The ticket's tabs: the order, the stop, the trailing step, the takes and the template. Returns
/// whether the choice moved, so the confirmation under the button is withdrawn.
fn tab_row(ui: &mut egui::Ui, tab: &mut TileTab) -> bool {
    let before = *tab;
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        for each in TileTab::ALL {
            if kit::choice_button(ui, each.title(), *tab == each, true).clicked() {
                *tab = each;
            }
        }
    });
    before != *tab
}

/// The two ways to say how big the trade is: a fixed price with whatever size the person types, or a
/// sum they are willing to lose that the ticket turns into a size — the stop's distance is what
/// decides how much a position can carry for that loss.
fn risk_row(
    ui: &mut egui::Ui,
    state: &mut TileState,
    price: f64,
    side: Side,
    stop_percent: f64,
) -> bool {
    let mut moved = false;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        if kit::choice_button(ui, tr!("Fixed price"), !state.risk_by_amount, true).clicked() {
            state.risk_by_amount = false;
            moved = true;
        }
        if kit::choice_button(ui, tr!("By the risk"), state.risk_by_amount, true).clicked() {
            state.risk_by_amount = true;
            moved = true;
        }
    });
    if !state.risk_by_amount {
        return moved;
    }
    // The distance the stop keeps, as the exchange would see it: the plan's percent from the entry.
    let stop = if side.is_long() {
        price * (1.0 - stop_percent / 100.0)
    } else {
        price * (1.0 + stop_percent / 100.0)
    };
    let distance = (price - stop).abs();
    let risk = state
        .risk_amount
        .trim()
        .parse::<f64>()
        .ok()
        .filter(|value| value.is_finite() && *value > 0.0)
        .unwrap_or(0.0);
    let size = if distance > 0.0 { risk / distance } else { 0.0 };
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        let button = kit::sheet_button_width(ui, tr!("Set size"), false);
        let field = (ui.available_width() - button - 20.0 - 6.0).max(48.0);
        ui.label(kit::text(
            tr!("Risk amount, $"),
            kit::size::CAPTION + 0.5,
            kit::REGULAR,
            theme::text_secondary(),
        ));
        kit::inline_field(ui, "risk-amount", "20", &mut state.risk_amount, field * 0.45);
        ui.label(kit::text(
            &format!("{size:.6}"),
            kit::size::CALLOUT,
            kit::SEMIBOLD,
            theme::text_primary(),
        ));
        if kit::accent_button(ui, None, tr!("Set size"), size > 0.0).clicked() {
            state.form.qty = crate::format::headline(size, false);
            moved = true;
        }
    });
    moved
}

/// The kind of order and whether it carries protection: one row for the two choices that say what
/// the order is. Returns whether either changed.
fn kind_row(ui: &mut egui::Ui, state: &mut TileState) -> bool {
    let mut changed = false;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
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
            changed = true;
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let mut on = state.form.protection;
            let switch = kit::switch(ui, &mut on, tr!("Take profit / stop loss"));
            if switch.clicked() {
                state.form.protection = on;
                changed = true;
            }
            // The chart's own two letters: a sentence beside the switch would push the kind of
            // order off a narrow panel, and the fields below say the rest.
            switch.on_hover_text(tr!("Take profit / stop loss"));
            ui.label(kit::text(
                tr!("TP / SL"),
                kit::size::CAPTION + 0.5,
                kit::REGULAR,
                theme::text_secondary(),
            ));
        });
    });
    changed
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
                .size(kit::size::CALLOUT + 1.0)
                .color(if selected { theme::background() } else { tint });
            let button = egui::Button::new(text)
                .fill(if selected { tint } else { theme::surface() })
                .stroke(egui::Stroke::new(1.0, tint));
            if ui.add_sized([width, 26.0], button).clicked() {
                *side = value;
            }
        }
    });
    before != *side
}

/// The limit price, its field, and the chart's own price one press away — on one row, so the ticket
/// costs a line rather than three. Returns whether the press wrote a price.
fn price_row(ui: &mut egui::Ui, state: &mut TileState, input: &TileInput) -> bool {
    let mut written = false;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        ui.label(kit::text(
            tr!("Limit price"),
            kit::size::CALLOUT,
            kit::SEMIBOLD,
            theme::text_secondary(),
        ));
        let last = tr!(
            "Last {price}",
            price = input
                .last_price
                .map(crate::format::price)
                .unwrap_or_else(|| DASH.to_owned())
        );
        let button = kit::push_button_width(ui, None, tr!("Last"));
        let text = kit::galley(
            ui,
            &last,
            kit::size::CAPTION,
            kit::REGULAR,
            theme::text_tertiary(),
            f32::INFINITY,
        )
        .size()
        .x;
        let room = ui.available_width();
        // The price beside the field is the first thing to go on a narrow panel: the field and the
        // press that fills it are what the row is for.
        let noted = room >= button + text + 6.0 + MIN_FIELD_WIDTH;
        let field = (room
            - button
            - if noted { text + 6.0 } else { 0.0 }
            - 3.0 * ui.spacing().item_spacing.x)
            .max(MIN_FIELD_WIDTH);
        ui.add_enabled_ui(state.form.kind == Kind::Limit, |ui| {
            kit::inline_field(ui, "tile-price", "0.00", &mut state.form.price, field);
        });
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            if kit::accent_button(ui, None, tr!("Last"), input.last_price.is_some()).clicked()
                && let Some(last) = input.last_price
            {
                state.form.price = number(last);
                state.form.percent = 0.0;
                written = true;
            }
            if noted {
                ui.label(kit::text(
                    last,
                    kit::size::CAPTION,
                    kit::REGULAR,
                    theme::text_tertiary(),
                ));
            }
        });
    });
    written
}

/// The size, its field and the share slider that writes it — on one row. What the account can spend
/// is the slider's subject, so it is said on the label rather than in a line under the ticket.
/// Returns whether the slider picked a size.
fn quantity_row(
    ui: &mut egui::Ui,
    state: &mut TileState,
    input: &TileInput,
    price: f64,
    budget: Budget,
) -> bool {
    let mut picked = false;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        // What the row's numbers are, and what the account can spend, without a line of small print
        // under the ticket: the field shows a size, and the coin it is in is said here.
        let money = match input.available_usdt {
            Some(amount) => tr!("Available {amount} USDT", amount = usdt(amount)),
            None => tr!("The account has not been read yet.").to_owned(),
        };
        // The multiplication the slider makes, in words: a share is a share of what the margin
        // buys, not of the free money alone.
        let capacity = tr!(
            "At {leverage}× the margin allows {capacity} USDT.",
            leverage = number(budget.leverage),
            capacity = usdt(budget.capacity())
        );
        let label = ui.label(kit::text(
            tr!("Quantity"),
            kit::size::CALLOUT,
            kit::SEMIBOLD,
            theme::text_secondary(),
        ));
        label.on_hover_text(format!("{money}\n{capacity}\n{}", tr!("In the base coin")));
        let field = (ui.available_width() * 0.38).clamp(76.0, 120.0);
        kit::inline_field(ui, "tile-qty", "0.001", &mut state.form.qty, field);
        // The whole size the account can carry, one press away: the slider reaches it too, but a
        // person who wants all of it should not have to drag a track to the end.
        if kit::accent_button(
            ui,
            None,
            tr!("Max"),
            budget.capacity() > 0.0 && price > 0.0,
        )
        .on_hover_text(tr!(
            "The whole size the free margin allows at this leverage"
        ))
        .clicked()
        {
            state.form.percent = 100.0;
            state
                .form
                .set_size_from_percent(&input.rules, budget, price);
            picked = true;
        }
        let room = ui.available_width() - ui.spacing().item_spacing.x;
        picked = percent_slider(ui, state, input, price, budget, room) || picked;
    });
    picked
}

/// The share slider in the row the size is typed in: the size as a percent of what the account can
/// spend, dragged rather than picked from a row of steps. Moving it picks a size; a size typed by
/// hand leaves it alone. Returns whether it picked one.
fn percent_slider(
    ui: &mut egui::Ui,
    state: &mut TileState,
    input: &TileInput,
    price: f64,
    budget: Budget,
    room: f32,
) -> bool {
    // Nothing to take a share of: no slider, and the row keeps its field alone.
    if budget.capacity() <= 0.0 || price <= 0.0 || room < SLIDER_MIN_WIDTH {
        return false;
    }
    // The slider shows its own percent to the right of the track, and the row must end where the
    // panel does: a row wider than the panel widens the panel itself.
    ui.spacing_mut().slider_width = (room - SLIDER_VALUE_WIDTH).max(24.0);
    let mut percent = state.form.percent;
    let response = ui.add(
        egui::Slider::new(&mut percent, 0.0..=100.0)
            .suffix("%")
            .step_by(1.0)
            .max_decimals(0)
            .show_value(true),
    );
    if !response.changed() {
        return false;
    }
    state.form.percent = percent;
    state
        .form
        .set_size_from_percent(&input.rules, budget, price);
    true
}

/// What the key's account can spend, in USDT, said once under the leverage: the number the sizes and
/// the percent slider are worked out from, so a person sees the money before the size.
fn balance_row(ui: &mut egui::Ui, input: &TileInput) {
    let Some(available) = input.available_usdt else {
        return;
    };
    ui.add_space(4.0);
    ui.label(kit::text(
        tr!("Available {usdt} USDT", usdt = usdt(available)),
        kit::size::CAPTION + 0.5,
        kit::REGULAR,
        theme::text_secondary(),
    ));
}

/// The market's leverage: what the exchange has now, and a number to change it to, on one row. Left
/// empty it keeps whatever the account stands at.
fn leverage_row(
    ui: &mut egui::Ui,
    state: &mut TileState,
    input: &TileInput,
    action: &mut Option<TileAction>,
) {
    let enabled = input.key_present && !input.busy;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        ui.label(kit::text(
            tr!("Leverage"),
            kit::size::CALLOUT,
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
            ui.spacing_mut().item_spacing.x = 6.0;
            if kit::accent_button(ui, None, tr!("Apply"), enabled).clicked() {
                *action = Some(TileAction::SetLeverage);
            }
            kit::inline_field(
                ui,
                "tile-leverage",
                "10",
                &mut state.leverage,
                LEVERAGE_FIELD_WIDTH,
            );
        });
    });
}

/// What the order costs, under the fields it is read from: the value, the commission the exchange
/// charges on the fill, and what the staged levels would cost or pay. Nothing here sends anything.
fn summary(ui: &mut egui::Ui, state: &TileState, input: &TileInput, budget: Budget, price: f64) {
    let form = &state.form;
    let value = form.order_value(&input.rules, budget, price);
    let risk = form.risk_usdt(&input.rules, budget, price);
    let share = form.risk_share(&input.rules, budget, price);
    let ratio = form.reward_ratio(&input.rules, budget, price);
    kit::card_frame(false).show(ui, |ui| {
        ui.set_width(ui.available_width());
        let dollars =
            |amount: Option<f64>| amount.map(|amount| tr!("{total} USDT", total = usdt(amount)));
        for (label, amount) in [
            (tr!("Order value"), value),
            // The exchange charges it on the fill, not on the ticket.
            (tr!("Commission"), None),
            (tr!("Total"), value),
        ] {
            summary_row(ui, label, dollars(amount), theme::text_primary());
        }
        summary_row(
            ui,
            tr!("Risk to the stop"),
            risk.map(|risk| {
                tr!(
                    "{total} USDT ({percent}% of the account)",
                    total = usdt(risk),
                    percent = format!("{:.1}", share.unwrap_or(0.0))
                )
            }),
            // A risk past the warning share is the one number on the ticket that asks to be looked
            // at before the press.
            match share {
                Some(share) if share > crate::service::market::order_form::RISK_WARNING_SHARE => {
                    theme::ORANGE
                }
                _ => theme::text_primary(),
            },
        );
        summary_row(
            ui,
            tr!("R:R to the take"),
            ratio.map(|ratio| tr!("1 : {ratio}", ratio = format!("{ratio:.1}"))),
            theme::text_primary(),
        );
    });
}

/// One line of [`summary`]: its label on the left, its figure on the right.
fn summary_row(ui: &mut egui::Ui, label: &str, figure: Option<String>, tint: egui::Color32) {
    ui.horizontal(|ui| {
        ui.label(kit::text(
            label,
            kit::size::CAPTION + 0.5,
            kit::REGULAR,
            theme::text_secondary(),
        ));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.label(kit::text(
                figure.unwrap_or_else(|| DASH.to_owned()),
                kit::size::CAPTION + 0.5,
                kit::MEDIUM,
                tint,
            ));
        });
    });
}

/// The two protection fields, once the ticket carries protection: a level and its number on one
/// row, the labels in a column of their own so the two fields line up. Returns whether anything
/// changed.
fn protection_fields(ui: &mut egui::Ui, state: &mut TileState) -> bool {
    if !state.form.protection {
        return false;
    }
    let mut changed = false;
    ui.add_space(6.0);
    // The risk they make is counted above, in the block the order's own numbers are in.
    egui::Grid::new("tile-protection")
        .num_columns(2)
        .spacing(egui::vec2(8.0, 6.0))
        .show(ui, |ui| {
            for (label, id, value) in [
                (tr!("Take profit"), "tile-tp", &mut state.form.take_profit),
                (tr!("Stop loss"), "tile-sl", &mut state.form.stop_loss),
            ] {
                ui.label(kit::text(
                    label,
                    kit::size::CALLOUT,
                    kit::SEMIBOLD,
                    theme::text_secondary(),
                ));
                let width = ui.available_width();
                if kit::inline_field(ui, id, "0.00", value, width).changed() {
                    changed = true;
                }
                ui.end_row();
            }
        });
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
    part: PositionPart,
) {
    let Some(position) = input.position.as_ref() else {
        return;
    };
    // The position itself — what it is, what it is worth, the trailing distance the exchange is
    // following, and the press that closes it — lives in the account panel under the chart. This
    // column keeps only what changes the position: its adds, its levels and its ladder.
    let enabled = input.key_present && !input.busy;
    // The three things the ticket does to a position that is already open: add to it, set its levels,
    // or shape its ladder. Each has a tab of its own, so each part is drawn alone.
    if part == PositionPart::Adds {
        ui.add_space(8.0);
    // Adding to the position on purpose: the person's own limits below the market, and what the
    // position becomes — the average, the risk the stop keeps, and the ladder rebuilt from it.
    state.avg.standing = input.carried.iter().filter(|order| order.is_add()).count();
    let standing: Vec<avg::Standing> = input
        .carried
        .iter()
        .filter(|order| order.is_add())
        .map(|order| avg::Standing {
            order_id: order.order_id.clone(),
            price: order.price,
            qty: order.qty,
        })
        .collect();
    let plan = state.plan.plan();
    if let Some(asked) = avg::block(
        ui,
        &mut state.avg,
        &avg::Input {
            side: position.side,
            last: input.last_price.unwrap_or(position.mark_price),
            entry: position.avg_price,
            size: position.size.abs(),
            stop: position.stop_loss,
            rules: input.rules,
            format: crate::model::PriceFormat::AUTO,
            plan: &plan,
            enabled,
            position_open: true,
            standing: &standing,
        },
    ) {
        match asked {
            avg::Action::Cancel { ids } => *action = Some(TileAction::CancelOrders { ids }),
            avg::Action::Place {
                price,
                qty,
                cancel_at,
            } => {
                state.avg.cancel_at = cancel_at;
                *action = Some(TileAction::PlaceAveraging { price, qty });
            }
            avg::Action::CancelAt(at) => state.avg.cancel_at = at,
        }
    }
        return;
    }
    if part == PositionPart::Stops {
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
        let button = kit::sheet_button_width(ui, tr!("Apply"), false);
        let field = ((ui.available_width() - button - 2.0 * 22.0 - 4.0 * 6.0) / 2.0).max(56.0);
        for (level, id, value) in [
            (
                ProtectionLevel::TakeProfit,
                "position-tp",
                &mut state.position_take_profit,
            ),
            (
                ProtectionLevel::StopLoss,
                "position-sl",
                &mut state.position_stop_loss,
            ),
        ] {
            // The chart's own short words for the two levels, so the row stays a line.
            ui.label(kit::text(
                level.short(),
                kit::size::CAPTION + 0.5,
                kit::SEMIBOLD,
                theme::text_secondary(),
            ));
            kit::inline_field(ui, id, "0.00", value, field);
        }
        if kit::accent_button(ui, None, tr!("Apply"), enabled).clicked() {
            *action = Some(TileAction::SetStops);
        }
    });
        return;
    }
    ui.add_space(8.0);
    // The ladder is four numbers a rung and one line of arithmetic: the shares must fit inside the
    // position, and each rung says what it is worth before anything is sent.
    let steps: Vec<crate::service::market::take_ladder::Step> =
        state.takes.iter().map(TakeRow::step).collect();
    let plan = crate::service::market::take_ladder::ladder(
        &steps,
        position.avg_price,
        position.size.abs(),
    );
    let fits = plan.fits();
    ui.horizontal(|ui| {
        ui.label(kit::text(
            tr!("Split take profits"),
            kit::size::CALLOUT + 1.0,
            kit::SEMIBOLD,
            theme::text_primary(),
        ));
        // What the shares add up to, and what the ladder earns when its rungs are reached: both
        // are read at a glance, one beside the other.
        if plan.shares > 0.0 {
            ui.label(kit::text(
                tr!("{shares}% of the position", shares = number(plan.shares)),
                kit::size::CAPTION + 0.5,
                kit::REGULAR,
                if fits {
                    theme::text_tertiary()
                } else {
                    theme::text_secondary()
                },
            ));
        }
        if fits && !plan.rungs.is_empty() {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.label(kit::text(
                    tr!("+{profit} USDT in all", profit = usdt(plan.profit)),
                    kit::size::CAPTION + 0.5,
                    kit::SEMIBOLD,
                    if plan.profit < 0.0 {
                        theme::DOWN
                    } else {
                        theme::UP
                    },
                ));
            });
        }
    });
    if !fits {
        hint(
            ui,
            tr!("The shares are more than the position: take a hundred percent or less.")
                .to_owned(),
        );
    }
    // The columns a rung is read in, said once above them: a price, its share of the position, the
    // size that share comes to and what the price earns there.
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        let caption = |ui: &mut egui::Ui, text: &str, width: f32| {
            ui.allocate_ui_with_layout(
                egui::vec2(width, ui.available_height()),
                egui::Layout::right_to_left(egui::Align::Center),
                |ui| {
                    ui.label(kit::text(
                        text,
                        kit::size::CAPTION,
                        kit::REGULAR,
                        theme::text_tertiary(),
                    ));
                },
            );
        };
        let button = kit::sheet_button_width(ui, tr!("Place"), false);
        let name = 52.0;
        caption(ui, tr!("Price"), (ui.available_width()
            - button
            - name
            - TAKE_SHARE_WIDTH
            - TAKE_QTY_WIDTH
            - TAKE_PERCENT_WIDTH
            - 5.0 * ui.spacing().item_spacing.x)
            .max(MIN_FIELD_WIDTH));
        caption(ui, tr!("Share %"), TAKE_SHARE_WIDTH);
        caption(ui, tr!("Size"), TAKE_QTY_WIDTH);
        caption(ui, tr!("Profit %"), TAKE_PERCENT_WIDTH);
    });
    if state.takes.is_empty() {
        state.takes = vec![TakeRow::default(); TAKE_ROWS];
    }
    // A ladder that already stands is a shape to adjust, not a form to retype: the rows open on the
    // rungs the exchange holds, with the share each takes off, while they are still untouched.
    if !input.takes_placed.is_empty()
        && state
            .takes
            .iter()
            .all(|row| row.step().price <= 0.0 && row.step().share <= 0.0)
    {
        let size = position.size.abs();
        let mut rows: Vec<TakeRow> = input
            .takes_placed
            .iter()
            .map(|(price, qty)| TakeRow {
                price: format!("{price}"),
                percent: if size > 0.0 {
                    format!("{:.1}", (qty / size * 100.0).clamp(0.0, 100.0))
                } else {
                    String::new()
                },
            })
            .take(MAX_TAKE_ROWS)
            .collect();
        if rows.len() < TAKE_ROWS {
            rows.resize(TAKE_ROWS, TakeRow::default());
        }
        state.takes = rows;
    }
    // A rung taken out is asked for inside the row and done after it: the row is borrowed by the
    // fields while it is drawn.
    let mut removed = None;
    let count = state.takes.len();
    for index in 0..count {
        let row = &mut state.takes[index];
        let step = row.step();
        let worth = plan.rungs.iter().find(|rung| rung.step == step).copied();
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            ui.label(kit::text(
                tr!("Take {number}", number = index + 1),
                kit::size::CAPTION + 0.5,
                kit::SEMIBOLD,
                theme::text_secondary(),
            ));
            let button = kit::push_button_width(ui, Some(crate::ui::icons::Icon::Xmark), "");
            let price = (ui.available_width()
                - button
                - TAKE_SHARE_WIDTH
                - TAKE_QTY_WIDTH
                - TAKE_PERCENT_WIDTH
                - 5.0 * ui.spacing().item_spacing.x)
                .max(MIN_FIELD_WIDTH);
            kit::inline_field(
                ui,
                format!("take-price-{index}"),
                "0.00",
                &mut row.price,
                price,
            );
            kit::inline_field(
                ui,
                format!("take-percent-{index}"),
                "20",
                &mut row.percent,
                TAKE_SHARE_WIDTH,
            );
            // The rung as the exchange would place it: the size the share comes to, and what the
            // price earns there — two numbers a person checks before pressing anything.
            match worth {
                Some(rung) => {
                    ui.allocate_ui_with_layout(
                        egui::vec2(TAKE_QTY_WIDTH, ui.available_height()),
                        egui::Layout::right_to_left(egui::Align::Center),
                        |ui| {
                            ui.label(kit::text(
                                &crate::format::headline(rung.qty, false),
                                kit::size::CAPTION + 0.5,
                                kit::REGULAR,
                                theme::text_secondary(),
                            ));
                        },
                    );
                    ui.allocate_ui_with_layout(
                        egui::vec2(TAKE_PERCENT_WIDTH, ui.available_height()),
                        egui::Layout::right_to_left(egui::Align::Center),
                        |ui| {
                            ui.label(kit::text(
                                tr!("{percent}%", percent = format!("{:.1}", rung.percent)),
                                kit::size::CAPTION + 0.5,
                                kit::REGULAR,
                                if rung.profit < 0.0 {
                                    theme::DOWN
                                } else {
                                    theme::UP
                                },
                            ));
                        },
                    );
                }
                None => {
                    ui.add_space(TAKE_QTY_WIDTH + TAKE_PERCENT_WIDTH + 2.0 * ui.spacing().item_spacing.x);
                }
            }
            if count > 1
                && kit::push_button(ui, Some(crate::ui::icons::Icon::Xmark), "", enabled)
                    .on_hover_text(tr!("Remove this take"))
                    .clicked()
            {
                removed = Some(index);
            }
        });
    }
    if let Some(index) = removed {
        state.takes.remove(index);
    }
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        if state.takes.len() < MAX_TAKE_ROWS
            && kit::accent_button(ui, None, tr!("Add a take"), enabled).clicked()
        {
            state.takes.push(TakeRow::default());
        }
        // One press for the whole ladder: the takes standing on the exchange are called off and the
        // rungs on screen are placed, so what a person edited is what the position ends up with.
        let rungs: Vec<(f64, f64)> = plan
            .rungs
            .iter()
            // The size the exchange will be sent, not the raw share of it: a rung of twenty percent
            // of 6097 is 1219.4, and the exchange trades whole coins.
            .filter(|rung| input.rules.is_tradable_qty(input.rules.round_qty(rung.qty)))
            .map(|rung| (rung.step.price, rung.step.share))
            .collect();
        let ready = fits && !rungs.is_empty();
        if kit::sheet_button(ui, tr!("Place them all"), true, enabled && ready).clicked() {
            *action = Some(TileAction::ReplaceTakes(rungs));
        }
        // A button that cannot be pressed says why: a rung without numbers and a share the market's
        // step cannot express are two different things to do about it.
        if !ready {
            let why = if !fits {
                tr!("The shares are more than the position: take a hundred percent or less.").to_owned()
            } else if plan.rungs.is_empty() {
                tr!("A take needs its price and its share of the size.").to_owned()
            } else {
                tr!("That share is smaller than the market's step.").to_owned()
            };
            hint(ui, why);
        }
    });
    // Where the ladder meets, as one price: the rungs weighted by what each takes off. It is the
    // number a person compares with the market, not the rungs one by one.
    if !plan.rungs.is_empty() {
        let taken: f64 = plan.rungs.iter().map(|rung| rung.qty).sum();
        if taken > 0.0 {
            let average = plan
                .rungs
                .iter()
                .map(|rung| rung.step.price * rung.qty)
                .sum::<f64>()
                / taken;
            ui.horizontal(|ui| {
                ui.label(kit::text(
                    tr!("Average take"),
                    kit::size::CAPTION + 0.5,
                    kit::REGULAR,
                    theme::text_secondary(),
                ));
                ui.label(kit::text(
                    &crate::format::price(average),
                    kit::size::CALLOUT,
                    kit::SEMIBOLD,
                    theme::text_primary(),
                ));
            });
        }
    }
    // What already stands on the exchange, so a rung is not placed twice: the account's own
    // reduce-only limits on this market, as prices.
    if !input.takes_placed.is_empty() {
        let prices: Vec<String> = input
            .takes_placed
            .iter()
            .map(|(price, _)| crate::format::price(*price))
            .collect();
        hint(
            ui,
            tr!("Already standing: {prices}", prices = prices.join(" · ")).to_owned(),
        );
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
    // A press that does nothing and says nothing reads as a broken ticket: the reason stands under
    // it, in the same words the rest of the panel uses.
    if !enabled {
        hint(
            ui,
            if input.busy {
                tr!("A request is on its way: the buttons come back when the exchange answers.")
                    .to_owned()
            } else {
                tr!("No key is set for this account: the ticket cannot send anything.").to_owned()
            },
        );
        ui.add_space(6.0);
    }
    if !state.confirming {
        // With protection on the press opens a whole trade by the shape on the fields, and it says
        // so: a person who picked a template has to see that the press will use it.
        let label: String = if state.form.protection {
            match state.form.side {
                Side::Buy => tr!("Open long by the template"),
                Side::Sell => tr!("Open short by the template"),
            }
            .to_owned()
        } else {
            match state.form.side {
                Side::Buy => tr!("Buy {coin}", coin = coin_of(symbol)),
                Side::Sell => tr!("Sell {coin}", coin = coin_of(symbol)),
            }
            .to_owned()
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
                // With protection on, the order is a trade: its entry, its stop, its ladder and
                // its trailing go together, and the plan is what carries them.
                *action = Some(if state.form.protection {
                    TileAction::OpenDeal(state.plan.plan())
                } else {
                    TileAction::Send
                });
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
    let size = state
        .form
        .qty_value(&input.rules);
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

/// What the rule will do to the position that is open, in the person's own words: when the stop
/// starts following, how far behind the price it rides, and where the stop stands right now. Fields
/// alone read as a form; a sentence reads as an outcome, which is what the press sends.
fn rule_sentence(state: &TileState, input: &TileInput) -> Vec<String> {
    let Some(position) = input.position.as_ref() else {
        return Vec::new();
    };
    let price = |value: f64| crate::format::price(value);
    let mut lines = Vec::new();
    let plan = state.plan.plan();
    let trailing = position.trailing_stop > 0.0
        || plan
            .trail
            .as_ref()
            .is_some_and(|trail| trail.distance_percent > 0.0);
    if position.trailing_stop > 0.0 {
        lines.push(tr!(
            "The exchange is following the price {distance} behind it now.",
            distance = price(position.trailing_stop)
        ));
    } else if let Some(trail) = &plan.trail {
        let distance = position.mark_price * trail.distance_percent / 100.0;
        lines.push(tr!(
            "Trailing starts now: {distance} behind the price.",
            distance = price(distance)
        ));
    }
    // A trailing exit is the only one the watcher lets lead: a break-even fixed stop beside it is
    // neither set nor wanted, so the sentence must not promise one.
    if !trailing && let Some(rung) = plan.breakeven {
        lines.push(tr!(
            "After TP{rung} the stop moves to the entry, past it by the round trip's cost.",
            rung = rung.to_string()
        ));
    }
    if position.stop_loss > 0.0 {
        lines.push(tr!("The stop stands at {stop}.", stop = price(position.stop_loss)));
    }
    lines
}

/// An amount of USDT as the ticket's small print shows it: two decimals, grouped by three.
pub(crate) fn usdt(amount: f64) -> String {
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
pub(crate) fn number(value: f64) -> String {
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

    /// The Stop tab tells the truth about an open position: before the watcher takes the step it
    /// says trailing starts now, not after a take, and once the exchange reports the distance it
    /// says the exchange is already following, even though the plan still carries a trailing step.
    #[test]
    fn an_open_positions_rule_sentence_says_trailing_starts_now_or_is_already_following() {
        use crate::service::market::order_form::Budget;

        let mut state = TileState::default();
        state.plan.trail_on = true;
        state.plan.trail_distance = "8".to_owned();
        let position = PositionRow {
            label: "Short".to_owned(),
            side: Side::Sell,
            size: 0.01,
            coin: "BTC".to_owned(),
            avg_price: 47_045.0,
            mark_price: 43_128.0,
            pnl: 0.0,
            liq_price: 51_542.0,
            stop_loss: 0.0,
            trailing_stop: 0.0,
        };
        let mut input = TileInput {
            venue: Venue::Bybit,
            network: Network::Demo,
            symbol: Some("BTCUSDT"),
            last_price: Some(43_128.0),
            change: None,
            rules: TradingRules::default(),
            available_usdt: Some(1000.0),
            key_present: true,
            busy: false,
            message: None,
            position: Some(position),
            leverage: Some(10.0),
            takes_placed: Vec::new(),
            carried: Vec::new(),
            budget: Budget::new(1000.0, Some(10.0)),
        };
        let lines = rule_sentence(&state, &input);
        assert!(
            lines.iter().any(|line| line.contains("starts now")),
            "{lines:?}"
        );
        assert!(!lines.iter().any(|line| line.contains("TP")), "{lines:?}");

        input.position.as_mut().expect("a position").trailing_stop = 3019.1;
        let lines = rule_sentence(&state, &input);
        assert!(
            lines
                .iter()
                .any(|line| line.contains("following the price")),
            "{lines:?}"
        );
        assert!(
            !lines.iter().any(|line| line.contains("starts now")),
            "an already-following exchange stop is not described as future: {lines:?}"
        );
    }

    /// The panel's own orders carry the name it put on them; the person's manual ones do not, and a
    /// take is told from an add by that name alone.
    #[test]
    fn our_orders_are_told_apart_by_the_name_the_app_gave_them() {
        let take = CarriedOrder {
            order_id: "t2".to_owned(),
            client_id: "svechka-1796929000-t2".to_owned(),
            price: 48_310.4,
            qty: 0.002,
            reduce_only: true,
        };
        let add = CarriedOrder {
            order_id: "a1".to_owned(),
            client_id: format!(
                "{}{}",
                crate::service::market::averaging::CLIENT_PREFIX,
                1_796_929_000
            ),
            price: 46_000.0,
            qty: 0.006,
            reduce_only: false,
        };
        let manual = CarriedOrder {
            order_id: "m1".to_owned(),
            client_id: String::new(),
            price: 47_000.0,
            qty: 0.01,
            reduce_only: true,
        };
        assert!(take.is_take());
        assert!(!take.is_add());
        assert!(add.is_add());
        assert!(!add.is_take());
        assert!(
            !manual.is_take(),
            "an order the app did not place is not ours"
        );
        assert!(!manual.is_add());
    }
}
