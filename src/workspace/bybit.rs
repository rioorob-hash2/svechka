//! An exchange account on a tab's charts: one read of the account for the whole workspace, and
//! each chart's levels of the market it shows.
//!
//! The account is the person's, not a chart's, so the read belongs to the workspace: one worker
//! reads it, and every chart in the tab takes its own market's levels from the one answer. A chart
//! of a market the account holds nothing on draws nothing, which is why the levels are filtered by
//! the chart's market rather than shown everywhere: only what is really there reaches a chart.
//!
//! Which exchange is read, and whether mainnet or testnet, are the account panel's settings, read
//! every frame: a chart that is already open follows a change the moment it is made. The read is a
//! signed GET whatever the exchange is; nothing here sends an order.
//!
//! A stop the person drops on a chart is the one thing here that is not the exchange's own answer:
//! its line stays on the price it was put at (a [`Hold`]) until the account is read after the
//! exchange has said yes or no, and it goes back if the exchange refused. The request itself is the
//! trading layer's, never this one's.
//!
//! [`REFRESH`] is the panel's own fifteen seconds, and [`venue_account::CACHE_TTL`] is the same
//! fifteen seconds, so a read started just after the panel's own read is answered from the shared
//! cache: the account is not asked twice for the same answer.
//!
//! Nothing is said about a failure. No key, a region the exchange refuses, a request that did not
//! arrive: all of them leave no answer, and no answer draws no line. The account page is where a
//! person looks for the reason.

use crate::model::DataSource;
use crate::service::market::account_levels::{
    self, AccountLevel, LevelMove, SHOW_ON_CHART_SETTING, Stop,
};
use crate::service::market::bybit_trading::TradingStop;
use crate::service::market::exchange_trading;
use crate::service::market::instruments;
use crate::service::market::venue_account::{
    self, AccountError, AccountSnapshot, Network, OrderCategory, Position, VENUE_SETTING, Venue,
};
use crate::service::work_queue::{self, Pending};
use crate::store::SharedStore;
use crate::store::frame_cache::ChangeCached;
use eframe::egui;
use eframe::egui::Color32;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// How often the charts' copy of the account is read, matching the account panel.
const REFRESH: Duration = Duration::from_secs(15);

/// The account panel's settings, as a chart reads them.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Preferences {
    /// "Show the account on the chart", on until the person says otherwise.
    show_on_chart: bool,
    /// The colours the levels are drawn in, as the person picked them.
    palette: account_levels::Palette,
    venue: Venue,
    network: Network,
}

impl Default for Preferences {
    fn default() -> Self {
        Self {
            show_on_chart: true,
            palette: account_levels::Palette::default(),
            venue: Venue::default(),
            network: Network::default(),
        }
    }
}

/// The colours saved for the account's lines. One lock, four reads, and the theme's own colour for
/// whatever was never picked.
fn read_palette(store: &crate::store::Store) -> account_levels::Palette {
    let read = |key: &str, fallback: Color32| {
        store
            .setting::<String>(key)
            .as_deref()
            .and_then(|text| crate::ui::kit::color_picker::parse_hex(text, false))
            .unwrap_or(fallback)
    };
    let default = account_levels::Palette::default();
    account_levels::Palette {
        limit_buy: read(account_levels::LIMIT_BUY_SETTING, default.limit_buy),
        limit_sell: read(account_levels::LIMIT_SELL_SETTING, default.limit_sell),
        take_profit: read(account_levels::TAKE_PROFIT_SETTING, default.take_profit),
        stop_loss: read(account_levels::STOP_LOSS_SETTING, default.stop_loss),
    }
}

/// A stop the person dropped on a new price on a chart and the exchange has not answered for yet:
/// the lines stay where they were put until the account is read after the answer.
struct Hold {
    /// The exchange's own name of the market, as the request carries it.
    symbol: String,
    /// What was dropped: the position's stop, or a resting order.
    moved: LevelMove,
}

