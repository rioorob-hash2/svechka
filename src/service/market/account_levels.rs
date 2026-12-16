//! The Bybit account on a chart: one market's entry, liquidation, stop, take profit and working
//! limits, read from an [`AccountSnapshot`] the panel already holds.
//!
//! A chart names its market its own exchange's way (`BTCUSDT` on Binance, `BTC-USDT` on OKX,
//! `XBT/USDT` on Kraken); Bybit spells its USDT perpetual `BTCUSDT` whatever the chart says, so a
//! market is matched by its two assets ([`venue_symbol`]). The pair the account holds no position
//! or order for is not on the chart: the levels are what is really there, never what the name
//! suggests.
//!
//! Nothing here is a drawing: the levels are read every frame from the answer and drawn apart from
//! the person's own drawings, so they take no id, are not selectable and are never saved.

use crate::model::DataSource;
use crate::model::kraken_asset;
use crate::service::market::venue_account::{
    AccountSnapshot, OpenOrder, OrderCategory, Position, Side, Venue,
};
use crate::ui::theme;
use eframe::egui::Color32;

/// Where the person's switch "Show the account on the chart" is kept (this computer only: it is a
/// preference about this screen, like the Bybit environment beside it).
pub const SHOW_ON_CHART_SETTING: &str = "bybit.showOnChart";

/// The colours of the account's lines, as `#RRGGBB`, one setting each: these lines share a chart
/// with the person's own drawings, and the colour that reads best on one market's candles is not
/// the one that reads best on another's.
pub const LIMIT_BUY_SETTING: &str = "bybit.colour.limitBuy";
pub const LIMIT_SELL_SETTING: &str = "bybit.colour.limitSell";
pub const TAKE_PROFIT_SETTING: &str = "bybit.colour.takeProfit";
pub const STOP_LOSS_SETTING: &str = "bybit.colour.stopLoss";

/// The colours the account's lines are drawn in. The entry and the liquidation are not here: the
/// first is the market's own muted ink, the second is the exchange's warning, and neither is a
/// level a person aims at.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Palette {
    pub limit_buy: Color32,
    pub limit_sell: Color32,
    pub take_profit: Color32,
    pub stop_loss: Color32,
}

impl Default for Palette {
    fn default() -> Self {
        Self {
            limit_buy: theme::pick(
                Color32::from_rgb(0, 199, 255),
                Color32::from_rgb(0, 112, 168),
            ),
            limit_sell: theme::ORANGE,
            take_profit: theme::UP,
            stop_loss: theme::pick(
                Color32::from_rgb(150, 33, 36),
                Color32::from_rgb(160, 42, 46),
            ),
        }
    }
}

/// `#RRGGBB` as the setting keeps it.
pub fn hex(colour: Color32) -> String {
    format!("#{:02X}{:02X}{:02X}", colour.r(), colour.g(), colour.b())
}

impl Palette {
    /// The palette saved on this computer, with the theme's colour for whatever was never picked.
    pub fn saved(store: &crate::store::SharedStore) -> Self {
        // The store is shared and locked: one lock for all four reads rather than one each.
        let held = store.lock().ok();
        let read = |key: &str, fallback: Color32| {
            held.as_ref()
                .and_then(|store| store.setting::<String>(key))
                .as_deref()
                .and_then(|text| crate::ui::kit::color_picker::parse_hex(text, false))
                .unwrap_or(fallback)
        };
        let default = Self::default();
        Self {
            limit_buy: read(LIMIT_BUY_SETTING, default.limit_buy),
            limit_sell: read(LIMIT_SELL_SETTING, default.limit_sell),
            take_profit: read(TAKE_PROFIT_SETTING, default.take_profit),
            stop_loss: read(STOP_LOSS_SETTING, default.stop_loss),
        }
    }

    /// The colour of a limit, which is the side's: a buy rests under the market, a sell over it.
    pub fn limit(&self, side: LevelSide) -> Color32 {
        match side {
            LevelSide::Buy => self.limit_buy,
            LevelSide::Sell => self.limit_sell,
        }
    }
}

/// The exchange's own name for a chart market, when the chart's market is a USDT pair the exchange
/// can hold: `BTCUSDT` on Bybit and Binance for `BTCUSDT`, `BTC-USDT`, `BTC_USDT` and `XBT/USDT`,
/// and `BTC-USDT` on OKX. `None` for a market that is not a pair settled in USDT (a stock, a
/// prediction market, `ETHBTC`) and for a pair the exchange would spell differently than the chart
/// does: the account's own names are the only ones matched, never a guess.
pub fn venue_symbol(venue: Venue, source: DataSource, symbol: &str) -> Option<String> {
    let quote = source.quote_asset(symbol)?;
    if quote != "USDT" {
        return None;
    }
    let mut base = source.base_asset(symbol);
    if source == DataSource::Kraken {
        // Kraken's own spelling of an asset is the legacy one (`XBT`); the exchanges use the common
        // one.
        base = kraken_asset(&base);
    }
    if base.is_empty() || !base.chars().all(|c| c.is_ascii_alphanumeric()) {
        return None;
    }
    Some(match venue {
        Venue::Bybit | Venue::Binance | Venue::Bitunix => format!("{base}{quote}"),
        Venue::Okx => format!("{base}-{quote}"),
    })
}

