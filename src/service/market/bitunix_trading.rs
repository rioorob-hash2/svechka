//! Bitunix, written from this app: orders, cancellations, in-place modification, leverage and the
//! position's take profit and stop loss on USDT-M perpetuals.
//!
//! Every request is a signed POST through [`BitunixAccount::post`], with the compact JSON body the
//! signature covers. Before a write goes out the order's numbers are checked and the account's
//! position mode is read: Svechka trades Bitunix in one-way mode only, where a reduce-only market
//! order on the opposite side closes the position. Hedge mode is refused with an explanation rather
//! than guessed at.
//!
//! Bitunix has no documented endpoint that describes an API key's permissions, so the key check is
//! the read the account page already makes; an insufficient permission comes back from Bitunix as
//! `code: 403` ("This API key does not support this operation"). No withdrawal, transfer or deposit
//! request exists in this module or anywhere else in Svechka.

use crate::i18n::tr;
use crate::service::keychain::exchange_keys;
use crate::service::market::bitunix_account::BitunixAccount;
use crate::service::market::bybit_trading::{Kind, OrderAck, TradeRequest, TradingStop};
use crate::service::market::exchange_trading::VenueTrader;
use crate::service::market::venue_account::{AccountError, Network, Side, Venue};
use serde_json::{Map, Value, json};
use std::sync::atomic::{AtomicU64, Ordering};

const PLACE_PATH: &str = "/api/v1/futures/trade/place_order";
const CANCEL_PATH: &str = "/api/v1/futures/trade/cancel_orders";
const AMEND_PATH: &str = "/api/v1/futures/trade/modify_order";
const LEVERAGE_PATH: &str = "/api/v1/futures/account/change_leverage";
const TPSL_POSITION_PLACE_PATH: &str = "/api/v1/futures/tpsl/position/place_order";
const TPSL_POSITION_MODIFY_PATH: &str = "/api/v1/futures/tpsl/position/modify_order";
const MARGIN_COIN: &str = "USDT";
const TRIGGER_TYPE: &str = "LAST_PRICE";

/// A number as the exchange reads it: shortest text, never in exponent form.
fn decimal(value: f64) -> String {
    let text = format!("{value}");
    if text.contains(['e', 'E']) {
        format!("{value:.12}")
    } else {
        text
    }
}

fn text_field(value: &Value, name: &str) -> String {
    value
        .get(name)
        .and_then(|field| match field {
            Value::String(text) => Some(text.clone()),
            Value::Null => None,
            other => Some(other.to_string()),
        })
        .unwrap_or_default()
}

fn failure_of(data: &Value) -> Option<(i64, String)> {
    let failure = data
        .get("failureList")
        .and_then(Value::as_array)
        .and_then(|list| list.first())?;
    let code = match failure.get("errorCode") {
        Some(Value::Number(number)) => number.as_i64().unwrap_or(0),
        Some(Value::String(text)) => text.trim().parse::<i64>().unwrap_or(0),
        _ => 0,
    };
    let message = text_field(failure, "errorMsg");
    Some((
        code,
        if message.is_empty() {
            "the order was refused".to_owned()
        } else {
            message
        },
    ))
}

// MARK: Pure request builders

/// The order's checks that need no network: the shared field rules plus what Bitunix does not
/// accept from Svechka.
pub fn check_request(request: &TradeRequest) -> Result<(), AccountError> {
    request.validate_fields()?;
    if request.trigger_price > 0.0 {
        return Err(AccountError::Refused(
            tr!(
                "Bitunix does not accept trigger orders through Svechka. Use the position's stop loss and take profit instead."
            )
            .to_owned(),
        ));
    }
    Ok(())
}

/// The `place_order` JSON body, compact and exactly as signed, for an entry. A reducing order
/// also carries the exchange id of the position it closes, so it goes through
/// [`place_body_for_position`].
pub fn place_body(request: &TradeRequest) -> Result<String, AccountError> {
    place_body_for_position(request, None)
}