/// The account on this workspace's charts: the person's switches, the last answer, and the one read
/// in flight.
#[derive(Default)]
pub(in crate::workspace) struct AccountOnCharts {
    /// The panel's settings, read again only after the database changed: a frame compares the
    /// database's stamp instead of running reads of its own.
    preferences: ChangeCached<Preferences>,
    /// "Show the account on the chart", as the panel keeps it.
    enabled: bool,
    /// The colours its lines are drawn in.
    palette: account_levels::Palette,
    /// The exchange and the network the answer came from.
    venue: Venue,
    network: Network,
    /// The last answer, shared with every chart that asks for its levels. `None` before the first
    /// answer and after any failure.
    snapshot: Option<Arc<AccountSnapshot>>,
    /// The stop that was dropped and not confirmed by a read, if any.
    hold: Option<Hold>,
    /// The exchange's own price step for each market the account has levels on, by its symbol.
    /// A line dropped on a chart lands on this tick, never on the chart's display precision.
    ticks: HashMap<String, f64>,
    /// The read in flight. One at a time: a second would only cost a second request. Its flag says
    /// whether the read was the forced one a change asked for: only that answer ends a hold.
    pending: Option<
        Pending<(
            bool,
            Result<AccountSnapshot, AccountError>,
            HashMap<String, f64>,
        )>,
    >,
    /// Whether the next read asks the exchange past the cache, because something changed.
    forced: bool,
    /// When the last read started, for the fifteen-second rhythm.
    last_started: Option<Instant>,
}

impl AccountOnCharts {
    /// Follows the panel's settings, takes the answer a read ended with, and starts the next read
    /// when its turn comes.
    pub(in crate::workspace) fn tick(&mut self, store: &SharedStore, ctx: &egui::Context) {
        // The panel writes these, so they are followed every frame: a chart that is already open
        // follows a change the moment it is made.
        let preferences = store
            .lock()
            .ok()
            .map(|store| {
                let stamp = store.change_stamp();
                *self.preferences.get(stamp, || Preferences {
                    show_on_chart: store.setting::<bool>(SHOW_ON_CHART_SETTING).unwrap_or(true),
                    palette: read_palette(&store),
                    venue: store
                        .setting::<String>(VENUE_SETTING)
                        .as_deref()
                        .and_then(Venue::parse)
                        .unwrap_or_default(),
                    network: store
                        .setting::<String>(venue_account::NETWORK_SETTING)
                        .as_deref()
                        .and_then(Network::parse)
                        .unwrap_or_default(),
                })
            })
            .unwrap_or_default();
        // Another exchange or another network is another account: the answer of the one before is
        // no answer at all, and the next read starts now rather than on the old answer's clock.
        if preferences.venue != self.venue || preferences.network != self.network {
            self.snapshot = None;
            self.hold = None;
            self.ticks.clear();
            self.last_started = None;
        }
        self.enabled = preferences.show_on_chart;
        // The colours the person picked for the account's lines, read in the same answer as the
        // switch: a pick shows on the next frame on every chart.
        self.palette = preferences.palette;
        self.venue = preferences.venue;
        self.network = preferences.network;

        self.poll();

        // The switch is off: nothing is read, and what was read is not drawn either.
        if !self.enabled || self.pending.is_some() {
            return;
        }
        let due = self
            .last_started
            .is_none_or(|started| started.elapsed() >= REFRESH);
        if !due {
            return;
        }
        self.start(ctx);
    }

    /// Ends a read that answered. A failure, no key included, drops the answer rather than keeping
    /// an older one: a chart never shows lines the account may no longer hold.
    fn poll(&mut self) {
        let answer = self.pending.as_mut().and_then(|pending| pending.poll());
        if let Some((forced, answer, ticks)) = answer {
            self.ticks = ticks;
            self.snapshot = answer.ok().map(Arc::new);
            // A read asked for after the change has the exchange's own answer on it: from here the
            // lines are the exchange's, whatever they became.
            if forced {
                self.hold = None;
            }
        }
        if self
            .pending
            .as_ref()
            .is_some_and(|pending| !pending.is_pending())
        {
            self.pending = None;
        }
    }