/// What a level is, which is how it is coloured and what its label says.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub enum LevelKind {
    /// Where the position was opened; carries the position's unrealised P&L.
    Entry,
    /// Where the exchange closes the position: the only level nobody asked for.
    Liquidation,
    StopLoss,
    /// The exchange's trailing stop at the market's current mark price: the distance follows the
    /// price, so the line moves with it instead of standing at a fixed level.
    TrailingStop,
    TakeProfit,
    /// A resting limit order, its size on the label.
    Limit,
    /// A conditional order that closes no position the account holds: a pending entry stop, which
    /// is neither a stop loss nor a take profit yet.
    Trigger,
}

/// Which way a level's order goes: a buy limit sits under the market, a sell limit over it.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum LevelSide {
    #[default]
    Buy,
    Sell,
}

impl LevelSide {
    fn of(order_side: Side) -> Self {
        if order_side.is_long() {
            Self::Buy
        } else {
            Self::Sell
        }
    }
}

/// Which of a position's two protection levels a person can move. The exchange keeps the take
/// profit and the stop loss on the position itself, one number each, and the chart draws each as
/// its own line: these are the only levels on a chart that are the account's to change.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum Stop {
    TakeProfit,
    StopLoss,
}

impl Stop {
    /// The stop a line is, or `None` for anything else on the chart. An order carries its own take
    /// profit and stop loss, which are drawn too and look the same, but moving one is a different
    /// request: only a line of the position (`market: None`) is one of these.
    pub fn of(level: &AccountLevel) -> Option<Self> {
        if level.market.is_some() {
            return None;
        }
        match level.kind {
            LevelKind::TakeProfit => Some(Self::TakeProfit),
            LevelKind::StopLoss => Some(Self::StopLoss),
            LevelKind::Entry
            | LevelKind::Liquidation
            | LevelKind::TrailingStop
            | LevelKind::Limit
            | LevelKind::Trigger => None,
        }
    }
}

/// A position's stop dropped on a new price on the chart: which of the two, and where it landed.
/// The exchange has not been told yet, and may refuse.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StopMoved {
    pub stop: Stop,
    pub price: f64,
}

/// A resting limit order dropped on a new price: the exchange moves it by amending the order, which
/// needs the order's own id and the size it keeps.
#[derive(Clone, Debug, PartialEq)]
pub struct OrderMoved {
    pub order_id: String,
    pub qty: f64,
    pub price: f64,
}

/// A line the person let go of on a new price. Nothing has been sent from here: the workspace asks
/// the exchange, which may refuse, and the line goes back if it does.
#[derive(Clone, Debug, PartialEq)]
pub enum LevelMove {
    /// The position's own take profit or stop loss: one number kept on the position.
    Stop(StopMoved),
    /// A resting order: an amend of that order.
    Order(OrderMoved),
}

impl LevelMove {
    pub fn price(&self) -> f64 {
        match self {
            Self::Stop(moved) => moved.price,
            Self::Order(moved) => moved.price,
        }
    }
}

/// The order a level may be dragged by, when it is one: a resting limit with an id of its own. A
/// conditional order is moved by re-placing it, and an order's own take profit is a level of the
/// order the exchange will not amend, so neither is grabbed.
pub fn movable_order(level: &AccountLevel) -> Option<(&str, f64)> {
    let id = level.order_id.as_deref().filter(|id| !id.is_empty())?;
    (level.kind == LevelKind::Limit && level.price > 0.0).then_some((id, level.qty))
}

/// One line the account puts on the chart.
#[derive(Clone, Debug, PartialEq)]
pub struct AccountLevel {
    pub kind: LevelKind,
    pub price: f64,
    pub side: LevelSide,
    /// An order's size; zero for the levels a position carries.
    pub qty: f64,
    /// The pair's base asset, so a limit's label can say `0.5 BTC`.
    pub coin: String,
    /// The position's unrealised P&L in the account's currency, on its entry level only.
    pub pnl: Option<f64>,
    /// For an order's level, the market the order works in: the perpetuals' and the spot markets'
    /// share a symbol, so a line says which one it belongs to. `None` for a position's levels.
    pub market: Option<OrderCategory>,
    /// The exchange's id of the order this level is, so a line the person moves can be amended;
    /// `None` for the levels a position carries, which move by a stop request instead.
    pub order_id: Option<String>,
    /// The name the app gave the order, when it gave one: a ladder rung and an add are both
    /// reduce-only limits of ours, and the name is what says which is which.
    pub client_id: Option<String>,
    /// What share of the position this order takes off, in percent: the rung's size over the
    /// position's. `None` where there is no position to take a share of.
    pub share: Option<f64>,
}

