//! OKX's account, read-only: the wallet's balances, the open positions, the open orders and what
//! the API key itself is allowed to do.
//!
//! This is one adapter of [`venue_account`], which the panel and the chart read: what comes back
//! from here is OKX's answer in the shapes every exchange's answer takes. Every request is a signed
//! GET, and nothing in this module sends a write: an order sheet cannot be wired to it by
//! accident.
//!
//! OKX signs with three things where Bybit needs two: the key, its secret, and the passphrase
//! chosen when the key was made. `OK-ACCESS-SIGN` is base64 of HMAC-SHA256(secret,
//! `timestamp + method + requestPath + body`), where the path is signed *with its query string*
//! (`/api/v5/account/balance?ccy=USDT`) and a read's body is empty. The rule is written whole, in
//! [`signable`], so a trading layer to come has nothing to work out again.
//!
//! The timestamp is ISO-8601 in UTC with milliseconds (`2020-12-08T09:08:57.715Z`), and it is part
//! of the signed text: the same string goes into the header and into the signature, so
//! [`iso_timestamp`] makes it once. It comes from OKX's own clock rather than this machine's
//! ([`exchange_clock`]), because a clock that runs fast cannot sign anything.
//!
//! The live account and the demo one are not two hosts: OKX serves both from `https://www.okx.com`
//! and calls demo trading *simulated*, told apart by a header. The testnet choice therefore sends
//! `x-simulated-trading: 1` with every request instead of changing the address.
//!
//! The key, its secret and the passphrase are read from the platform's secret store
//! (`keychain::exchange_keys`) and are never logged, kept with the snapshot or put into an error.
//!
//! Answers come back with HTTP 200 and a `code`; a region OKX refuses answers HTTP 403.

use crate::service::keychain::exchange_keys;
use crate::service::market::exchange_clock;
use crate::service::market::venue_account::{
    AccountError, AccountSnapshot, ApiKeyInfo, CoinBalance, Network, OpenOrder, OrderCategory,
    Position, ReadOnlyAccount, Side, Venue, WalletBalance,
};
use crate::service::net::http;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use hmac::{Hmac, Mac};
use serde::{Deserialize, Deserializer};
use serde_json::Value;
use sha2::Sha256;

// MARK: Environment

/// One host for both networks: what separates the live account from the demo one is a header, not
/// an address (see [`SIMULATED_HEADER`]).
const HOST: &str = "https://www.okx.com";

/// Where OKX publishes its own time; public, and signed by nobody.
const TIME_PATH: &str = "/api/v5/public/time";

const BALANCE_PATH: &str = "/api/v5/account/balance";
const POSITIONS_PATH: &str = "/api/v5/account/positions";
const ORDERS_PATH: &str = "/api/v5/trade/orders-pending";
const CONFIG_PATH: &str = "/api/v5/account/config";

/// What OKX calls demo trading: the header that moves a request to the simulated account, where a
/// key for it was made. The live account sends nothing.
const SIMULATED_HEADER: (&str, &str) = ("x-simulated-trading", "1");

/// The only method this module sends. A read is a GET, and every request here is one.
const GET: &str = "GET";

/// The header that moves a request to OKX's demo trading, or nothing on the live account.
fn simulated_header(network: Network) -> Option<(&'static str, &'static str)> {
    matches!(network, Network::Testnet).then_some(SIMULATED_HEADER)
}

// MARK: Signing

/// The text OKX signs: `timestamp + method + requestPath + body`, the parts in that order and
/// nothing between them. The path is the whole request path, its query string included, and a
/// read's body is empty.
pub fn signable(timestamp: &str, method: &str, request_path: &str, body: &str) -> String {
    format!("{timestamp}{method}{request_path}{body}")
}

/// `OK-ACCESS-SIGN`: base64 of HMAC-SHA256 over [`signable`], keyed with the API secret. OKX wants
/// base64 where Bybit wants lower-case hex.
pub fn signature(
    secret: &str,
    timestamp: &str,
    method: &str,
    request_path: &str,
    body: &str,
) -> String {
    hmac_sha256_base64(secret, &signable(timestamp, method, request_path, body))
}

/// The digest itself, base64-encoded: what any HMAC-SHA256 must agree with.
fn hmac_sha256_base64(secret: &str, text: &str) -> String {
    let mut mac =
        Hmac::<Sha256>::new_from_slice(secret.as_bytes()).expect("HMAC takes a key of any length");
    mac.update(text.as_bytes());
    BASE64.encode(mac.finalize().into_bytes())
}

/// OKX's spelling of a moment: ISO-8601 in UTC with milliseconds (`2020-12-08T09:08:57.715Z`).
/// The milliseconds are part of the signed text, so the header's string and the signature's are one
/// string, made here.
pub fn iso_timestamp(epoch_ms: i64) -> String {
    let seconds = epoch_ms.div_euclid(1_000);
    let millis = epoch_ms.rem_euclid(1_000);
    let days = seconds.div_euclid(86_400);
    let remainder = seconds.rem_euclid(86_400);
    let (year, month, day) = crate::format::civil_from_days(days);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{millis:03}Z",
        remainder / 3_600,
        remainder % 3_600 / 60,
        remainder % 60
    )
}

/// OKX's own clock out of its public time answer
/// (`{"code":"0","msg":"","data":[{"ts":"1672383903000"}]}`), in milliseconds.
pub fn parse_server_time(body: &str) -> Option<i64> {
    let value: Value = serde_json::from_str(body).ok()?;
    if value.get("code").and_then(Value::as_str) != Some("0") {
        return None;
    }
    let ts = value.get("data")?.as_array()?.first()?.get("ts")?;
    match ts {
        Value::String(text) => text.trim().parse().ok(),
        Value::Number(number) => number.as_i64(),
        _ => None,
    }
}

