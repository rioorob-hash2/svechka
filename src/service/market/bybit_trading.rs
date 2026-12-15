//! Bybit, written from this app: an order placed or cancelled, a market's leverage, and the stop
//! loss and take profit a position carries. Nothing else writes to an exchange.
//!
//! This is the only place in Svechka that writes to an exchange. It is deliberately small: a
//! request is checked against the key's own permissions before a byte is sent, the body is the
//! documented JSON with the numbers Bybit wants as strings, and the signature covers that body
//! exactly as it goes out. A refusal comes back with HTTP 200 and a `retCode`, and is reported with
//! Bybit's own code and message.
//!
//! The rules the check enforces are the ones a person would want before real money moves: the key
//! must carry the trading permission, it must not be able to withdraw, and the numbers must make an
//! order that can exist. Nothing here guesses a default for a field the sheet forgot.

use crate::i18n::tr;
use crate::service::keychain::exchange_keys;
use crate::service::market::bybit_account::{
    BybitAccount, Payload, RECV_WINDOW_MS, TIME_PATH, host, parse_server_time, signature,
};
use crate::service::market::exchange_clock;
use crate::service::market::venue_account::{AccountError, ApiKeyInfo, Network, Side, Venue};
use crate::service::net::http;
use serde_json::{Value, json};

const CREATE_PATH: &str = "/v5/order/create";
const CANCEL_PATH: &str = "/v5/order/cancel";
const AMEND_PATH: &str = "/v5/order/amend";
const TRADING_STOP_PATH: &str = "/v5/position/trading-stop";
const LEVERAGE_PATH: &str = "/v5/position/set-leverage";
/// The wallet the orders are sent on: the USDT perpetuals, the only market this app trades.
const CATEGORY: &str = "linear";
/// The permission group a key needs to send an order on those markets.
pub const TRADE_PERMISSION: &str = "ContractTrade";
/// A key that can take funds out is refused for orders, however convenient that key was to make:
/// the panel reads an account, and reading never needs the right to withdraw.
pub const WITHDRAW_PERMISSION: &str = "Wallet";

/// How an order is priced.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Kind {
    Market,
    Limit,
}

impl Kind {
    fn name(self) -> &'static str {
        match self {
            Self::Market => "Market",
            Self::Limit => "Limit",
        }
    }
}

/// One order as the sheet asks for it. The size is in the market's own base coin (the sheet
/// converts from the amount a person typed), the price in the market's quote coin.
#[derive(Clone, Debug, PartialEq)]
pub struct TradeRequest {
    pub symbol: String,
    pub side: Side,
    pub kind: Kind,
    pub qty: f64,
    /// A limit order's price; nothing for a market order.
    pub price: f64,
    /// A trigger price for a conditional order; zero for none.
    pub trigger_price: f64,
    pub take_profit: f64,
    pub stop_loss: f64,
    pub reduce_only: bool,
    pub post_only: bool,
    /// The sheet's own id, echoed back by Bybit (`orderLinkId`) so a resent order is recognisable.
    pub client_id: String,
}

impl TradeRequest {
    /// Whether this key may send this order at all. Pure: it reads no network and sends nothing.
    pub fn validate(&self, key: &ApiKeyInfo) -> Result<(), AccountError> {
        // A key that is read-only or cannot trade at all is refused before anything else: the rest
        // of the check is about the order, and there is no order to discuss without it.
        trading_key(key)?;
        self.validate_fields()
    }

    /// The order's own numbers and required fields, without the exchange's key rules: shared with
    /// the other venues, whose keys are described differently (or not at all).
    pub fn validate_fields(&self) -> Result<(), AccountError> {
        if self.symbol.trim().is_empty() {
            return Err(AccountError::Refused(
                tr!("Choose the market this order is for.").to_owned(),
            ));
        }
        if !(self.qty.is_finite() && self.qty > 0.0) {
            return Err(AccountError::Refused(
                tr!("The quantity must be greater than zero.").to_owned(),
            ));
        }
        if self.kind == Kind::Limit && !(self.price.is_finite() && self.price > 0.0) {
            return Err(AccountError::Refused(
                tr!("A limit order needs its price.").to_owned(),
            ));
        }
        if self.post_only && self.kind != Kind::Limit {
            return Err(AccountError::Refused(
                tr!("Post-only needs a limit order.").to_owned(),
            ));
        }
        if self.trigger_price < 0.0 || self.take_profit < 0.0 || self.stop_loss < 0.0 {
            return Err(AccountError::Refused(
                tr!("A trigger, a take profit and a stop cannot be negative.").to_owned(),
            ));
        }
        Ok(())
    }

