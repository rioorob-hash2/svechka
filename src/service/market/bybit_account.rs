//! The Bybit account, read-only: the wallet's balances, the open positions, the open orders and
//! what the API key itself is allowed to do (`/v5/user/query-api`).
//!
//! Every request here is a signed GET. The signing rule is written once and knows both bodies
//! Bybit signs — `timestamp + api_key + recv_window + queryString` for a read and
//! `… + jsonBody` for a write — so the trading layer to come has nothing to redo. Nothing in this
//! module sends a write: the order layer is [`BybitOrders`], and its only implementation today
//! refuses every call (see [`BybitReadClient`]).
//!
//! A key is read from the Windows Credential Manager (`keychain::bybit_keys`) and never written
//! anywhere: it is not logged, not stored with the snapshot and not part of an error message.
//!
//! Requests are stamped with Bybit's clock rather than this machine's ([`server_now_ms`]): Bybit
//! refuses a timestamp ahead of its server, so a computer whose clock runs a second fast cannot
//! sign a read at all. The offset is learned from the public time endpoint and trusted for
//! [`SERVER_CLOCK_TTL`], and a machine that cannot be told still signs with its own clock.
//!
//! Answers come back with HTTP 200 and a `retCode`; a region that Bybit refuses answers HTTP 403.
//! The snapshot is cached for [`CACHE_TTL`], since a panel that repaints every frame must not ask
//! Bybit every frame.

use crate::i18n::tr;
use crate::service::net::http;
use hmac::{Hmac, Mac};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;
use sha2::Sha256;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// How long a request stays valid at Bybit's end, in milliseconds (`X-BAPI-RECV-WINDOW`).
pub const RECV_WINDOW_MS: u64 = 5_000;

/// How long an answer is reused before the panel asks again.
pub const CACHE_TTL: Duration = Duration::from_secs(15);

const WALLET_PATH: &str = "/v5/account/wallet-balance";
const POSITIONS_PATH: &str = "/v5/position/list";
const ORDERS_PATH: &str = "/v5/order/realtime";
const API_KEY_PATH: &str = "/v5/user/query-api";

/// The wallet the balance is read from: Bybit's unified trading account.
const ACCOUNT_TYPE: &str = "accountType=UNIFIED";
/// Positions and orders of the USDT perpetuals, the markets a chart here trades.
const LINEAR_QUERY: &str = "category=linear&settleCoin=USDT";

// MARK: Environment

/// Where the mainnet or testnet choice is kept (this computer only: a key belongs to one of them).
pub const ENVIRONMENT_SETTING: &str = "bybit.environment";

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BybitEnvironment {
    #[default]
    Mainnet,
    Testnet,
}

impl BybitEnvironment {
    pub fn base_url(self) -> &'static str {
        match self {
            Self::Mainnet => "https://api.bybit.com",
            Self::Testnet => "https://api-testnet.bybit.com",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Mainnet => tr!("Mainnet"),
            Self::Testnet => tr!("Testnet"),
        }
    }

    /// `mainnet` or `testnet`, as the saved setting spells it.
    pub fn parse(name: &str) -> Option<Self> {
        match name.trim().to_ascii_lowercase().as_str() {
            "mainnet" => Some(Self::Mainnet),
            "testnet" => Some(Self::Testnet),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Mainnet => "mainnet",
            Self::Testnet => "testnet",
        }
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

// MARK: Errors

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum BybitAccountError {
    /// Nothing is saved in the Credential Manager.
    NoKeys,
    /// HTTP 403: Bybit refuses the region (and a client that asks too often).
    Forbidden,
    /// `retCode` other than 0: the request was understood and refused.
    Rejected {
        code: i64,
        message: String,
    },
    Network(String),
    /// An answer this app cannot read: a body that is not JSON, or one without a `result`.
    Data(String),
    /// A trading call: the layer exists, the trading does not.
    NotImplemented,
}

impl std::fmt::Display for BybitAccountError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoKeys => f.write_str(tr!("Add a Bybit API key in Settings ▸ Bybit.")),
            Self::Forbidden => f.write_str(tr!(
                "Bybit refused the request from this region (HTTP 403). It does not serve every country."
            )),
            Self::Rejected { code, message } => f.write_str(&tr!(
                "Bybit refused the request ({code}): {message}",
                code = code,
                message = message
            )),
            Self::Network(error) => {
                f.write_str(&tr!("Bybit could not be reached: {error}", error = error))
            }
            Self::Data(error) => f.write_str(&tr!(
                "Bybit sent an answer Svechka could not read: {error}",
                error = error
            )),
            Self::NotImplemented => f.write_str(tr!("Sending orders is not available yet.")),
        }
    }
}

