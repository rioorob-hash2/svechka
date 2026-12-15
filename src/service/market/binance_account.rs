//! Binance's account, read-only: the USDⓈ-M futures wallet's balances, the open positions, the open
//! orders and what the API key itself may do (`/sapi/v1/account/apiRestrictions`).
//!
//! This is one adapter of [`venue_account`], which the panel and the chart read: what comes back
//! from here is Binance's answer in the shapes every exchange's answer takes. Every request is a
//! signed GET: the key in `X-MBX-APIKEY`, `recvWindow` and `timestamp` as query parameters, and the
//! whole query string signed with HMAC-SHA256 under the secret, its lower case hex appended last as
//! `signature`. Nothing in this module sends a write: there is no POST here, no order and no
//! transfer, and the trading layer is a separate subject.
//!
//! A key is read from the Windows Credential Manager (`keychain::exchange_keys`) and never written
//! anywhere: it is not logged, not stored with the snapshot and not part of an error message.
//!
//! Requests are stamped with Binance's clock rather than this machine's ([`exchange_clock`]):
//! Binance refuses a timestamp too far from its server (`-1021`), so a computer whose clock runs
//! fast cannot sign a read at all. A machine that cannot be told still signs with its own clock.
//!
//! Answers carry no envelope — the wallet is the body itself — and a refusal is a body of
//! `{"code": -2015, "msg": "…"}`, which is what [`AccountError::Rejected`] reports. A region
//! Binance does not serve answers HTTP 403, which is [`AccountError::Forbidden`].
//!
//! [`venue_account`]: crate::service::market::venue_account

use crate::service::keychain::exchange_keys;
use crate::service::market::exchange_clock;
use crate::service::market::venue_account::{
    AccountError, AccountSnapshot, ApiKeyInfo, CoinBalance, Network, OpenOrder, OrderCategory,
    Position, ReadOnlyAccount, Side, Venue, WalletBalance,
};
use crate::service::net::http;
use hmac::{Hmac, Mac};
use serde::{Deserialize, Deserializer};
use serde_json::Value;
use sha2::Sha256;

/// How long a request stays valid at Binance's end, in milliseconds: a query parameter here, where
/// Bybit makes it a header.
pub const RECV_WINDOW_MS: u64 = 5_000;

/// Where Binance publishes its own time; public, and signed by nobody.
const TIME_PATH: &str = "/api/v3/time";

/// The futures account: its totals, its assets and its positions.
const WALLET_PATH: &str = "/fapi/v2/account";
/// One row per symbol: the amount, the entry, the mark, the leverage and the liquidation price.
const POSITIONS_PATH: &str = "/fapi/v2/positionRisk";
/// Every order still working.
const ORDERS_PATH: &str = "/fapi/v1/openOrders";
/// What the key may do. A spot endpoint, served by the spot host and not the futures one.
const API_KEY_PATH: &str = "/sapi/v1/account/apiRestrictions";

// MARK: Environment

fn host(network: Network) -> &'static str {
    match network {
        Network::Mainnet => "https://fapi.binance.com",
        Network::Testnet => "https://testnet.binancefuture.com",
        // Binance has no demo account of Bybit's kind, and `Venue::networks` keeps this network
        // out of the picker; a client for it reads as the testnet rather than inventing a host.
        Network::Demo => "https://testnet.binancefuture.com",
    }
}

/// The spot host of the same network: [`API_KEY_PATH`] exists only on the spot API, and a testnet
/// key is known only to the testnet's spot API. Reading it from the mainnet spot host would answer
/// for an account that is not the one the panel is showing.
fn spot_host(network: Network) -> &'static str {
    match network {
        Network::Mainnet => "https://api.binance.com",
        Network::Testnet => "https://testnet.binance.vision",
        Network::Demo => "https://testnet.binance.vision",
    }
}

// MARK: Signing

/// The text a request signs: the query exactly as it is sent, then `recvWindow` and `timestamp`.
/// Binance's signature covers the whole query string, in the order it is sent, and these two are
/// query parameters rather than headers, so a reader has no second rule to get wrong.
pub fn signable(query: &str, timestamp_ms: i64, recv_window_ms: u64) -> String {
    if query.is_empty() {
        format!("recvWindow={recv_window_ms}&timestamp={timestamp_ms}")
    } else {
        format!("{query}&recvWindow={recv_window_ms}&timestamp={timestamp_ms}")
    }
}

/// HMAC-SHA256 of the request's text with the secret, as lower case hex (`signature`).
pub fn signature(secret: &str, query: &str, timestamp_ms: i64, recv_window_ms: u64) -> String {
    hmac_sha256_hex(secret, &signable(query, timestamp_ms, recv_window_ms))
}

/// The query to send: the caller's parameters, the two stamps, and the signature last, so what
/// follows `?` is exactly the text that was signed with its digest appended.
pub fn signed_query(secret: &str, query: &str, timestamp_ms: i64, recv_window_ms: u64) -> String {
    let text = signable(query, timestamp_ms, recv_window_ms);
    format!(
        "{text}&signature={}",
        signature(secret, query, timestamp_ms, recv_window_ms)
    )
}

/// The digest itself, which is what RFC 4231 specifies: any HMAC-SHA256 must agree with it.
fn hmac_sha256_hex(secret: &str, text: &str) -> String {
    // HMAC accepts a key of any length: this construction cannot fail.
    let mut mac =
        Hmac::<Sha256>::new_from_slice(secret.as_bytes()).expect("HMAC takes a key of any length");
    mac.update(text.as_bytes());
    hex(mac.finalize().into_bytes())
}

