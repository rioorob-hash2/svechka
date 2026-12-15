//! Bybit's account, read-only: the wallet's balances, the open positions, the open orders and what
//! the API key itself is allowed to do (`/v5/user/query-api`).
//!
//! Positions belong to the USDT perpetuals. Orders are the perpetuals' and the spot markets';
//! Bybit keeps both categories on one endpoint and names the category in the answer, so the account
//! reads the two and hands one list to whoever draws them, every order saying which market it works
//! in ([`OrderCategory`]).
//!
//! This is one adapter of [`venue_account`], which the panel and the chart read: what comes back
//! from here is Bybit's answer in the shapes every exchange's answer takes. Every request is a
//! signed GET. The signing rule is written once and knows both bodies Bybit signs —
//! `timestamp + api_key + recv_window + queryString` for a read and `… + jsonBody` for a write — so
//! the trading layer to come has nothing to redo. Nothing in this module sends a write: the order
//! layer is [`BybitOrders`], and its only implementation today refuses every call.
//!
//! A key is read from the Windows Credential Manager (`keychain::exchange_keys`) and never written
//! anywhere: it is not logged, not stored with the snapshot and not part of an error message.
//!
//! Requests are stamped with Bybit's clock rather than this machine's ([`exchange_clock`]): Bybit
//! refuses a timestamp ahead of its server, so a computer whose clock runs a second fast cannot
//! sign a read at all. A machine that cannot be told still signs with its own clock.
//!
//! Answers come back with HTTP 200 and a `retCode`; a region that Bybit refuses answers HTTP 403.

use crate::i18n::tr;
use crate::service::keychain::exchange_keys;
use crate::service::market::exchange_clock;
use crate::service::market::venue_account::{
    AccountError, AccountSnapshot, ApiKeyInfo, ClosedPosition, CoinBalance, Network, OpenOrder,
    OrderCategory, Position, ReadOnlyAccount, Side, Venue, WalletBalance,
};
use crate::service::net::http;
use hmac::{Hmac, Mac};
use serde::{Deserialize, Deserializer};
use serde_json::Value;
use sha2::Sha256;

/// How long a request stays valid at Bybit's end, in milliseconds (`X-BAPI-RECV-WINDOW`).
///
/// Ten seconds rather than five: a machine whose clock has drifted — which is most of them, by a
/// few seconds a month — signs a request the exchange reads as wrongly dated (error 10002) and the
/// whole account page goes blind, while the ask itself was perfectly fine. The window is a tolerance
/// for a clock, not a licence: it is still one order of magnitude under Bybit's own ceiling.
pub const RECV_WINDOW_MS: u64 = 10_000;

/// Where Bybit publishes its own time; public, and signed by nobody.
pub(crate) const TIME_PATH: &str = "/v5/market/time";

const WALLET_PATH: &str = "/v5/account/wallet-balance";
const POSITIONS_PATH: &str = "/v5/position/list";
const ORDERS_PATH: &str = "/v5/order/realtime";
const API_KEY_PATH: &str = "/v5/user/query-api";
/// Positions that ended: Bybit keeps their own record of entry, exit and profit.
const CLOSED_PATH: &str = "/v5/position/closed-pnl";

/// The wallet the balance is read from: Bybit's unified trading account.
const ACCOUNT_TYPE: &str = "accountType=UNIFIED";
/// How many orders one category's read holds: Bybit's own maximum for [`ORDERS_PATH`]. A spot
/// answer and a perpetuals' answer are pages of the same size.
const ORDER_LIMIT: usize = 50;

/// The orders a realtime read keeps: the working ones. Bybit's scale runs the other way — `1`, and
/// any other value, lists the finished orders — so the working ones are asked for by name rather
/// than left to the default.
const OPEN_ONLY: &str = "openOnly=0";

/// How Bybit names a category in a read, with the coin the perpetuals alone are settled in. A spot
/// read names no settle coin: a spot order trades the coin itself.
fn category_query(category: OrderCategory) -> String {
    match category {
        OrderCategory::Linear => format!("category={}&settleCoin=USDT", category.name()),
        OrderCategory::Spot => format!("category={}", category.name()),
    }
}

/// One category's working orders, as one request asks for them.
fn orders_query(category: OrderCategory) -> String {
    format!(
        "{}&{OPEN_ONLY}&limit={ORDER_LIMIT}",
        category_query(category)
    )
}

// MARK: Environment

pub(crate) fn host(network: Network) -> &'static str {
    match network {
        Network::Mainnet => "https://api.bybit.com",
        Network::Testnet => "https://api-testnet.bybit.com",
        // Demo trading is its own host: not the mainnet with a flag, and not the testnet.
        Network::Demo => "https://api-demo.bybit.com",
    }
}

// MARK: Signing

/// What a signed request carries: the query string of a read, or the JSON body of a write. Bybit
/// signs both by the same rule, the body exactly as it is sent.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Payload<'a> {
    Query(&'a str),
    /// A write's body. Nothing sends one yet: the order layer that will is [`BybitOrders`], and
    /// its only implementation refuses every call. The signing rule is written now so that layer
    /// has nothing left to get wrong.
    #[allow(dead_code)]
    Json(&'a str),
}

impl Payload<'_> {
    fn text(&self) -> &str {
        match self {
            Self::Query(text) | Self::Json(text) => text,
        }
    }
}

/// The text a request signs: `timestamp + api_key + recv_window + payload`.
pub fn signable(timestamp_ms: i64, api_key: &str, recv_window_ms: u64, payload: &str) -> String {
    format!("{timestamp_ms}{api_key}{recv_window_ms}{payload}")
}

/// HMAC-SHA256 of the request's text with the secret, as lower case hex (`X-BAPI-SIGN`).
pub fn signature(
    secret: &str,
    timestamp_ms: i64,
    api_key: &str,
    recv_window_ms: u64,
    payload: Payload<'_>,
) -> String {
    hmac_sha256_hex(
        secret,
        &signable(timestamp_ms, api_key, recv_window_ms, payload.text()),
    )
}

/// The digest itself, which is what RFC 4231 specifies: any HMAC-SHA256 must agree with it.
fn hmac_sha256_hex(secret: &str, text: &str) -> String {
    let mut mac =
        Hmac::<Sha256>::new_from_slice(secret.as_bytes()).expect("HMAC takes a key of any length");
    mac.update(text.as_bytes());
    hex(mac.finalize().into_bytes())
}

fn hex(bytes: impl AsRef<[u8]>) -> String {
    let mut text = String::with_capacity(bytes.as_ref().len() * 2);
    for byte in bytes.as_ref() {
        text.push(char::from_digit(u32::from(byte >> 4), 16).unwrap_or('0'));
        text.push(char::from_digit(u32::from(byte & 0x0f), 16).unwrap_or('0'));
    }
    text
}

/// Bybit's own time out of a [`TIME_PATH`] answer: the top-level `time` in milliseconds, or the
/// whole seconds of `result.timeSecond` when that field is not there.
pub fn parse_server_time(body: &str) -> Option<i64> {
    let value: Value = serde_json::from_str(body).ok()?;
    if value.get("retCode").and_then(Value::as_i64) != Some(0) {
        return None;
    }
    if let Some(millis) = value.get("time").and_then(Value::as_i64) {
        return Some(millis);
    }
    let seconds = value
        .get("result")?
        .get("timeSecond")?
        .as_str()?
        .trim()
        .parse::<i64>()
        .ok()?;
    Some(seconds * 1_000)
}