impl std::error::Error for BybitAccountError {}

// MARK: Types

/// Numbers arrive as strings (`"12.5"`), and a field that is not there is zero.
fn number<'de, D: Deserializer<'de>>(deserializer: D) -> Result<f64, D::Error> {
    let value = Value::deserialize(deserializer)?;
    Ok(match value {
        Value::String(text) => text.trim().parse().unwrap_or(0.0),
        Value::Number(number) => number.as_f64().unwrap_or(0.0),
        _ => 0.0,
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

/// One coin of the unified account.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct CoinBalance {
    #[serde(default)]
    pub coin: String,
    #[serde(default, deserialize_with = "number")]
    pub wallet_balance: f64,
    #[serde(default, deserialize_with = "number")]
    pub equity: f64,
    #[serde(default, deserialize_with = "number")]
    pub usd_value: f64,
    /// What Bybit says may be withdrawn. A unified account sends an empty string here, so the
    /// field is absent and the free part of the balance has to be worked out from the numbers it
    /// does send ([`Self::available`]).
    #[serde(default, deserialize_with = "optional_number")]
    pub available_to_withdraw: Option<f64>,
    /// What the platform holds for working orders and positions of this coin.
    #[serde(default, deserialize_with = "number")]
    pub locked: f64,
}

impl CoinBalance {
    /// Whether the coin is worth a row: a zero balance of every kind is not.
    pub fn is_held(&self) -> bool {
        self.wallet_balance != 0.0 || self.equity != 0.0 || self.usd_value != 0.0
    }

    /// What the person can actually use: the withdrawable amount when Bybit names one (an account
    /// that is not unified), else what the balance holds beyond the part locked for orders. A
    /// unified account reports no withdrawable amount per coin at all, and a zero in its place
    /// would be a lie about the whole table.
    pub fn available(&self) -> f64 {
        self.available_to_withdraw
            .unwrap_or_else(|| (self.wallet_balance - self.locked).max(0.0))
    }
}

/// The whole wallet: the account's own totals and its coins. Bybit spells the list `coin`.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct WalletBalance {
    #[serde(default, deserialize_with = "number")]
    pub total_equity: f64,
    #[serde(default, deserialize_with = "number")]
    pub total_wallet_balance: f64,
    /// Bybit's own "available" total, in the account's currency; absent (an empty string) for the
    /// unified accounts this panel reads.
    #[serde(default, deserialize_with = "optional_number")]
    pub total_available_balance: Option<f64>,
    #[serde(default, rename = "coin")]
    pub coins: Vec<CoinBalance>,
}

/// One perpetual position. The fields are Bybit's own, so a future order screen can read a
/// position from the same type it reads an order from.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Position {
    #[serde(default)]
    pub symbol: String,
    /// `Buy` or `Sell`.
    #[serde(default)]
    pub side: String,
    #[serde(default, deserialize_with = "number")]
    pub size: f64,
    #[serde(default, deserialize_with = "number")]
    pub avg_price: f64,
    #[serde(default, deserialize_with = "number")]
    pub mark_price: f64,
    #[serde(default, deserialize_with = "number")]
    pub position_value: f64,
    #[serde(default, deserialize_with = "number")]
    pub unrealised_pnl: f64,
    #[serde(default, deserialize_with = "number")]
    pub leverage: f64,
    #[serde(default, deserialize_with = "number")]
    pub liq_price: f64,
    #[serde(default, deserialize_with = "number")]
    pub take_profit: f64,
    #[serde(default, deserialize_with = "number")]
    pub stop_loss: f64,
    #[serde(default, deserialize_with = "millis")]
    pub created_time: i64,
    #[serde(default, deserialize_with = "millis")]
    pub updated_time: i64,
}

impl Position {
    /// A closed position is on the list with `size` 0 and no P&L worth showing.
    pub fn is_open(&self) -> bool {
        self.size != 0.0
    }

    pub fn is_long(&self) -> bool {
        self.side.eq_ignore_ascii_case("Buy")
    }

    pub fn side_label(&self) -> String {
        if self.is_long() {
            tr!("Long").to_owned()
        } else {
            tr!("Short").to_owned()
        }
    }
}