/// Lower case hex, two characters per byte: the form Binance signs and publishes in.
fn hex(bytes: impl AsRef<[u8]>) -> String {
    use std::fmt::Write as _;
    bytes.as_ref().iter().fold(String::new(), |mut text, byte| {
        // Writing into a `String` cannot fail.
        let _ = write!(text, "{byte:02x}");
        text
    })
}

/// Binance's own time out of a [`TIME_PATH`] answer: the milliseconds of `serverTime`.
pub fn parse_server_time(body: &str) -> Option<i64> {
    let value: Value = serde_json::from_str(body).ok()?;
    value.get("serverTime").and_then(Value::as_i64)
}

// MARK: Answers

/// The body of a read, or Binance's refusal. A successful answer is the data itself — Binance
/// wraps nothing — so a body carrying `code` is an error rather than a payload.
fn payload_of(body: &str) -> Result<Value, AccountError> {
    let value: Value =
        serde_json::from_str(body).map_err(|error| AccountError::Data(error.to_string()))?;
    let Some(code) = value.get("code").and_then(Value::as_i64) else {
        return Ok(value);
    };
    let message = value
        .get("msg")
        .and_then(Value::as_str)
        .filter(|message| !message.is_empty())
        .unwrap_or("the request failed");
    Err(AccountError::Rejected {
        code,
        message: message.to_owned(),
    })
}

/// Numbers arrive as strings (`"12.5"`) and as numbers, and a field that is not there is zero.
fn number<'de, D: Deserializer<'de>>(deserializer: D) -> Result<f64, D::Error> {
    let value = Value::deserialize(deserializer)?;
    Ok(match value {
        Value::String(text) => text.trim().parse().unwrap_or(0.0),
        Value::Number(number) => number.as_f64().unwrap_or(0.0),
        _ => 0.0,
    })
}

/// A number Binance may leave out: an empty string or a missing field is not a zero the table
/// could show.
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

/// A timestamp: milliseconds since the epoch, as Binance numbers them.
fn millis<'de, D: Deserializer<'de>>(deserializer: D) -> Result<i64, D::Error> {
    let value = Value::deserialize(deserializer)?;
    Ok(match value {
        Value::String(text) => text.trim().parse().unwrap_or(0),
        Value::Number(number) => number.as_i64().unwrap_or(0),
        _ => 0,
    })
}

/// A flag: `true`/`false` on these answers, and `0`/`1` or `"true"`/`"false"` where a field is
/// spelled as a number or a string. A field that is not there is false.
fn flag<'de, D: Deserializer<'de>>(deserializer: D) -> Result<bool, D::Error> {
    let value = Value::deserialize(deserializer)?;
    Ok(match value {
        Value::Bool(flag) => flag,
        Value::Number(number) => number.as_f64().unwrap_or(0.0) != 0.0,
        Value::String(text) => matches!(text.trim().to_ascii_lowercase().as_str(), "true" | "1"),
        _ => false,
    })
}

/// An identifier Binance sends as a number (`orderId`) and repeats as a string elsewhere; the
/// panel shows it as text either way.
fn id_text<'de, D: Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
    let value = Value::deserialize(deserializer)?;
    Ok(match value {
        Value::String(text) => text,
        Value::Number(number) => number.to_string(),
        _ => String::new(),
    })
}

/// One asset of the futures wallet, as Binance spells it.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawAsset {
    #[serde(default)]
    asset: String,
    #[serde(default, deserialize_with = "number")]
    wallet_balance: f64,
    #[serde(default, deserialize_with = "number")]
    available_balance: f64,
    /// The wallet plus this asset's unrealised P&L; absent on some answers, hence
    /// [`optional_number`].
    #[serde(default, deserialize_with = "optional_number")]
    margin_balance: Option<f64>,
}

/// The futures account as `WALLET_PATH` answers it. Its `positions` list is the same one
/// [`POSITIONS_PATH`] answers with, read there instead so the panel has one source per row.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawAccount {
    #[serde(default, deserialize_with = "number")]
    total_wallet_balance: f64,
    #[serde(default, deserialize_with = "number")]
    total_margin_balance: f64,
    #[serde(default, deserialize_with = "optional_number")]
    available_balance: Option<f64>,
    #[serde(default)]
    assets: Vec<RawAsset>,
}

/// One position, as Binance spells it.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawPosition {
    #[serde(default)]
    symbol: String,
    /// Signed: a negative amount is a short.
    #[serde(default, deserialize_with = "number")]
    position_amt: f64,
    #[serde(default, deserialize_with = "number")]
    entry_price: f64,
    #[serde(default, deserialize_with = "number")]
    mark_price: f64,
    /// Binance spells this one field with a capital `R`.
    #[serde(default, rename = "unRealizedProfit", deserialize_with = "number")]
    unrealised_pnl: f64,
    #[serde(default, deserialize_with = "number")]
    liquidation_price: f64,
    #[serde(default, deserialize_with = "number")]
    leverage: f64,
    /// `BOTH` on a one-way account, `LONG` or `SHORT` when the account is hedged.
    #[serde(default)]
    position_side: String,
    #[serde(default, deserialize_with = "millis")]
    update_time: i64,
}