/// The `place_order` JSON body for `request`, with `position_id` naming the open position a
/// reducing order closes.
///
/// Bitunix marks every order with `tradeSide`: `OPEN` for an entry, `CLOSE` for an order that
/// reduces a position. A reducing order also carries the exchange id of the position it closes.
/// The execution side stays [`TradeRequest::side`] (`SELL` closes a long, `BUY` closes a short):
/// a long's take-profit limit is a sell above the market, which a buy limit cannot express.
/// Without `tradeSide` the exchange refuses the order with `code: 1`.
pub fn place_body_for_position(
    request: &TradeRequest,
    position_id: Option<&str>,
) -> Result<String, AccountError> {
    check_request(request)?;
    let position_id = position_id.map(str::trim).filter(|id| !id.is_empty());
    let side = if request.side.is_long() { "BUY" } else { "SELL" };
    let mut object = Map::new();
    object.insert("symbol".to_owned(), json!(request.symbol.trim()));
    object.insert("side".to_owned(), json!(side));
    object.insert(
        "orderType".to_owned(),
        json!(match request.kind {
            Kind::Market => "MARKET",
            Kind::Limit => "LIMIT",
        }),
    );
    object.insert("qty".to_owned(), json!(decimal(request.qty)));
    object.insert(
        "tradeSide".to_owned(),
        json!(if request.reduce_only { "CLOSE" } else { "OPEN" }),
    );
    object.insert("reduceOnly".to_owned(), json!(request.reduce_only));
    if request.reduce_only {
        let Some(position_id) = position_id else {
            return Err(AccountError::Refused(
                tr!("No open position on this market.").to_owned(),
            ));
        };
        object.insert("positionId".to_owned(), json!(position_id));
    }
    if !request.client_id.trim().is_empty() {
        object.insert("clientId".to_owned(), json!(request.client_id.trim()));
    }
    if request.kind == Kind::Limit {
        object.insert("price".to_owned(), json!(decimal(request.price)));
        object.insert(
            "effect".to_owned(),
            json!(if request.post_only {
                "POST_ONLY"
            } else {
                "GTC"
            }),
        );
    }
    if request.take_profit > 0.0 {
        object.insert("tpPrice".to_owned(), json!(decimal(request.take_profit)));
        object.insert("tpStopType".to_owned(), json!(TRIGGER_TYPE));
        object.insert("tpOrderType".to_owned(), json!("MARKET"));
    }
    if request.stop_loss > 0.0 {
        object.insert("slPrice".to_owned(), json!(decimal(request.stop_loss)));
        object.insert("slStopType".to_owned(), json!(TRIGGER_TYPE));
        object.insert("slOrderType".to_owned(), json!("MARKET"));
    }
    Ok(Value::Object(object).to_string())
}

/// The position TP/SL request for `stop` against a position that currently has
/// (`current_tp`, `current_sl`): the path (place or modify) and the compact body.
///
/// Bitunix has no documented trailing stop and no documented way to clear one level of a position's
/// TP/SL order, so both are refused instead of sent as a guess.
pub fn stop_plan(
    stop: &TradingStop,
    position_id: &str,
    current_tp: f64,
    current_sl: f64,
) -> Result<(&'static str, String), AccountError> {
    stop.validate_fields()?;
    if !(stop.trailing_stop.is_finite() && stop.trailing_stop >= 0.0)
        || !(stop.active_price.is_finite() && stop.active_price >= 0.0)
    {
        return Err(AccountError::Refused(
            tr!("A trailing stop's distance and price cannot be negative.").to_owned(),
        ));
    }
    if stop.trailing_stop > 0.0 || stop.active_price > 0.0 {
        return Err(AccountError::Refused(
            tr!(
                "Bitunix does not support trailing stops through Svechka yet. Move the stop loss or take profit by price instead."
            )
            .to_owned(),
        ));
    }
    if position_id.trim().is_empty() {
        return Err(AccountError::Data("expected the position id".to_owned()));
    }
    // Bitunix documents no way to clear one level of the position's TP/SL order, so a zero in the
    // request means "leave that level as it is": the existing price goes back in its place. A
    // request that names neither level was already refused by `validate_fields`.
    let take_profit = if stop.take_profit > 0.0 {
        stop.take_profit
    } else {
        current_tp
    };
    let stop_loss = if stop.stop_loss > 0.0 {
        stop.stop_loss
    } else {
        current_sl
    };
    let existing = current_tp > 0.0 || current_sl > 0.0;
    let mut object = Map::new();
    object.insert("symbol".to_owned(), json!(stop.symbol.trim()));
    object.insert("positionId".to_owned(), json!(position_id.trim()));
    if take_profit > 0.0 {
        object.insert("tpPrice".to_owned(), json!(decimal(take_profit)));
        object.insert("tpStopType".to_owned(), json!(TRIGGER_TYPE));
    }
    if stop_loss > 0.0 {
        object.insert("slPrice".to_owned(), json!(decimal(stop_loss)));
        object.insert("slStopType".to_owned(), json!(TRIGGER_TYPE));
    }
    let path = if existing {
        TPSL_POSITION_MODIFY_PATH
    } else {
        TPSL_POSITION_PLACE_PATH
    };
    Ok((path, Value::Object(object).to_string()))
}