/// One open order. `triggerPrice`, `takeProfit` and `stopLoss` are empty strings when the order
/// does not carry them, so they read as zero.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct OpenOrder {
    #[serde(default)]
    pub symbol: String,
    #[serde(default)]
    pub order_id: String,
    #[serde(default)]
    pub side: String,
    /// `Limit` or `Market`.
    #[serde(default)]
    pub order_type: String,
    /// `New`, `PartiallyFilled`, `Untriggered`, …
    #[serde(default)]
    pub order_status: String,
    /// `GTC`, `IOC`, `FOK`, `PostOnly`.
    #[serde(default)]
    pub time_in_force: String,
    #[serde(default, deserialize_with = "number")]
    pub qty: f64,
    #[serde(default, deserialize_with = "number")]
    pub price: f64,
    #[serde(default, deserialize_with = "number")]
    pub trigger_price: f64,
    #[serde(default, deserialize_with = "number")]
    pub take_profit: f64,
    #[serde(default, deserialize_with = "number")]
    pub stop_loss: f64,
    #[serde(default, deserialize_with = "flag")]
    pub reduce_only: bool,
    #[serde(default, deserialize_with = "millis")]
    pub created_time: i64,
    #[serde(default, deserialize_with = "millis")]
    pub updated_time: i64,
}

impl OpenOrder {
    pub fn side_label(&self) -> String {
        if self.side.eq_ignore_ascii_case("Buy") {
            tr!("Buy").to_owned()
        } else {
            tr!("Sell").to_owned()
        }
    }
}

/// The API key as Bybit describes it: what it may do, from where, and until when.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ApiKeyInfo {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub note: String,
    #[serde(default)]
    pub api_key: String,
    /// A read-only key cannot trade: the safest kind for this panel.
    #[serde(default, deserialize_with = "flag")]
    pub read_only: bool,
    /// `{"ContractTrade": ["Order", "Position"], "Spot": ["SpotTrade"], …}`: read into names below.
    #[serde(default)]
    pub permissions: Value,
    /// The allowed addresses; `["*"]` is every address.
    #[serde(default)]
    pub ips: Vec<String>,
    /// RFC 3339, empty for a key that does not expire.
    #[serde(default)]
    pub expired_at: String,
    /// Days left before the key expires, as Bybit counts them (`-1` for a key without a deadline).
    #[serde(default, deserialize_with = "millis")]
    pub deadline_day: i64,
    #[serde(default, deserialize_with = "flag")]
    pub unified: bool,
    #[serde(default, deserialize_with = "flag")]
    pub uta: bool,
}

impl ApiKeyInfo {
    /// The permission groups with at least one entry, sorted: `ContractTrade`, `Spot`, …
    pub fn permission_groups(&self) -> Vec<String> {
        let Some(groups) = self.permissions.as_object() else {
            return Vec::new();
        };
        let mut names: Vec<String> = groups
            .iter()
            .filter(|(_, functions)| {
                functions
                    .as_array()
                    .is_some_and(|functions| !functions.is_empty())
            })
            .map(|(name, _)| name.clone())
            .collect();
        names.sort();
        names
    }

    /// Whether the key is limited to some addresses (`["*"]` is every address).
    pub fn has_ip_whitelist(&self) -> bool {
        self.ips
            .iter()
            .any(|address| address.trim() != "*" && !address.trim().is_empty())
    }

    /// The expiry as the panel shows it: the date part of the RFC 3339 stamp, or nothing.
    pub fn expiry(&self) -> Option<String> {
        let text = self.expired_at.trim();
        if text.is_empty() {
            return None;
        }
        Some(text.split('T').next().unwrap_or(text).to_owned())
    }
}

/// Everything the panel shows, read in one go.
#[derive(Clone, Debug, PartialEq)]
pub struct AccountSnapshot {
    pub environment: BybitEnvironment,
    pub wallet: WalletBalance,
    pub positions: Vec<Position>,
    pub orders: Vec<OpenOrder>,
    pub api_key: ApiKeyInfo,
    /// When these answers arrived (milliseconds since the epoch), for the panel's "updated" line.
    pub fetched_at_ms: i64,
}

impl AccountSnapshot {
    /// The positions worth a row: Bybit lists closed ones with `size` 0.
    pub fn open_positions(&self) -> Vec<&Position> {
        self.positions
            .iter()
            .filter(|position| position.is_open())
            .collect()
    }

    pub fn held_coins(&self) -> Vec<&CoinBalance> {
        self.wallet
            .coins
            .iter()
            .filter(|coin| coin.is_held())
            .collect()
    }

    /// The sum of the open positions' unrealised P&L.
    pub fn unrealised_pnl(&self) -> f64 {
        self.positions
            .iter()
            .filter(|position| position.is_open())
            .map(|position| position.unrealised_pnl)
            .sum()
    }
}