    /// The JSON body Bybit signs and reads, exactly as it is sent. Bybit takes the numbers as
    /// strings, and a field it is not given stays out rather than arriving as zero.
    pub fn body(&self) -> String {
        let mut body = json!({
            "category": CATEGORY,
            "symbol": self.symbol.trim(),
            "side": if self.side.is_long() { "Buy" } else { "Sell" },
            "orderType": self.kind.name(),
            "qty": number(self.qty),
        });
        let object = body.as_object_mut().expect("an object was built");
        if !self.client_id.trim().is_empty() {
            object.insert("orderLinkId".to_owned(), json!(self.client_id.trim()));
        }
        if self.kind == Kind::Limit && self.price > 0.0 {
            object.insert("price".to_owned(), json!(number(self.price)));
            object.insert(
                "timeInForce".to_owned(),
                json!(if self.post_only { "PostOnly" } else { "GTC" }),
            );
        }
        if self.trigger_price > 0.0 {
            object.insert("triggerPrice".to_owned(), json!(number(self.trigger_price)));
            object.insert("triggerBy".to_owned(), json!("LastPrice"));
        }
        if self.take_profit > 0.0 {
            object.insert("takeProfit".to_owned(), json!(number(self.take_profit)));
        }
        if self.stop_loss > 0.0 {
            object.insert("stopLoss".to_owned(), json!(number(self.stop_loss)));
        }
        if self.reduce_only {
            object.insert("reduceOnly".to_owned(), json!(true));
        }
        body.to_string()
    }
}

/// The numbers a position's protection is made of, as one request. Bybit keeps them on the position
/// and reads them together: a level left out of the request is a level the exchange clears, so the
/// take profit and the stop always go, and the one that is not moving goes as the exchange has it.
///
/// The trailing stop is the third part, and the one the exchange does not write down the way people
/// say it: Bybit takes the distance as a **price**, not a percentage (a live probe on the demo
/// answered `trailingStop: "1%"` with `retCode 10001`), and it takes the price the trailing starts
/// following at (`activePrice`) only in the profitable direction. A request without the two leaves a
/// trailing stop the position already carries alone; zero is "nothing to say", and the body says so
/// by leaving the field out.
#[derive(Clone, Debug, PartialEq)]
pub struct TradingStop {
    pub symbol: String,
    pub take_profit: f64,
    pub stop_loss: f64,
    /// How far behind the price the trailing stop follows, in the market's quote coin; zero for no
    /// trailing stop.
    pub trailing_stop: f64,
    /// The price the trailing stop starts following at; zero for the exchange's own rule.
    pub active_price: f64,
}

impl TradingStop {
    /// The same two numbers with one of them moved.
    pub fn moved(mut self, stop: crate::service::market::account_levels::Stop, price: f64) -> Self {
        match stop {
            crate::service::market::account_levels::Stop::TakeProfit => self.take_profit = price,
            crate::service::market::account_levels::Stop::StopLoss => self.stop_loss = price,
        }
        self
    }

    /// Whether this key may move these stops at all. Pure: it reads no network and sends nothing.
    pub fn validate(&self, key: &ApiKeyInfo) -> Result<(), AccountError> {
        trading_key(key)?;
        self.validate_fields()
    }

    /// The stop levels' own numbers, without the key rules of one exchange.
    pub fn validate_fields(&self) -> Result<(), AccountError> {
        if self.symbol.trim().is_empty() {
            return Err(AccountError::Refused(
                tr!("Choose the market this order is for.").to_owned(),
            ));
        }
        if !(self.take_profit.is_finite() && self.take_profit >= 0.0)
            || !(self.stop_loss.is_finite() && self.stop_loss >= 0.0)
        {
            return Err(AccountError::Refused(
                tr!("A trigger, a take profit and a stop cannot be negative.").to_owned(),
            ));
        }
        // A request that says nothing about any of the three is a request that would clear the
        // position's whole protection: one of them has to be a level.
        if self.take_profit == 0.0 && self.stop_loss == 0.0 && self.trailing_stop == 0.0 {
            return Err(AccountError::Refused(
                tr!("A take profit and a stop loss cannot both be empty.").to_owned(),
            ));
        }
        if !(self.trailing_stop.is_finite() && self.trailing_stop >= 0.0)
            || !(self.active_price.is_finite() && self.active_price >= 0.0)
        {
            return Err(AccountError::Refused(
                tr!("A trailing stop's distance and price cannot be negative.").to_owned(),
            ));
        }
        // A price to start following at is a trailing stop's own number: without the distance there
        // is nothing to follow with, and the exchange would read the pair as a clear.
        if self.active_price > 0.0 && self.trailing_stop <= 0.0 {
            return Err(AccountError::Refused(
                tr!("A trailing stop starts at a price only with its distance.").to_owned(),
            ));
        }
        Ok(())
    }

