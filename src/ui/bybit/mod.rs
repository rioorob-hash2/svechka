//! The exchange account tab: what the saved API key may see — the wallet's equity and coins, the
//! open positions, the open orders, and the key's own permissions — refreshed every fifteen seconds
//! from a worker thread and drawn from the last answer.
//!
//! The tab reads. It has no button that sends anything: the order layer in
//! `service::market::bybit_account` refuses every call, and this page has no control for it. The
//! key itself is read from the platform's secret store when a request is made, and the page only
//! ever shows [`exchange_keys::mask_key`]'s ends of it.

use crate::i18n::tr;
use crate::service::market::account_levels::SHOW_ON_CHART_SETTING;
use crate::service::market::exchange_trading;
use crate::service::market::venue_account::{
    self, AccountError, AccountSnapshot, ApiKeyInfo, ClosedPosition, CoinBalance, NETWORK_SETTING,
    Network, OpenOrder, Position, VENUE_SETTING, Venue,
};
use crate::service::work_queue::{self, Pending};
use crate::store::SharedStore;
use crate::ui::icons::Icon;
use crate::ui::kit;
use crate::ui::kit::time_text;
use crate::ui::theme;
use eframe::egui;

use std::time::{Duration, Instant};

/// Whether a key is saved for an exchange: the page's empty state asks before a request can.
fn key_saved(venue: Venue, network: Network) -> bool {
    venue_account::configured(venue, network)
}

/// How often the tab asks Bybit on its own.
const REFRESH: Duration = Duration::from_secs(15);

/// How often the trade history is asked for: a page of closed trades is not something to read on
/// the fifteen-second rhythm of the living account.
const HISTORY_REFRESH: Duration = Duration::from_secs(60);

/// What a metric says when Bybit does not report it: a dash, never a zero nobody sent.
const DASH: &str = "—";

/// What a press on the page asks the app to do.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum BybitAction {
    /// Open Settings on the Bybit page, where the key is saved.
    OpenSettings,
}

/// One exchange account, as the tab shows it.
pub struct BybitTab {
    id: u64,
    store: SharedStore,
    /// The exchange this tab reads, and whether its mainnet or testnet account: two switches the
    /// panel keeps, and the charts follow them.
    venue: Venue,
    environment: Network,
    /// Whether the chart draws the account's levels; the person's switch, on by default.
    show_on_chart: bool,
    /// The key's first and last four characters, never the key.
    key_mask: String,
    snapshot: Option<AccountSnapshot>,
    error: Option<String>,
    pending: Option<Pending<Result<AccountSnapshot, AccountError>>>,
    /// When the last request started, for the fifteen-second rhythm.
    last_started: Option<Instant>,
    /// The Refresh button was pressed: ask again even inside the fifteen seconds.
    refresh: bool,
    /// A cancellation in flight.
    cancelling: Option<Pending<Result<(), String>>>,
    /// A close in flight: one order at a time, on the market its row names.
    closing: Option<Pending<Result<(), String>>>,
    close_error: Option<String>,
    /// The trades that are over, newest first, and the read that keeps them current.
    closed: Vec<ClosedPosition>,
    closed_job: Option<Pending<Result<Vec<ClosedPosition>, String>>>,
    closed_at: Option<Instant>,
    cancel_error: Option<String>,
    actions: Vec<BybitAction>,
}

impl BybitTab {
    pub fn new(id: u64, store: SharedStore) -> Self {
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
            .and_then(|name| Network::parse(&name))
            .unwrap_or_default();
        // A venue saved with a network it no longer offers (Bitunix has only Mainnet) opens on the
        // network it does have rather than on an error the segmented switch cannot even undo.
        let environment = if venue.has(environment) {
            environment
        } else {
            Network::Mainnet
        };
        let show_on_chart = store
            .lock()
            .ok()
            .and_then(|store| store.setting::<bool>(SHOW_ON_CHART_SETTING))
            .unwrap_or(true);
        Self {
            id,
            store,
            venue,
            environment,
            show_on_chart,
            key_mask: String::new(),
            snapshot: None,
            error: None,
            pending: None,
            last_started: None,
            refresh: false,

            cancelling: None,
            closing: None,
            close_error: None,
            closed: Vec::new(),
            closed_job: None,
            closed_at: None,
            cancel_error: None,
            actions: Vec::new(),
        }
    }