/// One open order, as Binance spells it.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawOrder {
    #[serde(default)]
    symbol: String,
    #[serde(default, deserialize_with = "id_text")]
    order_id: String,
    #[serde(default)]
    side: String,
    #[serde(default, rename = "type")]
    order_type: String,
    #[serde(default)]
    status: String,
    #[serde(default)]
    time_in_force: String,
    #[serde(default, deserialize_with = "number")]
    orig_qty: f64,
    #[serde(default, deserialize_with = "number")]
    price: f64,
    /// Where a conditional order triggers; zero on the ones that do not.
    #[serde(default, deserialize_with = "number")]
    stop_price: f64,
    #[serde(default, deserialize_with = "flag")]
    reduce_only: bool,
    #[serde(default, deserialize_with = "millis")]
    time: i64,
    #[serde(default, deserialize_with = "millis")]
    update_time: i64,
}

/// The API key as the restrictions endpoint describes it.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawApiKey {
    #[serde(default, deserialize_with = "flag")]
    ip_restrict: bool,
    #[serde(default, deserialize_with = "flag")]
    enable_reading: bool,
    #[serde(default, deserialize_with = "flag")]
    enable_spot_and_futures_trading: bool,
    #[serde(default, deserialize_with = "flag")]
    enable_withdrawals: bool,
}

/// The direction of a position: the account's own side when it is hedged, and the sign of the
/// amount on a one-way account, whose only `positionSide` is `BOTH`.
fn side_of(position_side: &str, amount: f64) -> Side {
    match position_side.trim().to_ascii_uppercase().as_str() {
        "LONG" => Side::Buy,
        "SHORT" => Side::Sell,
        _ if amount < 0.0 => Side::Sell,
        _ => Side::Buy,
    }
}

/// The dollar worth of one asset. The futures account reports no price per asset, so a dollar
/// stablecoin is worth its own balance and any other coin has no value here rather than a guessed
/// one.
fn usd_value_of(asset: &str, amount: f64) -> f64 {
    let asset = asset.trim();
    let is_dollar = ["USDT", "USDC", "BUSD"]
        .into_iter()
        .any(|dollar| asset.eq_ignore_ascii_case(dollar));
    if is_dollar { amount } else { 0.0 }
}

pub fn parse_wallet(body: &str) -> Result<WalletBalance, AccountError> {
    let account = payload_of(body)?;
    if !account.get("assets").is_some_and(Value::is_array) {
        return Err(AccountError::Data("expected an asset list".to_owned()));
    }
    let raw: RawAccount =
        serde_json::from_value(account).map_err(|error| AccountError::Data(error.to_string()))?;
    Ok(WalletBalance {
        // The margin balance is this wallet plus what the open positions are worth right now,
        // which is the equity the panel shows.
        total_equity: raw.total_margin_balance,
        total_wallet_balance: raw.total_wallet_balance,
        total_available_balance: raw.available_balance,
        coins: raw
            .assets
            .into_iter()
            .map(|asset| {
                let usd_value = usd_value_of(&asset.asset, asset.wallet_balance);
                CoinBalance {
                    coin: asset.asset,
                    wallet_balance: asset.wallet_balance,
                    // The account reports no equity per asset: the margin balance is the equity
                    // when positions move it, and the balance itself when there are none.
                    equity: asset.margin_balance.unwrap_or(asset.wallet_balance),
                    usd_value,
                    // What may be used on the futures side is `availableBalance`, which is exactly
                    // what a person looking at the row wants to know.
                    available_to_withdraw: Some(asset.available_balance),
                    // The rest of the balance is held for positions and working orders.
                    locked: (asset.wallet_balance - asset.available_balance).max(0.0),
                }
            })
            .collect(),
    })
}

/// Every position of an answer, the ones already closed included: Binance keeps a symbol whose
/// position is gone on the list with its amount at zero.
pub fn parse_positions(body: &str) -> Result<Vec<Position>, AccountError> {
    let rows = payload_of(body)?;
    let rows = rows
        .as_array()
        .ok_or_else(|| AccountError::Data("expected a position list".to_owned()))?;
    rows.iter()
        .map(|row| {
            let raw: RawPosition = serde_json::from_value(row.clone())
                .map_err(|error| AccountError::Data(error.to_string()))?;
            let size = raw.position_amt.abs();
            Ok(Position {
                symbol: raw.symbol,
                side: side_of(&raw.position_side, raw.position_amt),
                size,
                avg_price: raw.entry_price,
                mark_price: raw.mark_price,
                position_value: size * raw.mark_price,
                unrealised_pnl: raw.unrealised_pnl,
                leverage: raw.leverage,
                liq_price: raw.liquidation_price,
                // Binance keeps a position's take profit and stop loss on their own TP/SL orders
                // under `/fapi/v1/openOrders`, which this reader does not ask for.
                take_profit: 0.0,
                stop_loss: 0.0,
                // A trailing stop is a position's own setting on Binance too, and this reader does
                // not ask for it: nothing is invented here.
                trailing_stop: 0.0,
                // `positionRisk` reports when the position last changed, not when it opened.
                created_time: 0,
                updated_time: raw.update_time,
            })
        })
        .collect()
}