/// Every level of `symbol` the account holds, cheapest first. Empty when the chart's market is not
/// a Bybit USDT pair, and when the account has nothing on it.
///
/// Both markets are drawn, each line saying which one it belongs to: a chart shows one market's
/// candles, but the person trades both, and an order they placed has to be findable whether the
/// chart under it is the spot market or the perpetuals'.
pub fn levels(snapshot: &AccountSnapshot, source: DataSource, symbol: &str) -> Vec<AccountLevel> {
    let Some(exchange) = venue_symbol(snapshot.venue, source, symbol) else {
        return Vec::new();
    };
    let coin = coin_of(&exchange);
    let mut levels = Vec::new();
    // A hedged account can hold both a long and a short of one market: each is a position of its
    // own, with its own entry and its own stop.
    let positions: Vec<&Position> = snapshot
        .positions
        .iter()
        .filter(|position| position.is_open() && position.symbol.eq_ignore_ascii_case(&exchange))
        .collect();
    for position in &positions {
        let side = if position.side.is_long() {
            LevelSide::Buy
        } else {
            LevelSide::Sell
        };
        let carried = |kind, price| AccountLevel {
            kind,
            price,
            side,
            qty: 0.0,
            coin: coin.clone(),
            pnl: None,
            market: None,
            order_id: None,
            client_id: None,
            share: None,
        };
        add(
            &mut levels,
            AccountLevel {
                pnl: Some(position.unrealised_pnl),
                ..carried(LevelKind::Entry, position.avg_price)
            },
        );
        add(
            &mut levels,
            carried(LevelKind::Liquidation, position.liq_price),
        );
        add(
            &mut levels,
            carried(LevelKind::StopLoss, position.stop_loss),
        );
        if let Some(price) = trailing_price(position) {
            add(&mut levels, carried(LevelKind::TrailingStop, price));
        }
        add(
            &mut levels,
            carried(LevelKind::TakeProfit, position.take_profit),
        );
    }
    for order in snapshot
        .orders
        .iter()
        .filter(|order| order.symbol.eq_ignore_ascii_case(&exchange))
    {
        add_order(&mut levels, &positions, order, &coin);
    }
    levels.sort_by(|a, b| a.price.total_cmp(&b.price));
    levels
}

/// Where the exchange's trailing stop sits at the position's mark price: behind a long below the
/// mark, behind a short above it, by the distance the exchange reports. `None` when the position
/// carries no trailing stop.
fn trailing_price(position: &Position) -> Option<f64> {
    let distance = position.trailing_stop;
    let mark = position.mark_price;
    if !(distance.is_finite() && distance > 0.0 && mark.is_finite() && mark > 0.0) {
        return None;
    }
    let price = if position.side.is_long() {
        mark - distance
    } else {
        mark + distance
    };
    (price.is_finite() && price > 0.0).then_some(price)
}

/// `levels` with one of the position's stops at `price`, in the order a chart reads them. What a
/// person sees between letting go of a line and the exchange answering for it: the account's own
/// numbers are the truth, and this is the one the person just chose.
pub fn move_stop(levels: &mut [AccountLevel], stop: Stop, price: f64) {
    for level in levels.iter_mut() {
        if Stop::of(level) == Some(stop) {
            level.price = price;
        }
    }
    levels.sort_by(|a, b| a.price.total_cmp(&b.price));
}

/// The same for a resting order the person dragged: its line stands at the new price until the
/// exchange has answered for the amend.
pub fn move_order(levels: &mut [AccountLevel], order_id: &str, price: f64) {
    for level in levels.iter_mut() {
        if level.order_id.as_deref() == Some(order_id) {
            level.price = price;
        }
    }
    levels.sort_by(|a, b| a.price.total_cmp(&b.price));
}

/// What share of the position an order takes off, in percent: the rung's size over the size the
/// position has. An order against no position takes none of it.
fn share_of(positions: &[&Position], order: &OpenOrder) -> Option<f64> {
    // An order against a position is a reduce-only one, and a position holds one market: the
    // market is the order's own category, read from the order rather than from the position.
    let position = positions.first()?;
    let size = position.size.abs();
    (size > 0.0 && order.qty > 0.0 && order.reduce_only).then(|| order.qty / size * 100.0)
}