pub fn cancel_body(symbol: &str, order_id: &str) -> String {
    json!({
        "symbol": symbol.trim(),
        "orderList": [{"orderId": order_id.trim()}],
    })
    .to_string()
}

pub fn amend_body(symbol: &str, order_id: &str, qty: f64, price: f64) -> String {
    json!({
        "orderId": order_id.trim(),
        "symbol": symbol.trim(),
        "qty": decimal(qty),
        "price": decimal(price),
    })
    .to_string()
}

pub fn leverage_body(symbol: &str, leverage: i64) -> String {
    json!({
        "marginCoin": MARGIN_COIN,
        "symbol": symbol.trim(),
        "leverage": leverage,
    })
    .to_string()
}

// MARK: Trader

/// The Bitunix key, for the writes the ticket, the chart and the account page make.
pub struct BitunixTrader {
    network: Network,
    api_key: String,
    api_secret: String,
}

impl BitunixTrader {
    pub fn new(
        network: Network,
        api_key: impl Into<String>,
        api_secret: impl Into<String>,
    ) -> Self {
        Self {
            network,
            api_key: api_key.into(),
            api_secret: api_secret.into(),
        }
    }

    pub fn from_saved(network: Network) -> Result<Self, AccountError> {
        if !Venue::Bitunix.has(network) {
            return Err(AccountError::Refused(
                tr!(
                    "{venue} has no account on this network.",
                    venue = Venue::Bitunix.label()
                )
                .to_owned(),
            ));
        }
        let credentials =
            exchange_keys::credentials(Venue::Bitunix, network).ok_or(AccountError::NoKeys)?;
        Ok(Self::new(
            network,
            credentials.api_key,
            credentials.api_secret,
        ))
    }

    pub fn account(&self) -> BitunixAccount {
        BitunixAccount::new(self.network, self.api_key.clone(), self.api_secret.clone())
    }

    fn ensure_one_way(&self) -> Result<(), AccountError> {
        let mode = self.account().position_mode()?;
        if mode.eq_ignore_ascii_case("HEDGE") {
            return Err(AccountError::Refused(
                tr!(
                    "Bitunix hedge mode is not supported by Svechka. Switch the account to one-way mode to trade from the terminal."
                )
                .to_owned(),
            ));
        }
        Ok(())
    }

    /// Whether the key and the order may go out, without sending anything.
    pub fn check(&self, request: &TradeRequest) -> Result<(), AccountError> {
        check_request(request)?;
        self.ensure_one_way()
    }

    pub fn place(&self, request: &TradeRequest) -> Result<OrderAck, AccountError> {
        self.check(request)?;
        let account = self.account();
        let position_id = if request.reduce_only {
            account.position_id(request.symbol.trim())?
        } else {
            None
        };
        let body = place_body_for_position(request, position_id.as_deref())?;
        let data = account.post(PLACE_PATH, &body)?;
        let order_id = text_field(&data, "orderId");
        if order_id.is_empty() {
            return Err(AccountError::Data(
                "Bitunix did not return an order id".to_owned(),
            ));
        }
        Ok(OrderAck {
            order_id,
            client_id: text_field(&data, "clientId"),
        })
    }

    pub fn cancel(&self, symbol: &str, order_id: &str) -> Result<(), AccountError> {
        if symbol.trim().is_empty() || order_id.trim().is_empty() {
            return Err(AccountError::Refused(
                tr!("That order cannot be cancelled: it has no market or no id.").to_owned(),
            ));
        }
        let data = self
            .account()
            .post(CANCEL_PATH, &cancel_body(symbol, order_id))?;
        if let Some((code, message)) = failure_of(&data) {
            return Err(AccountError::Rejected { code, message });
        }
        let succeeded = data
            .get("successList")
            .and_then(Value::as_array)
            .is_some_and(|list| !list.is_empty());
        if !succeeded {
            return Err(AccountError::Data(
                "Bitunix did not confirm the cancellation".to_owned(),
            ));
        }
        Ok(())
    }

