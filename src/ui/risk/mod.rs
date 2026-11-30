//! The risk calculator tab: the position a deposit and a risk buy between two prices, with the
//! bot's formulas (`model::risk`) and nothing sent anywhere.
//!
//! It reads two things from the app: the market of the last chart tab in focus (for "use the chart
//! price") and the account panel's exchange wallet through the saved read-only key (for "use the
//! exchange equity"). The key's trading calls are refused by `service::market::bybit_account`; this
//! page has no control that would send one.

#[cfg(test)]
mod tests;

use crate::host::risk::ChartLink;
use crate::i18n::tr;
use crate::model::risk::{self, Direction, Instrument, RiskError, TradeResult};
use crate::service::market::venue_account::{self, NETWORK_SETTING, Network, VENUE_SETTING, Venue};
use crate::service::watchlist_quotes::WatchlistQuoteBook;
use crate::service::work_queue::{self, Pending};
use crate::store::SharedStore;
use crate::ui::icons::Icon;
use crate::ui::kit;
use crate::ui::theme;
use eframe::egui;
use rust_decimal::{Decimal, RoundingStrategy};

/// The preset a risk percentage is, for the segmented control's plate.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum RiskPreset {
    Half,
    One,
    Two,
    Five,
}

impl RiskPreset {
    const ALL: [(RiskPreset, &'static str); 4] = [
        (RiskPreset::Half, "0.5%"),
        (RiskPreset::One, "1%"),
        (RiskPreset::Two, "2%"),
        (RiskPreset::Five, "5%"),
    ];

    fn value(self) -> &'static str {
        match self {
            Self::Half => "0.5",
            Self::One => "1",
            Self::Two => "2",
            Self::Five => "5",
        }
    }

    fn of(value: Decimal) -> Option<Self> {
        Self::ALL
            .into_iter()
            .map(|(preset, _)| preset)
            .find(|preset| risk::parse_decimal(preset.value()).ok() == Some(value))
    }
}

/// What a press on the page asks the app for.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RiskAction {
    /// Open Settings on the API keys page, where the exchange keys are saved.
    OpenBybitSettings,
}

/// One open calculator, as a tab shows it.
pub struct RiskTab {
    id: u64,
    store: SharedStore,
    chart: ChartLink,
    /// The exchange whose wallet the equity buttons read: the account panel's choice.
    venue: Venue,
    /// And the network: a testnet key belongs to a testnet account.
    environment: Network,
    deposit: String,
    risk_pct: String,
    entry: String,
    stop: String,
    leverage: String,
    tps: [String; 3],
    instrument: Instrument,
    /// The exchange wallet read in flight, and why the last read failed.
    equity: Option<Pending<Result<f64, String>>>,
    equity_error: Option<String>,
    actions: Vec<RiskAction>,
}

impl RiskTab {
    pub fn new(id: u64, store: SharedStore, chart: ChartLink) -> Self {
        let venue = store
            .lock()
            .ok()
            .and_then(|store| store.setting::<String>(VENUE_SETTING))
            .as_deref()
            .and_then(Venue::parse)
            .unwrap_or_default();
        let environment = store
            .lock()
            .ok()
            .and_then(|store| store.setting::<String>(NETWORK_SETTING))
            .as_deref()
            .and_then(Network::parse)
            .unwrap_or_default();
        Self {
            id,
            store,
            chart,
            venue,
            environment,
            deposit: "1000".to_owned(),
            risk_pct: "1".to_owned(),
            entry: String::new(),
            stop: String::new(),
            leverage: "10".to_owned(),
            tps: Default::default(),
            instrument: Instrument::Futures,
            equity: None,
            equity_error: None,
            actions: Vec::new(),
        }
    }

    pub fn id(&self) -> u64 {
        self.id
    }