    pub fn id(&self) -> u64 {
        self.id
    }

    pub fn title(&self) -> &'static str {
        tr!("Exchange Account")
    }

    /// The next thing the page asked for, once.
    pub fn take_actions(&mut self) -> Vec<BybitAction> {
        std::mem::take(&mut self.actions)
    }

    pub fn ui(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        self.poll();
        self.tick(&ctx);
        self.tick_closed(&ctx);

        egui::Panel::top(egui::Id::new(("bybit-header", self.id)))
            .exact_size(kit::bar::HEIGHT)
            .frame(egui::Frame::new().fill(theme::chrome()))
            .show(ui, |ui| self.show_bar(ui));

        self.show_line_colours(ui);
        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(theme::background()))
            .show(ui, |ui| {
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| self.show_page(ui));
            });
    }

    /// The interval: an answer is asked for again every [`REFRESH`], and the frame that will need
    /// it is woken then. One request at a time; the panel never blocks the frame on the network.
    fn tick(&mut self, ctx: &egui::Context) {
        if let Some(started) = self.last_started {
            let elapsed = started.elapsed();
            if elapsed < REFRESH {
                ctx.request_repaint_after(REFRESH - elapsed);
            }
        }
        if self.pending.is_some() {
            return;
        }
        let due = self
            .last_started
            .is_none_or(|started| started.elapsed() >= REFRESH);
        if due || self.refresh {
            self.start(ctx);
        }
    }

    fn start(&mut self, ctx: &egui::Context) {
        let clicked = std::mem::take(&mut self.refresh);
        self.last_started = Some(Instant::now());
        // A press on Refresh asks for the history too: the person wants what the page shows now,
        // not what it showed a minute ago.
        if clicked {
            self.closed_at = None;
        }
        let Ok(client) = venue_account::client(self.venue, self.environment) else {
            // No key: the page says where to add one, and there is nothing to ask.
            self.key_mask.clear();
            self.snapshot = None;
            self.error = None;
            return;
        };
        self.key_mask = client.key_mask();
        self.pending = Some(work_queue::start(Some(ctx), move || {
            venue_account::snapshot_cached(client.as_ref(), Instant::now(), clicked)
        }));
    }

    /// Reads the trades that are over. The exchange keeps the history, so it is asked for once a
    /// minute rather than on the living account's fifteen-second rhythm; Bybit and Bitunix answer it.
    fn tick_closed(&mut self, ctx: &egui::Context) {
        if let Some(answer) = self.closed_job.as_mut().and_then(|pending| pending.poll()) {
            self.closed_job = None;
            self.closed_at = Some(Instant::now());
            match answer {
                Ok(trades) => self.closed = trades,
                Err(_) => self.closed.clear(),
            }
        }
        if self.closed_job.is_some() || !matches!(self.venue, Venue::Bybit | Venue::Bitunix) {
            return;
        }
        let due = self
            .closed_at
            .is_none_or(|at| at.elapsed() >= HISTORY_REFRESH);
        if !due {
            if let Some(at) = self.closed_at {
                ctx.request_repaint_after(HISTORY_REFRESH - at.elapsed());
            }
            return;
        }
        let (ctx, network, venue) = (ctx.clone(), self.environment, self.venue);
        self.closed_job = Some(work_queue::start(Some(&ctx), move || {
            let client =
                venue_account::client(venue, network).map_err(|error| error.to_string())?;
            client.closed_positions().map_err(|error| error.to_string())
        }));
    }

    fn poll(&mut self) {
        self.poll_cancel();
        self.poll_close();
        let Some(pending) = &mut self.pending else {
            return;
        };
        let Some(answer) = pending.poll() else {
            return;
        };
        self.pending = None;
        match answer {
            Ok(snapshot) => {
                self.snapshot = Some(snapshot);
                self.error = None;
            }
            Err(AccountError::NoKeys) => {
                self.snapshot = None;
                self.error = None;
            }
            Err(error) => self.error = Some(error.to_string()),
        }
    }

    /// The cancellation's answer: the account is read again either way, because an order
    /// that vanished is news too.
    fn poll_cancel(&mut self) {
        let Some(answer) = self.cancelling.as_mut().and_then(|pending| pending.poll()) else {
            return;
        };
        self.cancelling = None;
        match answer {
            Ok(()) => {
                self.cancel_error = None;
                self.refresh = true;
            }
            Err(error) => self.cancel_error = Some(error),
        }
    }

    /// The close's answer: the account is read again either way, because a position that is gone is
    /// news too, and a refusal is the one thing the person has to see.
    fn poll_close(&mut self) {
        let Some(answer) = self.closing.as_mut().and_then(|pending| pending.poll()) else {
            return;
        };
        self.closing = None;
        match answer {
            Ok(()) => {
                self.close_error = None;
                self.refresh = true;
            }
            Err(error) => self.close_error = Some(error),
        }
    }

    fn set_environment(&mut self, environment: Network) {
        if self.environment == environment {
            return;
        }
        self.environment = environment;
        if let Ok(store) = self.store.lock() {
            let _ = store.set_setting(NETWORK_SETTING, &environment.name().to_owned());
        }
        // The other network has another account: drop what this one showed and ask again now.
        self.snapshot = None;
        self.error = None;
        self.last_started = None;
        self.refresh = true;
    }

    /// The exchange is the person's choice and is saved as it is made: another exchange is another
    /// account, so what the page showed is dropped and the new one is asked for at once.
    fn set_venue(&mut self, venue: Venue) {
        if self.venue == venue {
            return;
        }
        self.venue = venue;
        if !venue.has(self.environment) {
            self.environment = Network::Mainnet;
        }
        if let Ok(store) = self.store.lock() {
            let _ = store.set_setting(VENUE_SETTING, &venue.name().to_owned());
            let _ = store.set_setting(NETWORK_SETTING, &self.environment.name().to_owned());
        }
        self.key_mask.clear();
        self.snapshot = None;
        self.error = None;
        self.last_started = None;
        self.refresh = true;
    }

    /// The chart draws its levels from this setting; it is saved as the switch is flipped.
    fn set_show_on_chart(&mut self, on: bool) {
        if self.show_on_chart == on {
            return;
        }
        self.show_on_chart = on;
        if let Ok(store) = self.store.lock() {
            let _ = store.set_setting(SHOW_ON_CHART_SETTING, &on);
        }
    }

    /// The colours the account's lines take on a chart: four wells, saved as the person picks them,
    /// and read back by the chart on its next frame. Shown only while the account is on the charts
    /// at all — colours for lines nobody draws are noise.
    fn show_line_colours(&mut self, ui: &mut egui::Ui) {
        if !self.show_on_chart {
            return;
        }
        let palette = crate::service::market::account_levels::Palette::saved(&self.store);
        let mut picked: Option<(&str, egui::Color32)> = None;
        ui.horizontal(|ui| {
            ui.add_space(12.0);
            ui.label(kit::text(
                tr!("Colours of the account's lines"),
                kit::size::CAPTION + 0.5,
                kit::REGULAR,
                theme::text_tertiary(),
            ));
            ui.add_space(4.0);
            for (key, label, colour) in [
                (
                    crate::service::market::account_levels::LIMIT_BUY_SETTING,
                    tr!("Buy limits"),
                    palette.limit_buy,
                ),
                (
                    crate::service::market::account_levels::LIMIT_SELL_SETTING,
                    tr!("Sell limits"),
                    palette.limit_sell,
                ),
                (
                    crate::service::market::account_levels::TAKE_PROFIT_SETTING,
                    tr!("Take profit"),
                    palette.take_profit,
                ),
                (
                    crate::service::market::account_levels::STOP_LOSS_SETTING,
                    tr!("Stop loss"),
                    palette.stop_loss,
                ),
            ] {
                if let Some(chosen) = kit::color_well(
                    ui,
                    egui::vec2(18.0, 18.0),
                    label,
                    colour,
                    egui::color_picker::Alpha::Opaque,
                ) {
                    picked = Some((key, chosen));
                }
            }
        });
        if let Some((key, colour)) = picked
            && let Ok(store) = self.store.lock()
        {
            let _ = store.set_setting(key, &crate::service::market::account_levels::hex(colour));
        }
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
                let mut on = self.show_on_chart;
                if kit::switch(ui, &mut on, tr!("Show the account on the chart")).clicked() {
                    self.set_show_on_chart(on);
                }
                ui.label(kit::text(
                    tr!("Show the account on the chart"),
                    kit::size::CALLOUT,
                    kit::REGULAR,
                    theme::text_secondary(),
                ));
                ui.add_space(12.0);
                let can_refresh = self.pending.is_none() && key_saved(self.venue, self.environment);
                if kit::sheet_button(ui, tr!("Refresh"), false, can_refresh).clicked() {
                    self.refresh = true;
                }
                // The networks this exchange has, so the picker never offers a dead one. The
                // row is laid out right to left, so the list is walked backwards.
                for &environment in self.venue.networks().iter().rev() {
                    let selected = self.environment == environment;
                    if kit::sheet_button(ui, environment.label(), selected, !selected).clicked() {
                        self.set_environment(environment);
                    }
                }
                ui.add_space(12.0);
                // Each exchange's name is its own brand: the picker shows it untranslated.
                let mut venue = self.venue;
                kit::segmented(
                    ui,
                    egui::Id::new(("account-venue", self.id)),
                    &Venue::ALL.map(|venue| (venue, venue.label())),
                    &mut venue,
                );
                if venue != self.venue {
                    self.set_venue(venue);
                }
            });
        });
    }

    fn show_page(&mut self, ui: &mut egui::Ui) {
        let margin = 16.0;
        ui.add_space(margin);
        ui.horizontal(|ui| {
            ui.add_space(margin);
            ui.vertical(|ui| {
                ui.set_max_width(ui.available_width().min(1180.0));
                self.show_content(ui);
            });
        });
    }

    fn show_content(&mut self, ui: &mut egui::Ui) {
        if !key_saved(self.venue, self.environment) {
            self.show_no_key(ui);
            return;
        }
        if let Some(error) = self.error.clone() {
            kit::notice_card(
                ui,
                Icon::Triangle,
                theme::ORANGE,
                tr!("The account could not be read"),
                Some(error.as_str()),
                None,
            );
            ui.add_space(12.0);
        }
        let Some(snapshot) = self.snapshot.clone() else {
            ui.add_space(24.0);
            ui.label(kit::text(
                if self.pending.is_some() {
                    tr!("Reading the account…")
                } else {
                    tr!("No answer yet.")
                },
                kit::size::BODY,
                kit::REGULAR,
                theme::text_secondary(),
            ));
            return;
        };
        self.show_summary(ui, &snapshot);
        ui.add_space(12.0);
        self.show_key(ui, &snapshot.api_key);
        ui.add_space(12.0);
        self.show_orders(ui, &snapshot);
        ui.add_space(12.0);
        // The positions, once, with the press that closes one: the page used to draw the same table
        // twice, once without that press, which only asked which of the two was the real one.
        self.show_positions_with_close(ui, &snapshot);
        ui.add_space(12.0);
        self.show_closed(ui);
    }

    /// No key saved: the page is one call to action, and the way to it.
    fn show_no_key(&mut self, ui: &mut egui::Ui) {
        ui.add_space(28.0);
        kit::card_frame(false).show(ui, |ui| {
            ui.set_width(ui.available_width().min(560.0));
            ui.label(kit::text(
                tr!("No {venue} key yet", venue = self.venue.label()),
                kit::size::TITLE2,
                kit::BOLD,
                theme::text_primary(),
            ));
            ui.add_space(6.0);
            ui.label(kit::text(
                tr!(
                    "Add a read-only {venue} API key in Settings ▸ API keys to see the balance, the positions and the open orders here.",
                    venue = self.venue.label()
                ),
                kit::size::BODY,
                kit::REGULAR,
                theme::text_secondary(),
            ));
            ui.add_space(12.0);
            if kit::sheet_button(ui, tr!("Open Settings"), true, true).clicked() {
                self.actions.push(BybitAction::OpenSettings);
                ui.ctx().request_repaint();
            }
        });
    }

    fn show_summary(&self, ui: &mut egui::Ui, snapshot: &AccountSnapshot) {
        let wallet = &snapshot.wallet;
        let pnl = snapshot.unrealised_pnl();
        kit::card_frame(false).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.label(kit::text(
                        tr!("Total equity"),
                        kit::size::CALLOUT,
                        kit::REGULAR,
                        theme::text_secondary(),
                    ));
                    ui.label(kit::text(
                        money(wallet.total_equity),
                        kit::size::TITLE2 + 6.0,
                        kit::BOLD,
                        theme::text_primary(),
                    ));
                });
                ui.add_space(28.0);
                metric(
                    ui,
                    tr!("Wallet balance"),
                    money(wallet.total_wallet_balance),
                );
                ui.add_space(28.0);
                // A unified account reports no available total; a zero there would say the
                // account can spend nothing, so the metric shows a dash instead.
                metric(
                    ui,
                    tr!("Available"),
                    available_text(wallet.total_available_balance),
                );
                ui.add_space(28.0);
                metric_tinted(ui, tr!("Unrealised P&L"), signed(pnl), tone_color(pnl));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(kit::text(
                        tr!(
                            "{environment} · updated {time} · every 15 seconds",
                            environment = snapshot.network.label(),
                            time = time_text::time_text(snapshot.fetched_at_ms)
                        ),
                        kit::size::CAPTION + 0.5,
                        kit::REGULAR,
                        theme::text_tertiary(),
                    ));
                });
            });
        });
        ui.add_space(12.0);
        kit::card_frame(false).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(kit::text(
                tr!("Coins"),
                kit::size::HEADLINE,
                kit::SEMIBOLD,
                theme::text_primary(),
            ));
            ui.add_space(8.0);
            let coins = snapshot.held_coins();
            if coins.is_empty() {
                empty_line(ui, tr!("No coin holds a balance."));
                return;
            }
            egui::Grid::new(("bybit-coins", self.id))
                .num_columns(5)
                .striped(true)
                .spacing([18.0, 6.0])
                .show(ui, |ui| {
                    for title in [
                        tr!("Coin"),
                        tr!("Wallet"),
                        tr!("Equity"),
                        tr!("Value"),
                        tr!("Available"),
                    ] {
                        ui.label(kit::text(
                            title,
                            kit::size::CAPTION + 0.5,
                            kit::SEMIBOLD,
                            theme::text_secondary(),
                        ));
                    }
                    ui.end_row();
                    for coin in coins {
                        coin_row(ui, coin);
                        ui.end_row();
                    }
                });
        });
    }

    fn show_key(&self, ui: &mut egui::Ui, key: &ApiKeyInfo) {
        kit::card_frame(false).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(kit::text(
                    tr!("API key"),
                    kit::size::HEADLINE,
                    kit::SEMIBOLD,
                    theme::text_primary(),
                ));
                ui.add_space(6.0);
                if !self.key_mask.is_empty() {
                    ui.label(kit::text(
                        self.key_mask.clone(),
                        kit::size::CALLOUT,
                        kit::REGULAR,
                        theme::text_secondary(),
                    ));
                }
                ui.add_space(10.0);
                let (label, tone) = if key.read_only {
                    (tr!("Trading is off for this key"), kit::Tone::Good)
                } else {
                    (tr!("This key may trade"), kit::Tone::Warning)
                };
                kit::status_badge(ui, label, tone);
            });
            ui.add_space(8.0);
            let permissions = key.permissions.clone();
            ui.horizontal_wrapped(|ui| {
                ui.label(kit::text(
                    tr!("Permissions"),
                    kit::size::CAPTION + 0.5,
                    kit::SEMIBOLD,
                    theme::text_secondary(),
                ));
                ui.add_space(6.0);
                if permissions.is_empty() {
                    ui.label(kit::text(
                        tr!("None"),
                        kit::size::CALLOUT,
                        kit::REGULAR,
                        theme::text_primary(),
                    ));
                } else {
                    for group in permissions {
                        kit::value_chip(ui, &group, false);
                    }
                }
                ui.add_space(14.0);
                ui.label(kit::text(
                    tr!("IP whitelist"),
                    kit::size::CAPTION + 0.5,
                    kit::SEMIBOLD,
                    theme::text_secondary(),
                ));
                ui.add_space(6.0);
                ui.label(kit::text(
                    if key.ip_whitelist {
                        tr!("On")
                    } else {
                        tr!("Off (any address)")
                    },
                    kit::size::CALLOUT,
                    kit::REGULAR,
                    theme::text_primary(),
                ));
                if let Some(expiry) = key.expiry.clone() {
                    ui.add_space(14.0);
                    ui.label(kit::text(
                        tr!("Expires {date}", date = expiry),
                        kit::size::CALLOUT,
                        kit::REGULAR,
                        theme::text_primary(),
                    ));
                }
            });
        });
    }

    /// The same positions again, at the foot of the page, with the press that closes one: the order
    /// card that stood here opened trades nobody asked this page for, while the thing a person
    /// reaches for after reading the table is the way out of the position.
    fn show_positions_with_close(&mut self, ui: &mut egui::Ui, snapshot: &AccountSnapshot) {
        let mut pressed = None;
        let busy = self.closing.is_some();
        kit::card_frame(false).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(kit::text(
                tr!("Positions"),
                kit::size::HEADLINE,
                kit::SEMIBOLD,
                theme::text_primary(),
            ));
            ui.add_space(8.0);
            let positions = snapshot.open_positions();
            if positions.is_empty() {
                empty_line(ui, tr!("No open position."));
                return;
            }
            egui::Grid::new(("bybit-positions-close", self.id))
                .num_columns(9)
                .striped(true)
                .spacing([18.0, 6.0])
                .show(ui, |ui| {
                    for title in [
                        tr!("Symbol"),
                        tr!("Side"),
                        tr!("Size"),
                        tr!("Entry"),
                        tr!("Mark"),
                        tr!("Unrealised P&L"),
                        tr!("Leverage"),
                        tr!("Liquidation"),
                        tr!("Close"),
                    ] {
                        ui.label(kit::text(
                            title,
                            kit::size::CAPTION + 0.5,
                            kit::SEMIBOLD,
                            theme::text_secondary(),
                        ));
                    }
                    ui.end_row();
                    for position in positions {
                        position_row(ui, position);
                        if kit::destructive_button(ui, tr!("Close")).clicked() && !busy {
                            pressed =
                                Some((position.symbol.clone(), position.side, position.size.abs()));
                        }
                        ui.end_row();
                    }
                });
        });
        if let Some(error) = &self.close_error {
            ui.add_space(6.0);
            ui.label(kit::text(
                error.as_str(),
                kit::size::CAPTION + 0.5,
                kit::REGULAR,
                theme::ORANGE,
            ));
        }
        if let Some((symbol, side, size)) = pressed {
            let (network, ctx) = (self.environment, ui.ctx().clone());
            self.close_error = None;
            let venue = self.venue;
            self.closing = Some(work_queue::start(Some(&ctx), move || {
                exchange_trading::from_saved(venue, network)
                    .and_then(|trader| trader.close_position(&symbol, side, size))
                    .map(|_| ())
                    .map_err(|error| error.to_string())
            }));
        }
    }

    /// The trades that are over: what the account made on each, newest first. The exchange keeps
    /// the history, so nothing here is stored on this computer.
    fn show_closed(&self, ui: &mut egui::Ui) {
        kit::card_frame(false).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(kit::text(
                tr!("Trade history"),
                kit::size::HEADLINE,
                kit::SEMIBOLD,
                theme::text_primary(),
            ));
            ui.add_space(8.0);
            if self.closed.is_empty() {
                empty_line(
                    ui,
                    if matches!(self.venue, Venue::Bybit | Venue::Bitunix) {
                        tr!("No closed trades yet.")
                    } else {
                        tr!("Trade history is not available for this exchange.")
                    },
                );
                return;
            }
            egui::Grid::new(("bybit-history", self.id))
                .num_columns(7)
                .striped(true)
                .spacing([18.0, 6.0])
                .show(ui, |ui| {
                    for title in [
                        tr!("Symbol"),
                        tr!("Side"),
                        tr!("Size"),
                        tr!("Entry"),
                        tr!("Exit"),
                        tr!("Closed P&L"),
                        tr!("Closed"),
                    ] {
                        ui.label(kit::text(
                            title,
                            kit::size::CAPTION + 0.5,
                            kit::SEMIBOLD,
                            theme::text_secondary(),
                        ));
                    }
                    ui.end_row();
                    for trade in &self.closed {
                        cell(ui, trade.symbol.clone(), theme::text_primary());
                        cell(ui, trade.side.position_label(), theme::text_primary());
                        cell(ui, crate::format::price(trade.qty), theme::text_primary());
                        cell(
                            ui,
                            crate::format::price(trade.entry),
                            theme::text_secondary(),
                        );
                        cell(
                            ui,
                            crate::format::price(trade.exit),
                            theme::text_secondary(),
                        );
                        cell(ui, signed(trade.profit), tone_color(trade.profit));
                        cell(
                            ui,
                            time_text::compact_text(trade.closed_at.saturating_mul(1000)),
                            theme::text_secondary(),
                        );
                        ui.end_row();
                    }
                });
        });
    }

    fn show_orders(&mut self, ui: &mut egui::Ui, snapshot: &AccountSnapshot) {
        kit::card_frame(false).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(kit::text(
                tr!("Open orders"),
                kit::size::HEADLINE,
                kit::SEMIBOLD,
                theme::text_primary(),
            ));
            ui.add_space(8.0);
            if snapshot.orders.is_empty() {
                empty_line(ui, tr!("No open order."));
                return;
            }
            egui::Grid::new(("bybit-orders", self.id))
                .num_columns(9)
                .striped(true)
                .spacing([18.0, 6.0])
                .show(ui, |ui| {
                    for title in [
                        tr!("Symbol"),
                        tr!("Market"),
                        tr!("Side"),
                        tr!("Type"),
                        tr!("Quantity"),
                        tr!("Price"),
                        tr!("Status"),
                        tr!("Placed"),
                        "",
                    ] {
                        ui.label(kit::text(
                            title,
                            kit::size::CAPTION + 0.5,
                            kit::SEMIBOLD,
                            theme::text_secondary(),
                        ));
                    }
                    ui.end_row();
                    let ctx = ui.ctx().clone();
                    for order in &snapshot.orders {
                        order_row(ui, order);
                        let busy = self.cancelling.is_some();
                        let id = order.order_id.clone();
                        if kit::destructive_button(ui, tr!("Cancel")).clicked() && !busy {
                            let network = self.environment;
                            let venue = self.venue;
                            let symbol = order.symbol.clone();
                            self.cancel_error = None;
                            self.cancelling = Some(work_queue::start(Some(&ctx), move || {
                                exchange_trading::from_saved(venue, network)
                                    .and_then(|trader| trader.cancel(&symbol, &id))
                                    .map_err(|error| error.to_string())
                            }));
                        }
                        ui.end_row();
                    }
                });
            if let Some(error) = &self.cancel_error {
                ui.add_space(6.0);
                ui.label(kit::text(
                    tr!(
                        "The order could not be cancelled: {error}",
                        error = error.clone()
                    ),
                    kit::size::CAPTION + 0.5,
                    kit::REGULAR,
                    theme::ORANGE,
                ));
            }
        });
    }
}

