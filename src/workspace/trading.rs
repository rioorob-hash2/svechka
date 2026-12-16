//! The order tile of a tab: whether the right-hand panel shows, the account it acts on, and the
//! two places it can be wrong — a market the exchange does not trade, and a key the exchange does
//! not accept. The panel itself is drawn in `ui::trading`; this is the half that talks to the
//! exchange, and it never sends anything without the panel's second press.

use super::ChartWorkspace;
use crate::i18n::{join_list, join_sentences, tr, tr_n};
use crate::model::PriceFormat;
use crate::service::market::account_levels::venue_symbol;
use crate::service::market::bybit_trading::{TradeRequest, TradingStop};
use crate::service::market::deal_plan::DealPlan;
use crate::service::market::exchange_trading;
use crate::service::market::instruments::{self, TradingRules};
use crate::service::market::order_form::Budget;
use crate::service::market::venue_account::{
    self, AccountSnapshot, NETWORK_SETTING, Network, VENUE_SETTING, Venue,
};
use crate::service::work_queue::{self, Pending};
use crate::ui::trading::plan::PLAN_SETTING;
use crate::ui::trading::{PositionRow, ProtectionLevel, TicketLevels};
use crate::ui::trading::{TileAction, TileInput, TileState};
use eframe::egui;
use std::time::{Duration, Instant};

/// A chart timeframe in seconds: what the watcher uses to decide how often a digest of small
/// moves is worth sending.
fn seconds_of(timeframe: crate::model::Timeframe) -> u64 {
    let count = u64::from(timeframe.count());
    match timeframe.unit() {
        crate::model::TimeUnit::Second => count,
        crate::model::TimeUnit::Minute => count * 60,
        crate::model::TimeUnit::Hour => count * 3_600,
        crate::model::TimeUnit::Day => count * 86_400,
        crate::model::TimeUnit::Week => count * 604_800,
        crate::model::TimeUnit::Month => count * 2_592_000,
    }
}

/// A background request that ended without an answer — a panic inside its worker — as an ordinary
/// refusal. The caller clears its handle and says what happened, rather than keeping the ticket
/// busy for the rest of the session.
fn request_stopped<T>() -> Result<T, String> {
    Err(tr!("The request stopped unexpectedly. Try again.").to_owned())
}

/// How often the account behind the tile is read again: the same rhythm the account page keeps.
const REFRESH: Duration = Duration::from_secs(15);

/// The setting the averaging block's own record is kept in: local to this Mac, like the plan's.
const AVERAGING_SETTING: &str = "bybit.averaging";

/// What a tab holds of the panel. A tab always starts with it closed, like the market flow's.
#[derive(Default)]
pub(super) struct TradePane {
    visible: bool,
    state: TileState,
    /// The account, the rules and the writes in flight, one at a time so two presses cannot race.
    account: Option<Pending<Result<AccountSnapshot, String>>>,
    /// The trades that ended, read when a person opens their table rather than on the account's
    /// own rhythm: the exchange charges a request for a page nobody asked to see.
    closed: Vec<crate::service::market::venue_account::ClosedPosition>,
    closed_job:
        Option<Pending<Result<Vec<crate::service::market::venue_account::ClosedPosition>, String>>>,
    closed_at: Option<Instant>,
    rules: Option<Pending<Result<TradingRules, String>>>,
    rules_for: Option<(String, Network, Venue)>,
    order: Option<Pending<Result<String, String>>>,
    /// The position's take profit and stop loss being set: from the panel's fields, or a line
    /// dropped on a chart. Both numbers went in one request.
    stops: Option<Pending<Result<(), String>>>,
    /// A plan being opened: the entry, the position's stop and every take, in that order. It
    /// outlives one request, so it has a job of its own.
    deal: Option<Pending<Result<String, String>>>,
    /// The ladder rebuilt after an add, or the adds called off at a take: one job, because it is
    /// several requests and the second must wait for the first.
    avg_job: Option<Pending<Result<String, String>>>,
    /// A resting order moved by dragging its line on a chart: an amend of that order, and the words
    /// its answer leaves in the panel.
    amend: Option<Pending<Result<String, String>>>,
    /// The rule a plan hands the watcher, kept from the press to the answer: the watcher is told
    /// only about a trade that really opened.
    deal_rule: Option<serde_json::Value>,
    /// The rule being sent to the watcher, and the words its answer leaves.
    watch_push: Option<Pending<Result<(), String>>>,
    /// The watcher was told about this trade: the panel says so once.
    /// Whether the plan has been read back from the settings, and the record as the store last had
    /// it: the editor saves what a person types, once per change.
    plan_loaded: bool,
    plan_saved: Option<serde_json::Value>,
    /// The averaging block's own record: the rows as typed and when the adds are called off.
    avg_saved: Option<serde_json::Value>,
    snapshot: Option<AccountSnapshot>,
    rules_value: TradingRules,
    message: Option<(String, bool)>,
    read_at: Option<Instant>,
}

impl TradePane {
    /// The open position on `symbol`, as the panel shows it: the account's own last answer, or
    /// nothing when this market holds none.
    pub(super) fn position_row(&self, symbol: Option<&str>) -> Option<PositionRow> {
        let symbol = symbol?;
        let position = self
            .snapshot
            .as_ref()?
            .open_positions()
            .into_iter()
            .find(|position| position.symbol == symbol)?;
        Some(PositionRow {
            label: position.side_label().into(),
            side: position.side,
            size: position.size.abs(),
            coin: symbol.split_once('-').map_or("", |(coin, _)| coin).into(),
            avg_price: position.avg_price,
            mark_price: position.mark_price,
            pnl: position.unrealised_pnl,
            liq_price: position.liq_price,
            stop_loss: position.stop_loss,
            trailing_stop: position.trailing_stop,
        })
    }

    /// A level moved by dragging its line on the chart: the ticket writes the number the chart
    /// reports, on the chart's own places, and arms itself again as after any other edit.
    pub(super) fn set_ticket_level(&mut self, level: ProtectionLevel, price: f64) {
        let written = PriceFormat::AUTO.plain(price);
        match level {
            ProtectionLevel::TakeProfit => self.state.form.take_profit = written,
            ProtectionLevel::StopLoss => self.state.form.stop_loss = written,
        }
        self.state.disarm();
    }
    /// The protection levels the chart draws for this ticket: only while the ticket is open and its
    /// toggle is on. An empty field has no level, and no level means no line.
    pub(super) fn ticket_levels(&self) -> TicketLevels {
        if !self.visible || !self.state.form.protection {
            return TicketLevels::default();
        }
        TicketLevels {
            take_profit: price(&self.state.form.take_profit),
            stop_loss: price(&self.state.form.stop_loss),
        }
    }
    pub(super) fn is_visible(&self) -> bool {
        self.visible
    }

    pub(super) fn toggle(&mut self) {
        self.visible = !self.visible;
    }

    /// Whether something is under way. A pending job is one that is held at all: it ends when it is
    /// polled, not by being asked whether it still runs.
    fn busy(&self) -> bool {
        self.writing() || self.account.is_some() || self.rules.is_some()
    }

    /// Whether a write is on its way to the exchange: an order, a plan's whole chain, or a change to
    /// a position's stops.
    pub(super) fn writing(&self) -> bool {
        self.order.is_some()
            || self.stops.is_some()
            || self.deal.is_some()
            || self.avg_job.is_some()
            || self.amend.is_some()
            || self.watch_push.is_some()
    }

    /// The plan the ticket was left with, read once from the settings when the panel first shows.
    fn restore_plan(&mut self, store: &crate::store::SharedStore) {
        if self.plan_loaded {
            return;
        }
        self.plan_loaded = true;
        let saved = store
            .lock()
            .ok()
            .and_then(|store| store.setting::<serde_json::Value>(PLAN_SETTING));
        if let Some(value) = saved {
            self.state.plan = crate::ui::trading::plan::PlanState::from_value(&value);
        }
        // The averaging block keeps its own record: the rows a person typed and when the adds are
        // called off are a habit, not a trade, and outlive the session.
        let averaging = store
            .lock()
            .ok()
            .and_then(|store| store.setting::<serde_json::Value>(AVERAGING_SETTING));
        if let Some(value) = averaging {
            self.state.avg = crate::ui::trading::avg::AvgState::from_value(&value);
        }
        // The record as the store has it: the first edit is what writes it, not a frame of drawing.
        self.plan_saved = Some(self.state.plan.to_value());
        self.avg_saved = Some(self.state.avg.to_value());
    }

    /// Saves the plan when it changed, so the next launch opens on it rather than on an empty
    /// editor.
    fn store_plan(&mut self, store: &crate::store::SharedStore) {
        let value = self.state.plan.to_value();
        if self.plan_saved.as_ref() != Some(&value) {
            if let Ok(store) = store.lock() {
                let _ = store.set_setting(PLAN_SETTING, &value);
            }
            self.plan_saved = Some(value);
        }
        // The averaging choices are saved on the same rule: only what a person changed.
        let averaging = self.state.avg.to_value();
        if self.avg_saved.as_ref() != Some(&averaging) {
            if let Ok(store) = store.lock() {
                let _ = store.set_setting(AVERAGING_SETTING, &averaging);
            }
            self.avg_saved = Some(averaging);
        }
    }