// MARK: Answers

/// The `data` rows of an answer. OKX's envelope is `{"code":"0","msg":"","data":[…]}`; a code other
/// than `"0"` is a refusal in OKX's own words, and its codes are numeric strings (`"50111"`).
fn data_rows(body: &str) -> Result<Vec<Value>, AccountError> {
    let value: Value =
        serde_json::from_str(body).map_err(|error| AccountError::Data(error.to_string()))?;
    let code = match value.get("code") {
        Some(Value::String(text)) => text.trim().to_owned(),
        Some(Value::Number(number)) => number.to_string(),
        _ => return Err(AccountError::Data("expected a code".to_owned())),
    };
    if code != "0" {
        // A refusal whose code cannot be read as a number cannot be reported by code, and a zero
        // would read as a success.
        let numeric = code
            .parse::<i64>()
            .map_err(|_| AccountError::Data(format!("an unreadable refusal code `{code}`")))?;
        let message = value
            .get("msg")
            .and_then(Value::as_str)
            .filter(|message| !message.is_empty())
            .unwrap_or("the request failed");
        return Err(AccountError::Rejected {
            code: numeric,
            message: message.to_owned(),
        });
    }
    value
        .get("data")
        .and_then(Value::as_array)
        .cloned()
        .ok_or_else(|| AccountError::Data("expected a data array".to_owned()))
}

/// Numbers arrive as strings (`"0.5"`) and occasionally as numbers; a field that is not there is
/// zero.
fn number<'de, D: Deserializer<'de>>(deserializer: D) -> Result<f64, D::Error> {
    let value = Value::deserialize(deserializer)?;
    Ok(match value {
        Value::String(text) => text.trim().parse().unwrap_or(0.0),
        Value::Number(number) => number.as_f64().unwrap_or(0.0),
        _ => 0.0,
    })
}

/// A number OKX may leave out or send as an empty string (`availBal`, `cashBal`), which is not a
/// zero the table could show.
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

/// A timestamp, which OKX writes as a string of milliseconds (`"1672383903000"`).
fn millis<'de, D: Deserializer<'de>>(deserializer: D) -> Result<i64, D::Error> {
    let value = Value::deserialize(deserializer)?;
    Ok(match value {
        Value::String(text) => text.trim().parse().unwrap_or(0),
        Value::Number(number) => number.as_i64().unwrap_or(0),
        _ => 0,
    })
}

/// A flag, which OKX writes as `"true"`/`"false"` in orders and as a boolean elsewhere.
fn flag<'de, D: Deserializer<'de>>(deserializer: D) -> Result<bool, D::Error> {
    let value = Value::deserialize(deserializer)?;
    Ok(match value {
        Value::Bool(flag) => flag,
        Value::Number(number) => number.as_f64().unwrap_or(0.0) != 0.0,
        Value::String(text) => {
            let text = text.trim();
            text == "true" || text == "1"
        }
        _ => false,
    })
}

/// One coin of the account, as OKX spells it in `details`.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawCoin {
    #[serde(default)]
    ccy: String,
    /// What the coin holds in cash. OKX sends it empty for an account mode that keeps no cash
    /// balance, where `eq` is the figure that means the same thing.
    #[serde(default, deserialize_with = "optional_number")]
    cash_bal: Option<f64>,
    #[serde(default, deserialize_with = "number")]
    eq: f64,
    #[serde(default, deserialize_with = "number")]
    eq_usd: f64,
    #[serde(default, deserialize_with = "optional_number")]
    avail_bal: Option<f64>,
    #[serde(default, deserialize_with = "number")]
    frozen_bal: f64,
}

/// The account's totals, as OKX spells them. The coins are `details`.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawWallet {
    #[serde(default, deserialize_with = "number")]
    total_eq: f64,
    #[serde(default)]
    details: Vec<RawCoin>,
}

/// One position, as OKX spells it. `pos` is in contracts for a SWAP, and its sign is the direction
/// in `net` mode.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawPosition {
    #[serde(default)]
    inst_id: String,
    #[serde(default)]
    pos_side: String,
    #[serde(default, deserialize_with = "number")]
    pos: f64,
    #[serde(default, deserialize_with = "number")]
    avg_px: f64,
    #[serde(default, deserialize_with = "number")]
    mark_px: f64,
    #[serde(default, deserialize_with = "number")]
    upl: f64,
    #[serde(default, deserialize_with = "number")]
    lever: f64,
    #[serde(default, deserialize_with = "number")]
    liq_px: f64,
    #[serde(default, deserialize_with = "number")]
    notional_usd: f64,
    #[serde(default, deserialize_with = "millis")]
    c_time: i64,
    #[serde(default, deserialize_with = "millis")]
    u_time: i64,
}

/// One working order, as OKX spells it. `sz` is in contracts for a SWAP, and `instType` says which
/// market the order works in: the pending list holds every instrument type unless a read narrows
/// it, and this one does not.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawOrder {
    #[serde(default)]
    inst_id: String,
    #[serde(default)]
    inst_type: String,
    #[serde(default)]
    ord_id: String,
    #[serde(default)]
    side: String,
    #[serde(default)]
    ord_type: String,
    #[serde(default)]
    state: String,
    #[serde(default, deserialize_with = "number")]
    sz: f64,
    #[serde(default, deserialize_with = "number")]
    px: f64,
    #[serde(default, deserialize_with = "number")]
    trigger_px: f64,
    #[serde(default, deserialize_with = "flag")]
    reduce_only: bool,
    #[serde(default, deserialize_with = "millis")]
    c_time: i64,
    #[serde(default, deserialize_with = "millis")]
    u_time: i64,
}