// MARK: Cells

fn cell(ui: &mut egui::Ui, text: impl Into<String>, color: egui::Color32) {
    ui.label(kit::text(
        text.into(),
        kit::size::CALLOUT,
        kit::REGULAR,
        color,
    ));
}

fn metric(ui: &mut egui::Ui, title: &str, value: String) {
    metric_tinted(ui, title, value, theme::text_primary());
}

fn metric_tinted(ui: &mut egui::Ui, title: &str, value: String, color: egui::Color32) {
    ui.vertical(|ui| {
        ui.label(kit::text(
            title,
            kit::size::CALLOUT,
            kit::REGULAR,
            theme::text_secondary(),
        ));
        ui.label(kit::text(value, kit::size::BODY + 1.0, kit::MEDIUM, color));
    });
}

fn empty_line(ui: &mut egui::Ui, text: &str) {
    ui.label(kit::text(
        text,
        kit::size::BODY,
        kit::REGULAR,
        theme::text_secondary(),
    ));
}

fn coin_row(ui: &mut egui::Ui, coin: &CoinBalance) {
    cell(ui, coin.coin.clone(), theme::text_primary());
    cell(
        ui,
        crate::format::price(coin.wallet_balance),
        theme::text_primary(),
    );
    cell(ui, crate::format::price(coin.equity), theme::text_primary());
    cell(ui, money(coin.usd_value), theme::text_primary());
    // What the coin holds beyond the part locked for orders: Bybit's unified account reports no
    // withdrawable amount, and a column of zeros would hide what is really there.
    cell(
        ui,
        crate::format::price(coin.available()),
        theme::text_secondary(),
    );
}