pub fn parse_orders(body: &str) -> Result<Vec<OpenOrder>, AccountError> {
    let rows = payload_of(body)?;
    let rows = rows
        .as_array()
        .ok_or_else(|| AccountError::Data("expected an order list".to_owned()))?;
    rows.iter()
        .map(|row| {
            let raw: RawOrder = serde_json::from_value(row.clone())
                .map_err(|error| AccountError::Data(error.to_string()))?;
            Ok(OpenOrder {
                symbol: raw.symbol,
                order_id: raw.order_id,
                // The reader does not ask Binance for the client id: the column stays empty.
                client_id: String::new(),
                // Every order here comes from the USDⓈ-M futures endpoint: this account trades
                // contracts, and a spot order is not among what it reads.
                category: OrderCategory::Linear,
                side: Side::of(&raw.side),
                order_type: raw.order_type,
                order_status: raw.status,
                time_in_force: raw.time_in_force,
                qty: raw.orig_qty,
                price: raw.price,
                trigger_price: raw.stop_price,
                // As on a position: Binance's take profit and stop loss are orders of their own,
                // and this reader asks for the working ones only.
                take_profit: 0.0,
                stop_loss: 0.0,
                reduce_only: raw.reduce_only,
                trailing: false,
                created_time: raw.time,
                updated_time: raw.update_time,
            })
        })
        .collect()
}

pub fn parse_api_key(body: &str) -> Result<ApiKeyInfo, AccountError> {
    let raw: RawApiKey = serde_json::from_value(payload_of(body)?)
        .map_err(|error| AccountError::Data(error.to_string()))?;
    // The panel says what the key may do, so only the permissions it holds are named — and
    // withdrawals are named because that is exactly what a person must see a key is allowed to do.
    let mut permissions: Vec<String> = [
        (raw.enable_reading, "Reading"),
        (raw.enable_spot_and_futures_trading, "Futures trading"),
        (raw.enable_withdrawals, "Withdrawals"),
    ]
    .into_iter()
    .filter(|(held, _)| *held)
    .map(|(_, name)| name.to_owned())
    .collect();
    permissions.sort();
    Ok(ApiKeyInfo {
        // The restrictions answer names no key and carries no note for it: the masked key the
        // panel already shows is the only identification there is.
        id: String::new(),
        note: String::new(),
        read_only: !raw.enable_spot_and_futures_trading
            && !raw.enable_withdrawals
            && raw.enable_reading,
        permissions,
        ip_whitelist: raw.ip_restrict,
        // Binance keys do not expire.
        expiry: None,
    })
}

// MARK: The client

/// A signed read of one Binance account. Holds the key for the requests it makes and for nothing
/// else.
pub struct BinanceAccount {
    network: Network,
    api_key: String,
    api_secret: String,
}

impl BinanceAccount {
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

    /// The account for the key saved for Binance, or [`AccountError::NoKeys`] when nothing is
    /// saved. This is the only way the interface makes one, so a request cannot be sent with an
    /// empty key.
    pub fn from_saved(network: Network) -> Result<Self, AccountError> {
        let credentials =
            exchange_keys::credentials(Venue::Binance, network).ok_or(AccountError::NoKeys)?;
        Ok(Self::new(
            network,
            credentials.api_key,
            credentials.api_secret,
        ))
    }

    /// A signed GET. This is the only request this module makes.
    ///
    /// It is stamped with Binance's clock, not this machine's: the exchange refuses a timestamp
    /// too far from its own server (`-1021`), so a computer whose clock is off could not sign a
    /// read at all. One exchange has one clock, so even the spot read is stamped with the offset
    /// learned from the futures host.
    fn get(&self, base: &str, path: &str) -> Result<String, AccountError> {
        let futures_host = host(self.network);
        let timestamp = exchange_clock::stamp(
            exchange_clock::server_now_ms(
                futures_host,
                &format!("{futures_host}{TIME_PATH}"),
                parse_server_time,
            ),
            crate::clock::now_ms(),
        );
        // A read here carries no parameters of its own: the two stamps are the whole query.
        let query = signed_query(&self.api_secret, "", timestamp, RECV_WINDOW_MS);
        let url = format!("{base}{path}?{query}");
        let headers = [("X-MBX-APIKEY", self.api_key.as_str())];
        http::get_text_keeping_refusal(&url, &headers, http::Retry::Transient)
            .map_err(|error| request_error(error))
    }

    pub fn wallet_balance(&self) -> Result<WalletBalance, AccountError> {
        parse_wallet(&self.get(host(self.network), WALLET_PATH)?)
    }

    /// The USDⓈ-M futures positions; a symbol whose position is closed keeps its row at amount
    /// zero, which the panel filters out.
    pub fn positions(&self) -> Result<Vec<Position>, AccountError> {
        parse_positions(&self.get(host(self.network), POSITIONS_PATH)?)
    }

    pub fn open_orders(&self) -> Result<Vec<OpenOrder>, AccountError> {
        parse_orders(&self.get(host(self.network), ORDERS_PATH)?)
    }

    /// What the key may do: the panel shows it so a key without trading rights is visible. The
    /// answer comes from the spot API, at the spot host of the account's own network.
    pub fn api_key_info(&self) -> Result<ApiKeyInfo, AccountError> {
        parse_api_key(&self.get(spot_host(self.network), API_KEY_PATH)?)
    }
}

/// What a failed request means: a region Binance refuses is its own answer, anything else is the
/// transport.
fn request_error(error: http::Error) -> AccountError {
    match error {
        http::Error::Status(403) => AccountError::Forbidden,
        error => AccountError::Network(error.to_string()),
    }
}