/// The key and the account it belongs to, as OKX spells them. `perm` is the comma-separated list of
/// what the key may do: `read_only`, `trade`, `withdraw`, `universal_transfer`, …. The answer also
/// carries the account level (`acctLv`), which the panel's key block has no line for.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawConfig {
    #[serde(default)]
    uid: String,
    #[serde(default)]
    perm: String,
}

/// The wallet of an answer. OKX lists one account, so the first row is the one.
pub fn parse_wallet(body: &str) -> Result<WalletBalance, AccountError> {
    let rows = data_rows(body)?;
    let raw: RawWallet = match rows.first() {
        Some(row) => serde_json::from_value(row.clone())
            .map_err(|error| AccountError::Data(error.to_string()))?,
        // No account in the answer is an empty wallet, not a failure.
        None => RawWallet::default(),
    };
    Ok(WalletBalance {
        total_equity: raw.total_eq,
        // OKX names no wallet total of its own: `totalEq` is the whole account's equity in USD,
        // and it is what the panel's wallet total line shows.
        total_wallet_balance: raw.total_eq,
        // OKX reports no account-wide available figure: the panel shows a dash where Bybit's
        // `totalAvailableBalance` would be rather than a zero that would be a lie.
        total_available_balance: None,
        coins: raw.details.into_iter().map(coin_of).collect(),
    })
}

/// One coin in the shape the panel reads.
fn coin_of(raw: RawCoin) -> CoinBalance {
    CoinBalance {
        coin: raw.ccy,
        wallet_balance: raw.cash_bal.unwrap_or(raw.eq),
        equity: raw.eq,
        usd_value: raw.eq_usd,
        available_to_withdraw: raw.avail_bal,
        locked: raw.frozen_bal,
    }
}

/// Every position of an answer, closed ones included (the panel filters them out).
pub fn parse_positions(body: &str) -> Result<Vec<Position>, AccountError> {
    data_rows(body)?
        .iter()
        .map(|row| {
            let raw: RawPosition = serde_json::from_value(row.clone())
                .map_err(|error| AccountError::Data(error.to_string()))?;
            Ok(position_of(raw))
        })
        .collect()
}

/// One position in the shape the panel reads.
fn position_of(raw: RawPosition) -> Position {
    Position {
        symbol: raw.inst_id,
        side: position_side(&raw.pos_side, raw.pos),
        size: size_in_coin(raw.pos, raw.notional_usd, raw.mark_px),
        avg_price: raw.avg_px,
        mark_price: raw.mark_px,
        position_value: raw.notional_usd,
        unrealised_pnl: raw.upl,
        leverage: raw.lever,
        liq_price: raw.liq_px,
        // OKX keeps a position's take profit and stop loss in its algo orders, which this reader
        // does not ask for: the answer carries nothing for these two columns, so they stay at zero.
        take_profit: 0.0,
        stop_loss: 0.0,
        // The trailing stop is one of those algo orders as well.
        trailing_stop: 0.0,
        created_time: raw.c_time,
        updated_time: raw.u_time,
    }
}

/// The direction a position is. In long/short mode OKX names it; in `net` mode there is one
/// position per market and its sign is the direction.
fn position_side(pos_side: &str, pos: f64) -> Side {
    if pos_side.trim().is_empty() || pos_side.eq_ignore_ascii_case("net") {
        if pos < 0.0 { Side::Sell } else { Side::Buy }
    } else {
        Side::of(pos_side)
    }
}

/// A position's size in the coin, not in contracts.
///
/// OKX writes `pos` in contracts for a SWAP, and a contract is not a coin: the panel's size column
/// means the amount of the coin held, so the size is worked out from the two numbers OKX also sends
/// — the position's notional value in USD over the mark price. A position that carries neither (a
/// closed one, whose `pos` is 0) falls back to `pos`, which is then the only size the answer holds.
fn size_in_coin(pos: f64, notional_usd: f64, mark_px: f64) -> f64 {
    if notional_usd > 0.0 && mark_px > 0.0 {
        notional_usd / mark_px
    } else {
        pos.abs()
    }
}

pub fn parse_orders(body: &str) -> Result<Vec<OpenOrder>, AccountError> {
    data_rows(body)?
        .iter()
        .map(|row| {
            let raw: RawOrder = serde_json::from_value(row.clone())
                .map_err(|error| AccountError::Data(error.to_string()))?;
            Ok(order_of(raw))
        })
        .collect()
}

/// One working order in the shape the panel reads.
fn order_of(raw: RawOrder) -> OpenOrder {
    OpenOrder {
        symbol: raw.inst_id,
        order_id: raw.ord_id,
        // The reader does not ask OKX for the client id: the column stays empty.
        client_id: String::new(),
        category: category_of(&raw.inst_type),
        side: Side::of(&raw.side),
        order_type: raw.ord_type,
        order_status: raw.state,
        // OKX's pending-order answer carries no time in force: a contract order's life is its
        // type's and the answer says nothing more, so the column stays empty rather than guessing.
        time_in_force: String::new(),
        // `sz` is in contracts for a SWAP, the unit a position's `pos` is in too.
        qty: raw.sz,
        price: raw.px,
        trigger_price: raw.trigger_px,
        take_profit: 0.0,
        stop_loss: 0.0,
        reduce_only: raw.reduce_only,
        trailing: false,
        created_time: raw.c_time,
        updated_time: raw.u_time,
    }
}