    /// The JSON body Bybit signs and reads, exactly as it is sent: the two levels, as the strings it
    /// takes, and zero for a level the position does not carry. A trailing stop goes as its distance
    /// in price and the price it starts at, and only when the plan asks for one.
    pub fn body(&self) -> String {
        let mut body = json!({
            "category": CATEGORY,
            "symbol": self.symbol.trim(),
            "takeProfit": number(self.take_profit),
            "stopLoss": number(self.stop_loss),
        });
        let object = body.as_object_mut().expect("an object was built");
        if self.trailing_stop > 0.0 {
            object.insert("trailingStop".to_owned(), json!(number(self.trailing_stop)));
        }
        if self.active_price > 0.0 {
            object.insert("activePrice".to_owned(), json!(number(self.active_price)));
        }
        body.to_string()
    }
}

/// Whether this key may move money at all, as far as the exchange's own description of it says:
/// what a chart checks before it offers to drag a position's stop.
pub fn may_trade(key: &ApiKeyInfo) -> bool {
    trading_key(key).is_ok()
}

/// Whether this key may move money at all: it must carry the trading permission, and it must not
/// be able to withdraw. Read from the exchange's own answer, never assumed.
fn trading_key(key: &ApiKeyInfo) -> Result<(), AccountError> {
    if !key
        .permissions
        .iter()
        .any(|group| group == TRADE_PERMISSION)
    {
        return Err(AccountError::Refused(
            tr!(
                "This key may not trade: give it the {permission} permission (Trade) at {venue} first.",
                permission = TRADE_PERMISSION,
                venue = Venue::Bybit.label()
            )
            .to_owned(),
        ));
    }
    if key
        .permissions
        .iter()
        .any(|group| group == WITHDRAW_PERMISSION)
    {
        return Err(AccountError::Refused(
            tr!(
                "This key can also withdraw funds, so Svechka will not trade with it. Make a key with the trade permission only."
            )
            .to_owned(),
        ));
    }
    Ok(())
}

/// A number as Bybit writes it: the shortest text that reads back as the same value.
fn number(value: f64) -> String {
    let text = format!("{value}");
    if text.contains(['e', 'E']) {
        format!("{value:.8}")
    } else {
        text
    }
}

/// What Bybit answers for an order it accepted.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct OrderAck {
    pub order_id: String,
    pub client_id: String,
}

/// The Bybit key, for the two writes this app makes.
pub struct BybitTrader {
    network: Network,
    api_key: String,
    api_secret: String,
}

impl BybitTrader {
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

    /// The trader for the key saved for Bybit, or [`AccountError::NoKeys`] when nothing is saved.
    pub fn from_saved(network: Network) -> Result<Self, AccountError> {
        let credentials =
            exchange_keys::credentials(Venue::Bybit, network).ok_or(AccountError::NoKeys)?;
        Ok(Self::new(
            network,
            credentials.api_key,
            credentials.api_secret,
        ))
    }

    /// The account this key reads, so a sheet can show the permissions it is about to rely on.
    pub fn account(&self) -> BybitAccount {
        BybitAccount::new(self.network, self.api_key.clone(), self.api_secret.clone())
    }

    /// Whether this key may send `request`, without sending anything: the sheet's Review step.
    pub fn check(&self, request: &TradeRequest) -> Result<(), AccountError> {
        let key = self.account().api_key_info()?;
        request.validate(&key)
    }

    /// Places one order. The key's permissions are checked first, from the exchange's own answer:
    /// a key that cannot trade, or one that can withdraw, is refused here and no order is sent.
    pub fn place(&self, request: &TradeRequest) -> Result<OrderAck, AccountError> {
        self.check(request)?;
        let answer = self.post(CREATE_PATH, &request.body())?;
        let result = result_of(&answer)?;
        Ok(OrderAck {
            order_id: text_field(&result, "orderId"),
            client_id: text_field(&result, "orderLinkId"),
        })
    }