impl ReadOnlyAccount for BinanceAccount {
    fn venue(&self) -> Venue {
        Venue::Binance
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
            venue: Venue::Binance,
            network: self.network,
            wallet: self.wallet_balance()?,
            positions: self.positions()?,
            orders: self.open_orders()?,
            api_key: self.api_key_info()?,
            fetched_at_ms: crate::clock::now_ms(),
        })
    }
}

/// The file as written, without the module of its own tests; the split ignores
/// the checkout's line endings, because Windows writes CRLF.
#[cfg(test)]
fn split_at_tests(text: &str) -> String {
    let (production, _) = text.split_once("\n#[cfg(test)]").unwrap_or((text, ""));
    production.to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    // MARK: Signing

    /// The secret and the query Binance's documentation signs with them.
    const DOC_SECRET: &str = "NhqPtmdSJYdKjVHjA7PZj4Mge3R5YNiP1e3UZjInClVN65XAbvqqM6A7H5fATj0j";
    const DOC_QUERY: &str =
        "symbol=LTCBTC&side=BUY&type=LIMIT&timeInForce=GTC&quantity=1&price=0.1";
    /// The whole text that query signs: its parameters, then the two stamps.
    const DOC_SIGNED: &str = concat!(
        "symbol=LTCBTC&side=BUY&type=LIMIT&timeInForce=GTC&quantity=1&price=0.1",
        "&recvWindow=5000&timestamp=1499827319559"
    );

    /// The value Binance publishes for that text, which is exactly what [`signable`] builds: a
    /// change to the order of the stamps or to the digest breaks this.
    #[test]
    fn the_signature_of_binances_documented_request_is_hmac_sha256_lower_case_hex() {
        assert_eq!(signable(DOC_QUERY, 1_499_827_319_559, 5_000), DOC_SIGNED);
        let signed = signature(DOC_SECRET, DOC_QUERY, 1_499_827_319_559, 5_000);
        assert_eq!(
            signed,
            "c8db56825ae71d6d79447849e617115f4a920fa2acdcab2b053c4b2838bd6b71"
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
    fn the_signed_query_appends_the_signature_last_over_the_text_before_it() {
        let signed = signed_query("s3cret", "symbol=BTCUSDT", 7, 5_000);
        let (text, digest) = signed.rsplit_once("&signature=").expect("a signature");
        assert_eq!(text, "symbol=BTCUSDT&recvWindow=5000&timestamp=7");
        assert_eq!(digest, hmac_sha256_hex("s3cret", text));
        assert_eq!(digest, signature("s3cret", "symbol=BTCUSDT", 7, 5_000));

        // The same input signs to the same digest; the secret, the stamps and the query each
        // change it.
        assert_eq!(
            signature("s", "a=1", 7, 5_000),
            signature("s", "a=1", 7, 5_000)
        );
        assert_ne!(
            signature("s", "a=1", 7, 5_000),
            signature("t", "a=1", 7, 5_000)
        );
        assert_ne!(
            signature("s", "a=1", 7, 5_000),
            signature("s", "a=2", 7, 5_000)
        );
        assert_ne!(
            signature("s", "a=1", 7, 5_000),
            signature("s", "a=1", 8, 5_000)
        );
        assert_ne!(
            signature("s", "a=1", 7, 5_000),
            signature("s", "a=1", 7, 4_000)
        );
        // Only what follows `?` is signed: the URL is not part of the text.
        assert_ne!(
            signature("s", "a=1", 7, 5_000),
            signature(
                "s",
                "https://fapi.binance.com/fapi/v2/account?a=1",
                7,
                5_000
            )
        );
        // No parameters of its own: the two stamps are the whole text.
        assert_eq!(signable("", 7, 5_000), "recvWindow=5000&timestamp=7");
    }

    #[test]
    fn the_network_picks_both_hosts() {
        assert_eq!(host(Network::Mainnet), "https://fapi.binance.com");
        assert_eq!(host(Network::Testnet), "https://testnet.binancefuture.com");
        // The key's permissions are a spot endpoint, read from the spot host of the same network.
        assert_eq!(spot_host(Network::Mainnet), "https://api.binance.com");
        assert_eq!(
            spot_host(Network::Testnet),
            "https://testnet.binance.vision"
        );
    }

    // MARK: The clock

    #[test]
    fn binances_own_time_reads_its_server_stamp() {
        assert_eq!(
            parse_server_time(r#"{"serverTime":1671017382656}"#),
            Some(1_671_017_382_656)
        );
        for junk in [
            "",
            "not json",
            "{}",
            r#"{"serverTime":"soon"}"#,
            r#"{"code":-1000,"msg":"junk"}"#,
        ] {
            assert_eq!(parse_server_time(junk), None, "{junk}");
        }
    }

    // MARK: The wallet

    /// A futures account with one dollar coin and one that is not a dollar, as Binance sends it.
    const WALLET: &str = r#"{"feeTier":0,"canTrade":true,"canDeposit":true,"canWithdraw":false,
        "updateTime":0,"totalInitialMargin":"6563.13","totalMaintMargin":"166.64",
        "totalWalletBalance":"10388.88","totalUnrealizedProfit":"5.95",
        "totalMarginBalance":"10394.83","totalPositionInitialMargin":"6563.13",
        "totalOpenOrderInitialMargin":"0","totalCrossWalletBalance":"9798.58",
        "totalCrossUnRealizedPnl":"5.95","availableBalance":"3825.75",
        "maxWithdrawAmount":"3825.75","assets":[
        {"asset":"USDT","walletBalance":"10100.5","unrealizedProfit":"5.95",
         "marginBalance":"10106.45","maintMargin":"166.64","initialMargin":"6563.13",
         "positionInitialMargin":"6563.13","openOrderInitialMargin":"0",
         "crossWalletBalance":"9514.15","crossUnRealizedPnl":"5.95",
         "availableBalance":"3825.75","maxWithdrawAmount":"3825.75","marginAvailable":true,
         "updateTime":0},
        {"asset":"BNB","walletBalance":"0.5","unrealizedProfit":"0","marginBalance":"0",
         "maintMargin":"0","initialMargin":"0","positionInitialMargin":"0",
         "openOrderInitialMargin":"0","crossWalletBalance":"0.5","crossUnRealizedPnl":"0",
         "availableBalance":"0.5","maxWithdrawAmount":"0.5","marginAvailable":true,
         "updateTime":0}],"positions":[]}"#;

    /// An asset Binance did not report a margin balance for.
    const WALLET_WITHOUT_MARGIN: &str = r#"{"totalWalletBalance":"250","totalMarginBalance":"250",
        "availableBalance":"200","assets":[
        {"asset":"USDC","walletBalance":"250","availableBalance":"200"}]}"#;

    #[test]
    fn the_wallet_reads_its_totals_and_coins() {
        let wallet = parse_wallet(WALLET).expect("a wallet");
        assert_eq!(wallet.total_equity, 10_394.83);
        assert_eq!(wallet.total_wallet_balance, 10_388.88);
        assert_eq!(wallet.total_available_balance, Some(3_825.75));
        assert_eq!(wallet.coins.len(), 2);

        let usdt = &wallet.coins[0];
        assert_eq!(usdt.coin, "USDT");
        assert_eq!(usdt.wallet_balance, 10_100.5);
        assert_eq!(usdt.equity, 10_106.45);
        assert_eq!(usdt.available_to_withdraw, Some(3_825.75));
        // The part of the balance held for positions and orders.
        assert!((usdt.locked - 6_274.75).abs() < 1e-9);
        assert!((usdt.available() - 3_825.75).abs() < 1e-9);

        // A dollar stablecoin is worth its own balance; the account gives no price for the rest.
        assert_eq!(usdt.usd_value, 10_100.5);
        assert_eq!(wallet.coins[1].coin, "BNB");
        assert_eq!(wallet.coins[1].usd_value, 0.0);
        // Nothing of this one is held, so all of it may be used.
        assert_eq!(wallet.coins[1].locked, 0.0);
        assert_eq!(wallet.coins[1].available(), 0.5);
    }

    #[test]
    fn an_asset_without_a_margin_balance_is_worth_its_wallet() {
        let wallet = parse_wallet(WALLET_WITHOUT_MARGIN).expect("a wallet");
        assert_eq!(wallet.coins.len(), 1);
        assert_eq!(wallet.coins[0].equity, 250.0);
        assert_eq!(wallet.coins[0].usd_value, 250.0);
        assert_eq!(wallet.coins[0].available_to_withdraw, Some(200.0));
        assert_eq!(wallet.coins[0].available(), 200.0);

        // A body with no assets is not an empty wallet: it is an answer to another question.
        assert!(parse_wallet(r#"{"totalWalletBalance":"1"}"#).is_err());
        // An empty list is an empty wallet.
        assert_eq!(
            parse_wallet(r#"{"totalWalletBalance":"0","assets":[]}"#),
            Ok(WalletBalance::default())
        );
    }

    // MARK: The positions

    /// One long on a one-way account, one short on a hedged one, and a symbol at zero.
    const POSITIONS: &str = r#"[
        {"symbol":"BTCUSDT","positionAmt":"0.5","entryPrice":"60000","markPrice":"61000",
         "unRealizedProfit":"500.25000000","liquidationPrice":"55000","leverage":"10",
         "maxNotionalValue":"1000000","marginType":"cross","isolatedMargin":"0",
         "isAutoAddMargin":"false","positionSide":"BOTH","notional":"30500",
         "isolatedWallet":"0","updateTime":1672383903000},
        {"symbol":"ETHUSDT","positionAmt":"-2","entryPrice":"3100","markPrice":"3000",
         "unRealizedProfit":"200","liquidationPrice":"3300","leverage":"5",
         "maxNotionalValue":"1000000","marginType":"cross","isolatedMargin":"0",
         "isAutoAddMargin":"false","positionSide":"SHORT","notional":"-6000",
         "isolatedWallet":"0","updateTime":1672383903000},
        {"symbol":"SOLUSDT","positionAmt":"0","entryPrice":"0","markPrice":"24.5",
         "unRealizedProfit":"0","liquidationPrice":"0","leverage":"20",
         "maxNotionalValue":"1000000","marginType":"cross","isolatedMargin":"0",
         "isAutoAddMargin":"false","positionSide":"BOTH","notional":"0",
         "isolatedWallet":"0","updateTime":1672383903000}]"#;

    #[test]
    fn a_positive_amount_is_long_and_a_negative_one_is_short() {
        let positions = parse_positions(POSITIONS).expect("positions");
        assert_eq!(positions.len(), 3);

        let long = &positions[0];
        assert!(long.is_open() && long.side.is_long());
        assert_eq!(long.side_label(), "Long");
        assert_eq!(long.size, 0.5);
        assert_eq!(long.avg_price, 60_000.0);
        assert_eq!(long.mark_price, 61_000.0);
        assert_eq!(long.position_value, 30_500.0);
        assert_eq!(long.unrealised_pnl, 500.25);
        assert_eq!(long.leverage, 10.0);
        assert_eq!(long.liq_price, 55_000.0);
        assert_eq!(long.updated_time, 1_672_383_903_000);
        assert_eq!(long.created_time, 0, "positionRisk reports no opening time");
        assert_eq!((long.take_profit, long.stop_loss), (0.0, 0.0));

        let short = &positions[1];
        assert!(short.is_open() && !short.side.is_long());
        assert_eq!(short.side_label(), "Short");
        assert_eq!(short.size, 2.0);
        assert_eq!(short.position_value, 6_000.0);

        let closed = &positions[2];
        assert!(!closed.is_open(), "amount 0 is a closed position");

        let snapshot = AccountSnapshot {
            venue: Venue::Binance,
            network: Network::Mainnet,
            wallet: WalletBalance::default(),
            positions,
            orders: Vec::new(),
            api_key: ApiKeyInfo::default(),
            fetched_at_ms: 0,
        };
        assert_eq!(snapshot.open_positions().len(), 2);
        assert_eq!(snapshot.unrealised_pnl(), 700.25);
    }

    // MARK: The orders

    /// A buy limit, and a sell stop whose trigger is its `stopPrice`.
    const ORDERS: &str = r#"[
        {"orderId":3485234567,"symbol":"BTCUSDT","status":"NEW","clientOrderId":"abc",
         "price":"59000.10","avgPrice":"0.00","origQty":"0.200","executedQty":"0",
         "cumQuote":"0","timeInForce":"GTC","type":"LIMIT","reduceOnly":false,
         "closePosition":false,"side":"BUY","positionSide":"BOTH","stopPrice":"0",
         "workingType":"CONTRACT_PRICE","priceProtect":false,"origType":"LIMIT",
         "time":1672383903000,"updateTime":1672383903000},
        {"orderId":3485234568,"symbol":"ETHUSDT","status":"NEW","clientOrderId":"def",
         "price":"0","avgPrice":"0","origQty":"1","executedQty":"0","cumQuote":"0",
         "timeInForce":"GTC","type":"STOP_MARKET","reduceOnly":true,"closePosition":false,
         "side":"SELL","positionSide":"BOTH","stopPrice":"2900.5",
         "workingType":"CONTRACT_PRICE","priceProtect":false,"origType":"STOP_MARKET",
         "time":1672383903000,"updateTime":1672383903000}]"#;

    #[test]
    fn open_orders_read_their_own_fields() {
        let orders = parse_orders(ORDERS).expect("orders");
        assert_eq!(orders.len(), 2);

        let limit = &orders[0];
        assert_eq!(limit.side_label(), "Buy");
        assert_eq!(limit.order_type, "LIMIT");
        assert_eq!(limit.order_status, "NEW");
        assert_eq!(limit.time_in_force, "GTC");
        assert_eq!(limit.qty, 0.2);
        assert_eq!(limit.price, 59_000.10);
        assert_eq!(limit.trigger_price, 0.0);
        assert!(!limit.reduce_only);
        assert_eq!(limit.created_time, 1_672_383_903_000);
        // Binance numbers the identifier; the panel shows it as text.
        assert_eq!(limit.order_id, "3485234567");

        let stop = &orders[1];
        assert_eq!(stop.side_label(), "Sell");
        assert_eq!(stop.order_type, "STOP_MARKET");
        assert_eq!(stop.trigger_price, 2_900.5);
        assert!(stop.reduce_only);
        assert_eq!((stop.take_profit, stop.stop_loss), (0.0, 0.0));

        // A body that is not a list of orders is not an empty list of orders.
        assert!(parse_orders(r#"{"code":0}"#).is_err());
        assert_eq!(parse_orders("[]"), Ok(Vec::new()));
        assert!(parse_positions(r#"{"symbol":"BTCUSDT"}"#).is_err());
    }

    // MARK: The key

    /// A key that may read and nothing else.
    const READ_ONLY_KEY: &str = r#"{"ipRestrict":true,"createTime":1672383903000,
        "enableReading":true,"enableWithdrawals":false,"enableInternalTransfer":false,
        "enableMargin":false,"enableSpotAndFuturesTrading":false,
        "permitsUniversalTransfer":false,"enableVanillaOptions":false,
        "enableFixApiTrade":false,"enableFixReadOnly":false,
        "enablePortfolioMarginTrading":false}"#;

    /// A key that may trade and withdraw.
    const TRADING_KEY: &str = r#"{"ipRestrict":false,"createTime":1672383903000,
        "enableReading":true,"enableWithdrawals":true,"enableInternalTransfer":false,
        "enableMargin":false,"enableSpotAndFuturesTrading":true,
        "permitsUniversalTransfer":false,"enableVanillaOptions":false,
        "enableFixApiTrade":false,"enableFixReadOnly":false,
        "enablePortfolioMarginTrading":false}"#;

    #[test]
    fn the_key_says_what_it_may_do() {
        let key = parse_api_key(READ_ONLY_KEY).expect("a key");
        assert!(key.read_only);
        assert_eq!(key.permissions, ["Reading"]);
        assert!(key.ip_whitelist);
        assert_eq!(key.id, "", "Binance names no key in this answer");
        assert_eq!(key.note, "");
        assert_eq!(key.expiry, None);

        let key = parse_api_key(TRADING_KEY).expect("a key");
        assert!(!key.read_only);
        assert_eq!(
            key.permissions,
            ["Futures trading", "Reading", "Withdrawals"]
        );
        assert!(!key.ip_whitelist);

        // Trading without withdrawals is still not a read-only key.
        let trading_only = r#"{"ipRestrict":false,"enableReading":true,
            "enableSpotAndFuturesTrading":true}"#;
        assert!(!parse_api_key(trading_only).expect("a key").read_only);
        // A key that may not even read holds no permission the panel could name.
        let none = parse_api_key(r#"{"ipRestrict":false}"#).expect("a key");
        assert!(none.permissions.is_empty());
        assert!(!none.read_only);
    }

    // MARK: Errors

    #[test]
    fn a_refusal_is_binances_code_and_message() {
        let refused = r#"{"code":-2015,"msg":"Invalid API-key, IP, or permissions for action."}"#;
        assert_eq!(
            parse_wallet(refused),
            Err(AccountError::Rejected {
                code: -2_015,
                message: "Invalid API-key, IP, or permissions for action.".to_owned(),
            })
        );
        let error = parse_orders(refused).expect_err("a refusal");
        assert!(error.to_string().contains("-2015"));
        // A code with no message still says what happened.
        assert_eq!(
            parse_api_key(r#"{"code":-1021}"#),
            Err(AccountError::Rejected {
                code: -1_021,
                message: "the request failed".to_owned(),
            })
        );
        // A body that is not JSON is the exchange's answer this app cannot read.
        for body in ["not json", "<html>blocked</html>", ""] {
            assert!(
                matches!(parse_wallet(body), Err(AccountError::Data(_))),
                "{body}"
            );
        }
    }

    #[test]
    fn a_refused_region_is_forbidden_and_nothing_else_is() {
        assert_eq!(
            request_error(http::Error::Status(403)),
            AccountError::Forbidden
        );
        for status in [400, 401, 404, 418, 429, 500] {
            let error = request_error(http::Error::Status(status));
            assert_eq!(
                error,
                AccountError::Network(format!("HTTP {status}")),
                "{status}"
            );
        }
        let network = request_error(http::Error::Network("connection reset".to_owned()));
        assert!(network.to_string().contains("connection reset"));
    }

    #[test]
    fn the_errors_never_carry_a_secret() {
        let client = BinanceAccount::new(Network::Mainnet, "the-key-the-key", "the-secret");
        assert_eq!(client.key_mask(), "the-\u{2026}-key");
        assert!(!client.key_mask().contains("the-secret"));
        for message in [
            AccountError::NoKeys,
            AccountError::Forbidden,
            parse_wallet(r#"{"code":-2015,"msg":"invalid key"}"#).expect_err("a refusal"),
            parse_wallet("not json").expect_err("not an answer"),
        ] {
            let text = message.to_string();
            assert!(!text.contains("the-secret"), "{text}");
            assert!(!text.contains("the-key-the-key"), "{text}");
        }
    }

    // MARK: The boundary

    fn production(path: &str) -> String {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let text = std::fs::read_to_string(root.join(path)).expect("a source file");
        split_at_tests(&text)
    }

    /// This panel reads. Nothing in this file may name a write: an order, a leverage change, a
    /// transfer, a withdrawal. The needles are spelled in parts so that this test is not one of
    /// the matches.
    #[test]
    fn the_panel_files_name_no_write() {
        let needles = [
            concat!("/fapi/v1/order"),
            concat!("batch", "Orders"),
            concat!("/fapi/v1/leverage"),
            concat!("/fapi/v1/position", "Side"),
            concat!("countdown", "CancelAll"),
            concat!("/sapi/v1/asset"),
            concat!("/sapi/v1/capital"),
            concat!("/sapi/v1/futures"),
        ];
        let text = production("src/service/market/binance_account.rs");
        for needle in needles {
            assert!(
                !text.contains(needle),
                "binance_account.rs names `{needle}`: this panel only reads"
            );
        }
        assert!(
            !text.contains("http::post") && !text.contains("Method::POST"),
            "binance_account.rs sends a POST: this panel only reads"
        );
    }

    /// Every request this adapter makes is one of the four reads or the clock's public time.
    #[test]
    fn the_adapter_asks_only_the_four_reads_and_the_clock() {
        let text = production("src/service/market/binance_account.rs");
        for path in [
            WALLET_PATH,
            POSITIONS_PATH,
            ORDERS_PATH,
            API_KEY_PATH,
            TIME_PATH,
        ] {
            assert!(text.contains(path), "{path} is missing");
        }
        // The paths that reach a request, as opposed to the ones a comment mentions: three futures
        // reads, the key's one spot read, and the clock.
        assert_eq!(text.matches("\"/fapi/").count(), 3);
        assert_eq!(text.matches("\"/sapi/").count(), 1);
        assert_eq!(text.matches("\"/api/v3/time\"").count(), 1);
    }
}