    pub fn title(&self) -> &'static str {
        tr!("Risk Calculator")
    }

    /// The next thing the page asked for, once.
    pub fn take_actions(&mut self) -> Vec<RiskAction> {
        std::mem::take(&mut self.actions)
    }

    pub fn ui(&mut self, ui: &mut egui::Ui, quotes: &WatchlistQuoteBook) {
        self.poll_equity();

        egui::Panel::top(egui::Id::new(("risk-header", self.id)))
            .exact_size(kit::bar::HEIGHT)
            .frame(egui::Frame::new().fill(theme::chrome()))
            .show(ui, |ui| self.show_bar(ui));

        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(theme::background()))
            .show(ui, |ui| {
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| self.show_page(ui, quotes));
            });
    }

    fn show_bar(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_centered(|ui| {
            ui.add_space(12.0);
            ui.label(kit::text(
                self.title(),
                kit::size::HEADLINE,
                kit::BOLD,
                theme::text_primary(),
            ));
            ui.add_space(8.0);
            kit::status_badge(ui, tr!("Read-only"), kit::Tone::Neutral);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.add_space(12.0);
                if !venue_account::configured(self.venue, self.environment)
                    && kit::push_button(ui, Some(Icon::Key), tr!("Add an API key…"), true).clicked()
                {
                    self.actions.push(RiskAction::OpenBybitSettings);
                    ui.ctx().request_repaint();
                }
            });
        });
    }

    fn show_page(&mut self, ui: &mut egui::Ui, quotes: &WatchlistQuoteBook) {
        let margin = 16.0;
        ui.add_space(margin);
        ui.horizontal(|ui| {
            ui.add_space(margin);
            ui.vertical(|ui| {
                ui.set_max_width(ui.available_width().min(1080.0));
                self.show_inputs(ui, quotes);
                ui.add_space(12.0);
                self.show_results(ui);
            });
        });
    }

    fn show_inputs(&mut self, ui: &mut egui::Ui, quotes: &WatchlistQuoteBook) {
        kit::card_frame(false).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(kit::text(
                tr!("Inputs"),
                kit::size::HEADLINE,
                kit::SEMIBOLD,
                theme::text_primary(),
            ));
            ui.add_space(10.0);
            ui.columns(3, |columns| {
                kit::field(
                    &mut columns[0],
                    ("risk-deposit", self.id),
                    tr!("Deposit"),
                    None,
                    tr!("For example 1000"),
                    &mut self.deposit,
                    false,
                );
                kit::field(
                    &mut columns[1],
                    ("risk-percent", self.id),
                    tr!("Risk %"),
                    None,
                    tr!("For example 1"),
                    &mut self.risk_pct,
                    false,
                );
                columns[2].add_enabled_ui(self.instrument == Instrument::Futures, |ui| {
                    kit::field(
                        ui,
                        ("risk-leverage", self.id),
                        tr!("Leverage"),
                        None,
                        tr!("1 to 125"),
                        &mut self.leverage,
                        false,
                    );
                });
            });
            ui.add_space(8.0);
            ui.columns(3, |columns| {
                kit::field(
                    &mut columns[0],
                    ("risk-entry", self.id),
                    tr!("Entry price"),
                    None,
                    tr!("For example 60000"),
                    &mut self.entry,
                    false,
                );
                kit::field(
                    &mut columns[1],
                    ("risk-stop", self.id),
                    tr!("Stop price"),
                    None,
                    tr!("For example 58200"),
                    &mut self.stop,
                    false,
                );
                kit::field_title(&mut columns[2], tr!("Instrument"));
                kit::segmented(
                    &mut columns[2],
                    egui::Id::new(("risk-instrument", self.id)),
                    &[
                        (Instrument::Spot, tr!("Spot")),
                        (Instrument::Futures, tr!("Futures")),
                    ],
                    &mut self.instrument,
                );
            });
            ui.add_space(8.0);
            ui.columns(3, |columns| {
                for (index, column) in columns.iter_mut().enumerate() {
                    kit::field(
                        column,
                        ("risk-take-profit", self.id * 4 + index as u64),
                        &tr!("Take profit {number}", number = index + 1),
                        None,
                        tr!("Optional"),
                        &mut self.tps[index],
                        false,
                    );
                }
            });
            ui.add_space(12.0);
            self.show_quick_actions(ui, quotes);
        });
    }

    fn show_quick_actions(&mut self, ui: &mut egui::Ui, quotes: &WatchlistQuoteBook) {
        let chart = self.chart.get();
        let last = chart
            .as_ref()
            .and_then(|instrument| quotes.get(instrument))
            .and_then(|quote| quote.last);
        let chart_price = last.filter(|price| price.is_finite() && *price > 0.0);
        ui.horizontal_wrapped(|ui| {
            let tip = match &chart {
                Some(instrument) => {
                    tr!(
                        "Take the live price of {symbol}",
                        symbol = instrument.symbol
                    )
                }
                None => tr!("Open a chart first").to_owned(),
            };
            if kit::sheet_button(ui, tr!("Use chart price"), false, chart_price.is_some())
                .on_hover_text(tip)
                .clicked()
                && let Some(price) = chart_price
            {
                self.entry = number_text(price);
            }
            let equity_busy = self.equity.as_ref().is_some_and(Pending::is_pending);
            let equity_enabled =
                venue_account::configured(self.venue, self.environment) && !equity_busy;
            let label = if equity_busy {
                tr!("Reading the balance…")
            } else {
                tr!("Use the exchange equity")
            };
            if kit::sheet_button(ui, label, false, equity_enabled).clicked() {
                self.start_equity(ui.ctx());
            }
            if let (Some(instrument), Some(price)) = (&chart, chart_price) {
                ui.label(kit::text(
                    tr!(
                        "{symbol} at {price}",
                        symbol = instrument.symbol,
                        price = number_text(price)
                    ),
                    kit::size::CAPTION + 0.5,
                    kit::REGULAR,
                    theme::text_tertiary(),
                ));
            }
            if let Some(error) = self.equity_error.as_deref() {
                ui.label(kit::text(
                    tr!("The exchange balance could not be read"),
                    kit::size::CAPTION + 0.5,
                    kit::REGULAR,
                    theme::ORANGE,
                ));
                if !error.is_empty() {
                    ui.label(kit::text(
                        error.to_owned(),
                        kit::size::CAPTION,
                        kit::REGULAR,
                        theme::text_tertiary(),
                    ));
                }
            }
        });
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            ui.label(kit::text(
                tr!("Risk preset"),
                kit::size::CAPTION + 0.5,
                kit::SEMIBOLD,
                theme::text_secondary(),
            ));
            let chosen = risk::parse_decimal(&self.risk_pct)
                .ok()
                .and_then(RiskPreset::of);
            let mut selected = chosen;
            kit::segmented(
                ui,
                egui::Id::new(("risk-preset", self.id)),
                &RiskPreset::ALL.map(|(preset, label)| (Some(preset), label)),
                &mut selected,
            );
            if selected != chosen
                && let Some(preset) = selected
            {
                self.risk_pct = preset.value().to_owned();
            }
        });
    }

    fn show_results(&mut self, ui: &mut egui::Ui) {
        if self.is_incomplete() {
            kit::card_frame(false).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(kit::text(
                    tr!("Enter a deposit, an entry and a stop to see the result."),
                    kit::size::BODY,
                    kit::REGULAR,
                    theme::text_secondary(),
                ));
            });
            return;
        }
        let result = match self.calculate() {
            Ok(result) => result,
            Err(error) => {
                kit::notice_card(
                    ui,
                    Icon::Triangle,
                    theme::ORANGE,
                    tr!("The inputs need checking"),
                    Some(message(error)),
                    None,
                );
                return;
            }
        };
        self.show_result(ui, &result);
    }

    fn show_result(&self, ui: &mut egui::Ui, result: &TradeResult) {
        kit::card_frame(false).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(kit::text(
                    tr!("Results"),
                    kit::size::HEADLINE,
                    kit::SEMIBOLD,
                    theme::text_primary(),
                ));
                ui.add_space(8.0);
                let (label, tone) = match result.direction {
                    Direction::Long => (tr!("Long"), kit::Tone::Good),
                    Direction::Short => (tr!("Short"), kit::Tone::Bad),
                };
                kit::status_badge(ui, label, tone);
                kit::status_badge(
                    ui,
                    match result.instrument {
                        Instrument::Spot => tr!("Spot"),
                        Instrument::Futures => tr!("Futures"),
                    },
                    kit::Tone::Neutral,
                );
                if let Some(instrument) = self.chart.get() {
                    ui.label(kit::text(
                        instrument.symbol,
                        kit::size::CALLOUT,
                        kit::REGULAR,
                        theme::text_secondary(),
                    ));
                }
            });
            ui.add_space(10.0);
            egui::Grid::new(("risk-facts", self.id))
                .num_columns(2)
                .spacing([28.0, 8.0])
                .show(ui, |ui| {
                    fact(ui, tr!("Max loss"), money(result.max_loss_usd));
                    fact(ui, tr!("Position size"), money(result.position_size_usd));
                    fact(ui, tr!("Coins"), coins(result.position_size_coins));
                    fact(ui, tr!("Margin required"), money(result.margin_required));
                    fact(ui, tr!("Stop distance"), percent(result.stop_distance_pct));
                    if let Some(liq) = result.liq_price {
                        fact(ui, tr!("Liquidation price"), money(liq));
                    }
                    if let Some(distance) = result.liq_distance_pct {
                        fact(ui, tr!("Liquidation distance"), percent(distance));
                    }
                });
            ui.add_space(8.0);
            if result.instrument == Instrument::Futures {
                ui.label(kit::text(
                    tr!("Leverage changes the margin, not the risk."),
                    kit::size::CAPTION + 0.5,
                    kit::REGULAR,
                    theme::text_tertiary(),
                ));
            }
            if result.stop_beyond_liq {
                ui.add_space(10.0);
                ui.label(kit::text(
                    tr!("Stop is behind the liquidation price"),
                    kit::size::SUBHEADLINE + 1.0,
                    kit::BOLD,
                    theme::DOWN,
                ));
                ui.label(kit::text(
                    tr!(
                        "The exchange closes the position before the stop fires: the whole margin is lost, not the planned risk."
                    ),
                    kit::size::CALLOUT,
                    kit::REGULAR,
                    theme::DOWN,
                ));
            }
            if result.instrument == Instrument::Spot {
                ui.add_space(8.0);
                ui.label(kit::text(
                    tr!("Spot cannot be liquidated: the whole position is paid from the deposit."),
                    kit::size::CAPTION + 0.5,
                    kit::REGULAR,
                    theme::text_tertiary(),
                ));
            }
        });
        if result.margin_required > result.deposit {
            ui.add_space(12.0);
            kit::notice_card(
                ui,
                Icon::Triangle,
                theme::ORANGE,
                tr!("The margin is larger than the deposit."),
                None,
                None,
            );
        }
        if !result.tps.is_empty() {
            ui.add_space(12.0);
            self.show_take_profits(ui, result);
        }
    }

    fn show_take_profits(&self, ui: &mut egui::Ui, result: &TradeResult) {
        kit::card_frame(false).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(kit::text(
                tr!("Take-profits"),
                kit::size::HEADLINE,
                kit::SEMIBOLD,
                theme::text_primary(),
            ));
            ui.add_space(8.0);
            egui::Grid::new(("risk-take-profits", self.id))
                .num_columns(4)
                .striped(true)
                .spacing([24.0, 6.0])
                .show(ui, |ui| {
                    for title in [tr!("Price"), tr!("P&L"), tr!("P&L %"), tr!("R:R")] {
                        ui.label(kit::text(
                            title,
                            kit::size::CAPTION + 0.5,
                            kit::SEMIBOLD,
                            theme::text_secondary(),
                        ));
                    }
                    ui.end_row();
                    for take_profit in &result.tps {
                        cell(ui, price_text(take_profit.price));
                        cell(ui, money(take_profit.pnl_usd));
                        cell(ui, percent(take_profit.pnl_pct));
                        cell(ui, format!("{:.2}", rounded(take_profit.rr, 2)));
                        ui.end_row();
                    }
                });
        });
    }

    fn is_incomplete(&self) -> bool {
        let mut required = vec![&self.deposit, &self.risk_pct, &self.entry, &self.stop];
        if self.instrument == Instrument::Futures {
            required.push(&self.leverage);
        }
        required.iter().any(|value| value.trim().is_empty())
    }

    fn calculate(&self) -> Result<TradeResult, RiskError> {
        let leverage = match self.instrument {
            Instrument::Spot => 1,
            Instrument::Futures => u32::try_from(risk::parse_int(&self.leverage)?)
                .map_err(|_| RiskError::LeverageOutOfRange)?,
        };
        let tps = self
            .tps
            .iter()
            .filter(|text| !text.trim().is_empty())
            .map(|text| risk::parse_decimal(text))
            .collect::<Result<Vec<_>, _>>()?;
        risk::calculate_trade(&risk::TradeInput {
            deposit: risk::parse_decimal(&self.deposit)?,
            risk_pct: risk::parse_decimal(&self.risk_pct)?,
            entry: risk::parse_decimal(&self.entry)?,
            stop: risk::parse_decimal(&self.stop)?,
            leverage,
            instrument: self.instrument,
            tps,
            ..risk::TradeInput::default()
        })
    }

    fn poll_equity(&mut self) {
        let Some(pending) = &mut self.equity else {
            return;
        };
        let Some(answer) = pending.poll_or(|| Err(String::new())) else {
            return;
        };
        self.equity = None;
        match answer {
            Ok(equity) if equity.is_finite() && equity > 0.0 => {
                self.deposit = format!("{equity:.2}");
                self.equity_error = None;
            }
            Ok(_) => self.equity_error = Some(String::new()),
            Err(detail) => self.equity_error = Some(detail),
        }
    }

    fn start_equity(&mut self, ctx: &egui::Context) {
        // Whichever exchange and network the account page is on now: the choice may have changed
        // since this tab was opened.
        let (venue, environment) = match self.store.lock() {
            Ok(store) => {
                let venue = store
                    .setting::<String>(VENUE_SETTING)
                    .as_deref()
                    .and_then(Venue::parse)
                    .unwrap_or(self.venue);
                let environment = store
                    .setting::<String>(NETWORK_SETTING)
                    .as_deref()
                    .and_then(Network::parse)
                    .unwrap_or(self.environment);
                (venue, environment)
            }
            Err(_) => (self.venue, self.environment),
        };
        self.venue = venue;
        self.environment = environment;
        self.equity_error = None;
        self.equity = Some(work_queue::start(Some(ctx), move || {
            venue_account::client(venue, environment)
                .and_then(|client| client.equity())
                .map_err(|error| error.to_string())
        }));
    }
}