    /// Says in the panel why what was asked for did not happen.
    pub(super) fn refuse(&mut self, text: String) {
        self.message = Some((text, true));
    }
}

impl ChartWorkspace {
    /// The settings the tile acts on: the exchange and the network the account page chose.
    pub(super) fn tile_venue(&self) -> (Venue, Network) {
        let venue = self
            .store
            .lock()
            .ok()
            .and_then(|store| store.setting::<String>(VENUE_SETTING))
            .as_deref()
            .and_then(Venue::parse)
            .unwrap_or_default();
        let network = self
            .store
            .lock()
            .ok()
            .and_then(|store| store.setting::<String>(NETWORK_SETTING))
            .as_deref()
            .and_then(Network::parse)
            .unwrap_or_default();
        let network = if venue.has(network) {
            network
        } else {
            Network::Mainnet
        };
        (venue, network)
    }

    /// The panel at the right while it is shown.
    /// The trades that ended, read when the table is opened and read again only once it has aged:
    /// a page of history is not something to ask for every fifteen seconds.
    fn tick_closed_trades(&mut self, ctx: &egui::Context, venue: Venue, network: Network) {
        if let Some(answer) = self
            .trade_tile
            .closed_job
            .as_mut()
            .and_then(|pending| pending.poll_or(request_stopped))
        {
            self.trade_tile.closed_job = None;
            self.trade_tile.closed_at = Some(Instant::now());
            match answer {
                Ok(trades) => self.trade_tile.closed = trades,
                Err(error) => {
                    self.trade_tile.closed.clear();
                    self.trade_tile.message = Some((error, true));
                }
            }
        }
        let due = self
            .trade_tile
            .closed_at
            .is_none_or(|at| at.elapsed() >= Duration::from_secs(60));
        if !due
            || self.trade_tile.closed_job.is_some()
            || !matches!(venue, Venue::Bybit | Venue::Bitunix)
        {
            return;
        }
        let ctx = ctx.clone();
        self.trade_tile.closed_job = Some(work_queue::start(Some(&ctx), move || {
            let client =
                venue_account::client(venue, network).map_err(|error| error.to_string())?;
            client.closed_positions().map_err(|error| error.to_string())
        }));
    }
    /// The account is read for the panel under the chart even when the ticket is closed: the panel is
    /// the place a person looks at what they hold, and a closed ticket is not a closed account.
    pub(super) fn tick_account_panel(&mut self, ctx: &egui::Context) {
        let (venue, network) = self.tile_venue();
        self.tick_tile_account(ctx, venue, network);
    }

    /// The account panel under the chart: every market the account is in, its working orders and its
    /// balances, read from the same snapshot the ticket keeps. What a row asks for is carried out
    /// here, through the paths the ticket already uses.
    pub(super) fn show_account_panel(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        // The panel's own grip: a hairline at its top that the pointer pulls. egui's resizable
        // panels forgot the height between frames on this panel, so the height is the workspace's
        // own number and this strip is the only thing that changes it.
        let grip = ui.allocate_response(egui::vec2(ui.available_width(), 6.0), egui::Sense::drag());
        if grip.hovered() || grip.dragged() {
            ctx.set_cursor_icon(egui::CursorIcon::ResizeVertical);
        }
        let line = egui::Rect::from_min_size(
            egui::pos2(grip.rect.left() + 8.0, grip.rect.center().y),
            egui::vec2((grip.rect.width() - 16.0).max(0.0), 1.0),
        );
        ui.painter().rect_filled(
            line,
            0.5,
            if grip.hovered() || grip.dragged() {
                crate::ui::theme::text_secondary()
            } else {
                crate::ui::theme::border()
            },
        );
        if grip.dragged() {
            // The panel never covers the whole window: a hundred pixels of the chart stay above it.
            let room = (ui.max_rect().bottom() - 120.0).max(96.0);
            let pulled = self.account.size - grip.drag_delta().y;
            self.account.size = pulled.clamp(96.0, room);
        }
        let (venue, network) = self.tile_venue();
        let wants_closed = self.account.tab == crate::ui::account_panel::Tab::Closed;
        if wants_closed {
            self.tick_closed_trades(ctx, venue, network);
        }
        // The window reads the account whether or not the ticket is open: the workspace's own read
        // is the one that keeps the charts' lines current, and it answers here too.
        let snapshot = self
            .trade_tile
            .snapshot
            .clone()
            .or_else(|| self.bybit.snapshot().cloned());
        let focused = self
            .focused_market_chart()
            .map(|chart| chart.symbol.clone());
        let asked = crate::ui::account_panel::show(
            ui,
            &mut self.account,
            snapshot.as_ref(),
            focused.as_deref(),
            &self.trade_tile.closed,
        );
        match asked {
            // A row pressed is a market asked for: the chart in focus moves to it, which is what a
            // person means by pressing the instrument they hold.
            Some(crate::ui::account_panel::Action::Focus(symbol)) => {
                let source = match venue {
                    Venue::Binance => crate::model::DataSource::Binance,
                    Venue::Okx => crate::model::DataSource::Okx,
                    Venue::Bybit => crate::model::DataSource::Bybit,
                    Venue::Bitunix => crate::model::DataSource::Bitunix,
                };
                let result =
                    crate::service::SearchResult::new(source, symbol.clone(), symbol.clone());
                self.replace_focused_market(&result, ctx);
            }
            None => {}
            Some(crate::ui::account_panel::Action::Close(symbol)) => {
                self.close_tile_position(ctx, venue, network, Some(&symbol))
            }
            Some(crate::ui::account_panel::Action::Cancel { symbol, order_id }) => {
                self.cancel_tile_adds(ctx, venue, network, Some(&symbol), vec![order_id])
            }
        }
    }