// MARK: Answers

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
            .unwrap_or("the request failed");
        return Err(AccountError::Rejected {
            code,
            message: message.to_owned(),
        });
    }
    value
        .get_mut("result")
        .map(Value::take)
        .ok_or_else(|| AccountError::Data("expected a result".to_owned()))
}

// MARK: The wallet

/// Numbers arrive as strings (`"12.5"`), and a field that is not there is zero.
fn number<'de, D: Deserializer<'de>>(deserializer: D) -> Result<f64, D::Error> {
    let value = Value::deserialize(deserializer)?;
    Ok(match value {
        Value::String(text) => text.trim().parse().unwrap_or(0.0),
        Value::Number(number) => number.as_f64().unwrap_or(0.0),
        _ => 0.0,
    })
}

/// A number Bybit may leave out: the unified account sends an empty string for fields it does not
/// report (`availableToWithdraw` is one), which is not a zero the table could show.
fn optional_number<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<f64>, D::Error> {
    let value = Value::deserialize(deserializer)?;
    Ok(match value {
        Value::String(text) => {
            let text = text.trim();
            (!text.is_empty()).then(|| text.parse().unwrap_or(0.0))
        }
        Value::Number(number) => number.as_f64(),
        _ => None,
    })
}

/// A timestamp arrives as a string of milliseconds (`"1672383903000"`).
fn millis<'de, D: Deserializer<'de>>(deserializer: D) -> Result<i64, D::Error> {
    let value = Value::deserialize(deserializer)?;
    Ok(match value {
        Value::String(text) => text.trim().parse().unwrap_or(0),
        Value::Number(number) => number.as_i64().unwrap_or(0),
        _ => 0,
    })
}

/// A flag arrives as `0`/`1`, as `"0"`/`"1"`, or (in orders) as `"true"`/`"false"`.
fn flag<'de, D: Deserializer<'de>>(deserializer: D) -> Result<bool, D::Error> {
    let value = Value::deserialize(deserializer)?;
    Ok(match value {
        Value::Bool(flag) => flag,
        Value::Number(number) => number.as_f64().unwrap_or(0.0) != 0.0,
        Value::String(text) => match text.trim().to_ascii_lowercase().as_str() {
            "true" => true,
            "1" => true,
            _ => false,
        },
        _ => false,
    })
}

/// A coin of the unified account, as Bybit spells it.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawCoin {
    #[serde(default)]
    coin: String,
    #[serde(default, deserialize_with = "number")]
    wallet_balance: f64,
    #[serde(default, deserialize_with = "number")]
    equity: f64,
    #[serde(default, deserialize_with = "number")]
    usd_value: f64,
    #[serde(default, deserialize_with = "optional_number")]
    available_to_withdraw: Option<f64>,
    #[serde(default, deserialize_with = "number")]
    locked: f64,
}

/// The whole wallet, as Bybit spells it. The list of coins is `coin`.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawWallet {
    #[serde(default, deserialize_with = "number")]
    total_equity: f64,
    #[serde(default, deserialize_with = "number")]
    total_wallet_balance: f64,
    #[serde(default, deserialize_with = "optional_number")]
    total_available_balance: Option<f64>,
    #[serde(default, rename = "coin")]
    coin: Vec<RawCoin>,
}

/// One perpetual position, as Bybit spells it.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawPosition {
    #[serde(default)]
    symbol: String,
    #[serde(default)]
    side: String,
    #[serde(default, deserialize_with = "number")]
    size: f64,
    #[serde(default, deserialize_with = "number")]
    avg_price: f64,
    #[serde(default, deserialize_with = "number")]
    mark_price: f64,
    #[serde(default, deserialize_with = "number")]
    position_value: f64,
    #[serde(default, deserialize_with = "number")]
    unrealised_pnl: f64,
    #[serde(default, deserialize_with = "number")]
    leverage: f64,
    #[serde(default, deserialize_with = "number")]
    liq_price: f64,
    #[serde(default, deserialize_with = "number")]
    take_profit: f64,
    #[serde(default, deserialize_with = "number")]
    stop_loss: f64,
    /// The distance the exchange keeps a trailing stop behind the price, in price; `"0"` for none.
    #[serde(default, deserialize_with = "number")]
    trailing_stop: f64,
    #[serde(default, deserialize_with = "millis")]
    created_time: i64,
    #[serde(default, deserialize_with = "millis")]
    updated_time: i64,
}

/// One open order, as Bybit spells it.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawOrder {
    #[serde(default)]
    symbol: String,
    #[serde(default)]
    order_id: String,
    /// The name the sheet gave the order, which Bybit hands back unchanged.
    #[serde(default)]
    order_link_id: String,
    #[serde(default)]
    side: String,
    #[serde(default)]
    order_type: String,
    #[serde(default)]
    order_status: String,
    #[serde(default)]
    time_in_force: String,
    #[serde(default, deserialize_with = "number")]
    qty: f64,
    #[serde(default, deserialize_with = "number")]
    price: f64,
    #[serde(default, deserialize_with = "number")]
    trigger_price: f64,
    #[serde(default, deserialize_with = "number")]
    take_profit: f64,
    #[serde(default, deserialize_with = "number")]
    stop_loss: f64,
    #[serde(default, deserialize_with = "reduce_only")]
    reduce_only: bool,
    #[serde(default)]
    stop_order_type: String,
    #[serde(default, deserialize_with = "millis")]
    created_time: i64,
    #[serde(default, deserialize_with = "millis")]
    updated_time: i64,
}

/// Bybit writes a flag as `"true"`/`"false"` here and as `0`/`1` elsewhere; both read the same.
fn reduce_only<'de, D: Deserializer<'de>>(deserializer: D) -> Result<bool, D::Error> {
    flag(deserializer)
}

/// The API key as Bybit describes it.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawApiKey {
    #[serde(default)]
    id: String,
    #[serde(default)]
    note: String,
    #[serde(default, deserialize_with = "flag")]
    read_only: bool,
    /// `{"ContractTrade": ["Order", "Position"], "Spot": ["SpotTrade"], …}`.
    #[serde(default)]
    permissions: Value,
    #[serde(default)]
    ips: Vec<String>,
    #[serde(default)]
    expired_at: String,
}

/// The wallet of an answer. Bybit lists one unified account, so the first entry is the one.
pub fn parse_wallet(body: &str) -> Result<WalletBalance, AccountError> {
    let accounts: Value = result_of(body)?;
    let list = accounts
        .get("list")
        .and_then(Value::as_array)
        .ok_or_else(|| AccountError::Data("expected an account list".to_owned()))?;
    let raw: RawWallet = match list.first() {
        Some(account) => serde_json::from_value(account.clone())
            .map_err(|error| AccountError::Data(error.to_string()))?,
        // No account in the answer is an empty wallet, not a failure.
        None => RawWallet::default(),
    };
    Ok(WalletBalance {
        total_equity: raw.total_equity,
        total_wallet_balance: raw.total_wallet_balance,
        total_available_balance: raw.total_available_balance,
        coins: raw
            .coin
            .into_iter()
            .map(|coin| CoinBalance {
                coin: coin.coin,
                wallet_balance: coin.wallet_balance,
                equity: coin.equity,
                usd_value: coin.usd_value,
                available_to_withdraw: coin.available_to_withdraw,
                locked: coin.locked,
            })
            .collect(),
    })
}