    pub fn amend(
        &self,
        symbol: &str,
        order_id: &str,
        qty: f64,
        price: f64,
    ) -> Result<(), AccountError> {
        if symbol.trim().is_empty() || order_id.trim().is_empty() {
            return Err(AccountError::Refused(
                tr!("That order cannot be moved: it has no market or no id.").to_owned(),
            ));
        }
        if !(price.is_finite() && price > 0.0) {
            return Err(AccountError::Refused(
                tr!("The order's price is a number above zero.").to_owned(),
            ));
        }
        if !(qty.is_finite() && qty > 0.0) {
            return Err(AccountError::Refused(
                tr!("The order's size is a number above zero.").to_owned(),
            ));
        }
        let data = self
            .account()
            .post(AMEND_PATH, &amend_body(symbol, order_id, qty, price))?;
        if text_field(&data, "orderId").is_empty() {
            return Err(AccountError::Data(
                "Bitunix did not confirm the modification".to_owned(),
            ));
        }
        Ok(())
    }

    pub fn set_leverage(&self, symbol: &str, leverage: f64) -> Result<(), AccountError> {
        if symbol.trim().is_empty() {
            return Err(AccountError::Refused(
                tr!("Choose the market this order is for.").to_owned(),
            ));
        }
        if !(leverage.is_finite() && leverage >= 1.0 && leverage <= 200.0)
            || (leverage - leverage.round()).abs() > 1e-9
        {
            return Err(AccountError::Refused(
                tr!("The leverage is a whole number from 1 to 200.").to_owned(),
            ));
        }
        self.ensure_one_way()?;
        self.account().post(
            LEVERAGE_PATH,
            &leverage_body(symbol, leverage.round() as i64),
        )?;
        Ok(())
    }

    pub fn set_trading_stop(&self, stop: &TradingStop) -> Result<(), AccountError> {
        stop.validate_fields()?;
        if stop.trailing_stop > 0.0 || stop.active_price > 0.0 {
            // The pure planner states the refusal; there is no need to ask the account first.
            let (_, _) = stop_plan(stop, "unused", 0.0, 0.0)?;
        }
        self.ensure_one_way()?;
        let symbol = stop.symbol.trim();
        let Some((position_id, current_tp, current_sl)) =
            self.account().position_protection(symbol)?
        else {
            return Err(AccountError::Refused(
                tr!("No open position on this market.").to_owned(),
            ));
        };
        let (path, body) = stop_plan(stop, &position_id, current_tp, current_sl)?;
        let data = self.account().post(path, &body)?;
        if text_field(&data, "orderId").is_empty() {
            return Err(AccountError::Data(
                "Bitunix did not confirm the position's stops".to_owned(),
            ));
        }
        Ok(())
    }

    pub fn close_position(
        &self,
        symbol: &str,
        position_side: Side,
        qty: f64,
    ) -> Result<OrderAck, AccountError> {
        static CLOSE_STEP: AtomicU64 = AtomicU64::new(0);
        let step = CLOSE_STEP.fetch_add(1, Ordering::Relaxed);
        let request = TradeRequest {
            symbol: symbol.to_owned(),
            // `Side` is the order's own word: a long is held by a buy, so closing it sells.
            side: match position_side {
                Side::Buy => Side::Sell,
                Side::Sell => Side::Buy,
            },
            kind: Kind::Market,
            qty,
            price: 0.0,
            trigger_price: 0.0,
            take_profit: 0.0,
            stop_loss: 0.0,
            reduce_only: true,
            post_only: false,
            client_id: format!("svechka-close-{}-{step}", crate::clock::now_ms()),
        };
        self.place(&request)
    }
}

impl VenueTrader for BitunixTrader {
    fn venue(&self) -> Venue {
        Venue::Bitunix
    }

    fn check(&self, request: &TradeRequest) -> Result<(), AccountError> {
        BitunixTrader::check(self, request)
    }

    fn place(&self, request: &TradeRequest) -> Result<OrderAck, AccountError> {
        BitunixTrader::place(self, request)
    }

    fn cancel(&self, symbol: &str, order_id: &str) -> Result<(), AccountError> {
        BitunixTrader::cancel(self, symbol, order_id)
    }

    fn amend(
        &self,
        symbol: &str,
        order_id: &str,
        qty: f64,
        price: f64,
    ) -> Result<(), AccountError> {
        BitunixTrader::amend(self, symbol, order_id, qty, price)
    }

    fn set_leverage(&self, symbol: &str, leverage: f64) -> Result<(), AccountError> {
        BitunixTrader::set_leverage(self, symbol, leverage)
    }