fn add_order(
    levels: &mut Vec<AccountLevel>,
    positions: &[&Position],
    order: &OpenOrder,
    coin: &str,
) {
    // A trailing exit is not a fixed level: its trigger is where the stop would sit once the
    // trailing starts, and until then it is dormant. Drawn as a stop it becomes a second SL beside
    // the position's real one (or a stop at a price the market never agreed to keep).
    if order.trailing {
        return;
    }
    let side = LevelSide::of(order.side);
    let level = |kind, price| AccountLevel {
        kind,
        price,
        side,
        qty: 0.0,
        coin: coin.to_owned(),
        pnl: None,
        market: Some(order.category),
        order_id: Some(order.order_id.clone()),
        client_id: (!order.client_id.is_empty()).then(|| order.client_id.clone()),
        share: share_of(positions, order),
    };
    // A resting order has a price. A conditional one has a trigger instead, and the order list
    // carries both fields for both kinds, empty as zero.
    if order.trigger_price <= 0.0
        && order.price > 0.0
        && order.order_type.eq_ignore_ascii_case("Limit")
    {
        add(
            levels,
            AccountLevel {
                qty: order.qty,
                ..level(LevelKind::Limit, order.price)
            },
        );
    }
    if order.trigger_price > 0.0 {
        let kind = trigger_kind(positions, side, order.trigger_price);
        add(levels, level(kind, order.trigger_price));
    }
    // An order can carry its own stop and take profit (a spot order; a perpetual's live on the
    // position). They are levels the person would look for, so they are drawn.
    if order.take_profit > 0.0 {
        add(levels, level(LevelKind::TakeProfit, order.take_profit));
    }
    if order.stop_loss > 0.0 {
        add(levels, level(LevelKind::StopLoss, order.stop_loss));
    }
}

/// Whether a conditional order protects or takes profit: it closes the position on the other side,
/// and its trigger is on the profit side of that position's entry when it is a take profit.
fn trigger_kind(positions: &[&Position], side: LevelSide, trigger: f64) -> LevelKind {
    let closing = positions
        .iter()
        .find(|position| position.side.is_long() != (side == LevelSide::Buy));
    match closing {
        Some(position) if position.avg_price > 0.0 => {
            let beyond = if position.side.is_long() {
                trigger > position.avg_price
            } else {
                trigger < position.avg_price
            };
            if beyond {
                LevelKind::TakeProfit
            } else {
                LevelKind::StopLoss
            }
        }
        _ => LevelKind::Trigger,
    }
}

/// Keeps a level worth a line: a positive, finite price the account really named, and one line per
/// level (a stop attached to the position and to its order is one stop).
fn add(levels: &mut Vec<AccountLevel>, level: AccountLevel) {
    if !level.price.is_finite() || level.price <= 0.0 {
        return;
    }
    let same = levels
        .iter()
        .any(|held| held.kind == level.kind && held.price == level.price);
    if !same {
        levels.push(level);
    }
}