    pub(super) fn show_trade_tile(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        if !self.trade_tile.visible {
            return;
        }
        self.trade_tile.restore_plan(&self.store);
        let (venue, network) = self.tile_venue();
        let market = self.focused_market_chart().map(|chart| {
            (
                chart.source,
                chart.symbol.clone(),
                chart.candles.last().map(|candle| candle.close),
                chart.chart.visible_change(&chart.candles),
                seconds_of(chart.timeframe),
            )
        });
        let symbol = market
            .as_ref()
            .and_then(|(source, symbol, _, _, _)| venue_symbol(venue, *source, symbol));
        let last = market.as_ref().and_then(|(_, _, last, _, _)| *last);
        let change = market.as_ref().and_then(|(_, _, _, change, _)| *change);
        let timeframe_secs = market.as_ref().map(|(_, _, _, _, secs)| *secs).unwrap_or(0);

        // The account, read on the same fifteen-second rhythm as the account page.
        self.tick_tile_account(ctx, venue, network);
        // An add that filled grows the position, and the ladder has to be rebuilt for the size it
        // now has; a take that filled is the moment the standing adds are called off.
        self.tick_averaging(ctx, venue, network, symbol.as_deref());
        // The exchange's own rules for this market, once per market and network.
        if let Some(symbol) = symbol.as_deref() {
            self.tick_tile_rules(ctx, venue, symbol, network);
        }

        let available = self.trade_tile.snapshot.as_ref().and_then(available_usdt);
        // A copy, so the panel's own mutable borrow of the ticket starts after this borrow ends.
        let position = self.trade_tile.position_row(symbol.as_deref());
        // The reduce-only limits that take this market's position off: the take profits already
        // standing, which the ladder shows so a rung is not sent twice.
        let takes_placed: Vec<(f64, f64)> = self
            .trade_tile
            .snapshot
            .as_ref()
            .map(|snapshot| {
                snapshot
                    .orders
                    .iter()
                    .filter(|order| {
                        order.reduce_only
                            && order.category
                                == crate::service::market::venue_account::OrderCategory::Linear
                            && Some(order.symbol.as_str()) == symbol.as_deref()
                            && order.order_type.eq_ignore_ascii_case("Limit")
                            && order.price > 0.0
                    })
                    .map(|order| (order.price, order.qty))
                    .collect()
            })
            .unwrap_or_default();
        // Our own resting orders on this market: the ladder and the adds, told apart by the name
        // the app put on them. The person's manual orders carry no such name and are left alone.
        let carried: Vec<crate::ui::trading::CarriedOrder> = self
            .trade_tile
            .snapshot
            .as_ref()
            .map(|snapshot| {
                snapshot
                    .orders
                    .iter()
                    .filter(|order| {
                        !order.client_id.is_empty()
                            && Some(order.symbol.as_str()) == symbol.as_deref()
                            && order.category
                                == crate::service::market::venue_account::OrderCategory::Linear
                    })
                    .map(|order| crate::ui::trading::CarriedOrder {
                        order_id: order.order_id.clone(),
                        client_id: order.client_id.clone(),
                        price: order.price,
                        qty: order.qty,
                        reduce_only: order.reduce_only,
                    })
                    .collect()
            })
            .unwrap_or_default();
        let leverage = self
            .trade_tile
            .snapshot
            .as_ref()
            .and_then(|snapshot| {
                snapshot
                    .positions
                    .iter()
                    .find(|held| held.is_open() && Some(held.symbol.as_str()) == symbol.as_deref())
                    .map(|held| held.leverage)
            })
            .filter(|value| *value > 0.0);
        let key_present =
            self.trade_tile.snapshot.is_some() || venue_account::configured(venue, network);
        // What the ticket may spend, worked out here once: the panel draws it and the check and the
        // send are built from the very same number. A leverage typed into the field counts before
        // the exchange confirms it, because that is the one the person is sizing at.
        let budget = Budget::new(
            available.unwrap_or(0.0),
            leverage.or_else(|| typed_leverage(&self.trade_tile.state.leverage)),
        );
        let input = TileInput {
            venue,
            network,
            symbol: symbol.as_deref(),
            last_price: last,
            change,
            rules: self.trade_tile.rules_value,
            available_usdt: available,
            key_present,
            busy: self.trade_tile.busy(),
            message: self.trade_tile.message.clone(),
            position,
            leverage,
            takes_placed,
            carried,
            budget,
        };
        let id = egui::Id::new(("trade-tile", self.id));
        let pane = &mut self.trade_tile;
        let mut action = None;
        egui::Panel::right(id)
            .resizable(true)
            .default_size(360.0)
            .min_size(320.0)
            .max_size(560.0)
            .frame(
                egui::Frame::new()
                    .fill(crate::ui::theme::chrome())
                    .inner_margin(egui::Margin::same(12)),
            )
            .show(ui, |ui| {
                action = crate::ui::trading::show(ui, &mut pane.state, &input);
            });
        // The plan is the panel's own record: saved as it is edited, and only when it changed.
        self.trade_tile.store_plan(&self.store);
        match action {
            Some(TileAction::Close) => self.trade_tile.visible = false,
            Some(TileAction::Check) => {
                self.check_tile_order(ctx, venue, network, symbol.as_deref(), budget)
            }
            Some(TileAction::PushRule(plan)) => {
                self.push_tile_rule(ctx, venue, plan, symbol.as_deref())
            }
            Some(TileAction::Send) => {
                self.send_tile_order(ctx, venue, network, symbol.as_deref(), budget)
            }
            Some(TileAction::ClosePosition) => {
                self.close_tile_position(ctx, venue, network, symbol.as_deref())
            }
            Some(TileAction::SetStops) => {
                self.set_tile_stops(ctx, venue, network, symbol.as_deref())
            }
            Some(TileAction::ClearTrailing) => {
                self.clear_tile_trailing(ctx, venue, network, symbol.as_deref())
            }
            Some(TileAction::SetLeverage) => {
                self.set_tile_leverage(ctx, venue, network, symbol.as_deref())
            }
            Some(TileAction::ReplaceTakes(rungs)) => {
                self.replace_tile_takes(ctx, venue, network, symbol.as_deref(), rungs)
            }
            Some(TileAction::OpenDeal(plan)) => self.open_tile_deal(
                ctx,
                venue,
                network,
                symbol.as_deref(),
                plan,
                budget,
                last,
                timeframe_secs,
            ),
            Some(TileAction::PlaceAveraging { price, qty }) => {
                self.place_tile_averaging(ctx, venue, network, symbol.as_deref(), price, qty, last)
            }
            Some(TileAction::CancelOrders { ids }) => {
                self.cancel_tile_adds(ctx, venue, network, symbol.as_deref(), ids)
            }
            None => {}
        }
    }

    /// Sets the market's leverage from the ticket's field. It changes what a position costs in
    /// margin, so it is the account's own number on the exchange, not something the app keeps.
    fn set_tile_leverage(
        &mut self,
        ctx: &egui::Context,
        venue: Venue,
        network: Network,
        symbol: Option<&str>,
    ) {
        let Some(symbol) = symbol.map(str::to_owned) else {
            self.trade_tile.message = Some((
                crate::i18n::tr!("The chart's market is not one this exchange trades.").to_owned(),
                true,
            ));
            return;
        };
        let typed = self.trade_tile.state.leverage.trim().parse::<f64>();
        let Ok(leverage) = typed else {
            self.trade_tile.message = Some((
                crate::i18n::tr!("The leverage is a number from 1 to 100.").to_owned(),
                true,
            ));
            return;
        };
        let ctx = ctx.clone();
        self.trade_tile.message = None;
        self.trade_tile.order = Some(work_queue::start(Some(&ctx), move || {
            exchange_trading::from_saved(venue, network)
                .and_then(|trader| trader.set_leverage(&symbol, leverage))
                .map(|()| String::new())
                .map_err(|error| error.to_string())
        }));
        self.trade_tile.read_at = None;
    }

    /// Calls off the adds standing on the exchange, one request per id: an add left behind is money
    /// working at a price nobody chose any more, and the person pressed its cross.
    fn cancel_tile_adds(
        &mut self,
        ctx: &egui::Context,
        venue: Venue,
        network: Network,
        symbol: Option<&str>,
        ids: Vec<String>,
    ) {
        let Some(symbol) = symbol.map(str::to_owned) else {
            return;
        };
        if ids.is_empty() {
            return;
        }
        let count = ids.len();
        let ctx = ctx.clone();
        self.trade_tile.message = None;
        self.trade_tile.order = Some(work_queue::start(Some(&ctx), move || {
            let trader =
                exchange_trading::from_saved(venue, network).map_err(|error| error.to_string())?;
            for id in &ids {
                trader
                    .cancel(&symbol, id)
                    .map_err(|error| error.to_string())?;
            }
            Ok(tr!("Adds called off: {count}.", count = count).to_owned())
        }));
        // The account is read again as soon as the exchange has answered.
        self.trade_tile.read_at = None;
    }

    /// Opens a whole trade by its plan: the entry at the market, then the position's own stop (and
    /// its trailing stop, when the plan has one), then one reduce-only limit per rung. The chain
    /// runs on the work queue, one request after another, because every step needs the answer of the
    /// one before it: the stop is a percentage of the price the entry *filled* at, not of the price
    /// the chart happened to show when the button was pressed.
    fn open_tile_deal(
        &mut self,
        ctx: &egui::Context,
        venue: Venue,
        network: Network,
        symbol: Option<&str>,
        plan: DealPlan,
        budget: Budget,
        last: Option<f64>,
        timeframe_secs: u64,
    ) {
        let Some(symbol) = symbol.map(str::to_owned) else {
            self.trade_tile.message = Some((
                crate::i18n::tr!("The chart's market is not one this exchange trades.").to_owned(),
                true,
            ));
            return;
        };
        // A plan is one new trade: an entry on top of a position already held would blend the two,
        // and every level of the plan would be a percentage of an average nobody planned.
        if self.trade_tile.position_row(Some(&symbol)).is_some() {
            self.trade_tile.message = Some((
                tr!("A template opens a new trade: this market already holds a position.")
                    .to_owned(),
                true,
            ));
            return;
        }
        let rules = self.trade_tile.rules_value;
        let typed = self.trade_tile.state.form.price_value(&rules);
        let reference = if typed > 0.0 {
            typed
        } else {
            last.unwrap_or(0.0)
        };
        let size = self.trade_tile.state.form.qty_value(&rules);
        if !(size > 0.0) || !rules.is_tradable_qty(size) {
            self.trade_tile.message =
                Some((tr!("The size must be greater than zero.").to_owned(), true));
            return;
        }
        if let Some(refusal) = plan.refuse() {
            self.trade_tile.message = Some((refusal.text(), true));
            return;
        }
        // Bitunix has no trailing stop in Svechka; a plan that relies on one must not open an entry
        // that no server-side stop will ever follow.
        if venue == Venue::Bitunix && plan.trail.is_some() {
            self.trade_tile.message = Some((
                tr!(
                    "Bitunix does not support trailing stops through Svechka yet. Use a plan without trailing, or trade on Bybit."
                )
                .to_owned(),
                true,
            ));
            return;
        }
        let entry = plan.entry(&symbol, self.trade_tile.state.form.side, size, &client_id());
        // The watcher is told what this trade wants before the entry is even sent: the daemon has to
        // know the plan from the position's first second, not from the moment the window closes. A
        // Mac with no watcher configured simply keeps the rule here and sends nothing.
        // The watcher daemon trades Bybit accounts only; a Bitunix plan's stop and takes are
        // standing on the exchange itself, so there is no rule to hand over.
        self.trade_tile.deal_rule = (venue == Venue::Bybit).then(|| {
            crate::service::market::watcher::rule(
                &plan,
                &symbol,
                timeframe_secs,
                self.trade_tile.state.avg.cancel_at,
            )
        });
        let ctx = ctx.clone();
        self.trade_tile.message = None;
        self.trade_tile.deal = Some(work_queue::start(Some(&ctx), move || {
            run_deal(venue, network, entry, plan)
        }));
        // The account is read again as soon as the chain has answered.
        self.trade_tile.read_at = None;
    }