/// The line under a field that the page names itself, such as the instrument picker.
fn fact(ui: &mut egui::Ui, label: &str, value: String) {
    ui.label(kit::text(
        label,
        kit::size::CALLOUT,
        kit::REGULAR,
        theme::text_secondary(),
    ));
    ui.label(kit::text(
        value,
        kit::size::CALLOUT,
        kit::MEDIUM,
        theme::text_primary(),
    ));
    ui.end_row();
}

fn cell(ui: &mut egui::Ui, text: String) {
    ui.label(kit::text(
        text,
        kit::size::CALLOUT,
        kit::REGULAR,
        theme::text_primary(),
    ));
}

/// What the interface says about a refused trade. One message per rule, as the bot writes them.
fn message(error: RiskError) -> &'static str {
    match error {
        RiskError::NotANumber => tr!("Type a number, for example 1000."),
        RiskError::NotAnInteger => tr!("The leverage must be a whole number."),
        RiskError::DepositNotPositive => tr!("The deposit must be greater than zero."),
        RiskError::RiskOutOfRange => tr!("The risk must be above 0 and at most 100%."),
        RiskError::PriceNotPositive => tr!("The entry and the stop must be greater than zero."),
        RiskError::EntryEqualsStop => tr!("The entry and the stop must differ."),
        RiskError::LeverageOutOfRange => tr!("The leverage must be from 1 to 125."),
        RiskError::MmrOutOfRange => tr!("The maintenance rate must be from 0 to 100%."),
        RiskError::StopTooClose => tr!("The stop must be at least 0.01% from the entry."),
        RiskError::TakeProfitNotPositive => tr!("A take-profit must be greater than zero."),
        RiskError::TakeProfitEqualsEntry => tr!("A take-profit cannot equal the entry."),
        RiskError::TakeProfitWrongSide => {
            tr!("A long's take-profit must be above the entry, a short's below it.")
        }
        RiskError::OutOfRange => tr!("The numbers are too large."),
    }
}

/// Money, two decimals, as the bot writes it: `$160.00`. The bot's `:.2f` rounds; the formatter
/// alone would cut, so the value is rounded first (half to even, as Python rounds).
fn money(value: Decimal) -> String {
    format!("${:.2}", rounded(value, 2))
}

/// The bot prints coins with eight decimals.
fn coins(value: Decimal) -> String {
    format!("{:.8}", rounded(value, 8))
}

/// A price as it was entered, without the zeros a decimal keeps: `90.5`, `54300`.
fn price_text(value: Decimal) -> String {
    value.normalize().to_string()
}

fn percent(value: Decimal) -> String {
    format!("{:.2}%", rounded(value, 2))
}

fn rounded(value: Decimal, places: u32) -> Decimal {
    value.round_dp_with_strategy(places, RoundingStrategy::MidpointNearestEven)
}

/// A chart price as an editable field, at the precision the quotes carry and no exponent.
fn number_text(value: f64) -> String {
    let mut text = format!("{value:.10}");
    if let Some(dot) = text.find('.') {
        while text.len() > dot + 1 && text.ends_with('0') {
            text.pop();
        }
        if text.len() == dot + 1 {
            text.pop();
        }
    }
    text
}