/// The base asset of a USDT pair: `BTC` of `BTCUSDT` and `BTC-USDT`, `1000PEPE` of `1000PEPEUSDT`.
fn coin_of(pair: &str) -> String {
    pair.strip_suffix("USDT")
        .or_else(|| pair.strip_suffix("-USDT"))
        .unwrap_or(pair)
        .to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::service::market::bybit_account::fixtures;
    use crate::service::market::bybit_account::{parse_orders, parse_positions};
    use crate::service::market::venue_account::{ApiKeyInfo, Network, Venue, WalletBalance};

    fn snapshot(positions: &str, orders: &str) -> AccountSnapshot {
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

    // MARK: The symbol

    #[test]
    fn a_market_is_named_the_way_bybit_names_it() {
        // Each exchange's own spelling of the same pair.
        for (source, symbol) in [
            (DataSource::Binance, "BTCUSDT"),
            (DataSource::Bybit, "BTCUSDT"),
            (DataSource::Bybit, "btcusdt"),
            (DataSource::Okx, "BTC-USDT"),
            (DataSource::Gate, "BTC_USDT"),
            (DataSource::Kraken, "BTC/USDT"),
            (DataSource::Kraken, "XBT/USDT"),
        ] {
            assert_eq!(
                venue_symbol(Venue::Bybit, source, symbol).as_deref(),
                Some("BTCUSDT"),
                "{source:?} {symbol}"
            );
        }
        for (source, symbol) in [
            // Not settled in USDT: another Bybit market, or none at all.
            (DataSource::Binance, "ETHBTC"),
            (DataSource::Binance, "BTCEUR"),
            (DataSource::Okx, "BTC-USDC"),
            (DataSource::Alpaca, "AAPL"),
            (DataSource::Oanda, "EUR_USD"),
            (DataSource::CoinGecko, "bitcoin"),
            (DataSource::Polymarket, "will-btc-close-above-100k"),
        ] {
            assert_eq!(
                venue_symbol(Venue::Bybit, source, symbol),
                None,
                "{source:?} {symbol}"
            );
        }
        // Bybit's own numbered perpetuals keep their number.
        assert_eq!(
            venue_symbol(Venue::Bybit, DataSource::Bybit, "1000PEPEUSDT").as_deref(),
            Some("1000PEPEUSDT")
        );
        // A pair the two exchanges spell differently is named from its assets; Bybit lists none
        // under this name, so the account simply holds nothing on it and nothing is drawn.
        assert_eq!(
            venue_symbol(Venue::Bybit, DataSource::Binance, "SHIBUSDT").as_deref(),
            Some("SHIBUSDT")
        );
    }

    #[test]
    fn the_coin_of_a_pair_is_what_the_size_is_counted_in() {
        assert_eq!(coin_of("BTCUSDT"), "BTC");
        assert_eq!(coin_of("1000PEPEUSDT"), "1000PEPE");
    }

    // MARK: The levels

    #[test]
    fn a_chart_draws_the_orders_of_its_own_market_and_the_positions_of_both() {
        // The same symbol is two markets at Bybit: a spot order and a perpetual's rule the same
        // pair, and a chart that shows the spot market must not draw the perpetuals' limits.
        let spot = r#"{"retCode":0,"result":{"category":"spot","list":[
            {"symbol":"BTCUSDT","orderId":"111","side":"Buy","orderType":"Limit",
             "orderStatus":"New","price":"55000","qty":"0.01"}
        ]}}"#;
        let perpetuals = r#"{"retCode":0,"result":{"category":"linear","list":[
            {"symbol":"BTCUSDT","orderId":"222","side":"Buy","orderType":"Limit",
             "orderStatus":"New","price":"54000","qty":"0.02"}
        ]}}"#;
        let mut account = snapshot(fixtures::POSITIONS, perpetuals);
        account
            .orders
            .extend(parse_orders(spot).expect("spot orders"));

        // Both markets are drawn, cheapest first, and each limit says which market it works in.
        let limits: Vec<(f64, Option<OrderCategory>)> =
            levels(&account, DataSource::Bybit, "BTCUSDT")
                .into_iter()
                .filter(|level| level.kind == LevelKind::Limit)
                .map(|level| (level.price, level.market))
                .collect();
        assert_eq!(
            limits,
            [
                (54_000.0, Some(OrderCategory::Linear)),
                (55_000.0, Some(OrderCategory::Spot)),
            ]
        );
        // A position lives in the perpetuals alone and is drawn whatever the chart shows.
        let kinds: Vec<LevelKind> = levels(&account, DataSource::Bybit, "BTCUSDT")
            .into_iter()
            .map(|level| level.kind)
            .collect();
        assert!(kinds.contains(&LevelKind::Entry), "{kinds:?}");
    }

    #[test]
    fn a_position_gives_its_entry_its_liquidation_and_its_attached_stop_and_target() {
        let positions = r#"{"retCode":0,"result":{"list":[
            {"symbol":"BTCUSDT","side":"Buy","size":"0.5","avgPrice":"60000","markPrice":"61000",
             "unrealisedPnl":"500.25","liqPrice":"55000","stopLoss":"58000","takeProfit":"62000"}
        ]}}"#;
        let levels = levels(
            &snapshot(positions, fixtures::NO_ORDERS),
            DataSource::Binance,
            "BTCUSDT",
        );
        let found: Vec<(LevelKind, f64)> = levels.iter().map(|l| (l.kind, l.price)).collect();
        assert_eq!(
            found,
            [
                (LevelKind::Liquidation, 55_000.0),
                (LevelKind::StopLoss, 58_000.0),
                (LevelKind::Entry, 60_000.0),
                (LevelKind::TakeProfit, 62_000.0),
            ]
        );
        let entry = levels
            .iter()
            .find(|level| level.kind == LevelKind::Entry)
            .expect("an entry");
        assert_eq!(entry.pnl, Some(500.25));
        assert_eq!(entry.side, LevelSide::Buy);
        assert_eq!(entry.coin, "BTC");
        // Only the entry carries a P&L.
        assert!(
            levels
                .iter()
                .filter(|level| level.kind != LevelKind::Entry)
                .all(|level| level.pnl.is_none())
        );
    }

    #[test]
    fn only_the_two_stops_of_the_position_are_lines_a_person_can_move() {
        // The position's own stop and target: the two numbers the exchange keeps on it. The order
        // beside them carries the same take profit, and the two are one line, the position's.
        let positions = r#"{"retCode":0,"result":{"list":[
            {"symbol":"BTCUSDT","side":"Buy","size":"0.5","avgPrice":"60000","markPrice":"61000",
             "unrealisedPnl":"500.25","liqPrice":"55000","stopLoss":"58000","takeProfit":"62000"}
        ]}}"#;
        let btc = levels(
            &snapshot(positions, fixtures::ORDERS),
            DataSource::Binance,
            "BTCUSDT",
        );
        let movable: Vec<(f64, Stop)> = btc
            .iter()
            .filter_map(|level| Stop::of(level).map(|stop| (level.price, stop)))
            .collect();
        assert_eq!(
            movable,
            [(58_000.0, Stop::StopLoss), (62_000.0, Stop::TakeProfit)]
        );
        // What is read and never moved: where the position was opened, where it dies, and an
        // order that rests on its own.
        for kind in [LevelKind::Entry, LevelKind::Liquidation, LevelKind::Limit] {
            let level = btc
                .iter()
                .find(|level| level.kind == kind)
                .unwrap_or_else(|| panic!("{kind:?} is on the chart: {btc:?}"));
            assert_eq!(
                Stop::of(level),
                None,
                "{kind:?} is not the person's to move"
            );
        }
    }

    #[test]
    fn an_orders_own_protection_is_not_the_positions_to_move() {
        // A resting order carries its own take profit and stop loss: both are drawn, and neither
        // is the position's, so a drag cannot reach them.
        let orders = r#"{"retCode":0,"result":{"category":"linear","list":[
            {"symbol":"BTCUSDT","orderId":"9","side":"Buy","orderType":"Limit","orderStatus":"New",
             "qty":"0.2","price":"59000","takeProfit":"62000","stopLoss":"57000"}
        ]}}"#;
        let btc = levels(
            &snapshot(fixtures::NO_POSITIONS, orders),
            DataSource::Binance,
            "BTCUSDT",
        );
        assert!(
            btc.iter()
                .any(|level| level.kind == LevelKind::TakeProfit && level.market.is_some()),
            "{btc:?}"
        );
        assert!(btc.iter().all(|level| Stop::of(level).is_none()), "{btc:?}");
    }

    #[test]
    fn a_dropped_stop_takes_its_place_among_the_levels() {
        let positions = r#"{"retCode":0,"result":{"list":[
            {"symbol":"BTCUSDT","side":"Buy","size":"0.5","avgPrice":"60000","markPrice":"61000",
             "unrealisedPnl":"500.25","liqPrice":"55000","stopLoss":"58000","takeProfit":"62000"}
        ]}}"#;
        let mut btc = levels(
            &snapshot(positions, fixtures::NO_ORDERS),
            DataSource::Binance,
            "BTCUSDT",
        );
        move_stop(&mut btc, Stop::StopLoss, 59_400.0);
        let found: Vec<(LevelKind, f64)> = btc.iter().map(|l| (l.kind, l.price)).collect();
        // Above the liquidation, under the entry: the order a chart reads them in is kept.
        assert_eq!(
            found,
            [
                (LevelKind::Liquidation, 55_000.0),
                (LevelKind::StopLoss, 59_400.0),
                (LevelKind::Entry, 60_000.0),
                (LevelKind::TakeProfit, 62_000.0),
            ]
        );
        // A market that carries no such stop is left exactly as it was.
        move_stop(&mut btc, Stop::TakeProfit, 63_000.0);
        assert_eq!(
            btc.iter()
                .find(|level| level.kind == LevelKind::TakeProfit)
                .map(|level| level.price),
            Some(63_000.0)
        );
        // And there is no line to move where the position carries no other stop.
        let no_stop = r#"{"retCode":0,"result":{"list":[
            {"symbol":"BTCUSDT","side":"Buy","size":"0.5","avgPrice":"60000","liqPrice":"55000"}
        ]}}"#;
        let mut bare = levels(
            &snapshot(no_stop, fixtures::NO_ORDERS),
            DataSource::Binance,
            "BTCUSDT",
        );
        let untouched = bare.clone();
        move_stop(&mut bare, Stop::StopLoss, 59_000.0);
        assert_eq!(bare, untouched);
    }

    #[test]
    fn a_market_the_account_holds_nothing_on_draws_nothing() {
        // The fixtures hold a position and an order on BTCUSDT, and one untriggered ETHUSDT order
        // whose position is closed.
        let account = snapshot(fixtures::POSITIONS, fixtures::ORDERS);
        assert!(levels(&account, DataSource::Binance, "SOLUSDT").is_empty());
        assert!(levels(&account, DataSource::Alpaca, "AAPL").is_empty());
        assert!(levels(&account, DataSource::Binance, "BTCUSDT").len() > 1);
        // An order alone is still a level: the closed position behind it is not.
        let eth: Vec<(LevelKind, f64)> = levels(&account, DataSource::Binance, "ETHUSDT")
            .iter()
            .map(|level| (level.kind, level.price))
            .collect();
        assert_eq!(eth, [(LevelKind::Trigger, 2_900.0)]);
    }

    #[test]
    fn a_closed_position_is_no_level() {
        // The fixture's ETH position has size 0.
        let closed = r#"{"retCode":0,"result":{"list":[
            {"symbol":"ETHUSDT","side":"Sell","size":"0","avgPrice":"3000","liqPrice":"3500",
             "stopLoss":"3600","takeProfit":"2000"}
        ]}}"#;
        assert!(
            levels(
                &snapshot(closed, fixtures::NO_ORDERS),
                DataSource::Binance,
                "ETHUSDT"
            )
            .is_empty()
        );
    }

    #[test]
    fn an_order_is_drawn_by_its_own_kind_and_side() {
        let account = snapshot(fixtures::POSITIONS, fixtures::ORDERS);
        let btc = levels(&account, DataSource::Binance, "BTCUSDT");
        let limit = btc
            .iter()
            .find(|level| level.kind == LevelKind::Limit)
            .expect("the resting limit");
        assert_eq!(limit.price, 59_000.0);
        assert_eq!(limit.qty, 0.2);
        assert_eq!(limit.side, LevelSide::Buy);
        assert_eq!(limit.coin, "BTC");
        // The order's own take profit is a level too.
        assert!(
            btc.iter()
                .any(|level| level.kind == LevelKind::TakeProfit && level.price == 62_000.0)
        );
        // The first fixture's order carries a buy-sized limit; the ETH one is another market.
        assert!(btc.iter().all(|level| level.price != 2_900.0));
    }

    #[test]
    fn a_conditional_order_is_a_target_above_the_entry_and_a_stop_below_it() {
        let positions = r#"{"retCode":0,"result":{"list":[
            {"symbol":"BTCUSDT","side":"Buy","size":"1","avgPrice":"60000","liqPrice":"0"}
        ]}}"#;
        let orders = r#"{"retCode":0,"result":{"category":"linear","list":[
            {"symbol":"BTCUSDT","orderId":"1","side":"Sell","orderType":"Market",
             "orderStatus":"Untriggered","qty":"1","price":"","triggerPrice":"58000","reduceOnly":true},
            {"symbol":"BTCUSDT","orderId":"2","side":"Sell","orderType":"Market",
             "orderStatus":"Untriggered","qty":"1","price":"","triggerPrice":"62000","reduceOnly":true}
        ]}}"#;
        let account = snapshot(positions, orders);
        let found: Vec<(LevelKind, f64)> = levels(&account, DataSource::Binance, "BTCUSDT")
            .iter()
            .map(|level| (level.kind, level.price))
            .collect();
        assert_eq!(
            found,
            [
                (LevelKind::StopLoss, 58_000.0),
                (LevelKind::Entry, 60_000.0),
                (LevelKind::TakeProfit, 62_000.0),
            ]
        );

        // A short is protected above and takes profit below: the buy that closes it is on the side
        // it is closed from.
        let short = r#"{"retCode":0,"result":{"list":[
            {"symbol":"BTCUSDT","side":"Sell","size":"1","avgPrice":"60000","liqPrice":"0"}
        ]}}"#;
        let closing = r#"{"retCode":0,"result":{"category":"linear","list":[
            {"symbol":"BTCUSDT","orderId":"1","side":"Buy","orderType":"Market",
             "orderStatus":"Untriggered","qty":"1","price":"","triggerPrice":"58000","reduceOnly":true},
            {"symbol":"BTCUSDT","orderId":"2","side":"Buy","orderType":"Market",
             "orderStatus":"Untriggered","qty":"1","price":"","triggerPrice":"62000","reduceOnly":true}
        ]}}"#;
        let found: Vec<(LevelKind, f64)> =
            levels(&snapshot(short, closing), DataSource::Binance, "BTCUSDT")
                .iter()
                .map(|level| (level.kind, level.price))
                .collect();
        assert_eq!(
            found,
            [
                (LevelKind::TakeProfit, 58_000.0),
                (LevelKind::Entry, 60_000.0),
                (LevelKind::StopLoss, 62_000.0),
            ]
        );
    }

    #[test]
    fn a_conditional_order_with_no_position_is_no_stop_loss_yet() {
        // Nothing is open, so a trigger is an entry stop: neither protecting nor taking profit.
        let orders = r#"{"retCode":0,"result":{"category":"linear","list":[
            {"symbol":"BTCUSDT","orderId":"3","side":"Buy","orderType":"Market",
             "orderStatus":"Untriggered","qty":"1","triggerPrice":"59000"}
        ]}}"#;
        let found: Vec<(LevelKind, f64)> = levels(
            &snapshot(fixtures::NO_POSITIONS, orders),
            DataSource::Binance,
            "BTCUSDT",
        )
        .iter()
        .map(|level| (level.kind, level.price))
        .collect();
        assert_eq!(found, [(LevelKind::Trigger, 59_000.0)]);
    }

    #[test]
    fn one_stop_named_twice_is_one_level() {
        // The position's stop and the order's are the same stop; the entry is named by no order.
        let orders = r#"{"retCode":0,"result":{"category":"linear","list":[
            {"symbol":"BTCUSDT","orderId":"4","side":"Sell","orderType":"Market",
             "orderStatus":"Untriggered","qty":"1","triggerPrice":"58000","stopLoss":"58000"}
        ]}}"#;
        let account = snapshot(fixtures::POSITIONS, orders);
        let stops = levels(&account, DataSource::Binance, "BTCUSDT")
            .into_iter()
            .filter(|level| level.kind == LevelKind::StopLoss)
            .count();
        assert_eq!(stops, 1);
    }

    #[test]
    fn a_trailing_exit_is_not_drawn_as_a_second_stop() {
        // A short: the fixed stop sits above the entry, and the exchange's trailing order carries
        // the level the trailing stop would sit at once it starts. That order is not a second
        // fixed stop; the trailing by distance is the one dynamic line the chart draws.
        let positions = r#"{"retCode":0,"result":{"list":[
            {"symbol":"TWTUSDT","side":"Sell","size":"2148.9","avgPrice":"0.2333",
             "markPrice":"0.2331","stopLoss":"0.238","trailingStop":"0.0093",
             "unrealisedPnl":"0.43"}
        ]}}"#;
        let orders = r#"{"retCode":0,"result":{"category":"linear","list":[
            {"symbol":"TWTUSDT","orderId":"sl","side":"Buy","orderType":"Market",
             "orderStatus":"Untriggered","qty":"2148.9","triggerPrice":"0.238",
             "stopOrderType":"StopLoss","reduceOnly":true},
            {"symbol":"TWTUSDT","orderId":"trail","side":"Buy","orderType":"Market",
             "orderStatus":"Untriggered","qty":"2148.9","triggerPrice":"0.2356",
             "stopOrderType":"TrailingProfit","reduceOnly":true}
        ]}}"#;
        let account = snapshot(positions, orders);
        let levels = levels(&account, DataSource::Bybit, "TWTUSDT");
        let found: Vec<(LevelKind, f64)> = levels
            .iter()
            .filter(|level| {
                matches!(
                    level.kind,
                    LevelKind::StopLoss | LevelKind::TakeProfit | LevelKind::Trigger
                )
            })
            .map(|level| (level.kind, level.price))
            .collect();
        assert_eq!(found, [(LevelKind::StopLoss, 0.238)]);
        let trailing: Vec<(LevelSide, f64)> = levels
            .iter()
            .filter(|level| level.kind == LevelKind::TrailingStop)
            .map(|level| (level.side, level.price))
            .collect();
        assert_eq!(trailing, [(LevelSide::Sell, 0.2424)]);
        assert!(
            Stop::of(
                levels
                    .iter()
                    .find(|level| level.kind == LevelKind::TrailingStop)
                    .expect("trailing")
            )
            .is_none()
        );
    }

    #[test]
    fn a_trailing_stop_is_drawn_a_distance_behind_the_mark_on_the_position_s_side() {
        let positions = r#"{"retCode":0,"result":{"list":[
            {"symbol":"BTCUSDT","side":"Buy","size":"1","avgPrice":"60000","markPrice":"62000",
             "trailingStop":"1500"}
        ]}}"#;
        let account = snapshot(positions, fixtures::NO_ORDERS);
        let found: Vec<(LevelKind, LevelSide, f64)> =
            levels(&account, DataSource::Bybit, "BTCUSDT")
                .into_iter()
                .filter(|level| level.kind == LevelKind::TrailingStop)
                .map(|level| (level.kind, level.side, level.price))
                .collect();
        assert_eq!(found, [(LevelKind::TrailingStop, LevelSide::Buy, 60_500.0)]);

        // A position with no trailing distance draws no trailing line, and neither does a mark
        // that would put the stop at or below zero.
        let positions = r#"{"retCode":0,"result":{"list":[
            {"symbol":"BTCUSDT","side":"Buy","size":"1","avgPrice":"60000","markPrice":"62000"},
            {"symbol":"ETHUSDT","side":"Buy","size":"1","avgPrice":"3000","markPrice":"50",
             "trailingStop":"60"}
        ]}}"#;
        let account = snapshot(positions, fixtures::NO_ORDERS);
        assert!(
            levels(&account, DataSource::Bybit, "BTCUSDT")
                .iter()
                .all(|level| level.kind != LevelKind::TrailingStop)
        );
        assert!(
            levels(&account, DataSource::Bybit, "ETHUSDT")
                .iter()
                .all(|level| level.kind != LevelKind::TrailingStop)
        );
    }

    #[test]
    fn a_hedged_market_draws_both_positions() {
        let positions = r#"{"retCode":0,"result":{"list":[
            {"symbol":"BTCUSDT","side":"Buy","size":"1","avgPrice":"60000","unrealisedPnl":"10"},
            {"symbol":"BTCUSDT","side":"Sell","size":"2","avgPrice":"61000","unrealisedPnl":"-20"}
        ]}}"#;
        let levels = levels(
            &snapshot(positions, fixtures::NO_ORDERS),
            DataSource::Binance,
            "BTCUSDT",
        );
        let entries: Vec<(LevelSide, f64, Option<f64>)> = levels
            .iter()
            .filter(|level| level.kind == LevelKind::Entry)
            .map(|level| (level.side, level.price, level.pnl))
            .collect();
        assert_eq!(
            entries,
            [
                (LevelSide::Buy, 60_000.0, Some(10.0)),
                (LevelSide::Sell, 61_000.0, Some(-20.0)),
            ]
        );
    }
}