    /// Starts one read in the background. The platform's secret store is asked whether a key is
    /// saved, and `last_started` moves whether or not one is: that check costs once per [`REFRESH`]
    /// rather than once per frame.
    fn start(&mut self, ctx: &egui::Context) {
        self.last_started = Some(Instant::now());
        let Ok(client) = venue_account::client(self.venue, self.network) else {
            // No key: there is nothing to read.
            return;
        };
        let forced = std::mem::take(&mut self.forced);
        let venue = self.venue;
        let network = self.network;
        self.pending = Some(work_queue::start(Some(ctx), move || {
            let answer = venue_account::snapshot_cached(client.as_ref(), Instant::now(), forced);
            let ticks = answer
                .as_ref()
                .map(|snapshot| market_ticks(venue, network, snapshot))
                .unwrap_or_default();
            (forced, answer, ticks)
        }));
    }

    /// The exchange's own price step for a chart market whose account levels are drawn here.
    pub(in crate::workspace) fn tick_for(&self, source: DataSource, symbol: &str) -> Option<f64> {
        let exchange = account_levels::venue_symbol(self.venue, source, symbol)?;
        self.ticks
            .get(&exchange)
            .copied()
            .filter(|tick| tick.is_finite() && *tick > 0.0)
    }

    /// Asks the exchange again now, past the shared cache: what a change made on the chart leaves
    /// behind, so the lines become the exchange's own numbers as soon as it has answered.
    pub(in crate::workspace) fn refresh(&mut self) {
        self.last_started = None;
        self.forced = true;
    }

    /// The line the person just dropped: it stays on the price it was put at until the read after
    /// the exchange's answer. `symbol` is the exchange's own name of the market.
    pub(in crate::workspace) fn hold_move(&mut self, symbol: &str, moved: LevelMove) {
        self.hold = Some(Hold {
            symbol: symbol.to_owned(),
            moved,
        });
    }

    /// The exchange refused the change, or could not be reached: the line goes back to the number
    /// the account last gave.
    pub(in crate::workspace) fn drop_hold(&mut self) {
        self.hold = None;
    }

    /// The open position this chart's market holds, when it holds exactly one. Two positions of one
    /// market are a hedged account, and a request without a position index cannot name either of
    /// them: those are left alone rather than moved by guess.
    fn open_position(&self, source: DataSource, symbol: &str) -> Option<&Position> {
        let exchange = account_levels::venue_symbol(self.venue, source, symbol)?;
        let snapshot = self.snapshot.as_ref()?;
        let mut held = snapshot
            .open_positions()
            .into_iter()
            .filter(|position| position.symbol.eq_ignore_ascii_case(&exchange));
        match (held.next(), held.next()) {
            (Some(position), None) => Some(position),
            _ => None,
        }
    }

    /// The position a market holds, by the exchange's own name for it: a request that only removes
    /// the exchange's trailing stop needs the stop and the take it must keep, and no chart.
    pub(in crate::workspace) fn position_by_symbol(&self, symbol: &str) -> Option<&Position> {
        let snapshot = self.snapshot.as_ref()?;
        let mut held = snapshot
            .open_positions()
            .into_iter()
            .filter(|position| position.symbol.eq_ignore_ascii_case(symbol));
        match (held.next(), held.next()) {
            (Some(position), None) => Some(position),
            _ => None,
        }
    }

    /// The last answer this workspace read, for the windows beside the charts: the positions window
    /// reads the account whether or not the ticket is open, and its own read is the one that keeps
    /// the charts' lines current.
    pub(in crate::workspace) fn snapshot(&self) -> Option<&AccountSnapshot> {
        self.snapshot.as_deref()
    }

    /// Whether the person may move the account's lines on this chart: the exchange on screen is the
    /// one this app writes to, the key on file may trade, and the market does not hold two positions
    /// that one stop request could not name. A resting order alone needs no position, so an empty
    /// market is movable too.
    pub(in crate::workspace) fn may_move_lines(&self, source: DataSource, symbol: &str) -> bool {
        if !self.enabled || !matches!(self.venue, Venue::Bybit | Venue::Bitunix) {
            return false;
        }
        let Some(snapshot) = self.snapshot.as_ref() else {
            return false;
        };
        if !exchange_trading::may_trade(self.venue, &snapshot.api_key) {
            return false;
        }
        let Some(exchange) = account_levels::venue_symbol(self.venue, source, symbol) else {
            return false;
        };
        snapshot
            .open_positions()
            .into_iter()
            .filter(|position| position.symbol.eq_ignore_ascii_case(&exchange))
            .count()
            <= 1
    }