/// Every position of an answer, closed ones included (the panel filters them out).
pub fn parse_positions(body: &str) -> Result<Vec<Position>, AccountError> {
    let result: Value = result_of(body)?;
    let list = result
        .get("list")
        .and_then(Value::as_array)
        .ok_or_else(|| AccountError::Data("expected a position list".to_owned()))?;
    list.iter()
        .map(|row| {
            let raw: RawPosition = serde_json::from_value(row.clone())
                .map_err(|error| AccountError::Data(error.to_string()))?;
            Ok(Position {
                symbol: raw.symbol,
                side: Side::of(&raw.side),
                size: raw.size,
                avg_price: raw.avg_price,
                mark_price: raw.mark_price,
                position_value: raw.position_value,
                unrealised_pnl: raw.unrealised_pnl,
                leverage: raw.leverage,
                liq_price: raw.liq_price,
                take_profit: raw.take_profit,
                stop_loss: raw.stop_loss,
                trailing_stop: raw.trailing_stop,
                created_time: raw.created_time,
                updated_time: raw.updated_time,
            })
        })
        .collect()
}

/// The category an answer names for its own rows. A list answer states it once, in
/// `result.category` — `linear` or `spot` — and every row of that answer is that category, so the
/// parse never has to guess from a symbol what an order trades.
fn category_of(result: &Value) -> Result<OrderCategory, AccountError> {
    let stated = result
        .get("category")
        .and_then(Value::as_str)
        .ok_or_else(|| AccountError::Data("expected a category".to_owned()))?;
    OrderCategory::parse(stated)
        .ok_or_else(|| AccountError::Data(format!("an unknown category `{stated}`")))
}

/// One trade that ended, as `/v5/position/closed-pnl` records it: what the position was, the average
/// it opened and closed at, and the profit after the exchange's own fees.
    #[derive(Clone, Debug, Default, Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct RawClosed {
    #[serde(default)]
    symbol: String,
    #[serde(default)]
    side: String,
    #[serde(default, deserialize_with = "number")]
    qty: f64,
    #[serde(default, deserialize_with = "number")]
    avg_entry_price: f64,
    #[serde(default, deserialize_with = "number")]
    avg_exit_price: f64,
    /// Bybit subtracts every fee it charged before it writes this number.
    #[serde(default, deserialize_with = "number")]
    closed_pnl: f64,
    #[serde(default, deserialize_with = "millis")]
    created_time: i64,
    #[serde(default, deserialize_with = "millis")]
    updated_time: i64,
}

/// The trades that ended, newest first: the exchange keeps them in its own order, and a person
/// reads the last trade first.
pub fn parse_closed(body: &str) -> Result<Vec<ClosedPosition>, AccountError> {
    let result: Value = result_of(body)?;
    let list = result
        .get("list")
        .and_then(Value::as_array)
        .ok_or_else(|| AccountError::Data("expected a closed-trade list".to_owned()))?;
    let mut closed: Vec<ClosedPosition> = list
        .iter()
        .map(|row| -> Result<ClosedPosition, AccountError> {
            let raw: RawClosed = serde_json::from_value(row.clone())
                .map_err(|error| AccountError::Data(error.to_string()))?;
            let _ = raw.created_time;
            Ok(ClosedPosition {
                symbol: raw.symbol,
                side: Side::of(&raw.side),
                qty: raw.qty,
                entry: raw.avg_entry_price,
                exit: raw.avg_exit_price,
                profit: raw.closed_pnl,
                closed_at: raw.updated_time / 1000,
            })
        })
        .collect::<Result<Vec<_>, _>>()?;
    closed.sort_by_key(|trade| std::cmp::Reverse(trade.closed_at));
    Ok(closed)
}

/// Every order of an answer, every one of them in the answer's own category. A spot row carries no
/// `tpslMode` and no position to close, and it may state `reduceOnly`, `takeProfit` and `stopLoss`
/// as zeros or leave them out: a field that is not there reads as its empty value, as everywhere in
/// this adapter.
pub fn parse_orders(body: &str) -> Result<Vec<OpenOrder>, AccountError> {    let result: Value = result_of(body)?;
    let category = category_of(&result)?;
    let list = result
        .get("list")
        .and_then(Value::as_array)
        .ok_or_else(|| AccountError::Data("expected an order list".to_owned()))?;
    list.iter()
        .map(|row| {
            let raw: RawOrder = serde_json::from_value(row.clone())
                .map_err(|error| AccountError::Data(error.to_string()))?;
            Ok(OpenOrder {
                symbol: raw.symbol,
                order_id: raw.order_id,
                client_id: raw.order_link_id,
                category,
                side: Side::of(&raw.side),
                order_type: raw.order_type,
                order_status: raw.order_status,
                time_in_force: raw.time_in_force,
                qty: raw.qty,
                price: raw.price,
                trigger_price: raw.trigger_price,
                take_profit: raw.take_profit,
                stop_loss: raw.stop_loss,
                reduce_only: raw.reduce_only,
                trailing: raw
                    .stop_order_type
                    .trim()
                    .to_ascii_lowercase()
                    .starts_with("trailing"),
                created_time: raw.created_time,
                updated_time: raw.updated_time,
            })
        })
        .collect()
}

pub fn parse_api_key(body: &str) -> Result<ApiKeyInfo, AccountError> {
    let result: Value = result_of(body)?;
    let raw: RawApiKey =
        serde_json::from_value(result).map_err(|error| AccountError::Data(error.to_string()))?;
    let mut permissions: Vec<String> = raw
        .permissions
        .as_object()
        .map(|groups| {
            groups
                .iter()
                .filter(|(_, functions)| {
                    functions
                        .as_array()
                        .is_some_and(|functions| !functions.is_empty())
                })
                .map(|(name, _)| name.clone())
                .collect()
        })
        .unwrap_or_default();
    permissions.sort();
    let ip_whitelist = raw
        .ips
        .iter()
        .any(|address| address.trim() != "*" && !address.trim().is_empty());
    let expiry = {
        let text = raw.expired_at.trim();
        (!text.is_empty()).then(|| text.split('T').next().unwrap_or(text).to_owned())
    };
    Ok(ApiKeyInfo {
        id: raw.id,
        note: raw.note,
        read_only: raw.read_only,
        permissions,
        ip_whitelist,
        expiry,
    })
}

/// The categories' answers as one list, in the order they were read. A category whose read failed
/// costs its own list and nothing else — an account whose spot markets refused still shows its
/// perpetuals — but an answer that could read neither is an error rather than an empty list.
fn merged_orders(
    answers: impl IntoIterator<Item = Result<Vec<OpenOrder>, AccountError>>,
) -> Result<Vec<OpenOrder>, AccountError> {
    let mut orders = Vec::new();
    let mut failure: Option<AccountError> = None;
    let mut answered = false;
    for answer in answers {
        match answer {
            Ok(list) => {
                answered = true;
                orders.extend(list);
            }
            // The first failure is the one reported: it is the one the read met first.
            Err(error) => failure = failure.or(Some(error)),
        }
    }
    match failure {
        Some(error) if !answered => Err(error),
        _ => Ok(orders),
    }
}

// MARK: The client

/// A signed read of one Bybit account. Holds the key for the requests it makes and for nothing
/// else.
pub struct BybitAccount {
    network: Network,
    api_key: String,
    api_secret: String,
}

impl BybitAccount {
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