    /// Takes one share of the position off at its price: a reduce-only limit of its own, sized by
    /// the share's percent of the position. Splitting a position into several targets is several
    /// orders, which is what an exchange can hold: the position's own stop stays on the position.
    fn replace_tile_takes(
        &mut self,
        ctx: &egui::Context,
        venue: Venue,
        network: Network,
        symbol: Option<&str>,
        rungs: Vec<(f64, f64)>,
    ) {
        let Some(symbol) = symbol.map(str::to_owned) else {
            self.trade_tile.message = Some((
                crate::i18n::tr!("The chart's market is not one this exchange trades.").to_owned(),
                true,
            ));
            return;
        };
        let Some((side, size)) = self.trade_tile.snapshot.as_ref().and_then(|snapshot| {
            snapshot
                .open_positions()
                .into_iter()
                .find(|position| position.symbol == symbol)
                .map(|position| (position.side, position.size.abs()))
        }) else {
            self.trade_tile.message = Some((
                crate::i18n::tr!("No open position on this market.").to_owned(),
                true,
            ));
            return;
        };
        if rungs.is_empty() {
            self.trade_tile.message = Some((
                crate::i18n::tr!("A take needs its price and its share of the size.").to_owned(),
                true,
            ));
            return;
        }
        let rules = self.trade_tile.rules_value;
        // A long is taken off by selling into it, a short by buying back.
        let take_side = match side {
            crate::service::market::venue_account::Side::Buy => {
                crate::service::market::venue_account::Side::Sell
            }
            crate::service::market::venue_account::Side::Sell => {
                crate::service::market::venue_account::Side::Buy
            }
        };
        let mut requests = Vec::new();
        for (price, share) in &rungs {
            let qty = rules.round_qty(size * (share / 100.0).min(1.0));
            if !rules.is_tradable_qty(qty) {
                self.trade_tile.message = Some((
                    crate::i18n::tr!("That share is smaller than the market's step.").to_owned(),
                    true,
                ));
                return;
            }
            requests.push(crate::service::market::bybit_trading::TradeRequest {
                symbol: symbol.clone(),
                side: take_side,
                kind: crate::service::market::bybit_trading::Kind::Limit,
                qty,
                price: rules.round_price(*price),
                trigger_price: 0.0,
                take_profit: 0.0,
                stop_loss: 0.0,
                reduce_only: true,
                post_only: false,
                client_id: client_id(),
            });
        }
        // Only this app's own ladder is called off: a take the person placed by hand carries no name
        // of ours, and an add is named differently again.
        let cancel: Vec<String> = self
            .trade_tile
            .snapshot
            .as_ref()
            .map(|snapshot| {
                snapshot
                    .orders
                    .iter()
                    .filter(|order| {
                        order.symbol == symbol
                            && order.reduce_only
                            && order.client_id.starts_with("svechka-")
                            && !order
                                .client_id
                                .starts_with(crate::service::market::averaging::CLIENT_PREFIX)
                    })
                    .map(|order| order.order_id.clone())
                    .collect()
            })
            .unwrap_or_default();
        let ctx = ctx.clone();
        self.trade_tile.message = None;
        self.trade_tile.order = Some(work_queue::start(Some(&ctx), move || {
            let trader =
                exchange_trading::from_saved(venue, network).map_err(|error| error.to_string())?;
            for id in &cancel {
                trader
                    .cancel(&symbol, id)
                    .map_err(|error| error.to_string())?;
            }
            for request in &requests {
                trader.place(request).map_err(|error| error.to_string())?;
            }
            Ok(tr!(
                "Takes placed: {count}, called off: {cancelled}.",
                count = requests.len().to_string(),
                cancelled = cancel.len().to_string()
            ))
        }));
        self.trade_tile.read_at = None;
    }

    /// Places one add of the averaging plan: a plain limit on the position's own side, below the
    /// market for a long (above it for a short), which filling makes the position bigger. The stop
    /// is not touched: it is the position's own and closes whatever size the position becomes.
    fn place_tile_averaging(
        &mut self,
        ctx: &egui::Context,
        venue: Venue,
        network: Network,
        symbol: Option<&str>,
        price: f64,
        qty: f64,
        last: Option<f64>,
    ) {
        let Some(symbol) = symbol.map(str::to_owned) else {
            self.trade_tile.message = Some((
                crate::i18n::tr!("The chart's market is not one this exchange trades.").to_owned(),
                true,
            ));
            return;
        };
        let Some((side, size)) = self.trade_tile.snapshot.as_ref().and_then(|snapshot| {
            snapshot
                .open_positions()
                .into_iter()
                .find(|position| position.symbol == symbol)
                .map(|position| (position.side, position.size.abs()))
        }) else {
            self.trade_tile.message = Some((
                crate::i18n::tr!("No open position on this market.").to_owned(),
                true,
            ));
            return;
        };
        let rules = self.trade_tile.rules_value;
        let add = crate::service::market::averaging::AddOrder {
            price: price.to_string(),
            qty: qty.to_string(),
        };
        let used = self.trade_tile.state.avg.used;
        if let Some(refusal) =
            crate::service::market::averaging::refuse(side, last.unwrap_or(price), size, used, &add)
        {
            self.trade_tile.message = Some((refusal.text(), true));
            return;
        }
        let request = crate::service::market::averaging::add_request(
            &symbol,
            side,
            &rules,
            &add,
            &format!(
                "{}{}",
                crate::service::market::averaging::CLIENT_PREFIX,
                crate::clock::now_ms()
            ),
        );
        let ctx = ctx.clone();
        self.trade_tile.message = None;
        self.trade_tile.state.avg_pending = true;
        self.trade_tile.order = Some(work_queue::start(Some(&ctx), move || {
            exchange_trading::from_saved(venue, network)
                .and_then(|trader| trader.place(&request))
                .map(|ack| ack.order_id)
                .map_err(|error| error.to_string())
        }));
        self.trade_tile.read_at = None;
    }