// MARK: Answers

fn result_of(body: &str) -> Result<Value, BybitAccountError> {
    let mut value: Value =
        serde_json::from_str(body).map_err(|error| BybitAccountError::Data(error.to_string()))?;
    let code = value
        .get("retCode")
        .and_then(Value::as_i64)
        .ok_or_else(|| BybitAccountError::Data("expected a retCode".to_owned()))?;
    if code != 0 {
        let message = value
            .get("retMsg")
            .and_then(Value::as_str)
            .filter(|message| !message.is_empty())
            .unwrap_or("the request failed");
        return Err(BybitAccountError::Rejected {
            code,
            message: message.to_owned(),
        });
    }
    value
        .get_mut("result")
        .map(Value::take)
        .ok_or_else(|| BybitAccountError::Data("expected a result".to_owned()))
}

fn parse_result<T: serde::de::DeserializeOwned>(body: &str) -> Result<T, BybitAccountError> {
    let result = result_of(body)?;
    serde_json::from_value(result).map_err(|error| BybitAccountError::Data(error.to_string()))
}

/// The wallet of an answer. Bybit lists one unified account, so the first entry is the one.
pub fn parse_wallet(body: &str) -> Result<WalletBalance, BybitAccountError> {
    let accounts: Value = result_of(body)?;
    let list = accounts
        .get("list")
        .and_then(Value::as_array)
        .ok_or_else(|| BybitAccountError::Data("expected an account list".to_owned()))?;
    match list.first() {
        Some(account) => serde_json::from_value(account.clone())
            .map_err(|error| BybitAccountError::Data(error.to_string())),
        // No account in the answer is an empty wallet, not a failure.
        None => Ok(WalletBalance::default()),
    }
}

/// Every position of an answer, closed ones included (the panel filters them out).
pub fn parse_positions(body: &str) -> Result<Vec<Position>, BybitAccountError> {
    let result: Value = result_of(body)?;
    let list = result
        .get("list")
        .and_then(Value::as_array)
        .ok_or_else(|| BybitAccountError::Data("expected a position list".to_owned()))?;
    list.iter()
        .map(|row| {
            serde_json::from_value(row.clone())
                .map_err(|error| BybitAccountError::Data(error.to_string()))
        })
        .collect()
}

pub fn parse_orders(body: &str) -> Result<Vec<OpenOrder>, BybitAccountError> {
    let result: Value = result_of(body)?;
    let list = result
        .get("list")
        .and_then(Value::as_array)
        .ok_or_else(|| BybitAccountError::Data("expected an order list".to_owned()))?;
    list.iter()
        .map(|row| {
            serde_json::from_value(row.clone())
                .map_err(|error| BybitAccountError::Data(error.to_string()))
        })
        .collect()
}

pub fn parse_api_key(body: &str) -> Result<ApiKeyInfo, BybitAccountError> {
    parse_result(body)
}

// MARK: The server's clock

/// Where Bybit publishes its own time; public, and signed by nobody.
const TIME_PATH: &str = "/v5/market/time";

/// How long an offset learned from [`TIME_PATH`] is trusted before it is learned again.
pub const SERVER_CLOCK_TTL: Duration = Duration::from_secs(600);

/// How far behind the learned server time a request is stamped. Bybit refuses a timestamp that is
/// ahead of its clock — even by a millisecond, and whatever `recv_window` says (answered as
/// `retCode` 10002), so a machine whose clock runs a second fast cannot sign with its own clock at
/// all. A stamp behind the server by this much is always accepted; the receive window allows far
/// more.
const TIMESTAMP_GUARD_MS: i64 = 1_000;

/// How far this machine's clock may move without the learned offset being learned again: a clock
/// set by hand or corrected by the network while an offset is trusted would otherwise put every
/// request in Bybit's future for the rest of the offset's life. Kept below [`TIMESTAMP_GUARD_MS`],
/// so a tolerated jump still leaves the stamp behind the server instead of ahead of it.
const CLOCK_JUMP_MS: i64 = 500;

/// The offset between this machine's clock and Bybit's, and the environment it was learned on
/// (the two networks have their own servers).
struct LearntOffset {
    environment: BybitEnvironment,
    offset_ms: i64,
    at: Instant,
    /// This machine's clock when the offset was learned, so a clock that is set by hand or by the
    /// network under a trusted offset is noticed.
    local_ms: i64,
}

static OFFSET: Mutex<Option<LearntOffset>> = Mutex::new(None);