    /// The account for the key saved for Bybit, or [`AccountError::NoKeys`] when nothing is saved.
    /// This is the only way the interface makes one, so a request cannot be sent with an empty
    /// key.
    pub fn from_saved(network: Network) -> Result<Self, AccountError> {
        let credentials =
            exchange_keys::credentials(Venue::Bybit, network).ok_or(AccountError::NoKeys)?;
        Ok(Self::new(
            network,
            credentials.api_key,
            credentials.api_secret,
        ))
    }

    /// The `X-BAPI-*` headers of one request. The signature is derived here and never kept.
    fn signed_headers(
        &self,
        timestamp_ms: i64,
        payload: Payload<'_>,
    ) -> Vec<(&'static str, String)> {
        let headers = vec![
            ("X-BAPI-API-KEY", self.api_key.clone()),
            ("X-BAPI-TIMESTAMP", timestamp_ms.to_string()),
            ("X-BAPI-RECV-WINDOW", RECV_WINDOW_MS.to_string()),
            (
                "X-BAPI-SIGN",
                signature(
                    &self.api_secret,
                    timestamp_ms,
                    &self.api_key,
                    RECV_WINDOW_MS,
                    payload,
                ),
            ),
        ];
        headers
    }

    /// A signed GET. This is the only request this module makes.
    ///
    /// It is stamped with Bybit's clock, not this machine's: the exchange refuses a timestamp ahead
    /// of its own server (error 10002), so a computer whose clock runs a second fast could not sign
    /// a read at all.
    fn get(&self, path: &str, query: &str) -> Result<String, AccountError> {
        let timestamp = exchange_clock::stamp(
            exchange_clock::server_now_ms(
                host(self.network),
                &format!("{}{TIME_PATH}", host(self.network)),
                parse_server_time,
            ),
            crate::clock::now_ms(),
        );
        let headers = self.signed_headers(timestamp, Payload::Query(query));
        let headers: Vec<(&str, &str)> = headers
            .iter()
            .map(|(name, value)| (*name, value.as_str()))
            .collect();
        let url = format!("{}{path}?{query}", host(self.network));
        match http::get_text_keeping_refusal(&url, &headers, http::Retry::Transient) {
            Ok(body) => Ok(body),
            Err(http::Error::Status(403)) => Err(AccountError::Forbidden),
            // Bybit answers an unknown key on this endpoint with a bare 401 and no body, which
            // reads as "could not be reached" unless it is named.
            Err(http::Error::Status(401)) => Err(AccountError::Rejected {
                code: 401,
                message: tr!("this key is unknown to the exchange").to_owned(),
            }),
            // Bybit's own sentence: an unknown key and a wrong signature are both "401" at the
            // transport and tell a person nothing.
            Err(http::Error::Refused { body, .. }) => Err(Self::refusal(&body)),
            Err(error) => Err(AccountError::Network(error.to_string())),
        }
    }

    /// Bybit's refusal, read from the body it sends: the code and the message a person can act on.
    fn refusal(body: &str) -> AccountError {
        let value: Value = match serde_json::from_str(body) {
            Ok(value) => value,
            Err(_) => return AccountError::Network(format!("HTTP 401: {body}")),
        };
        let Some(code) = value.get("retCode").and_then(Value::as_i64) else {
            return AccountError::Network(format!("HTTP 401: {body}"));
        };
        let message = value
            .get("retMsg")
            .and_then(Value::as_str)
            .unwrap_or("the exchange refused the request")
            .to_owned();
        if code == 0 {
            // A refusal whose body says "OK": the status is all we have.
            return AccountError::Network(format!("HTTP 401: {body}"));
        }
        AccountError::Rejected { code, message }
    }

    pub fn wallet_balance(&self) -> Result<WalletBalance, AccountError> {
        parse_wallet(&self.get(WALLET_PATH, ACCOUNT_TYPE)?)
    }

    /// The USDT perpetual positions; closed ones are on the list with `size` 0.
    pub fn positions(&self) -> Result<Vec<Position>, AccountError> {
        let query = format!("{}&limit=200", category_query(OrderCategory::Linear));
        parse_positions(&self.get(POSITIONS_PATH, &query)?)
    }

    /// One category's working orders: Bybit keeps them a page at a time, so this is one answer of
    /// at most [`ORDER_LIMIT`] of them.
    fn orders_of(&self, category: OrderCategory) -> Result<Vec<OpenOrder>, AccountError> {
        parse_orders(&self.get(ORDERS_PATH, &orders_query(category))?)
    }

    /// Every working order the account has: the perpetuals' and spot's, read one category at a
    /// time and answered as one list.
    pub fn open_orders(&self) -> Result<Vec<OpenOrder>, AccountError> {
        merged_orders(OrderCategory::ALL.map(|category| self.orders_of(category)))
    }

    /// What the key may do: the panel shows it so a key without trading rights is visible.
    pub fn api_key_info(&self) -> Result<ApiKeyInfo, AccountError> {
        parse_api_key(&self.get(API_KEY_PATH, "")?)
    }

    /// The trades that ended, newest first, as the exchange records them: the average the position
    /// opened at, the average it closed at, and the profit after its own fees.
    pub fn closed_positions(&self) -> Result<Vec<ClosedPosition>, AccountError> {
        let query = format!("{}&limit=50", category_query(OrderCategory::Linear));
        parse_closed(&self.get(CLOSED_PATH, &query)?)
    }
}

impl ReadOnlyAccount for BybitAccount {
    fn venue(&self) -> Venue {
        Venue::Bybit
    }

    fn network(&self) -> Network {
        self.network
    }

    fn key_mask(&self) -> String {
        exchange_keys::mask_key(&self.api_key)
    }

    /// Every read, or the first failure: a panel with half an account is worse than one error.
    fn snapshot(&self) -> Result<AccountSnapshot, AccountError> {
        Ok(AccountSnapshot {
            venue: Venue::Bybit,
            network: self.network,
            wallet: self.wallet_balance()?,
            positions: self.positions()?,
            orders: self.open_orders()?,
            api_key: self.api_key_info()?,
            fetched_at_ms: crate::clock::now_ms(),
        })
    }

    /// One number costs one request: Bybit's wallet carries the account's equity.
    fn equity(&self) -> Result<f64, AccountError> {
        Ok(self.wallet_balance()?.total_equity)
    }
}

// MARK: The order layer to come

/// What a future order screen will send. The fields are Bybit's, so the sheet that fills this
/// in is the only thing trading needs on top of it.
#[allow(dead_code)]
#[derive(Clone, Debug, Default, PartialEq)]
pub struct OrderRequest {
    /// `linear` for the USDT perpetuals.
    pub category: String,
    pub symbol: String,
    /// `Buy` or `Sell`.
    pub side: String,
    /// `Limit` or `Market`.
    pub order_type: String,
    pub qty: String,
    pub price: Option<String>,
    /// `GTC`, `IOC`, `FOK` or `PostOnly`.
    pub time_in_force: Option<String>,
    pub reduce_only: bool,
    pub trigger_price: Option<String>,
    pub take_profit: Option<String>,
    pub stop_loss: Option<String>,
}

/// What Bybit answers to an order.
#[allow(dead_code)]
#[derive(Clone, Debug, Default, PartialEq)]
pub struct OrderAck {
    pub order_id: String,
    pub order_link_id: String,
}