fn position_row(ui: &mut egui::Ui, position: &Position) {
    cell(ui, position.symbol.clone(), theme::text_primary());
    cell(ui, position.side_label(), theme::text_primary());
    cell(
        ui,
        crate::format::price(position.size),
        theme::text_primary(),
    );
    cell(
        ui,
        crate::format::price(position.avg_price),
        theme::text_secondary(),
    );
    cell(
        ui,
        crate::format::price(position.mark_price),
        theme::text_secondary(),
    );
    let pnl = position.unrealised_pnl;
    cell(ui, signed(pnl), tone_color(pnl));
    cell(
        ui,
        format!("{}x", crate::format::price(position.leverage)),
        theme::text_secondary(),
    );
    cell(
        ui,
        crate::format::price(position.liq_price),
        theme::text_secondary(),
    );
}

fn order_row(ui: &mut egui::Ui, order: &OpenOrder) {
    cell(ui, order.symbol.clone(), theme::text_primary());
    // Bybit keeps the spot orders and the perpetuals' on one list and one symbol names both: the
    // row says which market it works in, so two orders at one price stay tellable apart.
    let market = match order.category {
        crate::service::market::venue_account::OrderCategory::Spot => tr!("Spot"),
        crate::service::market::venue_account::OrderCategory::Linear => tr!("Perpetual"),
    };
    cell(ui, market, theme::text_secondary());
    cell(ui, order.side_label(), theme::text_primary());
    cell(ui, order.order_type.clone(), theme::text_secondary());
    cell(ui, crate::format::price(order.qty), theme::text_primary());
    let price = if order.order_type.eq_ignore_ascii_case("Market") {
        tr!("Market").to_owned()
    } else {
        crate::format::price(order.price)
    };
    cell(ui, price, theme::text_primary());
    // A limit order keeps its duration; a market order has none to show.
    let status = if order.time_in_force.trim().is_empty() {
        order.order_status.clone()
    } else {
        format!("{} · {}", order.order_status, order.time_in_force.trim())
    };
    cell(ui, status, theme::text_secondary());
    cell(
        ui,
        time_text::compact_text(order.created_time),
        theme::text_tertiary(),
    );
}