    /// Why an account line on this chart cannot be taken hold of, in the words the chart shows on
    /// hover: a line that cannot move and says nothing reads as a broken chart.
    pub(in crate::workspace) fn stops_refusal(
        &self,
        source: DataSource,
        symbol: &str,
    ) -> Option<String> {
        if !self.enabled {
            return Some(crate::i18n::tr!("The account is not shown on the chart.").to_owned());
        }
        if !matches!(self.venue, Venue::Bybit | Venue::Bitunix) {
            return Some(
                crate::i18n::tr!("Only a Bybit or Bitunix account is moved from here.").to_owned(),
            );
        }
        let Some(snapshot) = self.snapshot.as_ref() else {
            return Some(crate::i18n::tr!("The account has not been read yet.").to_owned());
        };
        if !exchange_trading::may_trade(self.venue, &snapshot.api_key) {
            return Some(crate::i18n::tr!("The key on file may not trade.").to_owned());
        }
        let Some(exchange) = account_levels::venue_symbol(self.venue, source, symbol) else {
            return Some(
                crate::i18n::tr!("The market's price step has not been read yet.").to_owned(),
            );
        };
        let held = snapshot
            .open_positions()
            .into_iter()
            .filter(|position| position.symbol.eq_ignore_ascii_case(&exchange))
            .count();
        if held > 1 {
            return Some(
                crate::i18n::tr!(
                    "More than one position is open on this market; move its stops from the panel."
                )
                .to_owned(),
            );
        }
        if self.tick_for(source, symbol).is_none() {
            return Some(
                crate::i18n::tr!("The market's price step has not been read yet.").to_owned(),
            );
        }
        None
    }

    /// The exchange's own name of a market whose resting order was dropped on a new price, when this
    /// app writes to the exchange on screen. An order carries its own id, so no position is needed:
    /// only the key's right to trade and the market's name.
    pub(in crate::workspace) fn amend_request(
        &self,
        source: DataSource,
        symbol: &str,
    ) -> Option<String> {
        if !self.enabled || !matches!(self.venue, Venue::Bybit | Venue::Bitunix) {
            return None;
        }
        let snapshot = self.snapshot.as_ref()?;
        if !exchange_trading::may_trade(self.venue, &snapshot.api_key) {
            return None;
        }
        account_levels::venue_symbol(self.venue, source, symbol)
    }

    /// The position's two stops as the request that moves one of them needs them: the one that is
    /// not moving goes as the exchange has it, or Bybit would read the request as clearing it.
    pub(in crate::workspace) fn stop_request(
        &self,
        source: DataSource,
        symbol: &str,
        stop: Stop,
        price: f64,
    ) -> Option<TradingStop> {
        let position = self.open_position(source, symbol)?;
        Some(
            TradingStop {
                symbol: position.symbol.clone(),
                take_profit: position.take_profit,
                stop_loss: position.stop_loss,
                // A line dragged on a chart says nothing about a trailing stop, and a request that
                // leaves it out leaves it as the exchange has it.
                trailing_stop: 0.0,
                active_price: 0.0,
            }
            .moved(stop, price),
        )
    }

    /// The levels one market has on the account: empty with the switch off, before the first
    /// answer, and for a market the account holds nothing on. A stop the person dropped sits where
    /// it was dropped until the exchange has answered for it.
    pub(in crate::workspace) fn levels(
        &self,
        source: DataSource,
        symbol: &str,
    ) -> Vec<AccountLevel> {
        if !self.enabled {
            return Vec::new();
        }
        let Some(snapshot) = &self.snapshot else {
            return Vec::new();
        };
        // Both markets are drawn and every order's label says which one it is: the chart's candles
        // are a spot market's, but the person trades the perpetuals too.
        let mut levels = account_levels::levels(snapshot, source, symbol);
        if let Some(hold) = self.hold.as_ref()
            && account_levels::venue_symbol(self.venue, source, symbol).as_deref()
                == Some(hold.symbol.as_str())
        {
            match &hold.moved {
                LevelMove::Stop(moved) => {
                    account_levels::move_stop(&mut levels, moved.stop, moved.price);
                }
                LevelMove::Order(moved) => {
                    account_levels::move_order(&mut levels, &moved.order_id, moved.price);
                }
            }
        }
        levels
    }