    /// Watches the position's size between reads: a bigger size means an add filled, and the
    /// take ladder — orders with a size each — has to be rebuilt for the new position; a smaller
    /// one means a take filled, and the adds still standing are called off at the rung the person
    /// chose. Only this app's own orders are touched: they are the ones carrying its name.
    fn tick_averaging(
        &mut self,
        ctx: &egui::Context,
        venue: Venue,
        network: Network,
        symbol: Option<&str>,
    ) {
        if let Some(answer) = self
            .trade_tile
            .avg_job
            .as_mut()
            .and_then(|pending| pending.poll_or(request_stopped))
        {
            self.trade_tile.avg_job = None;
            self.trade_tile.read_at = None;
            self.trade_tile.message = Some(match answer {
                Ok(text) => (text, false),
                Err(text) => (text, true),
            });
        }
        let Some(symbol) = symbol.map(str::to_owned) else {
            return;
        };
        // Another market's numbers are not this one's: a chart switch starts the arithmetic again.
        if self.trade_tile.state.ladder_symbol != symbol {
            let state = &mut self.trade_tile.state;
            state.ladder_symbol = symbol.clone();
            state.ladder_size = 0.0;
            state.ladder_takes.clear();
            state.adds_cancelled = false;
        }
        let Some(snapshot) = self.trade_tile.snapshot.as_ref() else {
            return;
        };
        let position = snapshot
            .open_positions()
            .into_iter()
            .find(|position| position.symbol == symbol);
        let Some(position) = position else {
            // No position: nothing this panel placed is worth remembering, and the next trade
            // starts with its three adds again.
            let state = &mut self.trade_tile.state;
            state.ladder_size = 0.0;
            state.ladder_takes.clear();
            state.adds_cancelled = false;
            state.avg.used = 0;
            return;
        };
        if self.trade_tile.writing() {
            return;
        }
        let size = position.size.abs();
        let side = position.side;
        let rules = self.trade_tile.rules_value;
        let is_take = |order: &crate::service::market::venue_account::OpenOrder| {
            order.reduce_only
                && order.price > 0.0
                && order.client_id.starts_with("svechka-")
                && !order
                    .client_id
                    .starts_with(crate::service::market::averaging::CLIENT_PREFIX)
                && order.symbol == symbol
        };
        let is_add = |order: &crate::service::market::venue_account::OpenOrder| {
            order
                .client_id
                .starts_with(crate::service::market::averaging::CLIENT_PREFIX)
                && order.symbol == symbol
        };
        let takes: Vec<&crate::service::market::venue_account::OpenOrder> = snapshot
            .orders
            .iter()
            .filter(|order| is_take(order))
            .collect();
        let adds: Vec<&crate::service::market::venue_account::OpenOrder> = snapshot
            .orders
            .iter()
            .filter(|order| is_add(order))
            .collect();
        let ladder: f64 = takes.iter().map(|order| order.qty).sum();
        // The ladder is remembered as it was *built*, and only when nothing is known yet: the
        // exchange trims a reduce-only rung to fit a position that shrank, so a ladder that still
        // covers the size says nothing about a take having filled.
        if self.trade_tile.state.ladder_size <= 0.0
            && !takes.is_empty()
            && (ladder - size).abs() <= rules.qty_step.max(1e-9)
        {
            let state = &mut self.trade_tile.state;
            state.ladder_size = size;
            state.ladder_takes = takes.iter().map(|order| order.qty).collect();
        }
        let known = self.trade_tile.state.ladder_size;
        // The judgement is the pure one, so it is tested without a snapshot.
        let step = crate::service::market::averaging::step(
            known,
            size,
            rules.qty_step,
            &self.trade_tile.state.ladder_takes,
            !adds.is_empty(),
            self.trade_tile.state.avg.cancel_at,
        );
        // An add filled: the position is bigger than the ladder was built for.
        if step == crate::service::market::averaging::Step::Rebuild && !takes.is_empty() {
            let plan = self.trade_tile.state.plan.plan();
            let base = client_id();
            let ladder = match crate::service::market::averaging::ladder(
                &plan,
                &symbol,
                side,
                position.avg_price,
                size,
                &rules,
                &base,
            ) {
                Ok(ladder) => ladder,
                Err(refusal) => {
                    self.trade_tile.message = Some((refusal.text(), true));
                    return;
                }
            };
            let ids: Vec<String> = takes.iter().map(|order| order.order_id.clone()).collect();
            let sizes: Vec<f64> = ladder.iter().map(|take| take.qty).collect();
            let prices: Vec<String> = ladder
                .iter()
                .map(|take| crate::format::price(take.price))
                .collect();
            let ctx = ctx.clone();
            self.trade_tile.avg_job = Some(work_queue::start(Some(&ctx), move || {
                let trader = exchange_trading::from_saved(venue, network)
                    .map_err(|error| error.to_string())?;
                for id in &ids {
                    trader
                        .cancel(&symbol, id)
                        .map_err(|error| error.to_string())?;
                }
                // The exchange answers a cancel before the order leaves the book: the new rungs
                // wait a moment, so the old ones cannot fill in between.
                std::thread::sleep(Duration::from_millis(1200));
                for take in &ladder {
                    trader.place(take).map_err(|error| error.to_string())?;
                }
                Ok(crate::i18n::tr!(
                    "The takes were rebuilt for {size}: {prices}.",
                    size = format!("{size}"),
                    prices = crate::i18n::join_list(&prices)
                ))
            }));
            let state = &mut self.trade_tile.state;
            state.ladder_size = size;
            state.ladder_takes = sizes;
            // A new ladder is a new round: the adds of the next step are called off at their own
            // take, not at the one the previous step already passed.
            state.adds_cancelled = false;
            self.trade_tile.read_at = None;
            return;
        }
        // A take filled: the adds still standing are called off, once.
        if step == crate::service::market::averaging::Step::CancelAdds
            && !self.trade_tile.state.adds_cancelled
        {
            let ids: Vec<String> = adds.iter().map(|order| order.order_id.clone()).collect();
            let count = ids.len();
            let ctx = ctx.clone();
            self.trade_tile.avg_job = Some(work_queue::start(Some(&ctx), move || {
                let trader = exchange_trading::from_saved(venue, network)
                    .map_err(|error| error.to_string())?;
                for id in &ids {
                    trader
                        .cancel(&symbol, id)
                        .map_err(|error| error.to_string())?;
                }
                Ok(crate::i18n::tr!(
                    "The take was reached: {count} adds were called off.",
                    count = count
                ))
            }));
            self.trade_tile.state.adds_cancelled = true;
            self.trade_tile.read_at = None;
        }
    }

    /// Closes the position on the ticket's market at the market price, reduce-only: the same order
    /// path as any other, with the opposite side and the whole size.
    pub(super) fn close_tile_position(
        &mut self,
        ctx: &egui::Context,
        venue: Venue,
        network: Network,
        symbol: Option<&str>,
    ) {
        let Some(symbol) = symbol else {
            self.trade_tile.message = Some((
                crate::i18n::tr!("The chart's market is not one this exchange trades.").to_owned(),
                true,
            ));
            return;
        };
        let Some((side, size)) = self.trade_tile.snapshot.as_ref().and_then(|snapshot| {
            snapshot
                .open_positions()
                .into_iter()
                .find(|position| position.symbol == symbol)
                .map(|position| (position.side, position.size.abs()))
        }) else {
            self.trade_tile.message = Some((
                crate::i18n::tr!("No open position on this market.").to_owned(),
                true,
            ));
            return;
        };
        let symbol = symbol.to_owned();
        let ctx = ctx.clone();
        self.trade_tile.message = None;
        self.trade_tile.order = Some(work_queue::start(Some(&ctx), move || {
            exchange_trading::from_saved(venue, network)
                .and_then(|trader| trader.close_position(&symbol, side, size))
                .map(|ack| ack.order_id)
                .map_err(|error| error.to_string())
        }));
        self.trade_tile.read_at = None;
    }

    /// Sets the position's own take profit and stop loss: the two numbers the exchange keeps for a
    /// position, changed on the position itself rather than on an order.
    fn set_tile_stops(
        &mut self,
        ctx: &egui::Context,
        venue: Venue,
        network: Network,
        symbol: Option<&str>,
    ) {
        let Some(symbol) = symbol else {
            self.trade_tile.message = Some((
                crate::i18n::tr!("The chart's market is not one this exchange trades.").to_owned(),
                true,
            ));
            return;
        };
        let stop = TradingStop {
            symbol: symbol.to_owned(),
            take_profit: typed_money(&self.trade_tile.state.position_take_profit),
            stop_loss: typed_money(&self.trade_tile.state.position_stop_loss),
            trailing_stop: 0.0,
            active_price: 0.0,
        };
        self.set_position_stops(ctx, venue, network, stop);
    }

    /// Takes the exchange's trailing stop off the position and leaves its stop and its take where
    /// they stand: the trailing is the one level a request removes without naming a price, and a zero
    /// is how the exchange is told there is none. The other two must still go, or the request clears
    /// them as well.
    fn clear_tile_trailing(
        &mut self,
        ctx: &egui::Context,
        venue: Venue,
        network: Network,
        symbol: Option<&str>,
    ) {
        let Some(symbol) = symbol else {
            self.trade_tile.message = Some((
                crate::i18n::tr!("The chart's market is not one this exchange trades.").to_owned(),
                true,
            ));
            return;
        };
        let Some(position) = self.bybit.position_by_symbol(symbol) else {
            self.trade_tile.message = Some((
                crate::i18n::tr!("This market has no position to set a stop on.").to_owned(),
                true,
            ));
            return;
        };
        let stop = TradingStop {
            symbol: position.symbol.clone(),
            take_profit: position.take_profit,
            stop_loss: position.stop_loss,
            trailing_stop: 0.0,
            active_price: 0.0,
        };
        self.set_position_stops(ctx, venue, network, stop);
    }

    /// Sends a position's two stops as one request: the exchange clears a level a request leaves
    /// out, so both always go, and the one that is not moving goes as the exchange has it. The
    /// account is read again after an answer, so the lines on the charts are the exchange's own.
    pub(super) fn set_position_stops(
        &mut self,
        ctx: &egui::Context,
        venue: Venue,
        network: Network,
        stop: TradingStop,
    ) {
        let ctx = ctx.clone();
        self.trade_tile.message = None;
        self.trade_tile.stops = Some(work_queue::start(Some(&ctx), move || {
            exchange_trading::from_saved(venue, network)
                .and_then(|trader| trader.set_trading_stop(&stop))
                .map_err(|error| error.to_string())
        }));
        self.trade_tile.read_at = None;
    }

    /// Moves one of the account's resting orders to the price its line was dropped on: an amend of
    /// the order itself, which keeps its id and its size. The position's stops are a different
    /// request; this is what a limit's line on a chart asks for.
    pub(super) fn amend_tile_order(
        &mut self,
        ctx: &egui::Context,
        venue: Venue,
        network: Network,
        symbol: &str,
        order: &crate::service::market::account_levels::OrderMoved,
    ) {
        let symbol = symbol.to_owned();
        let order_id = order.order_id.clone();
        let (qty, price) = (order.qty, order.price);
        let ctx = ctx.clone();
        self.trade_tile.message = None;
        self.trade_tile.amend = Some(work_queue::start(Some(&ctx), move || {
            exchange_trading::from_saved(venue, network)
                .and_then(|trader| trader.amend(&symbol, &order_id, qty, price))
                .map(|()| {
                    crate::i18n::tr!(
                        "The order moved to {price}.",
                        price = crate::format::price(price)
                    )
                })
                .map_err(|error| error.to_string())
        }));
        self.trade_tile.read_at = None;
    }