/// A gain is green, a loss red, and zero the text's own colour.
fn tone_color(value: f64) -> egui::Color32 {
    if value > 0.0 {
        theme::UP
    } else if value < 0.0 {
        theme::DOWN
    } else {
        theme::text_primary()
    }
}

/// Money with its sign and no cents beyond two: `1,234.56`.
fn money(value: f64) -> String {
    format!("{value:.2}")
}

/// The Available metric: Bybit's own number, or a dash when the account reports none (a unified
/// account sends an empty string).
fn available_text(available: Option<f64>) -> String {
    available.map_or_else(|| DASH.to_owned(), money)
}

/// P&L with its sign kept: `+12.50`, `-3.00`.
fn signed(value: f64) -> String {
    if value > 0.0 {
        format!("+{value:.2}")
    } else {
        format!("{value:.2}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_gain_a_loss_and_nothing_have_their_own_colours() {
        assert_eq!(tone_color(1.0), theme::UP);
        assert_eq!(tone_color(-1.0), theme::DOWN);
        assert_eq!(tone_color(0.0), theme::text_primary());
    }

    #[test]
    fn the_sign_is_kept_for_a_gain() {
        assert_eq!(signed(12.5), "+12.50");
        assert_eq!(signed(-3.0), "-3.00");
        assert_eq!(signed(0.0), "0.00");
        assert_eq!(money(1234.5), "1234.50");
    }

    #[test]
    fn an_available_the_account_does_not_report_is_a_dash_not_a_zero() {
        assert_eq!(available_text(Some(12000.1)), "12000.10");
        assert_eq!(
            available_text(Some(0.0)),
            "0.00",
            "a real zero is still a zero"
        );
        assert_eq!(available_text(None), DASH);
    }

    fn saved_show_on_chart(store: &SharedStore) -> Option<bool> {
        crate::lock::lock(store.as_ref()).setting::<bool>(SHOW_ON_CHART_SETTING)
    }

    #[test]
    fn the_switch_is_on_by_default_saves_at_once_and_ignores_a_repeat() {
        let store: SharedStore = std::sync::Arc::new(std::sync::Mutex::new(
            crate::store::Store::open_in_memory().expect("a store"),
        ));
        let mut tab = BybitTab::new(1, store.clone());
        assert!(tab.show_on_chart, "nothing saved draws the account");
        tab.set_show_on_chart(false);
        assert_eq!(saved_show_on_chart(&store), Some(false));
        assert!(!BybitTab::new(1, store.clone()).show_on_chart);
        // Another window turned it back on: a flip to the value held writes nothing.
        crate::lock::lock(store.as_ref())
            .set_setting(SHOW_ON_CHART_SETTING, &true)
            .expect("a write");
        tab.set_show_on_chart(false);
        assert_eq!(saved_show_on_chart(&store), Some(true));
    }
}