/// Which market an instrument type is: a coin traded for a coin — OKX's spot, and its margin
/// trading, which is spot with leverage — or a derivative, `SWAP` and `FUTURES` among them.
fn category_of(inst_type: &str) -> OrderCategory {
    match inst_type.trim().to_ascii_uppercase().as_str() {
        "SPOT" | "MARGIN" => OrderCategory::Spot,
        _ => OrderCategory::Linear,
    }
}

/// What the key may do. OKX names the permissions itself, as one comma-separated field, and this is
/// read literally: a key is read-only when OKX says it is. A key that merely lacks `trade` is not
/// that key — it may still be allowed to withdraw, which this panel may not call safe.
pub fn parse_api_key(body: &str) -> Result<ApiKeyInfo, AccountError> {
    let rows = data_rows(body)?;
    let raw: RawConfig = match rows.first() {
        Some(row) => serde_json::from_value(row.clone())
            .map_err(|error| AccountError::Data(error.to_string()))?,
        None => RawConfig::default(),
    };
    let mut permissions: Vec<String> = raw
        .perm
        .split(',')
        .map(str::trim)
        .filter(|word| !word.is_empty())
        .map(str::to_owned)
        .collect();
    permissions.sort();
    let read_only = permissions.iter().any(|word| word == "read_only");
    Ok(ApiKeyInfo {
        id: raw.uid,
        // OKX has no note for a key: its label lives on the key's own page, not in an answer.
        note: String::new(),
        read_only,
        permissions,
        // The config answer carries no address list per key, so nothing here shows a whitelist
        // rather than guessing that there is one.
        ip_whitelist: false,
        // The config answer carries no expiry for a key.
        expiry: None,
    })
}

// MARK: The client

/// A signed read of one OKX account. Holds the key, its secret and the passphrase for the requests
/// it makes and for nothing else — which is also why it has no `Debug`: a derived one would print
/// all three.
pub struct OkxAccount {
    network: Network,
    api_key: String,
    api_secret: String,
    passphrase: String,
}

impl OkxAccount {
    pub fn new(
        network: Network,
        api_key: impl Into<String>,
        api_secret: impl Into<String>,
        passphrase: impl Into<String>,
    ) -> Self {
        Self {
            network,
            api_key: api_key.into(),
            api_secret: api_secret.into(),
            passphrase: passphrase.into(),
        }
    }

    /// The account for the key saved for OKX, or [`AccountError::NoKeys`] when nothing is saved.
    /// This is the only way the interface makes one, so a request cannot be sent with an empty key.
    pub fn from_saved(network: Network) -> Result<Self, AccountError> {
        let credentials =
            exchange_keys::credentials(Venue::Okx, network).ok_or(AccountError::NoKeys)?;
        Self::from_credentials(network, credentials)
    }

    /// The account a saved key makes. OKX signs every request with the passphrase, so a key saved
    /// without one cannot make a single request: it is no key at all.
    fn from_credentials(
        network: Network,
        credentials: exchange_keys::ExchangeCredentials,
    ) -> Result<Self, AccountError> {
        if credentials.passphrase.trim().is_empty() {
            return Err(AccountError::NoKeys);
        }
        Ok(Self::new(
            network,
            credentials.api_key,
            credentials.api_secret,
            credentials.passphrase,
        ))
    }

    /// The `OK-ACCESS-*` headers of one request, and the demo-trading header on the testnet. The
    /// signature is derived here and never kept.
    fn signed_headers(&self, timestamp: &str, request_path: &str) -> Vec<(&'static str, String)> {
        let mut headers = vec![
            ("OK-ACCESS-KEY", self.api_key.clone()),
            ("OK-ACCESS-PASSPHRASE", self.passphrase.clone()),
            ("OK-ACCESS-TIMESTAMP", timestamp.to_owned()),
            (
                "OK-ACCESS-SIGN",
                signature(&self.api_secret, timestamp, GET, request_path, ""),
            ),
        ];
        if let Some((name, value)) = simulated_header(self.network) {
            headers.push((name, value.to_owned()));
        }
        headers
    }

    /// A signed GET. This is the only request this module makes, and it is stamped with OKX's clock
    /// rather than this machine's.
    fn get(&self, request_path: &str) -> Result<String, AccountError> {
        let timestamp = iso_timestamp(exchange_clock::stamp(
            exchange_clock::server_now_ms(HOST, &format!("{HOST}{TIME_PATH}"), parse_server_time),
            crate::clock::now_ms(),
        ));
        let headers = self.signed_headers(&timestamp, request_path);
        let headers: Vec<(&str, &str)> = headers
            .iter()
            .map(|(name, value)| (*name, value.as_str()))
            .collect();
        readable(http::get_text_keeping_refusal(
            &format!("{HOST}{request_path}"),
            &headers,
            http::Retry::Transient,
        ))
    }

    pub fn wallet_balance(&self) -> Result<WalletBalance, AccountError> {
        parse_wallet(&self.get(BALANCE_PATH)?)
    }

    /// Every position OKX holds for this account; a closed one is on the list with `pos` 0.
    pub fn positions(&self) -> Result<Vec<Position>, AccountError> {
        parse_positions(&self.get(POSITIONS_PATH)?)
    }

    pub fn open_orders(&self) -> Result<Vec<OpenOrder>, AccountError> {
        parse_orders(&self.get(ORDERS_PATH)?)
    }