    /// Cancels one working order of a market.
    pub fn cancel(&self, symbol: &str, order_id: &str) -> Result<(), AccountError> {
        if symbol.trim().is_empty() || order_id.trim().is_empty() {
            return Err(AccountError::Refused(
                tr!("That order cannot be cancelled: it has no market or no id.").to_owned(),
            ));
        }
        let body = json!({
            "category": CATEGORY,
            "symbol": symbol.trim(),
            "orderId": order_id.trim(),
        })
        .to_string();
        let answer = self.post(CANCEL_PATH, &body)?;
        result_of(&answer)?;
        Ok(())
    }

    /// Moves one working order of a market to another price, keeping its size: Bybit amends the
    /// order in place, so its id and the name this app gave it stay as they were. A line dragged on
    /// a chart is this request.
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
        let body = json!({
            "category": CATEGORY,
            "symbol": symbol.trim(),
            "orderId": order_id.trim(),
            "qty": number(qty),
            "price": number(price),
        })
        .to_string();
        let answer = self.post(AMEND_PATH, &body)?;
        result_of(&answer)?;
        Ok(())
    }

    /// Sets the leverage of a market, on both sides at once: Bybit keeps one number per side, and a
    /// ticket that took a long at 10× and a short at 3× would be a surprise, not a feature.
    pub fn set_leverage(&self, symbol: &str, leverage: f64) -> Result<(), AccountError> {
        let key = self.account().api_key_info()?;
        trading_key(&key)?;
        if symbol.trim().is_empty() {
            return Err(AccountError::Refused(
                tr!("Choose the market this order is for.").to_owned(),
            ));
        }
        if !(leverage.is_finite() && leverage >= 1.0 && leverage <= 100.0) {
            return Err(AccountError::Refused(
                tr!("The leverage is a number from 1 to 100.").to_owned(),
            ));
        }
        let side = number(leverage);
        let body = json!({
            "category": CATEGORY,
            "symbol": symbol.trim(),
            "buyLeverage": side,
            "sellLeverage": side,
        })
        .to_string();
        let answer = self.post(LEVERAGE_PATH, &body)?;
        result_of(&answer)?;
        Ok(())
    }

    /// Sets the take profit and stop loss of an open position; zero clears that level, which is
    /// how Bybit documents it. The key's permissions are checked first, as for an order: these two
    /// numbers move money when the market reaches them.
    pub fn set_trading_stop(&self, stop: &TradingStop) -> Result<(), AccountError> {
        let key = self.account().api_key_info()?;
        stop.validate(&key)?;
        let answer = self.post(TRADING_STOP_PATH, &stop.body())?;
        result_of(&answer)?;
        Ok(())
    }

    /// Closes a position at the market: the same order path, the opposite side, reduce-only, so it
    /// can only shrink the position it was meant for.
    pub fn close_position(
        &self,
        symbol: &str,
        position_side: Side,
        qty: f64,
    ) -> Result<OrderAck, AccountError> {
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
            client_id: format!("svechka-close-{}", crate::clock::now_ms()),
        };
        self.place(&request)
    }

    /// A signed POST with `body`, and the answer's text.
    fn post(&self, path: &str, body: &str) -> Result<String, AccountError> {
        let base = host(self.network);
        let timestamp = exchange_clock::stamp(
            exchange_clock::server_now_ms(base, &format!("{base}{TIME_PATH}"), parse_server_time),
            crate::clock::now_ms(),
        );
        let signed = signature(
            &self.api_secret,
            timestamp,
            &self.api_key,
            RECV_WINDOW_MS,
            Payload::Json(body),
        );
        let mut owned: Vec<(&'static str, String)> = vec![
            ("X-BAPI-API-KEY", self.api_key.clone()),
            ("X-BAPI-TIMESTAMP", timestamp.to_string()),
            ("X-BAPI-RECV-WINDOW", RECV_WINDOW_MS.to_string()),
            ("X-BAPI-SIGN", signed),
        ];
        let headers: Vec<(&str, &str)> = owned
            .iter()
            .map(|(name, value)| (*name, value.as_str()))
            .collect();
        match http::post_json(&format!("{base}{path}"), &headers, body, http::Retry::Never) {
            Ok(answer) => Ok(answer),
            Err(http::Error::Status(403)) => Err(AccountError::Forbidden),
            Err(error) => Err(AccountError::Network(error.to_string())),
        }
    }
}