/// Where a live order is sent from, once trading exists. Implemented today by
/// [`BybitAccount`], which refuses every call: an order sheet cannot be wired to it by accident.
///
/// To turn trading on: sign a POST with [`Payload::Json`] (the signing rule is already written),
/// send it to Bybit's order-create and order-cancel endpoints under `/v5/trade`, check the key's
/// permissions through [`ApiKeyInfo::permissions`] before the first order, and put a confirmation
/// sheet in front of every one of them. Nothing of that is here on purpose: this panel is a
/// reader.
#[allow(dead_code)]
pub trait BybitOrders {
    fn place_order(&self, request: &OrderRequest) -> Result<OrderAck, AccountError>;
    fn cancel_order(
        &self,
        category: &str,
        symbol: &str,
        order_id: &str,
    ) -> Result<(), AccountError>;
}

impl BybitOrders for BybitAccount {
    fn place_order(&self, _request: &OrderRequest) -> Result<OrderAck, AccountError> {
        Err(AccountError::NotImplemented)
    }

    fn cancel_order(
        &self,
        _category: &str,
        _symbol: &str,
        _order_id: &str,
    ) -> Result<(), AccountError> {
        Err(AccountError::NotImplemented)
    }
}

/// The answers Bybit gave in the documentation and in its samples, as they arrive: the panel's
/// tests and the chart's levels read the same ones.
#[cfg(test)]
pub(crate) mod fixtures {
    /// One open BTCUSDT long, and one closed ETHUSDT short.
    pub(crate) const POSITIONS: &str = r#"{"retCode":0,"retMsg":"OK","result":{"category":"linear","list":[
        {"symbol":"BTCUSDT","side":"Buy","size":"0.5","avgPrice":"60000","markPrice":"61000",
         "positionValue":"30500","unrealisedPnl":"500.25","leverage":"10","liqPrice":"55000",
         "takeProfit":"","stopLoss":"","createdTime":"1672383903000","updatedTime":"1672383903000"},
        {"symbol":"ETHUSDT","side":"Sell","size":"0","avgPrice":"0","markPrice":"3000",
         "positionValue":"0","unrealisedPnl":"0","leverage":"5","liqPrice":"0",
         "createdTime":"1672383903000","updatedTime":"1672383903000"}
    ]}}"#;

    /// A BTCUSDT buy limit with a take profit, and an untriggered ETHUSDT sell.
    pub(crate) const ORDERS: &str = r#"{"retCode":0,"retMsg":"OK","result":{"category":"linear","list":[
        {"symbol":"BTCUSDT","orderId":"5f1a","side":"Buy","orderType":"Limit","orderStatus":"New",
         "timeInForce":"GTC","qty":"0.2","price":"59000","triggerPrice":"","takeProfit":"62000",
         "stopLoss":"","reduceOnly":"false","createdTime":"1672383903000","updatedTime":"1672383903000"},
        {"symbol":"ETHUSDT","orderId":"5f1b","side":"Sell","orderType":"Market","orderStatus":"Untriggered",
         "qty":"1","price":"","triggerPrice":"2900","reduceOnly":true}
    ]}}"#;

    /// A spot answer, as Bybit sent one for `/v5/order/realtime?category=spot&openOnly=0`: the first
    /// row is a live spot order (a resting BTCUSDT sell), the fields this adapter does not read
    /// trimmed out, and the second keeps only what every answer carries. A spot order states
    /// `reduceOnly`, `takeProfit` and `stopLoss` — `false`, `"0"`, `"0"` — and has no `tpslMode`,
    /// and the answer's own `category` is the only thing that tells the two markets apart.
    pub(crate) const SPOT_ORDERS: &str = r#"{"retCode":0,"retMsg":"OK","result":{"category":"spot","list":[
        {"symbol":"BTCUSDT","orderId":"2364636260137702912","orderLinkId":"CAPISA7lriw","side":"Sell",
         "orderType":"Limit","orderStatus":"New","timeInForce":"GTC","qty":"0.001591",
         "price":"53310.1","avgPrice":"0.0","triggerPrice":"0.0","takeProfit":"0","stopLoss":"0",
         "cumExecQty":"0","leavesQty":"0.001591","cumFeeDetail":{},"reduceOnly":false,
         "positionIdx":0,"isLeverage":"0","basePrice":"47681.4",
         "createdTime":"1796622608617","updatedTime":"1796622608619"},
        {"symbol":"ETHUSDT","orderId":"2357086793670855936","side":"Buy","orderType":"Limit",
         "orderStatus":"New","timeInForce":"GTC","qty":"0.05","price":"1900",
         "createdTime":"1795722642083","updatedTime":"1795722642399"}
    ]}}"#;

    /// An answer with no position on it.
    pub(crate) const NO_POSITIONS: &str =
        r#"{"retCode":0,"retMsg":"OK","result":{"category":"linear","list":[]}}"#;

    /// An answer with no order on it.
    pub(crate) const NO_ORDERS: &str =
        r#"{"retCode":0,"retMsg":"OK","result":{"category":"linear","list":[]}}"#;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::service::market::venue_account::AccountError;
    use std::path::Path;

    // MARK: Signing

    /// The text the documentation signs for this request.
    #[test]
    fn the_demo_is_its_own_host_beside_mainnet_and_testnet() {
        // Verified against Bybit: a demo key answers on api-demo.bybit.com and nowhere else.
        assert_eq!(host(Network::Demo), "https://api-demo.bybit.com");
        assert_eq!(host(Network::Mainnet), "https://api.bybit.com");
        assert_eq!(host(Network::Testnet), "https://api-testnet.bybit.com");
    }

    #[test]
    fn the_signed_text_is_the_documented_one() {
        assert_eq!(
            signable(
                1_658_384_314_791,
                "XXXXXXXXXX",
                5_000,
                "category=option&symbol=BTC-29JUL22-25000-C"
            ),
            "1658384314791XXXXXXXXXX5000category=option&symbol=BTC-29JUL22-25000-C"
        );
        // A JSON body is signed the same way, exactly as sent: the trading layer's rule.
        assert_eq!(
            signable(1, "K", 5_000, r#"{"symbol":"BTCUSDT"}"#),
            r#"1K5000{"symbol":"BTCUSDT"}"#
        );
    }

    /// The documentation publishes the signature of that text (`410e0f38…`) but not the secret it
    /// signs with, so the published digest cannot be reproduced here. What is checked instead: the
    /// documented text above, and this digest, computed independently with .NET's HMAC-SHA256 over
    /// the same text with the secret Bybit's samples use. A change to the signing rule breaks it.
    #[test]
    fn the_signature_of_the_documented_request_is_hmac_sha256_lower_case_hex() {
        let signed = signature(
            "YYYYYYYYYY",
            1_658_384_314_791,
            "XXXXXXXXXX",
            5_000,
            Payload::Query("category=option&symbol=BTC-29JUL22-25000-C"),
        );
        assert_eq!(
            signed,
            "37813c67fafb3017e92354eb88f218e7e52a98f9f5eb74cfcf0b21f17edb143b"
        );
        assert_eq!(signed.len(), 64);
        assert!(
            signed
                .chars()
                .all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c))
        );
    }

    /// RFC 4231, test case 2: the digest every HMAC-SHA256 must agree with.
    #[test]
    fn the_digest_matches_rfc_4231() {
        assert_eq!(
            hmac_sha256_hex("Jefe", "what do ya want for nothing?"),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
    }

    #[test]
    fn a_query_and_a_json_body_of_the_same_text_sign_alike() {
        // Bybit's rule does not differ between the two; only the text does.
        assert_eq!(
            signature("s", 7, "k", 5_000, Payload::Query("a=1")),
            signature("s", 7, "k", 5_000, Payload::Json("a=1"))
        );
        assert_ne!(
            signature("s", 7, "k", 5_000, Payload::Query("a=1")),
            signature("s", 8, "k", 5_000, Payload::Query("a=1"))
        );
        assert_ne!(
            signature("s", 7, "k", 5_000, Payload::Query("a=1")),
            signature("t", 7, "k", 5_000, Payload::Query("a=1"))
        );
    }

    #[test]
    fn the_network_picks_its_host() {
        assert_eq!(host(Network::Mainnet), "https://api.bybit.com");
        assert_eq!(host(Network::Testnet), "https://api-testnet.bybit.com");
        assert_eq!(Network::parse("mainnet"), Some(Network::Mainnet));
        assert_eq!(Network::parse(" TESTNET "), Some(Network::Testnet));
    }

    // MARK: Answers

    const WALLET: &str = r#"{"retCode":0,"retMsg":"OK","result":{"list":[{
        "accountType":"UNIFIED",
        "totalEquity":"15234.56",
        "totalWalletBalance":"15000.00",
        "totalAvailableBalance":"12000.10",
        "coin":[
            {"coin":"USDT","walletBalance":"10000","equity":"10100.5","usdValue":"10100.5","availableToWithdraw":"9000"},
            {"coin":"BTC","walletBalance":"0.1","equity":"0.1","usdValue":"5134.06"}
        ]
    }]},"retExtInfo":{},"time":1671017382656}"#;

    /// The answer a unified account really gives: the fields it does not report arrive as empty
    /// strings, `availableToWithdraw` and `totalAvailableBalance` among them.
    const UNIFIED_WALLET: &str = r#"{"retCode":0,"retMsg":"OK","result":{"list":[{
        "accountType":"UNIFIED",
        "totalEquity":"988.68",
        "totalWalletBalance":"988.68",
        "totalAvailableBalance":"",
        "totalMarginBalance":"",
        "coin":[
            {"coin":"USDT","walletBalance":"63.64155708","equity":"63.64155708",
             "usdValue":"63.57","availableToWithdraw":"","locked":"39.5824"},
            {"coin":"BTC","walletBalance":"0.00642569","equity":"0.00642569",
             "usdValue":"385.02","availableToWithdraw":"","locked":"0.01"}
        ]
    }]}}"#;

    #[test]
    fn the_wallet_reads_its_totals_and_coins() {
        let wallet = parse_wallet(WALLET).expect("a wallet");
        assert_eq!(wallet.total_equity, 15_234.56);
        assert_eq!(wallet.total_wallet_balance, 15_000.0);
        assert_eq!(wallet.total_available_balance, Some(12_000.10));
        assert_eq!(wallet.coins.len(), 2);
        assert_eq!(wallet.coins[0].coin, "USDT");
        assert_eq!(wallet.coins[0].equity, 10_100.5);
        assert_eq!(wallet.coins[0].available_to_withdraw, Some(9_000.0));
        assert_eq!(
            wallet.coins[1].available_to_withdraw, None,
            "the field is absent, which is not a zero"
        );
        // What it holds, having reported no locked part.
        assert_eq!(wallet.coins[1].available(), 0.1);
    }

    #[test]
    fn a_unified_answer_reports_no_withdrawable_amount_and_the_free_part_is_worked_out() {
        let wallet = parse_wallet(UNIFIED_WALLET).expect("a wallet");
        assert_eq!(
            wallet.total_available_balance, None,
            "sent as an empty string"
        );
        assert_eq!(wallet.coins[0].available_to_withdraw, None);
        // 63.64155708 − 39.5824 locked in orders, to the cent of the field itself.
        assert!((wallet.coins[0].available() - 24.05915708).abs() < 1e-9);
        // Locked more than the balance holds: nothing is free, and never a negative.
        assert_eq!(wallet.coins[1].available(), 0.0);
    }

    use super::fixtures::{NO_ORDERS, ORDERS, POSITIONS, SPOT_ORDERS};

    #[test]
    fn positions_keep_closed_ones_apart_and_read_the_numbers() {
        let positions = parse_positions(POSITIONS).expect("positions");
        assert_eq!(positions.len(), 2);
        let open = positions[0].clone();
        assert!(open.is_open() && open.side.is_long());
        assert_eq!(open.side_label(), "Long");
        assert_eq!(open.size, 0.5);
        assert_eq!(open.mark_price, 61_000.0);
        assert_eq!(open.unrealised_pnl, 500.25);
        assert_eq!(open.leverage, 10.0);
        assert_eq!(open.liq_price, 55_000.0);
        assert_eq!(open.created_time, 1_672_383_903_000);
        assert!(!positions[1].is_open(), "size 0 is a closed position");
        assert!(!positions[1].side.is_long());
        assert_eq!(positions[1].side_label(), "Short");
        let snapshot = AccountSnapshot {
            venue: Venue::Bybit,
            network: Network::Mainnet,
            wallet: WalletBalance::default(),
            positions,
            orders: Vec::new(),
            api_key: ApiKeyInfo::default(),
            fetched_at_ms: 0,
        };
        assert_eq!(snapshot.open_positions().len(), 1);
        assert_eq!(snapshot.unrealised_pnl(), 500.25);
    }

    #[test]
    fn open_orders_read_their_own_fields() {
        let orders = parse_orders(ORDERS).expect("orders");
        assert_eq!(orders.len(), 2);
        for order in &orders {
            assert_eq!(
                order.category,
                OrderCategory::Linear,
                "the answer says `linear`"
            );
        }
        assert_eq!(orders[0].side_label(), "Buy");
        assert_eq!(orders[0].order_type, "Limit");
        assert_eq!(orders[0].time_in_force, "GTC");
        assert_eq!(orders[0].qty, 0.2);
        assert_eq!(orders[0].price, 59_000.0);
        assert_eq!(orders[0].take_profit, 62_000.0);
        assert!(!orders[0].reduce_only);
        assert_eq!(orders[0].order_id, "5f1a");
        assert_eq!(orders[1].side_label(), "Sell");
        assert!(orders[1].reduce_only);
        assert_eq!(orders[1].trigger_price, 2_900.0);
        assert_eq!(orders[1].created_time, 0, "the field is absent");
        // An answer that names no order carries no name back.
        assert_eq!(orders[1].client_id, "", "Bybit reported none");
        // The name the sheet gave an order comes back as it was sent.
        let named = r#"{"retCode":0,"retMsg":"OK","result":{"category":"linear","list":[
            {"symbol":"BTCUSDT","orderId":"5f1c","orderLinkId":"svechka-1-t2","side":"Buy",
             "orderType":"Limit","orderStatus":"New","qty":"0.1","price":"59000"}
        ]}}"#;
        let named = parse_orders(named).expect("a named order");
        assert_eq!(named[0].client_id, "svechka-1-t2");
        assert_eq!(named[0].order_id, "5f1c", "the exchange's id is its own");
        // A trailing exit names its own kind: its trigger is not a fixed stop the chart may draw.
        let trailing = r#"{"retCode":0,"retMsg":"OK","result":{"category":"linear","list":[
            {"symbol":"TWTUSDT","orderId":"trail","side":"Buy","orderType":"Market",
             "orderStatus":"Untriggered","qty":"2148.9","triggerPrice":"0.2356",
             "stopOrderType":"TrailingProfit","reduceOnly":true},
            {"symbol":"TWTUSDT","orderId":"sl","side":"Buy","orderType":"Market",
             "orderStatus":"Untriggered","qty":"2148.9","triggerPrice":"0.238",
             "stopOrderType":"StopLoss","reduceOnly":true}
        ]}}"#;
        let trailing = parse_orders(trailing).expect("trailing and stop orders");
        assert!(trailing[0].trailing, "TrailingProfit is the exchange's trailing exit");
        assert!(!trailing[1].trailing, "a plain stop loss is a fixed level");
    }

    /// A spot order carries no `tpslMode` and no position to close, and the answer may state
    /// `reduceOnly`, `takeProfit` and `stopLoss` as zeros or leave them out: neither shape is a
    /// parse failure, and both are orders of the answer's own category.
    #[test]
    fn a_spot_order_reads_as_spot_without_the_fields_only_a_contract_has() {
        let orders = parse_orders(SPOT_ORDERS).expect("spot orders");
        assert_eq!(orders.len(), 2);
        for order in &orders {
            assert_eq!(
                order.category,
                OrderCategory::Spot,
                "the answer says `spot`"
            );
        }
        let resting = &orders[0];
        assert_eq!(resting.symbol, "BTCUSDT");
        // A spot order's id is a number wider than a double: it stays the string Bybit sent.
        assert_eq!(resting.order_id, "2364636260137702912");
        // A spot answer carries the name the sheet gave the order, as the other category's does.
        assert_eq!(resting.client_id, "CAPISA7lriw");
        assert_eq!(resting.side_label(), "Sell");
        assert_eq!(resting.order_type, "Limit");
        assert_eq!(resting.order_status, "New");
        assert_eq!(resting.qty, 0.001591);
        assert_eq!(resting.price, 53_310.1);
        assert_eq!(resting.created_time, 1_796_622_608_617);
        // The zeros a spot answer states read as zeros, not as a missing field.
        assert_eq!(resting.take_profit, 0.0);
        assert_eq!(resting.stop_loss, 0.0);
        assert!(!resting.reduce_only);
        // The row that omits them reads as one more spot order, with every absent field empty.
        let minimal = &orders[1];
        assert_eq!(minimal.symbol, "ETHUSDT");
        assert_eq!(minimal.side_label(), "Buy");
        assert_eq!(minimal.take_profit, 0.0);
        assert_eq!(minimal.stop_loss, 0.0);
        assert!(!minimal.reduce_only);
        assert_eq!(minimal.trigger_price, 0.0);
        assert_eq!(minimal.updated_time, 1_795_722_642_399);
    }

    /// The account reads both categories and hands one list to the chart: every order says which
    /// market it works in, so the spot ones can be told from the perpetuals' at any later point.
    #[test]
    fn the_two_categories_make_one_snapshot() {
        let linear = parse_orders(ORDERS).expect("linear");
        let spot = parse_orders(SPOT_ORDERS).expect("spot");
        let merged = merged_orders([Ok(linear.clone()), Ok(spot.clone())]).expect("both answers");
        assert_eq!(merged.len(), linear.len() + spot.len());
        assert_eq!(
            merged
                .iter()
                .filter(|order| order.category == OrderCategory::Linear)
                .count(),
            linear.len()
        );
        assert_eq!(
            merged
                .iter()
                .filter(|order| order.category == OrderCategory::Spot)
                .count(),
            spot.len()
        );
        let snapshot = AccountSnapshot {
            venue: Venue::Bybit,
            network: Network::Mainnet,
            wallet: WalletBalance::default(),
            positions: Vec::new(),
            orders: merged,
            api_key: ApiKeyInfo::default(),
            fetched_at_ms: 0,
        };
        assert_eq!(snapshot.orders.len(), 4);
        assert!(
            snapshot
                .orders
                .iter()
                .any(|order| order.symbol == "BTCUSDT" && order.category == OrderCategory::Spot)
        );
    }

    /// A category that could not be read costs its own list; reading neither is the error, and it
    /// is reported rather than answered with an empty account.
    #[test]
    fn one_refused_category_keeps_the_other_and_a_total_refusal_is_an_error() {
        let refused = AccountError::Rejected {
            code: 10_006,
            message: "Spot trading is not enabled for this account".to_owned(),
        };
        let linear = parse_orders(ORDERS).expect("linear");
        let spot = parse_orders(SPOT_ORDERS).expect("spot");
        assert_eq!(
            merged_orders([Ok(linear.clone()), Err(refused.clone())]),
            Ok(linear.clone())
        );
        assert_eq!(
            merged_orders([Err(refused.clone()), Ok(spot.clone())]),
            Ok(spot.clone())
        );
        // An empty answer of one category is an answer, not a failure.
        let none = parse_orders(NO_ORDERS).expect("no orders");
        assert_eq!(merged_orders([Ok(linear.clone()), Ok(none)]), Ok(linear));
        assert_eq!(
            merged_orders([Err(refused.clone()), Err(refused.clone())]),
            Err(refused)
        );
    }

    /// The requests themselves: the perpetuals' read is narrowed to the USDT-settled markets, a
    /// spot read names no settle coin, and both ask for the working orders alone.
    #[test]
    fn each_category_asks_for_itself() {
        assert_eq!(
            orders_query(OrderCategory::Linear),
            "category=linear&settleCoin=USDT&openOnly=0&limit=50"
        );
        assert_eq!(
            orders_query(OrderCategory::Spot),
            "category=spot&openOnly=0&limit=50"
        );
        assert!(
            !orders_query(OrderCategory::Spot).contains("settleCoin"),
            "a spot order trades the coin itself: no settle coin narrows it"
        );
        // `openOnly` runs the other way at Bybit (`1` is the finished orders): the working ones are
        // asked for by name.
        for category in OrderCategory::ALL {
            assert!(orders_query(category).contains(OPEN_ONLY), "{category:?}");
        }
    }

    /// An answer that does not say which category its rows are is not readable as either.
    #[test]
    fn an_order_answer_without_a_category_is_not_read() {
        let unlabelled = r#"{"retCode":0,"retMsg":"OK","result":{"list":[
            {"symbol":"BTCUSDT","orderId":"5f1a","side":"Buy","orderType":"Limit","qty":"1"}
        ]}}"#;
        assert!(parse_orders(unlabelled).is_err());
        let unknown = r#"{"retCode":0,"retMsg":"OK","result":{"category":"inverse","list":[]}}"#;
        let error = parse_orders(unknown).expect_err("`inverse` is not a category here");
        assert!(error.to_string().contains("inverse"), "{error}");
    }

    const API_KEY: &str = r#"{"retCode":0,"retMsg":"OK","result":{
        "id":"12345","note":"reader","apiKey":"XXXXXXXXXX","readOnly":1,
        "permissions":{"ContractTrade":["Order","Position"],"Spot":["SpotTrade"],
                       "Wallet":[],"Options":[],"Derivatives":[],"Exchange":["ExchangeHistory"],
                       "CopyTrading":[]},
        "ips":["1.2.3.4"],"deadlineDay":-1,"expiredAt":"","unified":1,"uta":0
    }}"#;

    #[test]
    fn the_key_says_what_it_may_do() {
        let key = parse_api_key(API_KEY).expect("a key");
        assert!(key.read_only);
        assert_eq!(key.permissions, ["ContractTrade", "Exchange", "Spot"]);
        assert!(key.ip_whitelist);
        assert_eq!(key.expiry, None);
        assert_eq!(key.note, "reader");

        let open = r#"{"retCode":0,"result":{"readOnly":0,"permissions":{},"ips":["*"]}}"#;
        let key = parse_api_key(open).expect("a key");
        assert!(!key.read_only);
        assert!(key.permissions.is_empty());
        assert!(!key.ip_whitelist, "`*` is every address");
        assert_eq!(key.expiry, None);

        let dated = r#"{"retCode":0,"result":{"expiredAt":"2026-11-30T00:00:00.000Z"}}"#;
        assert_eq!(
            parse_api_key(dated).unwrap().expiry.as_deref(),
            Some("2026-11-30")
        );
    }

    #[test]
    fn a_refusal_is_bybits_code_and_message() {
        let refused = r#"{"retCode":10003,"retMsg":"API key is invalid","result":{}}"#;
        assert_eq!(
            parse_wallet(refused),
            Err(AccountError::Rejected {
                code: 10_003,
                message: "API key is invalid".to_owned(),
            })
        );
        let error = parse_positions(refused).unwrap_err();
        assert!(error.to_string().contains("10003"));
        assert!(parse_orders("not json").is_err());
        assert!(parse_orders(r#"{"retCode":0,"result":{}}"#).is_err());
        assert!(parse_api_key(r#"{"result":{}}"#).is_err());
        // An empty wallet is not an error.
        assert_eq!(
            parse_wallet(r#"{"retCode":0,"result":{"list":[]}}"#),
            Ok(WalletBalance::default())
        );
    }

    #[test]
    fn the_errors_never_carry_a_secret() {
        let client = BybitAccount::new(Network::Mainnet, "the-key", "the-secret");
        for message in [
            AccountError::NoKeys,
            AccountError::Forbidden,
            AccountError::NotImplemented,
            client
                .place_order(&OrderRequest::default())
                .expect_err("no order is sent"),
        ] {
            let text = message.to_string();
            assert!(!text.contains("the-secret"), "{text}");
        }
    }

    // MARK: The live account

    #[test]
    #[ignore = "asks Bybit with the saved key"]
    fn probe_the_live_account() {
        let client = BybitAccount::from_saved(Network::Mainnet).expect("a key");
        println!("local clock {}", crate::clock::now_ms());
        match client.snapshot() {
            Ok(snapshot) => println!(
                "ok: equity {}, positions {}, orders {}",
                snapshot.wallet.total_equity,
                snapshot.positions.len(),
                snapshot.orders.len()
            ),
            Err(error) => println!("failed: {error}"),
        }
    }

    // MARK: The boundary

    fn production(path: &str) -> String {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let text = std::fs::read_to_string(root.join(path)).expect("a source file");
        // A checkout's line endings are not the code's: Windows writes CRLF.
        let (production, _) = text.split_once("\n#[cfg(test)]").unwrap_or((&text, ""));
        production.to_owned()
    }

    /// The `/v5/…` literals a production part names, exactly as written.
    fn paths_in(text: &str) -> Vec<String> {
        text.match_indices("\"/v5/")
            .map(|(at, _)| {
                text[at + 1..]
                    .split('"')
                    .next()
                    .unwrap_or_default()
                    .to_owned()
            })
            .collect()
    }

    /// This panel reads. Nothing in its files may name a write: an order, a transfer, a
    /// withdrawal. The needles are spelled in parts so that this test is not one of the matches,
    /// and a wallet field that happens to hold the word (`availableToWithdraw`) is not one either:
    /// what is looked for is a path a request would go to.
    #[test]
    fn the_panel_files_name_no_write() {
        let needles = [
            concat!("order", "/create"),
            concat!("order", "/cancel"),
            concat!("/v5/asset/with", "draw"),
            concat!("asset", "/transfer"),
            concat!("set-trading-stop"),
            concat!("set-leverage"),
            concat!("switch", "-position"),
        ];
        for path in [
            "src/service/market/bybit_account.rs",
            "src/service/keychain/exchange_keys.rs",
            "src/ui/bybit/mod.rs",
        ] {
            let text = production(path);
            for needle in needles {
                assert!(
                    !text.contains(needle),
                    "{path} names `{needle}`: this panel only reads"
                );
            }
            assert!(
                !text.contains("http::post") && !text.contains("Method::POST"),
                "{path} sends a POST: this panel only reads"
            );
        }
    }

    /// Every request this adapter makes is one of the four reads or the clock's public time.
    #[test]
    fn the_adapter_asks_only_the_four_reads_and_the_clock() {
        let text = production("src/service/market/bybit_account.rs");
        for path in [
            WALLET_PATH,
            POSITIONS_PATH,
            ORDERS_PATH,
            API_KEY_PATH,
            TIME_PATH,
            CLOSED_PATH,
        ] {
            assert!(text.contains(path), "{path} is missing");
        }
        let paths = paths_in(&text);
        let expected = [
            WALLET_PATH,
            POSITIONS_PATH,
            ORDERS_PATH,
            API_KEY_PATH,
            TIME_PATH,
            // The trade history: a page of trades that ended, read by the account panel and the
            // account page's own history card.
            CLOSED_PATH,
        ];
        for path in expected {
            assert!(
                paths.iter().any(|found| found == path),
                "{path} is not a literal in this file: {paths:?}"
            );
        }
        assert_eq!(paths.len(), expected.len(), "{paths:?}");
    }

    /// The history as `/v5/position/closed-pnl` really writes it: camelCase fields, numbers as
    /// strings. A field name the struct does not expect is not an error — it reads as zero — so a
    /// trade whose entry, exit and profit all come out as zero means the names drifted, and this
    /// checks the numbers rather than the shape.
    #[test]
    fn a_closed_trade_keeps_its_prices_and_its_profit() {
        let body = r#"{"retCode":0,"retMsg":"OK","result":{"category":"linear","list":[
            {"symbol":"TWTUSDT","orderType":"Market","side":"Sell","qty":"420.6",
             "avgEntryPrice":"0.2393","avgExitPrice":"0.2380","closedPnl":"-0.5467",
             "createdTime":"1797151000000","updatedTime":"1797152000000"},
            {"symbol":"BTCUSDT","side":"Buy","qty":"0.003","avgEntryPrice":"47486.9",
             "avgExitPrice":"48000.5","closedPnl":"1.5408",
             "createdTime":"1797140000000","updatedTime":"1797140600000"}]}}"#;
        let closed = parse_closed(body).expect("a closed-trade answer");
        assert_eq!(closed.len(), 2);
        let newest = &closed[0];
        assert_eq!(newest.symbol, "TWTUSDT", "newest first");
        assert_eq!(newest.side, Side::Sell);
        assert!((newest.qty - 420.6).abs() < 1e-9);
        assert!((newest.entry - 0.2393).abs() < 1e-9);
        assert!((newest.exit - 0.2380).abs() < 1e-9);
        assert!((newest.profit + 0.5467).abs() < 1e-9, "a loss stays negative");
        assert_eq!(newest.closed_at, 1_797_152_000);
        let older = &closed[1];
        assert_eq!(older.symbol, "BTCUSDT");
        assert_eq!(older.side, Side::Buy);
        assert!((older.entry - 47_486.9).abs() < 1e-9);
        assert!((older.exit - 48_000.5).abs() < 1e-9);
        assert!((older.profit - 1.5408).abs() < 1e-9);
        assert_eq!(older.closed_at, 1_797_140_600);
    }
}