    /// What the key may do: the panel shows it, so a key without trading rights is visible.
    pub fn api_key_info(&self) -> Result<ApiKeyInfo, AccountError> {
        parse_api_key(&self.get(CONFIG_PATH)?)
    }
}

/// What a transport answer is in the panel's terms: OKX refuses a region with HTTP 403, and every
/// other failure is the network's.
fn readable(response: Result<String, http::Error>) -> Result<String, AccountError> {
    match response {
        Ok(body) => Ok(body),
        Err(http::Error::Status(403)) => Err(AccountError::Forbidden),
        Err(error) => Err(AccountError::Network(error.to_string())),
    }
}

impl ReadOnlyAccount for OkxAccount {
    fn venue(&self) -> Venue {
        Venue::Okx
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
            venue: Venue::Okx,
            network: self.network,
            wallet: self.wallet_balance()?,
            positions: self.positions()?,
            orders: self.open_orders()?,
            api_key: self.api_key_info()?,
            fetched_at_ms: crate::clock::now_ms(),
        })
    }
}

/// The answers OKX sends, in its own shape: the tests here read them, and so may any test that
/// needs an OKX account answer.
#[cfg(test)]
pub(crate) mod fixtures {
    /// The unified account's balance: one coin with every figure, one without `eqUsd`, and one that
    /// OKX reports without `cashBal` as well.
    pub(crate) const BALANCE: &str = r#"{"code":"0","msg":"","data":[{
        "uTime":"1672383903000","totalEq":"10800.75","isoEq":"0","adjEq":"","imr":"","mmr":"",
        "mgnRatio":"","notionalUsd":"",
        "details":[
            {"ccy":"USDT","eq":"10000.5","cashBal":"10000.5","eqUsd":"10000.5","availBal":"9000.25",
             "frozenBal":"1000.25","ordFrozen":"1000.25","upl":"0","liab":"0","isoEq":"0"},
            {"ccy":"BTC","eq":"0.05","cashBal":"0.05","frozenBal":"0","availBal":"","upl":"0"},
            {"ccy":"ETH","eq":"1.5","frozenBal":"0.5","availBal":"","upl":"0"}
        ]
    }]}"#;

    /// One long SWAP in long/short mode, one short given by a negative size in `net` mode, and one
    /// closed.
    pub(crate) const POSITIONS: &str = r#"{"code":"0","msg":"","data":[
        {"instId":"BTC-USDT-SWAP","instType":"SWAP","pos":"3","posSide":"long","avgPx":"60000",
         "markPx":"61000","upl":"150.5","lever":"10","liqPx":"55000","notionalUsd":"18300",
         "cTime":"1672383903000","uTime":"1672383960000"},
        {"instId":"ETH-USDT-SWAP","instType":"SWAP","pos":"-2","posSide":"net","avgPx":"1900",
         "markPx":"1850","upl":"100","lever":"5","liqPx":"","notionalUsd":"3700",
         "cTime":"1672383903000","uTime":"1672383960000"},
        {"instId":"SOL-USDT-SWAP","instType":"SWAP","pos":"0","posSide":"net","avgPx":"0",
         "markPx":"25","upl":"0","lever":"3","liqPx":"0","notionalUsd":"0",
         "cTime":"1672383903000","uTime":"1672383960000"}
    ]}"#;

    /// A buy limit, a sell whose price is the trigger that fires it, and a spot order beside them:
    /// the pending list is not narrowed by instrument type, so a row says which market it is.
    pub(crate) const ORDERS: &str = r#"{"code":"0","msg":"","data":[
        {"instId":"BTC-USDT-SWAP","instType":"SWAP","ordId":"612345678901234567","side":"buy",
         "ordType":"limit","state":"live","sz":"5","px":"59000","triggerPx":"","reduceOnly":"false",
         "cTime":"1672383903000","uTime":"1672383960000"},
        {"instId":"ETH-USDT-SWAP","instType":"SWAP","ordId":"612345678901234568","side":"sell",
         "ordType":"conditional","state":"live","sz":"2","px":"","triggerPx":"1800",
         "reduceOnly":"true","cTime":"1672383903000","uTime":"1672383960000"},
        {"instId":"BTC-USDT","instType":"SPOT","ordId":"612345678901234569","side":"buy",
         "ordType":"limit","state":"live","sz":"0.01","px":"55000","triggerPx":"",
         "cTime":"1672383999000","uTime":"1672383999000"}
    ]}"#;

    /// A key that may only read.
    pub(crate) const CONFIG_READ_ONLY: &str = r#"{"code":"0","msg":"","data":[{
        "uid":"4123456789012345","mainUid":"4123456789012345","acctLv":"2","posMode":"net_mode",
        "perm":"read_only","kycLv":"2","level":"Lv1","label":"","ip":""
    }]}"#;

    /// A key that may trade.
    pub(crate) const CONFIG_TRADE: &str = r#"{"code":"0","msg":"","data":[{
        "uid":"4123456789012346","mainUid":"4123456789012346","acctLv":"2",
        "posMode":"long_short_mode","perm":"trade,withdraw,universal_transfer","kycLv":"2",
        "level":"Lv1","label":"","ip":""
    }]}"#;

    /// The public time answer the clock is corrected against.
    pub(crate) const SERVER_TIME: &str = r#"{"code":"0","msg":"","data":[{"ts":"1672383903000"}]}"#;

    /// An answer with nothing on it.
    pub(crate) const EMPTY: &str = r#"{"code":"0","msg":"","data":[]}"#;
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
    use super::fixtures;
    use super::*;
    use std::path::Path;

    // MARK: Signing

    /// The string is pinned because its milliseconds are part of the signed text, and because a
    /// format OKX does not accept is refused with a code that says nothing about the cause.
    #[test]
    fn the_timestamp_is_iso_utc_with_milliseconds() {
        assert_eq!(iso_timestamp(1_607_418_537_715), "2020-12-08T09:08:57.715Z");
        assert_eq!(iso_timestamp(1_672_383_903_000), "2022-12-30T07:05:03.000Z");
        assert_eq!(iso_timestamp(0), "1970-01-01T00:00:00.000Z");
    }

    /// The app's own ISO parser reads the string back as the moment it names: the format is the
    /// standard one, not only OKX's sample.
    #[test]
    fn the_timestamp_reads_back_as_the_moment_it_names() {
        for millis in [0, 1, 999, 1_607_418_537_715, 1_672_383_903_123] {
            let text = iso_timestamp(millis);
            assert_eq!(crate::format::parse_iso8601(&text), Some(millis), "{text}");
        }
    }

    #[test]
    fn the_signed_text_is_the_four_parts_in_order() {
        assert_eq!(
            signable(
                "2020-12-08T09:08:57.715Z",
                "GET",
                "/api/v5/account/balance?ccy=USDT",
                ""
            ),
            "2020-12-08T09:08:57.715ZGET/api/v5/account/balance?ccy=USDT"
        );
        // A read signs no body; a write, if one is ever added, signs the JSON exactly as sent.
        assert_eq!(
            signable("t", "POST", "/api/v5/trade/order", r#"{"sz":"1"}"#),
            r#"tPOST/api/v5/trade/order{"sz":"1"}"#
        );
    }

    /// The digests were worked out outside this crate twice over the same signed text: with .NET's
    /// `HMACSHA256` through PowerShell, and with Python's `hmac` and `base64`. Both gave these
    /// values. A change to the rule — the order of the parts, the alphabet, the secret — breaks
    /// them.
    #[test]
    fn the_signature_is_base64_of_hmac_sha256() {
        assert_eq!(
            signature(
                "SECRETKEY",
                "2020-12-08T09:08:57.715Z",
                "GET",
                "/api/v5/account/balance?ccy=USDT",
                ""
            ),
            "6uziiD6K+Hch9GaIQZvT7Gu2nbTIzjkYXExkVzh2ZQc="
        );
        assert_eq!(
            signature(
                "another-secret",
                "1672383903000",
                "GET",
                "/api/v5/public/time",
                ""
            ),
            "bTVw7t8TPcv+8VUam2mPN7b4Bf9KP7VhFGhofE2Ed8E="
        );
    }

    /// RFC 4231, test case 2: the digest every HMAC-SHA256 must agree with, in the base64 OKX wants.
    #[test]
    fn the_digest_matches_rfc_4231() {
        assert_eq!(
            hmac_sha256_base64("Jefe", "what do ya want for nothing?"),
            "W9zBRr9gdU5qBCQmCJV1x1oAPwidJzmDnexYuWTsOEM="
        );
    }

    #[test]
    fn another_secret_or_moment_or_method_signs_differently() {
        let signed = signature("s", "t", "GET", "/api/v5/account/balance", "");
        assert_ne!(
            signed,
            signature("q", "t", "GET", "/api/v5/account/balance", "")
        );
        assert_ne!(
            signed,
            signature("s", "u", "GET", "/api/v5/account/balance", "")
        );
        assert_ne!(
            signed,
            signature("s", "t", "POST", "/api/v5/account/balance", "")
        );
        // Standard base64 of a 32-byte digest: 44 characters, one pad, that alphabet alone.
        assert_eq!(signed.len(), 44);
        assert!(signed.ends_with('='));
        assert!(
            signed
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '/' | '='))
        );
    }

    #[test]
    fn the_network_picks_the_demo_header_not_a_host() {
        assert_eq!(simulated_header(Network::Mainnet), None);
        assert_eq!(simulated_header(Network::Testnet), Some(SIMULATED_HEADER));
        // Demo trading is the live host with one header, so there is no second address to pick.
        assert_eq!(HOST, "https://www.okx.com");
    }

    #[test]
    fn the_servers_own_time_is_read_from_its_answer() {
        assert_eq!(
            parse_server_time(fixtures::SERVER_TIME),
            Some(1_672_383_903_000)
        );
        assert_eq!(parse_server_time("not json"), None);
        assert_eq!(
            parse_server_time(r#"{"code":"0","msg":"","data":[]}"#),
            None
        );
        assert_eq!(
            parse_server_time(r#"{"code":"50011","msg":"Busy","data":[{"ts":"1"}]}"#),
            None
        );
    }

    // MARK: Answers

    #[test]
    fn the_wallet_reads_its_totals_and_coins() {
        let wallet = parse_wallet(fixtures::BALANCE).expect("a wallet");
        assert_eq!(wallet.total_equity, 10_800.75);
        assert_eq!(
            wallet.total_wallet_balance, 10_800.75,
            "OKX's whole-account equity is the total it calls a balance"
        );
        assert_eq!(
            wallet.total_available_balance, None,
            "OKX reports no account-wide available figure, so the panel shows a dash"
        );
        assert_eq!(wallet.coins.len(), 3);

        let usdt = &wallet.coins[0];
        assert_eq!(usdt.coin, "USDT");
        assert_eq!(usdt.wallet_balance, 10_000.5, "cashBal");
        assert_eq!(usdt.equity, 10_000.5);
        assert_eq!(usdt.usd_value, 10_000.5);
        assert_eq!(usdt.available_to_withdraw, Some(9_000.25));
        assert_eq!(usdt.locked, 1_000.25);
        assert!(usdt.is_held());

        // A coin whose answer has no `eqUsd`: its USD value is zero rather than invented, and an
        // empty `availBal` is not a zero the table may show.
        let btc = &wallet.coins[1];
        assert_eq!(btc.coin, "BTC");
        assert_eq!(btc.usd_value, 0.0);
        assert_eq!(btc.wallet_balance, 0.05);
        assert_eq!(btc.available_to_withdraw, None);
        assert_eq!(btc.available(), 0.05);

        // A coin reported without `cashBal` falls back to `eq`; what is free is that less the part
        // OKX holds.
        let eth = &wallet.coins[2];
        assert_eq!(eth.coin, "ETH");
        assert_eq!(eth.wallet_balance, 1.5);
        assert_eq!(eth.locked, 0.5);
        assert_eq!(eth.available(), 1.0);
    }

    #[test]
    fn positions_are_read_in_the_coin_they_are_worth() {
        let positions = parse_positions(fixtures::POSITIONS).expect("positions");
        assert_eq!(positions.len(), 3);

        let long = &positions[0];
        assert_eq!(long.symbol, "BTC-USDT-SWAP");
        assert!(long.side.is_long());
        assert_eq!(long.side_label(), "Long");
        // 18300 USD over a mark of 61000 is 0.3 of a coin, not the 3 contracts OKX reports.
        assert!((long.size - 0.3).abs() < 1e-12, "{}", long.size);
        assert_eq!(long.position_value, 18_300.0);
        assert_eq!(long.avg_price, 60_000.0);
        assert_eq!(long.mark_price, 61_000.0);
        assert_eq!(long.unrealised_pnl, 150.5);
        assert_eq!(long.leverage, 10.0);
        assert_eq!(long.liq_price, 55_000.0);
        assert_eq!(long.take_profit, 0.0, "OKX keeps it in an algo order");
        assert_eq!(long.created_time, 1_672_383_903_000);
        assert_eq!(long.updated_time, 1_672_383_960_000);

        // `net` mode: one position per market, and the sign of `pos` is the direction.
        let short = &positions[1];
        assert!(!short.side.is_long());
        assert_eq!(short.side_label(), "Short");
        assert!((short.size - 2.0).abs() < 1e-12, "{}", short.size);

        // A closed position is on the list with a zero size.
        assert!(!positions[2].is_open());
        assert_eq!(positions[2].size, 0.0);

        let snapshot = AccountSnapshot {
            venue: Venue::Okx,
            network: Network::Testnet,
            wallet: WalletBalance::default(),
            positions,
            orders: Vec::new(),
            api_key: ApiKeyInfo::default(),
            fetched_at_ms: 0,
        };
        assert_eq!(snapshot.open_positions().len(), 2);
        assert_eq!(snapshot.unrealised_pnl(), 250.5);
    }

    #[test]
    fn open_orders_keep_their_ids_and_triggers() {
        let orders = parse_orders(fixtures::ORDERS).expect("orders");
        assert_eq!(orders.len(), 3);

        let limit = &orders[0];
        assert_eq!(limit.order_id, "612345678901234567", "ordId is a string");
        assert_eq!(limit.symbol, "BTC-USDT-SWAP");
        assert_eq!(limit.category, OrderCategory::Linear, "a SWAP");
        assert_eq!(limit.side_label(), "Buy");
        assert_eq!(limit.order_type, "limit");
        assert_eq!(limit.order_status, "live");
        assert_eq!(limit.qty, 5.0, "contracts, as OKX sizes a SWAP order");
        assert_eq!(limit.price, 59_000.0);
        assert_eq!(limit.trigger_price, 0.0);
        assert!(!limit.reduce_only);
        assert_eq!(
            limit.time_in_force, "",
            "the answer carries none, so the column stays empty"
        );
        assert_eq!(limit.created_time, 1_672_383_903_000);

        let stop = &orders[1];
        assert_eq!(stop.order_id, "612345678901234568");
        assert_eq!(stop.category, OrderCategory::Linear);
        assert_eq!(stop.side_label(), "Sell");
        assert_eq!(stop.order_type, "conditional");
        assert_eq!(stop.trigger_price, 1_800.0);
        assert_eq!(stop.price, 0.0, "a triggered order has no limit price");
        assert_eq!(stop.qty, 2.0);
        assert!(stop.reduce_only);

        // The pending list holds spot orders beside the contracts': a row says which it is.
        let spot = &orders[2];
        assert_eq!(spot.symbol, "BTC-USDT");
        assert_eq!(spot.category, OrderCategory::Spot);
        assert_eq!(spot.created_time, 1_672_383_999_000);
    }

    #[test]
    fn the_key_says_what_it_may_do() {
        let read_only = parse_api_key(fixtures::CONFIG_READ_ONLY).expect("a key");
        assert!(read_only.read_only);
        assert_eq!(read_only.permissions, ["read_only"]);
        assert_eq!(read_only.id, "4123456789012345");
        assert_eq!(read_only.note, "");
        assert!(!read_only.ip_whitelist, "the answer says nothing about one");
        assert_eq!(read_only.expiry, None);

        let trading = parse_api_key(fixtures::CONFIG_TRADE).expect("a key");
        assert!(!trading.read_only);
        assert_eq!(
            trading.permissions,
            ["trade", "universal_transfer", "withdraw"],
            "the words as OKX spells them, sorted, with the empty ones skipped"
        );
        assert_eq!(trading.id, "4123456789012346");

        // The words are trimmed and the empty ones skipped. A key with none of OKX's `read_only`
        // words is not called read-only on the strength of that alone: saying a key may trade is
        // the safe way to be wrong.
        let mixed = r#"{"code":"0","msg":"","data":[{"uid":"1","perm":" trade , "}]}"#;
        let key = parse_api_key(mixed).expect("a key");
        assert_eq!(key.permissions, ["trade"]);
        assert!(!key.read_only);

        let none = r#"{"code":"0","msg":"","data":[{"uid":"2","perm":" , "}]}"#;
        let key = parse_api_key(none).expect("a key");
        assert!(key.permissions.is_empty());
        assert!(!key.read_only);
    }

    #[test]
    fn a_refusal_is_oks_code_and_message() {
        let refused = r#"{"code":"50111","msg":"Invalid OK-ACCESS-KEY","data":[]}"#;
        assert_eq!(
            parse_wallet(refused),
            Err(AccountError::Rejected {
                code: 50_111,
                message: "Invalid OK-ACCESS-KEY".to_owned(),
            })
        );
        let error = parse_positions(refused).expect_err("a refusal");
        assert!(error.to_string().contains("50111"), "{error}");

        // A body this app cannot read, in three ways.
        assert!(parse_orders("not json").is_err());
        assert!(parse_orders(r#"{"msg":"no code"}"#).is_err());
        assert!(parse_api_key(r#"{"code":"0","msg":""}"#).is_err());
    }

    #[test]
    fn an_empty_answer_is_an_empty_account() {
        assert_eq!(parse_wallet(fixtures::EMPTY), Ok(WalletBalance::default()));
        assert_eq!(parse_positions(fixtures::EMPTY), Ok(Vec::new()));
        assert_eq!(parse_orders(fixtures::EMPTY), Ok(Vec::new()));
        assert_eq!(parse_api_key(fixtures::EMPTY), Ok(ApiKeyInfo::default()));
    }

    #[test]
    fn a_region_oks_refuses_is_forbidden_and_the_rest_is_the_network() {
        assert_eq!(
            readable(Err(http::Error::Status(403))),
            Err(AccountError::Forbidden)
        );
        assert!(matches!(
            readable(Err(http::Error::Status(401))),
            Err(AccountError::Network(_))
        ));
        assert!(matches!(
            readable(Err(http::Error::Network("timed out".to_owned()))),
            Err(AccountError::Network(_))
        ));
        assert_eq!(
            readable(Ok(r#"{"code":"0","msg":"","data":[]}"#.to_owned())),
            Ok(r#"{"code":"0","msg":"","data":[]}"#.to_owned())
        );
    }

    // MARK: The key

    #[test]
    fn a_key_without_its_passphrase_is_no_key_at_all() {
        let without = exchange_keys::ExchangeCredentials {
            api_key: "K".to_owned(),
            api_secret: "S".to_owned(),
            passphrase: "  ".to_owned(),
        };
        assert!(matches!(
            OkxAccount::from_credentials(Network::Mainnet, without),
            Err(AccountError::NoKeys)
        ));

        let whole = exchange_keys::ExchangeCredentials {
            api_key: "K".to_owned(),
            api_secret: "S".to_owned(),
            passphrase: "P".to_owned(),
        };
        let account = OkxAccount::from_credentials(Network::Testnet, whole).expect("an account");
        assert_eq!(account.venue(), Venue::Okx);
        assert_eq!(account.network(), Network::Testnet);
    }

    #[test]
    fn an_error_never_carries_the_secret_or_the_passphrase() {
        let client = OkxAccount::new(
            Network::Mainnet,
            "the-key-abcdefgh",
            "the-secret",
            "the-passphrase",
        );
        let failures = [
            AccountError::NoKeys,
            readable(Err(http::Error::Status(403))).expect_err("a refusal"),
            parse_wallet(r#"{"code":"50111","msg":"Invalid OK-ACCESS-KEY"}"#)
                .expect_err("a refusal"),
            parse_orders("not json").expect_err("an unreadable answer"),
        ];
        for error in failures {
            let text = error.to_string();
            assert!(!text.contains("the-secret"), "{text}");
            assert!(!text.contains("the-passphrase"), "{text}");
        }
        // What the panel is shown of the key is its ends, never its middle.
        assert_eq!(client.key_mask(), "the-\u{2026}efgh");
    }

    // MARK: The boundary

    const FILE: &str = "src/service/market/okx_account.rs";

    fn production(path: &str) -> String {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let text = std::fs::read_to_string(root.join(path)).expect("a source file");
        split_at_tests(&text)
    }

    /// This panel reads. Nothing here may name a write, and every read goes through the one signed
    /// GET: the four account answers, and the clock's public time.
    #[test]
    fn the_adapter_only_reads() {
        let text = production(FILE);
        for path in [
            BALANCE_PATH,
            POSITIONS_PATH,
            ORDERS_PATH,
            CONFIG_PATH,
            TIME_PATH,
        ] {
            assert!(text.contains(path), "{path} is missing");
        }
        let paths: Vec<&str> = text
            .match_indices("\"/api/v5/")
            .map(|(at, _)| &text[at + 1..at + 40])
            .collect();
        assert_eq!(paths.len(), 5, "{paths:?}");
        assert_eq!(
            text.matches("http::get_text").count(),
            1,
            "one request, and every read goes through it"
        );
        for needle in [concat!("http::", "post"), concat!("Method::", "POST")] {
            assert!(!text.contains(needle), "{needle}: this panel only reads");
        }
    }
}