    /// Reads the account behind the tile, at most once per [`REFRESH`]. The answer is taken first:
    /// a pending job ends by being polled, so asking whether it still runs would never end.
    fn tick_tile_account(&mut self, ctx: &egui::Context, venue: Venue, network: Network) {
        if let Some(answer) = self
            .trade_tile
            .account
            .as_mut()
            .and_then(|pending| pending.poll_or(request_stopped))
        {
            self.trade_tile.account = None;
            match answer {
                Ok(snapshot) => {
                    self.trade_tile.snapshot = Some(snapshot);
                }
                Err(error) => {
                    self.trade_tile.snapshot = None;
                    self.trade_tile.message = Some((error, true));
                }
            }
        }
        let due = self
            .trade_tile
            .read_at
            .is_none_or(|at| at.elapsed() >= REFRESH);
        if !due || self.trade_tile.account.is_some() {
            return;
        }
        self.trade_tile.read_at = Some(Instant::now());
        let ctx = ctx.clone();
        self.trade_tile.account = Some(work_queue::start(Some(&ctx), move || {
            let client =
                venue_account::client(venue, network).map_err(|error| error.to_string())?;
            venue_account::snapshot_cached(client.as_ref(), Instant::now(), false)
                .map_err(|error| error.to_string())
        }));
    }

    /// Asks for the market's trading rules when the market or the network changed.
    fn tick_tile_rules(
        &mut self,
        ctx: &egui::Context,
        venue: Venue,
        symbol: &str,
        network: Network,
    ) {
        if let Some(answer) = self
            .trade_tile
            .rules
            .as_mut()
            .and_then(|pending| pending.poll_or(request_stopped))
        {
            self.trade_tile.rules = None;
            match answer {
                Ok(rules) => self.trade_tile.rules_value = rules,
                // Unknown rules leave the numbers as they were typed: the exchange says no
                // sooner than a guess of ours would.
                Err(_) => self.trade_tile.rules_value = TradingRules::default(),
            }
        }
        let wanted = (symbol.to_owned(), network, venue);
        if self.trade_tile.rules_for.as_ref() == Some(&wanted) || self.trade_tile.rules.is_some() {
            return;
        }
        self.trade_tile.rules_for = Some(wanted);
        let ctx = ctx.clone();
        let symbol = symbol.to_owned();
        self.trade_tile.rules = Some(work_queue::start(Some(&ctx), move || {
            instruments::rules_for_venue(venue, &symbol, network).map_err(|error| error.to_string())
        }));
    }

    /// The request the ticket describes, or the sentence saying why it cannot be built.
    fn tile_request(
        &self,
        symbol: Option<&str>,
        budget: Budget,
    ) -> Result<crate::service::market::bybit_trading::TradeRequest, String> {
        let Some(symbol) = symbol else {
            return Err(
                crate::i18n::tr!("The chart's market is not one this exchange trades.").to_owned(),
            );
        };
        let rules = self.trade_tile.rules_value;
        let price = self.trade_tile.state.form.price_value(&rules);
        let size = self.trade_tile.state.form.qty_value(&rules);
        if !rules.is_tradable_qty(size) && size <= 0.0 {
            return Err(crate::i18n::tr!("The size must be greater than zero.").to_owned());
        }
        if !rules.is_tradable_qty(size) {
            return Err(crate::i18n::tr!(
                "The size is below the market's minimum of {min}.",
                min = rules.min_qty
            )
            .to_owned());
        }
        self.trade_tile
            .state
            .form
            .request(&rules, budget, price, symbol, &client_id())
            .map_err(|refusal| refusal.text())
    }

    fn check_tile_order(
        &mut self,
        ctx: &egui::Context,
        venue: Venue,
        network: Network,
        symbol: Option<&str>,
        budget: Budget,
    ) {
        match self.tile_request(symbol, budget) {
            Err(text) => self.trade_tile.message = Some((text, true)),
            Ok(request) => {
                self.trade_tile.message = None;
                let ctx = ctx.clone();
                self.trade_tile.order = Some(work_queue::start(Some(&ctx), move || {
                    exchange_trading::from_saved(venue, network)
                        .and_then(|trader| trader.check(&request))
                        .map(|()| String::new())
                        .map_err(|error| error.to_string())
                }));
            }
        }
    }

    /// Hands the plan to the watcher again, for a trade that is already open: the trailing and the
    /// break-even are the two things that change while it runs, and the daemon is what acts on
    /// them with this window closed.
    fn push_tile_rule(
        &mut self,
        ctx: &egui::Context,
        venue: Venue,
        plan: crate::service::market::deal_plan::DealPlan,
        symbol: Option<&str>,
    ) {
        if venue != Venue::Bybit {
            self.trade_tile.message = Some((
                tr!("The watcher works with Bybit accounts only.").to_owned(),
                true,
            ));
            return;
        }
        let Some(symbol) = symbol.map(str::to_owned) else {
            self.trade_tile.message = Some((
                crate::i18n::tr!("The chart's market is not one this exchange trades.").to_owned(),
                true,
            ));
            return;
        };
        let Some((url, token)) = crate::service::market::watcher::endpoint(&self.store) else {
            self.trade_tile.message = Some((
                crate::i18n::tr!(
                    "No watcher is set, so nothing will move this stop while the window is closed."
                )
                .to_owned(),
                true,
            ));
            return;
        };
        let timeframe = self
            .focused_market_chart()
            .map(|chart| seconds_of(chart.timeframe))
            .unwrap_or(0);
        let rule = crate::service::market::watcher::rule_for_position(
            &plan,
            &symbol,
            timeframe,
            self.trade_tile.state.avg.cancel_at,
        );
        let ctx = ctx.clone();
        self.trade_tile.watch_push = Some(work_queue::start(Some(&ctx), move || {
            crate::service::market::watcher::push(&url, &token, &rule)
        }));
    }

    fn send_tile_order(
        &mut self,
        ctx: &egui::Context,
        venue: Venue,
        network: Network,
        symbol: Option<&str>,
        budget: Budget,
    ) {
        match self.tile_request(symbol, budget) {
            Err(text) => self.trade_tile.message = Some((text, true)),
            Ok(request) => {
                let ctx = ctx.clone();
                self.trade_tile.order = Some(work_queue::start(Some(&ctx), move || {
                    exchange_trading::from_saved(venue, network)
                        .and_then(|trader| trader.place(&request))
                        .map(|ack| ack.order_id)
                        .map_err(|error| error.to_string())
                }));
                // The account is read again as soon as the order lands.
                self.trade_tile.read_at = None;
            }
        }
    }