/// The milliseconds since the epoch Bybit's clock reads, or `None` when this machine has not been
/// told yet and could not ask. `None` means the request signs with the local clock, which is what
/// a machine with a correct clock wants anyway.
fn server_now_ms(environment: BybitEnvironment, now: Instant) -> Option<i64> {
    let offset = fresh_offset(environment, now).or_else(|| learn_offset(environment))?;
    Some(crate::clock::now_ms() + offset)
}

fn fresh_offset(environment: BybitEnvironment, now: Instant) -> Option<i64> {
    let learned = OFFSET.lock().ok()?;
    let learned = learned.as_ref()?;
    if learned.environment != environment
        || now.saturating_duration_since(learned.at) >= SERVER_CLOCK_TTL
    {
        return None;
    }
    let elapsed = now.saturating_duration_since(learned.at).as_millis() as i64;
    offset_still_describes(crate::clock::now_ms(), learned.local_ms, elapsed)
        .then_some(learned.offset_ms)
}

/// Whether a learned offset still describes this machine's clock: the clock must have moved by the
/// time that passed since it was learned, no more and no less.
fn offset_still_describes(local_now: i64, learned_local: i64, elapsed_ms: i64) -> bool {
    (local_now - learned_local - elapsed_ms).abs() <= CLOCK_JUMP_MS
}

/// Asks Bybit what its clock says and keeps the difference from this machine's. A failure is not
/// an error of the request that asked: the caller then signs with the local clock, as it always
/// did, and Bybit's own answer says what went wrong.
fn learn_offset(environment: BybitEnvironment) -> Option<i64> {
    let url = format!("{}{TIME_PATH}", environment.base_url());
    let body = http::get_text(&url, &[], http::Retry::Transient).ok()?;
    let server_ms = parse_server_time(&body)?;
    let local_ms = crate::clock::now_ms();
    let offset_ms = server_ms - local_ms;
    if let Ok(mut learned) = OFFSET.lock() {
        *learned = Some(LearntOffset {
            environment,
            offset_ms,
            at: Instant::now(),
            local_ms,
        });
    }
    Some(offset_ms)
}