    /// The colours the account's lines are drawn in.
    pub(in crate::workspace) fn palette(&self) -> account_levels::Palette {
        self.palette
    }

    /// The venues the panel offers, so a workspace test can name them.
    #[cfg(test)]
    pub(in crate::workspace) fn venues() -> &'static [Venue] {
        &Venue::ALL
    }

    /// The state after an answer, for the tests: no store and no read.
    #[cfg(test)]
    fn with(snapshot: AccountSnapshot, enabled: bool) -> Self {
        let ticks = snapshot
            .positions
            .iter()
            .map(|position| (position.symbol.clone(), 0.1))
            .chain(
                snapshot
                    .orders
                    .iter()
                    .map(|order| (order.symbol.clone(), 0.1)),
            )
            .collect();
        Self {
            enabled,
            venue: snapshot.venue,
            network: snapshot.network,
            snapshot: Some(Arc::new(snapshot)),
            ticks,
            ..Self::default()
        }
    }
}

/// The exchange's price step for every market the account holds a position or order on. The rule
/// is public and cached, so a fifteen-second account read does not ask for it again; a market
/// whose rules cannot be read has no tick and its lines are not draggable rather than dragged on
/// a guessed precision.
fn market_ticks(
    venue: Venue,
    network: Network,
    snapshot: &AccountSnapshot,
) -> HashMap<String, f64> {
    let symbols = snapshot
        .positions
        .iter()
        .filter(|position| position.is_open())
        .map(|position| position.symbol.as_str())
        .chain(snapshot.orders.iter().map(|order| order.symbol.as_str()));
    let mut ticks = HashMap::new();
    for symbol in symbols {
        let key = symbol.to_ascii_uppercase();
        if ticks.contains_key(&key) {
            continue;
        }
        if let Ok(rules) = instruments::rules_for_venue(venue, symbol, network)
            && rules.tick_size.is_finite()
            && rules.tick_size > 0.0
        {
            ticks.insert(key, rules.tick_size);
        }
    }
    ticks
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::service::market::account_levels::{AccountLevel, LevelKind, StopMoved};
    use crate::service::market::bybit_account::fixtures;
    use crate::service::market::bybit_account::{parse_orders, parse_positions};
    use crate::service::market::venue_account::{ApiKeyInfo, WalletBalance};

    fn account(positions: &str, orders: &str) -> AccountSnapshot {
        AccountSnapshot {
            venue: Venue::Bybit,
            network: Network::Mainnet,
            wallet: WalletBalance::default(),
            positions: parse_positions(positions).expect("positions"),
            orders: parse_orders(orders).expect("orders"),
            api_key: ApiKeyInfo::default(),
            fetched_at_ms: 0,
        }
    }

    /// The account the fixtures hold: an open BTCUSDT long and a resting BTCUSDT limit.
    fn held() -> AccountSnapshot {
        account(fixtures::POSITIONS, fixtures::ORDERS)
    }

    #[test]
    fn the_switch_off_draws_no_level() {
        let charts = AccountOnCharts::with(held(), false);
        assert!(charts.levels(DataSource::Binance, "BTCUSDT").is_empty());
        assert!(charts.levels(DataSource::Bybit, "BTCUSDT").is_empty());
    }

    #[test]
    fn a_chart_gets_the_levels_of_its_own_market_only() {
        let charts = AccountOnCharts::with(held(), true);
        // The account holds nothing at all on these markets.
        assert!(charts.levels(DataSource::Binance, "SOLUSDT").is_empty());
        assert!(charts.levels(DataSource::Alpaca, "AAPL").is_empty());
        let btc = charts.levels(DataSource::Binance, "BTCUSDT");
        assert!(
            btc.iter()
                .any(|level| level.kind == LevelKind::Entry && level.price == 60_000.0),
            "{btc:?}"
        );
        assert!(
            btc.iter()
                .any(|level| level.kind == LevelKind::Limit && level.price == 59_000.0),
            "{btc:?}"
        );
        // An account holding nothing draws nothing, even on the market it could have held.
        let empty = account(fixtures::NO_POSITIONS, fixtures::NO_ORDERS);
        let nothing = AccountOnCharts::with(empty, true);
        assert!(nothing.levels(DataSource::Binance, "BTCUSDT").is_empty());
    }

    #[test]
    fn a_failed_read_draws_nothing() {
        let mut charts = AccountOnCharts::with(held(), true);
        // What a failed read leaves: no answer at all, so no chart keeps a line from before.
        charts.snapshot = None;
        assert!(charts.levels(DataSource::Binance, "BTCUSDT").is_empty());
        assert!(charts.levels(DataSource::Bybit, "BTCUSDT").is_empty());
    }

    #[test]
    fn every_venue_the_panel_offers_can_be_read() {
        assert_eq!(
            AccountOnCharts::venues(),
            [Venue::Bybit, Venue::Binance, Venue::Okx, Venue::Bitunix]
        );
    }

    /// One open BTCUSDT long carrying its own stop and target, and the key's permissions.
    const STOPPED: &str = r#"{"retCode":0,"retMsg":"OK","result":{"list":[
        {"symbol":"BTCUSDT","side":"Buy","size":"0.5","avgPrice":"60000","markPrice":"61000",
         "unrealisedPnl":"500.25","liqPrice":"55000","stopLoss":"58000","takeProfit":"62000"}
    ]}}"#;

    fn stopped(permissions: &[&str]) -> AccountSnapshot {
        let mut snapshot = account(STOPPED, fixtures::NO_ORDERS);
        snapshot.api_key = ApiKeyInfo {
            permissions: permissions
                .iter()
                .map(|group| (*group).to_owned())
                .collect(),
            ..ApiKeyInfo::default()
        };
        snapshot
    }

    fn stop_loss(levels: &[AccountLevel]) -> Option<f64> {
        levels
            .iter()
            .find(|level| level.kind == LevelKind::StopLoss)
            .map(|level| level.price)
    }

    #[test]
    fn a_dropped_stop_stays_where_it_was_put_until_the_account_is_read() {
        let mut charts = AccountOnCharts::with(stopped(&["ContractTrade"]), true);
        assert_eq!(
            stop_loss(&charts.levels(DataSource::Binance, "BTCUSDT")),
            Some(58_000.0)
        );
        charts.hold_move(
            "BTCUSDT",
            LevelMove::Stop(StopMoved {
                stop: Stop::StopLoss,
                price: 59_400.0,
            }),
        );
        assert_eq!(
            stop_loss(&charts.levels(DataSource::Binance, "BTCUSDT")),
            Some(59_400.0)
        );
        // The other stop is the exchange's own number, not a guess beside the held one.
        let take_profit = charts
            .levels(DataSource::Binance, "BTCUSDT")
            .into_iter()
            .find(|level| level.kind == LevelKind::TakeProfit)
            .map(|level| level.price);
        assert_eq!(take_profit, Some(62_000.0));
        // Another market draws its own numbers, and a refused change goes back.
        charts.hold_move(
            "ETHUSDT",
            LevelMove::Stop(StopMoved {
                stop: Stop::StopLoss,
                price: 1_900.0,
            }),
        );
        assert_eq!(
            stop_loss(&charts.levels(DataSource::Binance, "BTCUSDT")),
            Some(58_000.0)
        );
        charts.hold_move(
            "BTCUSDT",
            LevelMove::Stop(StopMoved {
                stop: Stop::StopLoss,
                price: 59_400.0,
            }),
        );
        charts.drop_hold();
        assert_eq!(
            stop_loss(&charts.levels(DataSource::Binance, "BTCUSDT")),
            Some(58_000.0)
        );
    }

    #[test]
    fn a_market_s_stops_are_the_pointer_s_only_when_the_key_may_trade() {
        let charts = AccountOnCharts::with(stopped(&["ContractTrade"]), true);
        assert!(charts.may_move_lines(DataSource::Binance, "BTCUSDT"));
        // Without the trading group the lines are read and nothing more.
        let reading = AccountOnCharts::with(stopped(&["Spot"]), true);
        assert!(!reading.may_move_lines(DataSource::Binance, "BTCUSDT"));
        // A key that could take the money out is not a key this app trades with.
        let withdrawing = AccountOnCharts::with(stopped(&["ContractTrade", "Wallet"]), true);
        assert!(!withdrawing.may_move_lines(DataSource::Binance, "BTCUSDT"));
        // The switch off draws nothing, and another exchange is not one this app writes to.
        let hidden = AccountOnCharts::with(stopped(&["ContractTrade"]), false);
        assert!(!hidden.may_move_lines(DataSource::Binance, "BTCUSDT"));
        let mut binance = AccountOnCharts::with(stopped(&["ContractTrade"]), true);
        binance.venue = Venue::Binance;
        assert!(!binance.may_move_lines(DataSource::Binance, "BTCUSDT"));
    }

    #[test]
    fn a_resting_order_moves_without_a_position_and_a_chart_market_gets_the_venues_tick() {
        let mut snapshot = account(fixtures::NO_POSITIONS, fixtures::ORDERS);
        snapshot.api_key = ApiKeyInfo {
            permissions: vec!["ContractTrade".to_owned()],
            ..ApiKeyInfo::default()
        };
        let charts = AccountOnCharts::with(snapshot, true);
        assert!(
            charts.may_move_lines(DataSource::Binance, "BTCUSDT"),
            "a limit needs no position"
        );
        assert_eq!(charts.tick_for(DataSource::Binance, "BTCUSDT"), Some(0.1));
        // A chart of another market has no tick of its own and draws no line to drag.
        assert_eq!(charts.tick_for(DataSource::Binance, "SOLUSDT"), None);
        // Before the exchange's rules are read no drag is allowed on a guessed tick.
        let mut waiting = AccountOnCharts::with(stopped(&["ContractTrade"]), true);
        waiting.ticks.clear();
        assert_eq!(waiting.tick_for(DataSource::Binance, "BTCUSDT"), None);
        assert_eq!(
            waiting.stops_refusal(DataSource::Binance, "BTCUSDT").as_deref(),
            Some("The market's price step has not been read yet.")
        );
    }

    #[test]
    fn a_hedged_market_is_left_alone_because_one_request_cannot_name_either_position() {
        let both = r#"{"retCode":0,"retMsg":"OK","result":{"list":[
            {"symbol":"BTCUSDT","side":"Buy","size":"0.5","avgPrice":"60000","liqPrice":"55000",
             "stopLoss":"58000","takeProfit":"62000"},
            {"symbol":"BTCUSDT","side":"Sell","size":"0.2","avgPrice":"61000","liqPrice":"65000",
             "stopLoss":"64000","takeProfit":"58000"}
        ]}}"#;
        let mut snapshot = account(both, fixtures::NO_ORDERS);
        snapshot.api_key = ApiKeyInfo {
            permissions: vec!["ContractTrade".to_owned()],
            ..ApiKeyInfo::default()
        };
        let charts = AccountOnCharts::with(snapshot, true);
        assert!(!charts.may_move_lines(DataSource::Binance, "BTCUSDT"));
        assert!(
            charts
                .stops_refusal(DataSource::Binance, "BTCUSDT")
                .is_some_and(|hint| hint.contains("More than one position")),
            "the hedged market says why its stops do not move"
        );
        assert_eq!(
            charts.stop_request(DataSource::Binance, "BTCUSDT", Stop::StopLoss, 59_400.0),
            None
        );
    }

    #[test]
    fn the_request_takes_the_other_stop_from_the_exchange_as_it_is() {
        let charts = AccountOnCharts::with(stopped(&["ContractTrade"]), true);
        let moved = charts
            .stop_request(DataSource::Binance, "BTCUSDT", Stop::TakeProfit, 63_000.0)
            .expect("a request");
        assert_eq!(moved.symbol, "BTCUSDT");
        assert_eq!(moved.take_profit, 63_000.0);
        assert_eq!(
            moved.stop_loss, 58_000.0,
            "the stop goes as the exchange has it"
        );
        // A market the account holds nothing on builds nothing: no request is a guess.
        assert_eq!(
            charts.stop_request(DataSource::Binance, "SOLUSDT", Stop::StopLoss, 1.0),
            None
        );
    }
}