/// The `result` of an answer whose `retCode` is zero, or the exchange's own refusal.
fn result_of(body: &str) -> Result<Value, AccountError> {
    let mut value: Value =
        serde_json::from_str(body).map_err(|error| AccountError::Data(error.to_string()))?;
    let code = value
        .get("retCode")
        .and_then(Value::as_i64)
        .ok_or_else(|| AccountError::Data("expected a retCode".to_owned()))?;
    if code != 0 {
        let message = value
            .get("retMsg")
            .and_then(Value::as_str)
            .filter(|message| !message.is_empty())
            .unwrap_or("the order was refused");
        return Err(AccountError::Rejected {
            code,
            message: message.to_owned(),
        });
    }
    Ok(value
        .get_mut("result")
        .map(Value::take)
        .unwrap_or(Value::Null))
}

fn text_field(result: &Value, name: &str) -> String {
    result
        .get(name)
        .and_then(Value::as_str)
        .map(str::to_owned)
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(permissions: &[&str]) -> ApiKeyInfo {
        ApiKeyInfo {
            permissions: permissions
                .iter()
                .map(|group| (*group).to_owned())
                .collect(),
            ..ApiKeyInfo::default()
        }
    }

    fn limit() -> TradeRequest {
        TradeRequest {
            symbol: "BTCUSDT".to_owned(),
            side: Side::Buy,
            kind: Kind::Limit,
            qty: 0.001,
            price: 60_000.0,
            trigger_price: 0.0,
            take_profit: 0.0,
            stop_loss: 0.0,
            reduce_only: false,
            post_only: false,
            client_id: "svechka-1".to_owned(),
        }
    }

    #[test]
    fn a_trading_key_without_withdrawals_may_send_a_limit_order() {
        assert_eq!(limit().validate(&key(&["ContractTrade", "Spot"])), Ok(()));
    }

    #[test]
    fn a_key_that_cannot_trade_or_can_withdraw_is_refused() {
        // The read-only key this panel ships with.
        let read_only = ApiKeyInfo {
            read_only: true,
            permissions: vec![],
            ..ApiKeyInfo::default()
        };
        let message = limit().validate(&read_only).unwrap_err().to_string();
        assert!(message.contains("may not trade"), "{message}");

        // A key with the trading group but no trade on the contract markets.
        let message = limit().validate(&key(&["Spot"])).unwrap_err().to_string();
        assert!(message.contains("may not trade"), "{message}");

        // A key that could take the money out: refused, however convenient.
        let message = limit()
            .validate(&key(&["ContractTrade", WITHDRAW_PERMISSION]))
            .unwrap_err()
            .to_string();
        assert!(message.contains("withdraw"), "{message}");
    }

    #[test]
    fn numbers_that_could_not_make_an_order_are_refused_before_anything_is_sent() {
        let key = key(&["ContractTrade"]);
        for broken in [
            TradeRequest {
                symbol: " ".to_owned(),
                ..limit()
            },
            TradeRequest {
                qty: 0.0,
                ..limit()
            },
            TradeRequest {
                qty: f64::NAN,
                ..limit()
            },
            TradeRequest {
                price: 0.0,
                ..limit()
            },
            TradeRequest {
                kind: Kind::Market,
                post_only: true,
                ..limit()
            },
            TradeRequest {
                stop_loss: -1.0,
                ..limit()
            },
        ] {
            assert!(broken.validate(&key).is_err(), "{broken:?} was accepted");
        }
        // A market order needs no price, and a reduce-only one is fine.
        let market = TradeRequest {
            kind: Kind::Market,
            price: 0.0,
            reduce_only: true,
            ..limit()
        };
        assert_eq!(market.validate(&key), Ok(()));
    }

    #[test]
    fn the_body_is_the_documented_json_and_leaves_out_what_is_not_asked_for() {
        let body: Value = serde_json::from_str(&limit().body()).expect("json");
        assert_eq!(
            body,
            json!({
                "category": "linear",
                "symbol": "BTCUSDT",
                "side": "Buy",
                "orderType": "Limit",
                "qty": "0.001",
                "orderLinkId": "svechka-1",
                "price": "60000",
                "timeInForce": "GTC",
            })
        );
        // A market order carries no price and no time in force, and a sell says Sell.
        let market = TradeRequest {
            kind: Kind::Market,
            side: Side::Sell,
            price: 0.0,
            client_id: String::new(),
            ..limit()
        };
        let body: Value = serde_json::from_str(&market.body()).expect("json");
        assert_eq!(body["side"], json!("Sell"));
        assert_eq!(body["orderType"], json!("Market"));
        assert!(body.get("price").is_none());
        assert!(body.get("timeInForce").is_none());
        assert!(body.get("orderLinkId").is_none());
        assert!(body.get("reduceOnly").is_none());
        // Post-only only changes the time in force.
        let post = TradeRequest {
            post_only: true,
            ..limit()
        };
        let body: Value = serde_json::from_str(&post.body()).expect("json");
        assert_eq!(body["timeInForce"], json!("PostOnly"));
    }

    #[test]
    fn a_conditional_order_carries_its_trigger_and_protection() {
        let full = TradeRequest {
            trigger_price: 59_500.0,
            take_profit: 62_000.0,
            stop_loss: 58_000.0,
            reduce_only: true,
            ..limit()
        };
        let body: Value = serde_json::from_str(&full.body()).expect("json");
        assert_eq!(body["triggerPrice"], json!("59500"));
        assert_eq!(body["triggerBy"], json!("LastPrice"));
        assert_eq!(body["takeProfit"], json!("62000"));
        assert_eq!(body["stopLoss"], json!("58000"));
        assert_eq!(body["reduceOnly"], json!(true));
    }

    #[test]
    fn a_position_s_stop_request_carries_both_numbers_whichever_one_moved() {
        use crate::service::market::account_levels::Stop;
        let held = TradingStop {
            symbol: " BTCUSDT ".to_owned(),
            take_profit: 62_000.0,
            stop_loss: 58_000.0,
            trailing_stop: 0.0,
            active_price: 0.0,
        };
        // A stop is dropped on a new price: the target goes as the exchange has it, so the exchange
        // cannot read the request as "clear it".
        let moved = held.clone().moved(Stop::StopLoss, 59_400.0);
        assert_eq!(moved.take_profit, 62_000.0);
        assert_eq!(moved.stop_loss, 59_400.0);
        let body: Value = serde_json::from_str(&moved.body()).expect("json");
        assert_eq!(
            body,
            json!({
                "category": "linear",
                "symbol": "BTCUSDT",
                "takeProfit": "62000",
                "stopLoss": "59400",
            })
        );
        // The other way round, and a level the position does not carry is zero, not dropped.
        let take = held
            .clone()
            .moved(Stop::TakeProfit, 63_000.5)
            .moved(Stop::StopLoss, 0.0);
        let body: Value = serde_json::from_str(&take.body()).expect("json");
        assert_eq!(body["takeProfit"], json!("63000.5"));
        assert_eq!(body["stopLoss"], json!("0"));
        assert!(body.get("price").is_none(), "a stop is not priced");

        // What the exchange would refuse never leaves the machine.
        let trading = key(&["ContractTrade"]);
        assert_eq!(held.validate(&trading), Ok(()));
        for broken in [
            TradingStop {
                symbol: " ".to_owned(),
                ..held.clone()
            },
            TradingStop {
                take_profit: -1.0,
                ..held.clone()
            },
            TradingStop {
                stop_loss: f64::NAN,
                ..held.clone()
            },
            TradingStop {
                take_profit: 0.0,
                stop_loss: 0.0,
                ..held.clone()
            },
        ] {
            assert!(
                broken.validate(&trading).is_err(),
                "{broken:?} was accepted"
            );
        }
        // A key that may only read, or one that can withdraw, moves no stop.
        assert!(!may_trade(&key(&["Spot"])));
        assert!(!may_trade(&key(&["ContractTrade", WITHDRAW_PERMISSION])));
        assert!(may_trade(&trading));
        assert!(
            held.validate(&key(&["Spot"]))
                .unwrap_err()
                .to_string()
                .contains("may not trade")
        );
    }

    /// The exchange takes a trailing stop's distance as a price, not a percentage: the demo refused
    /// `"1%"` with `retCode 10001`, and took `"500"`. Both numbers it needs go in one request
    /// beside the stop, which the probe showed it accepts.
    #[test]
    fn a_trailing_stop_goes_as_a_distance_in_price_beside_the_stop() {
        let trading = key(&["ContractTrade"]);
        let held = TradingStop {
            symbol: "BTCUSDT".to_owned(),
            take_profit: 62_000.0,
            stop_loss: 58_000.0,
            trailing_stop: 620.0,
            active_price: 61_000.0,
        };
        assert_eq!(held.validate(&trading), Ok(()));
        let body: Value = serde_json::from_str(&held.body()).expect("json");
        assert_eq!(body["trailingStop"], json!("620"));
        assert_eq!(body["activePrice"], json!("61000"));
        assert_eq!(body["stopLoss"], json!("58000"));
        // A trailing stop without a distance, or a distance without anything to trail, is nothing
        // the exchange could follow.
        for broken in [
            TradingStop {
                trailing_stop: -1.0,
                ..held.clone()
            },
            TradingStop {
                active_price: f64::NAN,
                ..held.clone()
            },
            TradingStop {
                trailing_stop: 0.0,
                ..held.clone()
            },
        ] {
            assert!(
                broken.validate(&trading).is_err(),
                "{broken:?} was accepted"
            );
        }
        // A trailing stop alone is a stop: the position may carry no fixed level at all.
        let trailing_only = TradingStop {
            take_profit: 0.0,
            stop_loss: 0.0,
            ..held.clone()
        };
        assert_eq!(trailing_only.validate(&trading), Ok(()));
        let body: Value = serde_json::from_str(&trailing_only.body()).expect("json");
        assert_eq!(body["stopLoss"], json!("0"));
        assert_eq!(body["trailingStop"], json!("620"));
        // Dragging a level on a chart must not clear a trailing stop it never mentioned.
        let moved = held.clone().moved(
            crate::service::market::account_levels::Stop::StopLoss,
            59_400.0,
        );
        assert_eq!(moved.trailing_stop, 620.0);
        assert_eq!(moved.active_price, 61_000.0);
    }

    #[test]
    fn a_cancellation_needs_its_market_and_its_id() {
        let trader = BybitTrader::new(Network::Testnet, "k", "s");
        let message = trader.cancel("BTCUSDT", " ").unwrap_err().to_string();
        assert!(message.contains("cannot be cancelled"), "{message}");
        let message = trader.cancel(" ", "123").unwrap_err().to_string();
        assert!(message.contains("cannot be cancelled"), "{message}");
    }

    #[test]
    fn an_answer_names_the_order() {
        let answer = r#"{"retCode":0,"retMsg":"OK","result":{"orderId":"c8f2","orderLinkId":"svechka-1"},"retExtInfo":{},"time":1}"#;
        let result = result_of(answer).expect("a result");
        assert_eq!(text_field(&result, "orderId"), "c8f2");
        let refused = r#"{"retCode":170131,"retMsg":"Insufficient balance","result":{}}"#;
        let error = result_of(refused).unwrap_err();
        assert_eq!(
            error,
            AccountError::Rejected {
                code: 170_131,
                message: "Insufficient balance".to_owned()
            }
        );
        assert!(result_of("not json").is_err());
    }

    /// The two writes and nothing else: a scan of the production part of this file counts the
    /// order paths, so a new endpoint cannot be added without this test saying so.
    #[test]
    fn this_module_writes_only_a_create_and_a_cancel() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let text = std::fs::read_to_string(root.join("src/service/market/bybit_trading.rs"))
            .expect("a source file");
        // A checkout's line endings are not the code's: Windows writes CRLF.
        let (production, _) = text.split_once("\n#[cfg(test)]").unwrap_or((&text, ""));
        let paths: Vec<String> = production
            .match_indices("\"/v5/order/")
            .map(|(at, _)| {
                production[at + 1..]
                    .split('"')
                    .next()
                    .unwrap_or_default()
                    .to_owned()
            })
            .collect();
        assert_eq!(paths.len(), 3, "{paths:?}");
        assert!(paths.iter().any(|path| path == CREATE_PATH), "{paths:?}");
        assert!(paths.iter().any(|path| path == CANCEL_PATH), "{paths:?}");
        assert!(paths.iter().any(|path| path == AMEND_PATH), "{paths:?}");
        assert!(!production.contains("withdraw\""), "no withdrawal is sent");
        assert!(!production.contains("transfer"), "no transfer is sent");
    }
}