    /// The answer of the check or the send, once.
    pub(super) fn tick_trade_tile(&mut self, ctx: &egui::Context) {
        if let Some(answer) = self
            .trade_tile
            .amend
            .as_mut()
            .and_then(|pending| pending.poll_or(request_stopped))
        {
            self.trade_tile.amend = None;
            self.trade_tile.read_at = None;
            self.trade_tile.message = Some(match answer {
                Ok(text) => {
                    // The exchange has the order at its new price: read the account back rather than
                    // keep the line the chart was told while the request was flying.
                    self.bybit.refresh();
                    (text, false)
                }
                Err(error) => {
                    // The line on the chart goes back to what the account last said.
                    self.bybit.drop_hold();
                    (error, true)
                }
            });
        }
        if let Some(answer) = self
            .trade_tile
            .deal
            .as_mut()
            .and_then(|pending| pending.poll_or(request_stopped))
        {
            self.trade_tile.deal = None;
            self.trade_tile.read_at = None;
            // What is standing on the exchange is the account's own answer, read next frame; the
            // report only names what each step of the chain did.
            self.bybit.refresh();
            let opened = answer.is_ok();
            self.trade_tile.message = Some(match answer {
                Ok(report) => (report, false),
                Err(report) => (report, true),
            });
            // The watcher hears about a trade that really opened, and about nothing else: a chain
            // that failed leaves no position for a rule to protect.
            let rule = self.trade_tile.deal_rule.take();
            if opened && let Some(rule) = rule {
                match crate::service::market::watcher::endpoint(&self.store) {
                    Some((url, token)) => {
                        let ctx = ctx.clone();
                        self.trade_tile.watch_push =
                            Some(work_queue::start(Some(&ctx), move || {
                                crate::service::market::watcher::push(&url, &token, &rule)
                            }));
                    }
                    None => {
                        self.trade_tile.message = Some((
                            crate::i18n::tr!(
                                "The trade opened; no watcher is set, so nothing will move its stop \
                                 while this window is closed."
                            )
                            .to_owned(),
                            true,
                        ));
                    }
                }
            }
        }
        if let Some(answer) = self
            .trade_tile
            .watch_push
            .as_mut()
            .and_then(|pending| pending.poll_or(request_stopped))
        {
            self.trade_tile.watch_push = None;
            self.trade_tile.message = Some(match answer {
                Ok(()) => (
                    crate::i18n::tr!("The watcher has the rule.").to_owned(),
                    false,
                ),
                Err(error) => (
                    crate::i18n::tr!("The watcher did not take the rule: {error}", error = error)
                        .to_owned(),
                    true,
                ),
            });
        }
        if let Some(answer) = self
            .trade_tile
            .stops
            .as_mut()
            .and_then(|pending| pending.poll_or(request_stopped))
        {
            self.trade_tile.stops = None;
            self.trade_tile.read_at = None;
            self.trade_tile.message = Some(match &answer {
                Ok(()) => {
                    // The exchange has the new numbers: read them back rather than keep the ones
                    // the chart was told while the request was flying.
                    self.bybit.refresh();
                    (
                        crate::i18n::tr!("The position's stops are set.").to_owned(),
                        false,
                    )
                }
                Err(error) => {
                    // The line on the chart goes back to what the account last said.
                    self.bybit.drop_hold();
                    (
                        crate::i18n::tr!(
                            "The position's stops were not changed: {error}",
                            error = error
                        )
                        .to_owned(),
                        true,
                    )
                }
            });
        }
        if let Some(answer) = self
            .trade_tile
            .order
            .as_mut()
            .and_then(|pending| pending.poll_or(request_stopped))
        {
            self.trade_tile.order = None;
            self.trade_tile.read_at = None;
            // A refusal is no ticket to send: the confirmation closes and the words stay.
            self.trade_tile.state.checked = matches!(&answer, Ok(id) if id.is_empty());
            if !self.trade_tile.state.checked {
                self.trade_tile.state.confirming = false;
            }
            self.trade_tile.message = Some(match answer {
                Ok(id) if id.is_empty() => {
                    (crate::i18n::tr!("The order checks out.").to_owned(), false)
                }
                Ok(id) => {
                    // An add the exchange took is a step of the averaging plan spent; a check, or a
                    // refusal, costs nothing.
                    if self.trade_tile.state.avg_pending {
                        let used = self.trade_tile.state.avg.used + 1;
                        self.trade_tile.state.avg.used =
                            used.min(crate::service::market::averaging::MAX_ADDS);
                    }
                    (
                        crate::i18n::tr!("Order sent: {id}", id = id).to_owned(),
                        false,
                    )
                }
                Err(error) => (
                    crate::i18n::tr!("The order was not sent: {error}", error = error).to_owned(),
                    true,
                ),
            });
            self.trade_tile.state.avg_pending = false;
        }
    }
}

/// The market's rules first, so a plan that cannot be priced is never sent: a position opened and
/// then found unpriceable would ride every tick without a stop. Then the entry, then the position's
/// stop (and its trailing stop), then every rung as a reduce-only limit.
///
/// The chain reports each step in the exchange's own words: an entry that went in and a stop that
/// did not is not a failure to hide, it is the one thing the person has to act on now.
fn run_deal(
    venue: Venue,
    network: Network,
    entry: TradeRequest,
    plan: DealPlan,
) -> Result<String, String> {
    let trader = exchange_trading::from_saved(venue, network).map_err(|error| error.to_string())?;
    let symbol = entry.symbol.clone();
    let side = entry.side;
    let base = entry.client_id.clone();
    let ordered = entry.qty;
    let rules = instruments::rules_for_venue(venue, &symbol, network).map_err(|error| {
        tr!(
            "The plan was not opened: the market's rules could not be read: {error}.",
            error = error.to_string()
        )
        .to_owned()
    })?;
    // The exchange's own answer, not the panel's fifteen-second-old copy: an entry on top of a
    // position already held would blend the two, and every level of the plan would be a percentage
    // of an average nobody planned.
    let reader = venue_account::client(venue, network).map_err(|error| error.to_string())?;
    let held = reader.positions().map_err(|error| {
            tr!(
                "The plan was not opened: the account could not be read: {error}.",
                error = error.to_string()
            )
            .to_owned()
        })?;
    if held
        .iter()
        .any(|position| position.symbol == symbol && position.is_open())
    {
        return Err(
            tr!("A template opens a new trade: this market already holds a position.").to_owned(),
        );
    }
    trader.place(&entry).map_err(|error| {
        tr!(
            "The plan's entry was not sent: {error}.",
            error = error.to_string()
        )
        .to_owned()
    })?;
    // A market order answers with an id, not a fill: the levels are percentages of the price the
    // position actually opened at, which the exchange reports once it has one.
    let (price, size) = wait_for_fill(venue, network, &symbol, side).map_err(|reason| {
        tr!(
            "The entry of {size} {symbol} went in, and no stop was set: {reason}. Check the position.",
            size = format!("{ordered}"),
            symbol = symbol,
            reason = reason
        )
        .to_owned()
    })?;
    let protection = plan
        .protection(&symbol, side, price, size, &rules, &base)
        .map_err(|refusal| {
            tr!(
                "The entry is in ({size} {symbol} at {price}), but the plan could not be priced: {reason} Check the position.",
                size = format!("{size}"),
                symbol = symbol,
                price = crate::format::price(price),
                reason = refusal.text()
            )
            .to_owned()
        })?;
    let mut sentences = vec![tr!(
        "Entry: {size} {symbol} at {price}.",
        size = format!("{size}"),
        symbol = symbol,
        price = crate::format::price(price)
    )];
    let mut unprotected = false;
    match trader.set_trading_stop(&protection.stop) {
        Ok(()) => {
            sentences.push(tr!(
                "Stop {price}.",
                price = crate::format::price(protection.stop.stop_loss)
            ));
            if protection.stop.trailing_stop > 0.0 {
                sentences.push(tr!(
                    "The trailing stop follows {distance} behind the price from {activation}.",
                    distance = crate::format::price(protection.stop.trailing_stop),
                    activation = crate::format::price(protection.stop.active_price)
                ));
            }
        }
        Err(error) => {
            unprotected = true;
            sentences.push(tr!(
                "The stop was not set: {error}.",
                error = error.to_string()
            ));
        }
    }
    // Every rung is attempted even when one is refused: what stands is what the person has.
    let mut standing: Vec<String> = Vec::new();
    let mut first_error = String::new();
    for take in &protection.takes {
        match trader.place(take) {
            Ok(_) => standing.push(crate::format::price(take.price)),
            Err(error) => {
                if first_error.is_empty() {
                    first_error = error.to_string();
                }
            }
        }
    }
    let total = protection.takes.len();
    if standing.len() == total {
        sentences.push(tr!(
            "Takes standing: {prices}.",
            prices = join_list(&standing)
        ));
        sentences.push(tr!(
            "They take {taken} of {size}.",
            taken = format!("{}", protection.taken),
            size = format!("{size}")
        ));
    } else if standing.is_empty() {
        sentences.push(tr!("No take was placed: {error}.", error = first_error));
    } else {
        sentences.push(tr!(
            "Takes standing: {prices}. The rest were refused: {error}.",
            prices = join_list(&standing),
            error = first_error
        ));
    }
    if unprotected {
        sentences.push(
            tr!("The position is open without a stop: close it, or set its stop in the panel.")
                .to_owned(),
        );
        return Err(join_sentences(&sentences));
    }
    Ok(join_sentences(&sentences))
}

/// The price and the size the entry filled at, as the exchange reports the position. A market order
/// is answered before the position exists, so this waits for it for a few seconds and says so when
/// it never appears. The position must be the side the entry was on: another one on the same market
/// is somebody else's trade, not this plan's fill.
fn wait_for_fill(
    venue: Venue,
    network: Network,
    symbol: &str,
    side: crate::service::market::venue_account::Side,
) -> Result<(f64, f64), String> {
    let client = venue_account::client(venue, network).map_err(|error| error.to_string())?;
    for attempt in 0..20 {
        if attempt > 0 {
            std::thread::sleep(Duration::from_millis(250));
        }
        let Ok(positions) = client.positions() else {
            continue;
        };
        if let Some(position) = positions.into_iter().find(|position| {
            position.symbol == symbol && position.is_open() && position.side == side
        }) && position.avg_price > 0.0
        {
            return Ok((position.avg_price, position.size.abs()));
        }
    }
    Err(tr!("the exchange did not show the position within five seconds").to_owned())
}

/// The leverage the ticket's own field names, when it names one: a number from 1 to 100, the same
/// range the exchange takes. Empty or nonsense is no leverage to size with.
fn typed_leverage(typed: &str) -> Option<f64> {
    typed
        .trim()
        .parse::<f64>()
        .ok()
        .filter(|value| value.is_finite() && (1.0..=100.0).contains(value))
}