    fn set_trading_stop(&self, stop: &TradingStop) -> Result<(), AccountError> {
        BitunixTrader::set_trading_stop(self, stop)
    }

    fn close_position(
        &self,
        symbol: &str,
        position_side: Side,
        qty: f64,
    ) -> Result<OrderAck, AccountError> {
        BitunixTrader::close_position(self, symbol, position_side, qty)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request() -> TradeRequest {
        TradeRequest {
            symbol: "BTCUSDT".to_owned(),
            side: Side::Buy,
            kind: Kind::Limit,
            qty: 0.001,
            price: 60000.0,
            trigger_price: 0.0,
            take_profit: 0.0,
            stop_loss: 0.0,
            reduce_only: false,
            post_only: false,
            client_id: "svechka-1".to_owned(),
        }
    }

    #[test]
    fn a_limit_order_is_the_documented_json_with_strings_for_numbers() {
        let mut order = request();
        order.post_only = true;
        order.take_profit = 61000.0;
        order.stop_loss = 59000.0;
        let body: Value = serde_json::from_str(&place_body(&order).expect("a body")).expect("json");
        assert_eq!(body["symbol"], "BTCUSDT");
        assert_eq!(body["side"], "BUY");
        assert_eq!(body["orderType"], "LIMIT");
        assert_eq!(body["qty"], "0.001");
        assert_eq!(body["tradeSide"], "OPEN");
        assert_eq!(body["reduceOnly"], false);
        assert_eq!(body["price"], "60000");
        assert_eq!(body["effect"], "POST_ONLY");
        assert_eq!(body["clientId"], "svechka-1");
        assert_eq!(body["tpPrice"], "61000");
        assert_eq!(body["tpStopType"], "LAST_PRICE");
        assert_eq!(body["tpOrderType"], "MARKET");
        assert_eq!(body["slPrice"], "59000");
        assert_eq!(body["slStopType"], "LAST_PRICE");
        assert_eq!(body["slOrderType"], "MARKET");
        assert!(body.get("positionId").is_none());
    }

    #[test]
    fn a_market_reduce_only_order_carries_the_close_mark_and_the_position_id() {
        let mut order = request();
        order.kind = Kind::Market;
        order.price = 0.0;
        order.side = Side::Sell;
        order.reduce_only = true;
        let body: Value = serde_json::from_str(
            &place_body_for_position(&order, Some(" 12345678 ")).expect("a body"),
        )
        .expect("json");
        assert_eq!(body["orderType"], "MARKET");
        assert_eq!(body["side"], "SELL");
        assert_eq!(body["tradeSide"], "CLOSE");
        assert_eq!(body["reduceOnly"], true);
        assert_eq!(body["positionId"], "12345678");
        assert!(body.get("price").is_none());
        assert!(body.get("effect").is_none());
        // Without the position id there is nothing to close: refused before the wire.
        assert!(matches!(
            place_body_for_position(&order, None),
            Err(AccountError::Refused(_))
        ));
    }

    #[test]
    fn a_limit_take_buys_back_a_short_with_its_close_mark() {
        let mut take = request();
        take.side = Side::Buy;
        take.reduce_only = true;
        take.price = 61000.0;
        let body: Value =
            serde_json::from_str(&place_body_for_position(&take, Some("42")).expect("a body"))
                .expect("json");
        assert_eq!(body["side"], "BUY");
        assert_eq!(body["tradeSide"], "CLOSE");
        assert_eq!(body["reduceOnly"], true);
        assert_eq!(body["positionId"], "42");
        assert_eq!(body["price"], "61000");
        assert_eq!(body["effect"], "GTC");
    }

    #[test]
    fn a_trigger_order_is_refused_before_anything_is_sent() {
        let mut order = request();
        order.trigger_price = 59000.0;
        let error = place_body(&order).expect_err("no trigger orders");
        assert!(matches!(error, AccountError::Refused(_)));
        assert!(error.to_string().contains("trigger orders"));
    }

    #[test]
    fn fields_are_still_checked_like_bybits() {
        let mut order = request();
        order.qty = 0.0;
        assert!(place_body(&order).is_err());
        let mut order = request();
        order.symbol.clear();
        assert!(place_body(&order).is_err());
        let mut order = request();
        order.post_only = true;
        order.kind = Kind::Market;
        assert!(place_body(&order).is_err());
    }

    #[test]
    fn cancel_and_amend_bodies_match_the_documented_shapes() {
        let cancel: Value = serde_json::from_str(&cancel_body(" BTCUSDT ", " 111 ")).expect("json");
        assert_eq!(
            cancel,
            json!({"symbol": "BTCUSDT", "orderList": [{"orderId": "111"}]})
        );
        let amend: Value =
            serde_json::from_str(&amend_body("BTCUSDT", "111", 0.5, 60000.5)).expect("json");
        assert_eq!(amend["orderId"], "111");
        assert_eq!(amend["symbol"], "BTCUSDT");
        assert_eq!(amend["qty"], "0.5");
        assert_eq!(amend["price"], "60000.5");
        let leverage: Value = serde_json::from_str(&leverage_body("BTCUSDT", 20)).expect("json");
        assert_eq!(
            leverage,
            json!({"marginCoin": "USDT", "symbol": "BTCUSDT", "leverage": 20})
        );
    }

    #[test]
    fn a_failed_cancel_list_is_the_exchanges_refusal() {
        let data = json!({"successList": [], "failureList": [{"orderId": "1", "errorCode": 10013, "errorMsg": "Order status error"}]});
        assert_eq!(
            failure_of(&data),
            Some((10013, "Order status error".to_owned()))
        );
        assert_eq!(
            failure_of(&json!({"successList": [{"orderId": "1"}]})),
            None
        );
    }

    fn stop() -> TradingStop {
        TradingStop {
            symbol: "BTCUSDT".to_owned(),
            take_profit: 61000.0,
            stop_loss: 59000.0,
            trailing_stop: 0.0,
            active_price: 0.0,
        }
    }

    #[test]
    fn a_position_without_protection_places_its_stops_with_last_price_triggers() {
        let (path, body) = stop_plan(&stop(), "12345678", 0.0, 0.0).expect("a plan");
        assert_eq!(path, TPSL_POSITION_PLACE_PATH);
        let body: Value = serde_json::from_str(&body).expect("json");
        assert_eq!(body["symbol"], "BTCUSDT");
        assert_eq!(body["positionId"], "12345678");
        assert_eq!(body["tpPrice"], "61000");
        assert_eq!(body["tpStopType"], "LAST_PRICE");
        assert_eq!(body["slPrice"], "59000");
        assert_eq!(body["slStopType"], "LAST_PRICE");
    }

    #[test]
    fn a_position_with_protection_is_modified_instead_of_placed_twice() {
        let mut moved = stop();
        moved.stop_loss = 59500.0;
        let (path, body) = stop_plan(&moved, "12345678", 61000.0, 59000.0).expect("a plan");
        assert_eq!(path, TPSL_POSITION_MODIFY_PATH);
        let body: Value = serde_json::from_str(&body).expect("json");
        assert_eq!(body["tpPrice"], "61000");
        assert_eq!(body["slPrice"], "59500");
    }

    #[test]
    fn trailing_is_refused_and_a_zero_level_keeps_the_existing_price() {
        let mut trailing = stop();
        trailing.trailing_stop = 500.0;
        let error = stop_plan(&trailing, "1", 0.0, 0.0).expect_err("no trailing stop");
        assert!(matches!(error, AccountError::Refused(_)));

        // Moving only the stop loss leaves the existing take profit in the request: a zero is not
        // a clear on Bitunix.
        let mut only_sl = stop();
        only_sl.take_profit = 0.0;
        only_sl.stop_loss = 59500.0;
        let (path, body) = stop_plan(&only_sl, "12345678", 61000.0, 59000.0).expect("a plan");
        assert_eq!(path, TPSL_POSITION_MODIFY_PATH);
        let body: Value = serde_json::from_str(&body).expect("json");
        assert_eq!(body["tpPrice"], "61000");
        assert_eq!(body["slPrice"], "59500");

        // Setting only the missing level is a place, with no zero sent for the other.
        let (path, body) = stop_plan(&only_sl, "1", 0.0, 0.0).expect("a plan");
        assert_eq!(path, TPSL_POSITION_PLACE_PATH);
        let body: Value = serde_json::from_str(&body).expect("json");
        assert!(body.get("tpPrice").is_none());
        assert_eq!(body["slPrice"], "59500");
    }

    #[test]
    fn a_stop_that_says_nothing_is_refused_like_on_bybit() {
        let empty = TradingStop {
            symbol: "BTCUSDT".to_owned(),
            take_profit: 0.0,
            stop_loss: 0.0,
            trailing_stop: 0.0,
            active_price: 0.0,
        };
        assert!(stop_plan(&empty, "1", 0.0, 0.0).is_err());
    }

}