/// The timestamp a request is signed with: the server's clock less the guard, or this machine's
/// own clock when Bybit's has not been read.
fn request_timestamp(server_ms: Option<i64>, local_ms: i64) -> i64 {
    server_ms.map_or(local_ms, |server| server - TIMESTAMP_GUARD_MS)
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

// MARK: The client

/// A signed read of one account. Holds the key for the requests it makes and for nothing else.
pub struct BybitReadClient {
    environment: BybitEnvironment,
    api_key: String,
    api_secret: String,
}

impl BybitReadClient {
    pub fn new(
        environment: BybitEnvironment,
        api_key: impl Into<String>,
        api_secret: impl Into<String>,
    ) -> Self {
        Self {
            environment,
            api_key: api_key.into(),
            api_secret: api_secret.into(),
        }
    }

    /// The client for the key saved in the platform's secret store, or [`NoKeys`] when nothing is
    /// saved. This is the only way the interface makes a client, so a request cannot be sent with
    /// an empty key.
    ///
    /// [`NoKeys`]: BybitAccountError::NoKeys
    pub fn from_saved(environment: BybitEnvironment) -> Result<Self, BybitAccountError> {
        let credentials =
            crate::service::keychain::bybit_keys::credentials().ok_or(BybitAccountError::NoKeys)?;
        Ok(Self::new(
            environment,
            credentials.api_key,
            credentials.api_secret,
        ))
    }

    /// The saved key as the interface shows it: its first and last four characters.
    pub fn key_mask(&self) -> String {
        crate::service::keychain::bybit_keys::mask_key(&self.api_key)
    }

    /// The `X-BAPI-*` headers of one request. The signature is derived here and never kept.
    fn signed_headers(
        &self,
        timestamp_ms: i64,
        payload: Payload<'_>,
    ) -> Vec<(&'static str, String)> {
        vec![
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
        ]
    }

    /// A signed GET. This is the only request this module makes.
    ///
    /// It is stamped with Bybit's clock, not this machine's: the API refuses a timestamp ahead of
    /// its own server (error 10002), so a computer whose clock runs a second fast could not sign a
    /// read at all. The offset comes from [`TIME_PATH`], learned once and trusted for
    /// [`SERVER_CLOCK_TTL`]; a machine that cannot be told (no answer from the time endpoint) still
    /// signs with its own clock.
    fn get(&self, path: &str, query: &str) -> Result<String, BybitAccountError> {
        let local_ms = crate::clock::now_ms();
        let timestamp =
            request_timestamp(server_now_ms(self.environment, Instant::now()), local_ms);
        let headers = self.signed_headers(timestamp, Payload::Query(query));
        let headers: Vec<(&str, &str)> = headers
            .iter()
            .map(|(name, value)| (*name, value.as_str()))
            .collect();
        let url = format!("{}{path}?{query}", self.environment.base_url());
        match http::get_text(&url, &headers, http::Retry::Transient) {
            Ok(body) => Ok(body),
            Err(http::Error::Status(403)) => Err(BybitAccountError::Forbidden),
            Err(error) => Err(BybitAccountError::Network(error.to_string())),
        }
    }

    pub fn wallet_balance(&self) -> Result<WalletBalance, BybitAccountError> {
        parse_wallet(&self.get(WALLET_PATH, ACCOUNT_TYPE)?)
    }

    /// The USDT perpetual positions; closed ones are on the list with `size` 0.
    pub fn positions(&self) -> Result<Vec<Position>, BybitAccountError> {
        let query = format!("{LINEAR_QUERY}&limit=200");
        parse_positions(&self.get(POSITIONS_PATH, &query)?)
    }

    pub fn open_orders(&self) -> Result<Vec<OpenOrder>, BybitAccountError> {
        let query = format!("{LINEAR_QUERY}&limit=50");
        parse_orders(&self.get(ORDERS_PATH, &query)?)
    }

    /// What the key may do: the panel shows it so a key without trading rights is visible.
    pub fn api_key_info(&self) -> Result<ApiKeyInfo, BybitAccountError> {
        parse_api_key(&self.get(API_KEY_PATH, "")?)
    }

    /// Every read, or the first failure: a panel with half an account is worse than one error.
    pub fn snapshot(&self) -> Result<AccountSnapshot, BybitAccountError> {
        Ok(AccountSnapshot {
            environment: self.environment,
            wallet: self.wallet_balance()?,
            positions: self.positions()?,
            orders: self.open_orders()?,
            api_key: self.api_key_info()?,
            fetched_at_ms: crate::clock::now_ms(),
        })
    }

    /// [`Self::snapshot`] through the cache: an answer younger than [`CACHE_TTL`] for the same
    /// account and environment is reused. `refresh` skips the cache (the Refresh button).
    pub fn snapshot_cached(
        &self,
        now: Instant,
        refresh: bool,
    ) -> Result<AccountSnapshot, BybitAccountError> {
        if !refresh && let Some(hit) = cached(self.environment, &self.api_key, now) {
            return Ok(hit);
        }
        let snapshot = self.snapshot()?;
        store(self.environment, &self.api_key, now, &snapshot);
        Ok(snapshot)
    }
}

// MARK: Cache

struct Cached {
    environment: BybitEnvironment,
    api_key: String,
    at: Instant,
    snapshot: AccountSnapshot,
}

static CACHE: Mutex<Option<Cached>> = Mutex::new(None);

/// Whether an answer taken at `at` may still be shown at `now`.
fn is_fresh(at: Instant, now: Instant) -> bool {
    now.saturating_duration_since(at) < CACHE_TTL
}

fn cached(environment: BybitEnvironment, api_key: &str, now: Instant) -> Option<AccountSnapshot> {
    let cache = CACHE.lock().ok()?;
    let entry = cache.as_ref()?;
    (entry.environment == environment && entry.api_key == api_key && is_fresh(entry.at, now))
        .then(|| entry.snapshot.clone())
}

fn store(environment: BybitEnvironment, api_key: &str, now: Instant, snapshot: &AccountSnapshot) {
    if let Ok(mut cache) = CACHE.lock() {
        *cache = Some(Cached {
            environment,
            api_key: api_key.to_owned(),
            at: now,
            snapshot: snapshot.clone(),
        });
    }
}

/// Drops the cached answer, so the next read asks Bybit (a key was saved or removed). The offset
/// learned from the time endpoint stays: it is a property of this machine and a network, not of
/// the account.
pub fn forget_cache() {
    if let Ok(mut cache) = CACHE.lock() {
        *cache = None;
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
/// [`BybitReadClient`], which refuses every call: an order sheet cannot be wired to it by
/// accident.
///
/// To turn trading on: sign a POST with [`Payload::Json`] (the signing rule is already written),
/// send it to Bybit's order-create and order-cancel endpoints under `/v5/trade`, check the key's
/// permissions through [`ApiKeyInfo::permission_groups`] before the first order, and put a
/// confirmation sheet in front of every one of them. Nothing of that is here on purpose: this
/// panel is a reader.
#[allow(dead_code)]
pub trait BybitOrders {
    fn place_order(&self, request: &OrderRequest) -> Result<OrderAck, BybitAccountError>;
    fn cancel_order(
        &self,
        category: &str,
        symbol: &str,
        order_id: &str,
    ) -> Result<(), BybitAccountError>;
}

impl BybitOrders for BybitReadClient {
    fn place_order(&self, _request: &OrderRequest) -> Result<OrderAck, BybitAccountError> {
        Err(BybitAccountError::NotImplemented)
    }

    fn cancel_order(
        &self,
        _category: &str,
        _symbol: &str,
        _order_id: &str,
    ) -> Result<(), BybitAccountError> {
        Err(BybitAccountError::NotImplemented)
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
    use std::path::Path;

    // MARK: Signing

    /// The text the documentation signs for this request.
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
    fn the_environment_picks_its_host_and_round_trips() {
        assert_eq!(
            BybitEnvironment::Mainnet.base_url(),
            "https://api.bybit.com"
        );
        assert_eq!(
            BybitEnvironment::Testnet.base_url(),
            "https://api-testnet.bybit.com"
        );
        for environment in [BybitEnvironment::Mainnet, BybitEnvironment::Testnet] {
            assert_eq!(
                BybitEnvironment::parse(environment.name()),
                Some(environment)
            );
            assert_eq!(
                BybitEnvironment::parse(" TESTNET "),
                Some(BybitEnvironment::Testnet)
            );
        }
        assert_eq!(BybitEnvironment::parse("demo"), None);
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
        // What a person sees is not a column of zeros.
        assert!(wallet.coins[0].available() > 0.0);
    }

    use super::fixtures::{ORDERS, POSITIONS};

    #[test]
    fn positions_keep_closed_ones_apart_and_read_the_numbers() {
        let positions = parse_positions(POSITIONS).expect("positions");
        assert_eq!(positions.len(), 2);
        let open = positions[0].clone();
        assert!(open.is_open() && open.is_long());
        assert_eq!(open.side_label(), "Long");
        assert_eq!(open.size, 0.5);
        assert_eq!(open.mark_price, 61_000.0);
        assert_eq!(open.unrealised_pnl, 500.25);
        assert_eq!(open.leverage, 10.0);
        assert_eq!(open.liq_price, 55_000.0);
        assert_eq!(open.created_time, 1_672_383_903_000);
        assert!(!positions[1].is_open(), "size 0 is a closed position");
        assert!(!positions[1].is_long());
        assert_eq!(positions[1].side_label(), "Short");
        let snapshot = AccountSnapshot {
            environment: BybitEnvironment::Mainnet,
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
        assert_eq!(
            key.permission_groups(),
            ["ContractTrade", "Exchange", "Spot"]
        );
        assert!(key.has_ip_whitelist());
        assert_eq!(key.expiry(), None);
        assert!(key.unified);
        assert!(!key.uta);

        let open = r#"{"retCode":0,"result":{"readOnly":0,"permissions":{},"ips":["*"]}}"#;
        let key = parse_api_key(open).expect("a key");
        assert!(!key.read_only);
        assert!(key.permission_groups().is_empty());
        assert!(!key.has_ip_whitelist(), "`*` is every address");
        assert_eq!(key.expiry(), None);

        let dated = r#"{"retCode":0,"result":{"expiredAt":"2026-11-30T00:00:00.000Z"}}"#;
        assert_eq!(
            parse_api_key(dated).unwrap().expiry().as_deref(),
            Some("2026-11-30")
        );
    }

    #[test]
    fn a_refusal_is_bybits_code_and_message() {
        let refused = r#"{"retCode":10003,"retMsg":"API key is invalid","result":{}}"#;
        assert_eq!(
            parse_wallet(refused),
            Err(BybitAccountError::Rejected {
                code: 10_003,
                message: "API key is invalid".to_owned(),
            })
        );
        let error = parse_positions(refused).unwrap_err();
        assert_eq!(
            error.to_string(),
            "Bybit refused the request (10003): API key is invalid"
        );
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
        let client = BybitReadClient::new(BybitEnvironment::Mainnet, "the-key", "the-secret");
        for message in [
            BybitAccountError::NoKeys,
            BybitAccountError::Forbidden,
            BybitAccountError::NotImplemented,
            client
                .place_order(&OrderRequest::default())
                .expect_err("no order is sent"),
        ] {
            let text = message.to_string();
            assert!(!text.contains("the-secret"), "{text}");
        }
    }

    #[test]
    fn the_cache_holds_an_answer_for_fifteen_seconds() {
        let start = Instant::now();
        assert!(is_fresh(start, start));
        assert!(is_fresh(
            start,
            start + CACHE_TTL - Duration::from_millis(1)
        ));
        assert!(!is_fresh(start, start + CACHE_TTL));
        assert!(!is_fresh(start, start + Duration::from_secs(60)));
    }

    // MARK: The server's clock

    /// The answer the time endpoint gives, as Bybit sends it.
    const TIME: &str = r#"{"retCode":0,"retMsg":"OK","result":{"timeSecond":"1795964292",
        "timeNano":"1795964292930921417"},"retExtInfo":{},"time":1795964292930}"#;

    #[test]
    fn the_server_time_is_read_from_the_answer() {
        assert_eq!(parse_server_time(TIME), Some(1_795_964_292_930));
        // Without the millisecond field, the whole seconds are what there is.
        let seconds_only = r#"{"retCode":0,"result":{"timeSecond":"1795964292"}}"#;
        assert_eq!(parse_server_time(seconds_only), Some(1_795_964_292_000));
        // A refusal, or something that is not the time at all, teaches nothing.
        assert_eq!(
            parse_server_time(r#"{"retCode":10002,"retMsg":"no","result":{}}"#),
            None
        );
        assert_eq!(parse_server_time("not json"), None);
        assert_eq!(parse_server_time(r#"{"retCode":0,"result":{}}"#), None);
        assert_eq!(
            parse_server_time(r#"{"retCode":0,"result":{"timeSecond":"soon"}}"#),
            None
        );
    }

    #[test]
    fn a_request_is_stamped_behind_the_server_and_never_in_its_future() {
        // Bybit's own clock, less the guard: accepted even when this machine runs fast.
        assert_eq!(
            request_timestamp(Some(1_795_964_292_930), 1_795_964_293_500),
            1_795_964_292_930 - TIMESTAMP_GUARD_MS
        );
        // Never told: this machine's clock, as before.
        assert_eq!(
            request_timestamp(None, 1_795_964_293_500),
            1_795_964_293_500
        );
        assert!(TIMESTAMP_GUARD_MS < RECV_WINDOW_MS as i64);
    }

    #[test]
    fn a_clock_set_under_a_learned_offset_means_the_offset_is_learned_again() {
        // A clock that kept time describes the offset still.
        assert!(offset_still_describes(1_000_000, 1_000_000, 0));
        assert!(offset_still_describes(1_060_000, 1_000_000, 60_000));
        // Set by hand, or corrected by the network: the offset no longer fits this clock.
        assert!(!offset_still_describes(1_000_000 + 3_600_000, 1_000_000, 0));
        assert!(!offset_still_describes(1_000_000 - 5_500_000, 1_000_000, 0));
        // The machine's own small error is not a setting, but the guard has to cover every jump
        // that is tolerated, or a tolerated one puts the stamp in the server's future.
        assert!(offset_still_describes(1_000_000 + 100, 1_000_000, 0));
        assert!(!offset_still_describes(
            1_000_000 + CLOCK_JUMP_MS + 1,
            1_000_000,
            0
        ));
        assert!(CLOCK_JUMP_MS < TIMESTAMP_GUARD_MS);
    }

    // MARK: The live account

    #[test]
    #[ignore = "asks Bybit with the saved key"]
    fn probe_the_live_account() {
        let client = BybitReadClient::from_saved(BybitEnvironment::Mainnet).expect("a key");
        let local = crate::clock::now_ms();
        let server = server_now_ms(BybitEnvironment::Mainnet, Instant::now());
        println!("local clock {local}, server clock {server:?}");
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
        text.split("\n#[cfg(test)]\nmod ")
            .next()
            .unwrap_or(&text)
            .to_owned()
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
            "src/service/keychain/bybit_keys.rs",
            "src/ui/bybit/mod.rs",
            "src/ui/risk/mod.rs",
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

    /// Every request this panel makes is a GET, and every GET is one of the four account reads or
    /// the clock's public time.
    #[test]
    fn the_panel_asks_only_the_four_reads_and_the_clock() {
        let text = production("src/service/market/bybit_account.rs");
        for path in [
            WALLET_PATH,
            POSITIONS_PATH,
            ORDERS_PATH,
            API_KEY_PATH,
            TIME_PATH,
        ] {
            assert!(text.contains(path), "{path} is missing");
        }
        let paths: Vec<&str> = text
            .match_indices("\"/v5/")
            .map(|(at, _)| &text[at + 1..at + 40])
            .collect();
        assert_eq!(paths.len(), 5, "{paths:?}");
    }
}