/// What the account can spend in USDT: the wallet's own available total, or the stable coin's
/// free balance on a unified account that does not report one.
/// A typed price, zero when the field is empty: Bybit reads zero as "no level here".
fn typed_money(typed: &str) -> f64 {
    // The one reader every field that takes a number uses: `0,003` is three thousandths, and
    // `46,000` is forty-six thousand.
    crate::service::market::numbers::read(typed).unwrap_or(0.0)
}

/// A typed protection price, or `None` for an empty field: a level is a number or nothing.
fn price(typed: &str) -> Option<f64> {
    typed
        .trim()
        .parse::<f64>()
        .ok()
        .filter(|price| price.is_finite() && *price > 0.0)
}

fn available_usdt(snapshot: &AccountSnapshot) -> Option<f64> {
    if let Some(total) = snapshot.wallet.total_available_balance {
        return Some(total);
    }
    snapshot
        .wallet
        .coins
        .iter()
        .find(|coin| coin.coin.eq_ignore_ascii_case("USDT"))
        .map(|coin| coin.available())
}

/// The order's own name, so a resent order is recognisable in Bybit's list.
fn client_id() -> String {
    // The name the exchange keeps for this order: ours, and different from every other order this
    // process sends. A ladder places its rungs in one breath, so the millisecond alone is not enough
    // — two orders inside it would carry one name, and the exchange refuses the second as a
    // duplicate (`110072`).
    static ORDINAL: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let ordinal = ORDINAL.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    format!("svechka-{}-{ordinal}", crate::clock::now_ms())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::service::market::bybit_trading::BybitTrader;

    /// Two orders sent in one breath carry two names: the exchange refuses the second of a pair that
    /// shares one (`110072`), and a ladder is exactly such a pair.
    #[test]
    fn every_order_gets_a_name_of_its_own() {
        let first = client_id();
        let second = client_id();
        assert_ne!(first, second);
        assert!(first.starts_with("svechka-"));
        assert!(second.starts_with("svechka-"));
        // The exchange keeps at most thirty-six characters of it.
        assert!(first.len() <= 36 && second.len() <= 36);
    }

    #[test]
    fn the_panel_starts_closed_and_toggles() {
        let mut pane = TradePane::default();
        assert!(!pane.is_visible());
        pane.toggle();
        assert!(pane.is_visible());
        assert!(!pane.busy());
    }

    #[test]
    fn an_order_is_named_after_the_moment_it_was_made() {
        let id = client_id();
        assert!(id.starts_with("svechka-"), "{id}");
        assert!(id.len() > "svechka-".len() + 6, "{id}");
    }

    /// A whole plan on Bybit's demo account, for real, end to end: the entry, the position's stop
    /// with its trailing stop, and the three takes — then everything cancelled and closed again.
    ///
    /// The key never comes from the OS store here: a test build's store is the in-memory one, so
    /// the two variables carry it for this run and it is written nowhere. Run by hand:
    /// `SVECHKA_DEMO_KEY=… SVECHKA_DEMO_SECRET=… cargo test --lib a_plan_opens_on_the_demo_account
    /// -- --ignored --nocapture`.
    #[test]
    #[ignore = "sends real orders to a demo account"]
    fn a_plan_opens_on_the_demo_account() {
        use crate::service::keychain::exchange_keys::{self, ExchangeCredentials};
        use crate::service::market::deal_plan::Trail;
        use crate::service::market::venue_account::Side;

        let (Ok(api_key), Ok(api_secret)) = (
            std::env::var("SVECHKA_DEMO_KEY"),
            std::env::var("SVECHKA_DEMO_SECRET"),
        ) else {
            eprintln!("set SVECHKA_DEMO_KEY and SVECHKA_DEMO_SECRET: nothing was sent");
            return;
        };
        exchange_keys::store(Venue::Bybit, Network::Demo)
            .save(&ExchangeCredentials {
                api_key,
                api_secret,
                passphrase: String::new(),
            })
            .expect("the key of this run");

        const SYMBOL: &str = "BTCUSDT";
        let network = Network::Demo;
        let Ok(trader) = BybitTrader::from_saved(network) else {
            eprintln!("no demo key is saved: nothing was sent");
            return;
        };
        let rules = instruments::rules_for(SYMBOL, network).expect("the market's rules");
        // The panel's own plan, with the trailing stop turned on: the numbers a person would get
        // from the default block. Six lot steps, so a third of the position is still an order the
        // market takes.
        let mut plan = crate::ui::trading::plan::PlanState::default().plan();
        plan.trail = Some(Trail {
            activation_rung: 0,
            distance_percent: 1.0,
        });
        let size = 0.006;
        let entry = plan.entry(SYMBOL, Side::Buy, size, &client_id());
        let client = venue_account::client(Venue::Bybit, network).expect("a client");
        // The account's own answer before anything is sent: this test must never trade on top of a
        // position it did not open, and neither does a plan.
        let before = venue_account::snapshot_cached(client.as_ref(), Instant::now(), true)
            .expect("the account");
        if let Some(held) = before
            .open_positions()
            .into_iter()
            .find(|held| held.symbol == SYMBOL)
        {
            eprintln!(
                "the demo account already holds {} {} on {SYMBOL}: nothing was sent",
                held.side_label(),
                held.size
            );
            return;
        }
        let report = run_deal(Venue::Bybit, network, entry, plan);
        eprintln!("the chain said: {report:?}");
        let snapshot = venue_account::snapshot_cached(client.as_ref(), Instant::now(), true)
            .expect("the account");
        let position = snapshot
            .open_positions()
            .into_iter()
            .find(|position| position.symbol == SYMBOL);
        let takes: Vec<(String, f64, f64)> = snapshot
            .orders
            .iter()
            // The takes are the reduce-only *limits*. The position's own stop sits in the same
            // answer as a conditional order with no price and the whole size: it is not a take.
            .filter(|order| {
                order.reduce_only
                    && order.symbol == SYMBOL
                    && order.order_type.eq_ignore_ascii_case("Limit")
                    && order.price > 0.0
            })
            .map(|order| (order.order_id.clone(), order.price, order.qty))
            .collect();
        eprintln!("takes standing: {takes:?}");
        // A line dragged on a chart sends the two levels it knows about, with no trailing stop in
        // the request: the exchange must leave the one the plan armed alone. This is measured, not
        // assumed — a drag that disarmed the trailing stop would be a silent loss of protection.
        let trailing = position.map(|position| position.trailing_stop);
        let mut kept = None;
        if let Some(position) = position {
            let _ = trader.set_trading_stop(&TradingStop {
                symbol: SYMBOL.to_owned(),
                take_profit: 0.0,
                stop_loss: rules.round_price(position.avg_price * 0.98),
                trailing_stop: 0.0,
                active_price: 0.0,
            });
            let after = venue_account::snapshot_cached(client.as_ref(), Instant::now(), true)
                .expect("the account");
            kept = after
                .open_positions()
                .into_iter()
                .find(|held| held.symbol == SYMBOL)
                .map(|held| held.trailing_stop);
            eprintln!("a dragged stop left the trailing stop at: {kept:?}");
        }
        // Put the account back before anything is asserted: a failing assertion must never leave
        // an order or a position behind on the account.
        for (order_id, _, _) in &takes {
            let _ = trader.cancel(SYMBOL, order_id);
        }
        if let Some(position) = position {
            eprintln!(
                "position: {} {} at {} stop {} tp {} trailing {}",
                position.side_label(),
                position.size,
                position.avg_price,
                position.stop_loss,
                position.take_profit,
                position.trailing_stop
            );
            let _ = trader.close_position(SYMBOL, position.side, position.size.abs());
        }
        let report = report.expect("the plan opened");
        let position = position.expect("a position was opened");
        let price = position.avg_price;
        // The stop is a percentage of the price the entry filled at, not of the price the ticket
        // was drawn with, and the exchange carries a trailing stop as a distance in price.
        assert_eq!(
            position.stop_loss,
            rules.round_price(price * 0.97),
            "the stop of {price}"
        );
        assert_eq!(
            position.take_profit, 0.0,
            "the takes are orders, not a level"
        );
        assert_eq!(
            position.trailing_stop,
            rules.round_price(price * 0.01),
            "the trailing distance of {price}"
        );
        let mut prices: Vec<f64> = takes.iter().map(|(_, price, _)| *price).collect();
        prices.sort_by(f64::total_cmp);
        assert_eq!(
            prices,
            vec![
                rules.round_price(price * 1.02),
                rules.round_price(price * 1.05),
                rules.round_price(price * 1.15)
            ]
        );
        let mut sizes: Vec<f64> = takes.iter().map(|(_, _, qty)| *qty).collect();
        sizes.sort_by(f64::total_cmp);
        // The shares are floored to the lot step and the last rung takes what is left: the whole
        // position, in orders the market takes.
        assert_eq!(sizes, vec![0.001, 0.002, 0.003]);
        assert!(report.contains("Stop"), "{report}");
        assert_eq!(kept, trailing, "a dragged stop kept the trailing stop");
    }
}
