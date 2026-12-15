//! Bitunix's futures account, read-only and the signed REST transport the trading layer shares.
//!
//! Bitunix signs every private request with two SHA-256 passes:
//! `digest = SHA256(nonce + timestamp + api_key + query_params + body)` and
//! `sign = SHA256(digest + secret)`. GET parameters go into the signature as sorted `key` + `value`
//! pairs with no separators; a POST body is the exact compact JSON that is sent. Answers arrive
//! with HTTP 200 and a business `code`; a non-zero code is the exchange's refusal.
//!
//! Nothing here writes: orders, cancels, leverage and stops live in [`bitunix_trading`]. Keys come
//! from the OS key store through [`exchange_keys`] and are never logged or stored in a snapshot.
//!
//! [`bitunix_trading`]: crate::service::market::bitunix_trading

use crate::service::keychain::exchange_keys;
use crate::service::market::venue_account::{
    AccountError, AccountSnapshot, ApiKeyInfo, ClosedPosition, CoinBalance, Network, OpenOrder,
    OrderCategory, Position, ReadOnlyAccount, Side, Venue, WalletBalance,
};
use crate::service::net::http;
use serde_json::Value;

/// The one documented futures REST host: production keys trade the real account here.
pub const HOST: &str = "https://fapi.bitunix.com";

const ACCOUNT_PATH: &str = "/api/v1/futures/account";
const POSITIONS_PATH: &str = "/api/v1/futures/position/get_pending_positions";
const CLOSED_PATH: &str = "/api/v1/futures/position/get_history_positions";
const ORDERS_PATH: &str = "/api/v1/futures/trade/get_pending_orders";
const TPSL_PENDING_PATH: &str = "/api/v1/futures/tpsl/get_pending_orders";
const TICKERS_PATH: &str = "/api/v1/futures/market/tickers";
const MARGIN_COIN: &str = "USDT";
const PAGE_LIMIT: usize = 100;

pub fn host(network: Network) -> &'static str {
    let _ = network;
    HOST
}

// MARK: Signing

fn sha256_hex(text: &str) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(text.as_bytes());
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        out.push(char::from_digit(u32::from(byte >> 4), 16).unwrap_or('0'));
        out.push(char::from_digit(u32::from(byte & 0x0f), 16).unwrap_or('0'));
    }
    out
}

/// The first pass of Bitunix's double SHA-256 signature.
pub fn digest(nonce: &str, timestamp: &str, api_key: &str, query: &str, body: &str) -> String {
    sha256_hex(&format!("{nonce}{timestamp}{api_key}{query}{body}"))
}

/// The signature header: SHA-256 of the first digest followed by the secret.
pub fn signature(
    secret: &str,
    nonce: &str,
    timestamp: &str,
    api_key: &str,
    query: &str,
    body: &str,
) -> String {
    let digest = digest(nonce, timestamp, api_key, query, body);
    sha256_hex(&format!("{digest}{secret}"))
}

/// GET parameters in both forms the request needs: the URL query (`a=1&b=2`) and the signature
/// input (sorted `a1b2`, no separators).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SignedQuery {
    pairs: Vec<(String, String)>,
}

impl SignedQuery {
    pub fn new(params: &[(&str, &str)]) -> Self {
        let mut pairs: Vec<(String, String)> = params
            .iter()
            .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
            .collect();
        pairs.sort_by(|left, right| left.0.cmp(&right.0));
        Self { pairs }
    }

    pub fn url(&self) -> String {
        self.pairs
            .iter()
            .map(|(key, value)| format!("{key}={value}"))
            .collect::<Vec<_>>()
            .join("&")
    }

    pub fn sign_input(&self) -> String {
        self.pairs
            .iter()
            .map(|(key, value)| format!("{key}{value}"))
            .collect::<Vec<_>>()
            .join("")
    }
}

fn nonce() -> String {
    let mut bytes = [0u8; 16];
    if getrandom::fill(&mut bytes).is_err() {
        let seed = format!("{}:{}", crate::clock::now_ms(), std::process::id());
        let digest = sha256_hex(&seed);
        return digest[..32].to_owned();
    }
    let mut out = String::with_capacity(32);
    for byte in bytes {
        out.push(char::from_digit(u32::from(byte >> 4), 16).unwrap_or('0'));
        out.push(char::from_digit(u32::from(byte & 0x0f), 16).unwrap_or('0'));
    }
    out
}

// MARK: Envelope and numbers

/// The `data` of a `code == 0` answer, or the exchange's refusal (which also comes with HTTP 200).
pub fn data_of(body: &str) -> Result<Value, AccountError> {
    let mut value: Value =
        serde_json::from_str(body).map_err(|error| AccountError::Data(error.to_string()))?;
    let code = value
        .get("code")
        .and_then(Value::as_i64)
        .ok_or_else(|| AccountError::Data("expected a code".to_owned()))?;
    if code != 0 {
        let message = value
            .get("msg")
            .and_then(Value::as_str)
            .filter(|message| !message.is_empty())
            .unwrap_or("the request failed");
        return Err(AccountError::Rejected {
            code,
            message: message.to_owned(),
        });
    }
    Ok(value
        .get_mut("data")
        .map(Value::take)
        .unwrap_or(Value::Null))
}

fn map_transport(error: http::Error) -> AccountError {
    match error {
        http::Error::Status(403) | http::Error::Refused { code: 403, .. } => {
            AccountError::Forbidden
        }
        other => AccountError::Network(other.to_string()),
    }
}

fn scalar_number(value: &Value) -> Option<f64> {
    match value {
        Value::String(text) => text.trim().parse::<f64>().ok(),
        Value::Number(number) => number.as_f64(),
        _ => None,
    }
    .filter(|number| number.is_finite())
}

fn number(value: &Value, key: &str) -> f64 {
    value.get(key).and_then(scalar_number).unwrap_or(0.0)
}

fn integer(value: &Value, key: &str) -> i64 {
    match value.get(key) {
        Some(Value::String(text)) => text.trim().parse::<i64>().unwrap_or(0),
        Some(Value::Number(number)) => number
            .as_i64()
            .or_else(|| number.as_f64().map(|value| value as i64))
            .unwrap_or(0),
        _ => 0,
    }
}

fn text(value: &Value, key: &str) -> String {
    match value.get(key) {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Null) | None => String::new(),
        Some(other) => other.to_string(),
    }
}

fn flag(value: &Value, key: &str) -> bool {
    match value.get(key) {
        Some(Value::Bool(flag)) => *flag,
        Some(Value::String(text)) => text.eq_ignore_ascii_case("true"),
        _ => false,
    }
}

fn list_of<'a>(data: &'a Value, key: &str) -> Vec<&'a Value> {
    if let Some(items) = data.as_array() {
        return items.iter().collect();
    }
    data.get(key)
        .and_then(Value::as_array)
        .map(|items| items.iter().collect())
        .unwrap_or_default()
}

fn account_entry(data: &Value) -> Result<&Value, AccountError> {
    data.as_array()
        .and_then(|items| items.first())
        .or_else(|| data.is_object().then_some(data))
        .ok_or_else(|| AccountError::Data("expected the account object".to_owned()))
}

// MARK: Parsers

pub fn parse_wallet(data: &Value) -> Result<WalletBalance, AccountError> {
    let entry = account_entry(data)?;
    let available = number(entry, "available");
    let frozen = number(entry, "frozen");
    let margin = number(entry, "margin");
    let wallet_balance = available + frozen + margin;
    let equity = wallet_balance
        + number(entry, "crossUnrealizedPNL")
        + number(entry, "isolationUnrealizedPNL");
    let coin = CoinBalance {
        coin: MARGIN_COIN.to_owned(),
        wallet_balance,
        equity,
        usd_value: equity,
        available_to_withdraw: None,
        locked: frozen + margin,
    };
    Ok(WalletBalance {
        total_equity: equity,
        total_wallet_balance: wallet_balance,
        total_available_balance: Some(available),
        coins: vec![coin],
    })
}

pub fn parse_positions(data: &Value) -> Result<Vec<Position>, AccountError> {
    let items = match data {
        Value::Null => Vec::new(),
        Value::Array(items) => items.iter().collect(),
        other => {
            return Err(AccountError::Data(format!(
                "expected a position list, got {other}"
            )));
        }
    };
    let mut positions = Vec::with_capacity(items.len());
    for item in items {
        let qty = number(item, "qty");
        let avg_price = number(item, "avgOpenPrice");
        let position_value = number(item, "entryValue");
        positions.push(Position {
            symbol: text(item, "symbol"),
            side: Side::of(&text(item, "side")),
            size: qty.abs(),
            avg_price,
            mark_price: 0.0,
            position_value: if position_value > 0.0 {
                position_value
            } else {
                qty.abs() * avg_price
            },
            unrealised_pnl: number(item, "unrealizedPNL"),
            leverage: number(item, "leverage"),
            liq_price: number(item, "liqPrice"),
            take_profit: 0.0,
            stop_loss: 0.0,
            trailing_stop: 0.0,
            created_time: integer(item, "ctime"),
            updated_time: integer(item, "mtime"),
        });
    }
    Ok(positions)
}

/// The mark price of each symbol from `/tickers`; falls back to the last price when mark is absent.
pub fn parse_marks(data: &Value) -> std::collections::HashMap<String, f64> {
    let mut marks = std::collections::HashMap::new();
    for item in list_of(data, "tickers") {
        let symbol = text(item, "symbol");
        let mark = number(item, "markPrice");
        let last = number(item, "lastPrice");
        let price = if mark > 0.0 { mark } else { last };
        if !symbol.is_empty() && price > 0.0 {
            marks.insert(symbol, price);
        }
    }
    marks
}

pub fn parse_tpsl(data: &Value) -> Vec<(String, f64, f64)> {
    list_of(data, "orderList")
        .into_iter()
        .map(|item| {
            (
                text(item, "positionId"),
                number(item, "tpPrice"),
                number(item, "slPrice"),
            )
        })
        .collect()
}

fn order_status(word: &str) -> String {
    match word {
        "NEW" => "New".to_owned(),
        "PART_FILLED" => "PartiallyFilled".to_owned(),
        "CANCELED" => "Canceled".to_owned(),
        "FILLED" => "Filled".to_owned(),
        "INIT" => "Init".to_owned(),
        other => other.to_owned(),
    }
}

fn order_type(word: &str) -> String {
    match word.to_ascii_uppercase().as_str() {
        "LIMIT" => "Limit".to_owned(),
        "MARKET" => "Market".to_owned(),
        _ => word.to_owned(),
    }
}

pub fn parse_orders(data: &Value) -> Result<Vec<OpenOrder>, AccountError> {
    let items = list_of(data, "orderList");
    let mut orders = Vec::with_capacity(items.len());
    for item in items {
        let mut kind = text(item, "orderType");
        if kind.is_empty() {
            kind = text(item, "type");
        }
        orders.push(OpenOrder {
            symbol: text(item, "symbol"),
            order_id: text(item, "orderId"),
            client_id: text(item, "clientId"),
            category: OrderCategory::Linear,
            side: Side::of(&text(item, "side")),
            order_type: order_type(&kind),
            order_status: order_status(&text(item, "status")),
            time_in_force: text(item, "effect"),
            qty: number(item, "qty"),
            price: number(item, "price"),
            trigger_price: 0.0,
            take_profit: number(item, "tpPrice"),
            stop_loss: number(item, "slPrice"),
            reduce_only: flag(item, "reduceOnly"),
            trailing: false,
            created_time: integer(item, "ctime"),
            updated_time: integer(item, "mtime"),
        });
    }
    Ok(orders)
}

pub fn parse_closed(data: &Value) -> Result<Vec<ClosedPosition>, AccountError> {
    let items = list_of(data, "positionList");
    Ok(items
        .into_iter()
        .map(|item| {
            let realized = number(item, "realizedPNL");
            let fee = number(item, "fee").abs();
            let funding = number(item, "funding");
            ClosedPosition {
                symbol: text(item, "symbol"),
                side: Side::of(&text(item, "side")),
                qty: number(item, "maxQty"),
                entry: number(item, "entryPrice"),
                exit: number(item, "closePrice"),
                profit: realized + funding - fee,
                closed_at: integer(item, "mtime") / 1000,
            }
        })
        .collect())
}

/// The page total some answers carry, for pagination.
fn total_of(data: &Value, key: &str) -> usize {
    let items = list_of(data, key);
    data.get("total")
        .and_then(|value| match value {
            Value::Number(number) => number.as_u64().map(|n| n as usize),
            Value::String(text) => text.trim().parse::<usize>().ok(),
            _ => None,
        })
        .unwrap_or(items.len())
}

// MARK: The client

pub struct BitunixAccount {
    network: Network,
    api_key: String,
    api_secret: String,
}

impl BitunixAccount {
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
                crate::i18n::tr!(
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

    pub fn api_key_info(&self) -> ApiKeyInfo {
        // Bitunix publishes no key-description endpoint; only the account read proves the key works.
        ApiKeyInfo {
            id: exchange_keys::mask_key(&self.api_key),
            note: String::new(),
            read_only: false,
            permissions: Vec::new(),
            ip_whitelist: false,
            expiry: None,
        }
    }

    fn auth_headers(&self, query: &str, body: &str) -> Vec<(&'static str, String)> {
        let nonce = nonce();
        let timestamp = crate::clock::now_ms().to_string();
        let sign = signature(
            &self.api_secret,
            &nonce,
            &timestamp,
            &self.api_key,
            query,
            body,
        );
        vec![
            ("api-key", self.api_key.clone()),
            ("sign", sign),
            ("nonce", nonce),
            ("timestamp", timestamp),
            ("language", "en-US".to_owned()),
        ]
    }

    fn get(&self, path: &str, params: &[(&str, &str)]) -> Result<Value, AccountError> {
        let query = SignedQuery::new(params);
        let query_url = query.url();
        let url = if query_url.is_empty() {
            format!("{HOST}{path}")
        } else {
            format!("{HOST}{path}?{query_url}")
        };
        let owned = self.auth_headers(&query.sign_input(), "");
        let headers: Vec<(&str, &str)> = owned
            .iter()
            .map(|(name, value)| (*name, value.as_str()))
            .collect();
        let body = http::get_text(&url, &headers, http::Retry::Transient).map_err(map_transport)?;
        data_of(&body)
    }

    /// A signed POST, with the JSON body signed exactly as it is sent.
    pub fn post(&self, path: &str, body: &str) -> Result<Value, AccountError> {
        let owned = self.auth_headers("", body);
        let headers: Vec<(&str, &str)> = owned
            .iter()
            .map(|(name, value)| (*name, value.as_str()))
            .collect();
        let url = format!("{HOST}{path}");
        let answer =
            http::post_json(&url, &headers, body, http::Retry::Never).map_err(map_transport)?;
        data_of(&answer)
    }

    /// The account's `positionMode` (`ONE_WAY` or `HEDGE`).
    pub fn position_mode(&self) -> Result<String, AccountError> {
        let data = self.get(ACCOUNT_PATH, &[("marginCoin", MARGIN_COIN)])?;
        let entry = account_entry(&data)?;
        let mode = text(entry, "positionMode");
        if mode.is_empty() {
            return Err(AccountError::Data(
                "expected the account position mode".to_owned(),
            ));
        }
        Ok(mode)
    }

    fn orders(&self) -> Result<Vec<OpenOrder>, AccountError> {
        let mut all = Vec::new();
        let mut skip = 0usize;
        for _ in 0..10 {
            let skip_text = skip.to_string();
            let limit_text = PAGE_LIMIT.to_string();
            let data = self.get(ORDERS_PATH, &[("skip", &skip_text), ("limit", &limit_text)])?;
            let page = parse_orders(&data)?;
            let total = total_of(&data, "orderList");
            let fetched = page.len();
            all.extend(page);
            skip += fetched;
            if fetched < PAGE_LIMIT || skip >= total {
                break;
            }
        }
        Ok(all)
    }

    fn marks(
        &self,
        symbols: &[String],
    ) -> Result<std::collections::HashMap<String, f64>, AccountError> {
        if symbols.is_empty() {
            return Ok(std::collections::HashMap::new());
        }
        let joined = symbols.join(",");
        let data = self.get(TICKERS_PATH, &[("symbols", &joined)])?;
        Ok(parse_marks(&data))
    }

    /// Open positions with their exchange TP/SL. Closed positions are in [`Self::closed_positions`].
    pub fn closed_positions(&self) -> Result<Vec<ClosedPosition>, AccountError> {
        let limit_text = PAGE_LIMIT.to_string();
        let data = self.get(CLOSED_PATH, &[("limit", &limit_text)])?;
        parse_closed(&data)
    }

    /// One open position of `symbol`: its exchange id and the TP/SL the exchange currently holds.
    /// `None` when the account holds no position in that market.
    pub fn position_protection(
        &self,
        symbol: &str,
    ) -> Result<Option<(String, f64, f64)>, AccountError> {
        let data = self.get(POSITIONS_PATH, &[("symbol", symbol)])?;
        let Some(position_id) = open_position_id(&data, symbol)? else {
            return Ok(None);
        };
        let tpsl = self.get(TPSL_PENDING_PATH, &[("symbol", symbol)])?;
        let (tp, sl) = parse_tpsl(&tpsl)
            .into_iter()
            .find(|(id, _, _)| id == &position_id)
            .map(|(_, tp, sl)| (tp, sl))
            .unwrap_or((0.0, 0.0));
        Ok(Some((position_id, tp, sl)))
    }

    /// The exchange id of the open position in `symbol`, if the account holds one.
    pub fn position_id(&self, symbol: &str) -> Result<Option<String>, AccountError> {
        let data = self.get(POSITIONS_PATH, &[("symbol", symbol)])?;
        open_position_id(&data, symbol)
    }

    pub fn snapshot(&self) -> Result<AccountSnapshot, AccountError> {
        let wallet = parse_wallet(&self.get(ACCOUNT_PATH, &[("marginCoin", MARGIN_COIN)])?)?;
        let raw_positions = self.get(POSITIONS_PATH, &[])?;
        let position_ids = position_ids(&raw_positions);
        let mut positions = parse_positions(&raw_positions)?;
        let orders = self.orders()?;
        let tpsl = self.get(TPSL_PENDING_PATH, &[])?;
        let protection = parse_tpsl(&tpsl);
        let symbols: Vec<String> = positions
            .iter()
            .map(|position| position.symbol.clone())
            .collect();
        // Mark price is an enrichment of the position row: a ticker failure leaves the price
        // unknown instead of hiding the whole account.
        let marks = self.marks(&symbols).unwrap_or_default();
        for (index, position) in positions.iter_mut().enumerate() {
            if let Some(mark) = marks.get(&position.symbol) {
                position.mark_price = *mark;
                position.position_value = position.size * mark;
            }
            if let Some(id) = position_ids.get(index)
                && let Some((_, tp, sl)) = protection
                    .iter()
                    .find(|(position_id, _, _)| position_id == id)
            {
                position.take_profit = *tp;
                position.stop_loss = *sl;
            }
        }
        Ok(AccountSnapshot {
            venue: Venue::Bitunix,
            network: self.network,
            wallet,
            positions,
            orders,
            api_key: self.api_key_info(),
            fetched_at_ms: crate::clock::now_ms(),
        })
    }
}

fn position_ids(data: &Value) -> Vec<String> {
    match data {
        Value::Array(items) => items.iter().map(|item| text(item, "positionId")).collect(),
        _ => Vec::new(),
    }
}

/// The id of the open position in `symbol` from a pending-positions answer.
fn open_position_id(data: &Value, symbol: &str) -> Result<Option<String>, AccountError> {
    let ids = position_ids(data);
    let positions = parse_positions(data)?;
    let Some(index) = positions
        .iter()
        .position(|position| position.is_open() && position.symbol.eq_ignore_ascii_case(symbol))
    else {
        return Ok(None);
    };
    let position_id = ids.get(index).cloned().unwrap_or_default();
    if position_id.is_empty() {
        return Err(AccountError::Data("expected the position id".to_owned()));
    }
    Ok(Some(position_id))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_signature_matches_the_official_reference_vector() {
        let body = r#"{"uid":"2899","arr":[{"id":1,"name":"maple"},{"id":2,"name":"lily"}]}"#;
        let digest = digest("123456", "20241120123045", "yourApiKey", "id1uid200", body);
        assert_eq!(
            digest,
            "75099831ac6803e9c5b79dd3cde2c3c529b4750bd3508186afdde0dd13599b38"
        );
        let sign = signature(
            "yourSecretKey",
            "123456",
            "20241120123045",
            "yourApiKey",
            "id1uid200",
            body,
        );
        assert_eq!(
            sign,
            "00397cd1e52c7dce3258067324363b6361fabc9178a0912b330c138db8745655"
        );
    }

    #[test]
    fn a_query_is_sorted_and_signed_without_separators() {
        let query = SignedQuery::new(&[("symbol", "BTCUSDT"), ("marginCoin", "USDT")]);
        assert_eq!(query.url(), "marginCoin=USDT&symbol=BTCUSDT");
        assert_eq!(query.sign_input(), "marginCoinUSDTsymbolBTCUSDT");
        let empty = SignedQuery::new(&[]);
        assert!(empty.url().is_empty());
        assert!(empty.sign_input().is_empty());
        assert_eq!(nonce().len(), 32);
        assert_ne!(nonce(), nonce());
    }

    #[test]
    fn a_business_error_is_a_refusal_even_with_http_200() {
        let error = data_of(r#"{"code":10005,"data":null,"msg":"Too many requests"}"#)
            .expect_err("a refusal");
        assert_eq!(
            error,
            AccountError::Rejected {
                code: 10005,
                message: "Too many requests".to_owned()
            }
        );
        let data = data_of(r#"{"code":0,"data":{"serverTime":1},"msg":"Success"}"#).expect("data");
        assert_eq!(data["serverTime"], 1);
    }

    #[test]
    fn the_wallet_is_one_usdt_coin_with_equity_and_available() {
        let body = r#"{"code":0,"data":[{"marginCoin":"USDT","available":"1000","frozen":"20","margin":"10","transfer":"900","positionMode":"ONE_WAY","crossUnrealizedPNL":"2","isolationUnrealizedPNL":"-0.5","bonus":"0"}],"msg":"Success"}"#;
        let wallet = parse_wallet(&data_of(body).expect("data")).expect("a wallet");
        assert_eq!(wallet.total_wallet_balance, 1030.0);
        assert_eq!(wallet.total_equity, 1031.5);
        assert_eq!(wallet.total_available_balance, Some(1000.0));
        assert_eq!(wallet.coins.len(), 1);
        let coin = &wallet.coins[0];
        assert_eq!(coin.coin, "USDT");
        assert_eq!(coin.locked, 30.0);
        assert_eq!(coin.available(), 1000.0);
        assert!(coin.is_held());
    }

    #[test]
    fn positions_and_tpsl_keep_side_size_entry_and_levels() {
        let body = r#"{"code":0,"data":[{"positionId":"12345678","symbol":"BTCUSDT","qty":"0.5","entryValue":"30000","side":"SHORT","positionMode":"ONE_WAY","marginMode":"ISOLATION","leverage":100,"fee":"0.1","funding":"-0.2","realizedPNL":"102.9","margin":"300","unrealizedPNL":"1.5","liqPrice":"22209","marginRate":"0.01","avgOpenPrice":"60000","ctime":1691382137448,"mtime":1691382137449}],"msg":"Success"}"#;
        let data = data_of(body).expect("data");
        let ids = position_ids(&data);
        let positions = parse_positions(&data).expect("positions");
        assert_eq!(ids, vec!["12345678"]);
        assert_eq!(positions.len(), 1);
        let position = &positions[0];
        assert_eq!(position.symbol, "BTCUSDT");
        assert_eq!(position.side, Side::Sell);
        assert_eq!(position.size, 0.5);
        assert_eq!(position.avg_price, 60000.0);
        assert_eq!(position.position_value, 30000.0);
        assert_eq!(position.unrealised_pnl, 1.5);
        assert_eq!(position.leverage, 100.0);
        assert_eq!(position.side_label(), "Short");

        let tpsl = data_of(r#"{"code":0,"data":[{"id":"1","positionId":"12345678","symbol":"BTCUSDT","tpPrice":"50000","slPrice":"70000"}],"msg":"Success"}"#).expect("tpsl");
        assert_eq!(
            parse_tpsl(&tpsl),
            vec![("12345678".to_owned(), 50000.0, 70000.0)]
        );
    }

    #[test]
    fn orders_read_both_order_type_spellings_and_reduce_only() {
        let body = r#"{"code":0,"data":{"orderList":[{"orderId":"111","clientId":"svechka-1","symbol":"BTCUSDT","qty":"1","tradeQty":"0.5","price":"60000","side":"SELL","orderType":"LIMIT","effect":"PostOnly","reduceOnly":true,"status":"PART_FILLED","tpPrice":"61000","slPrice":"59000","ctime":1597026383085,"mtime":1597026383086},{"orderId":"222","symbol":"ETHUSDT","qty":"2","price":"3000","side":"BUY","type":"MARKET","reduceOnly":false,"status":"NEW","ctime":1,"mtime":2}],"total":2},"msg":"Success"}"#;
        let orders = parse_orders(&data_of(body).expect("data")).expect("orders");
        assert_eq!(orders.len(), 2);
        assert_eq!(orders[0].order_id, "111");
        assert_eq!(orders[0].client_id, "svechka-1");
        assert_eq!(orders[0].side, Side::Sell);
        assert_eq!(orders[0].order_type, "Limit");
        assert_eq!(orders[0].order_status, "PartiallyFilled");
        assert_eq!(orders[0].time_in_force, "PostOnly");
        assert!(orders[0].reduce_only);
        assert_eq!(orders[0].take_profit, 61000.0);
        assert_eq!(orders[0].stop_loss, 59000.0);
        assert_eq!(orders[1].order_type, "Market");
        assert_eq!(orders[1].order_status, "New");
        assert!(!orders[1].reduce_only);
    }

    #[test]
    fn closed_positions_carry_entry_exit_and_net_result() {
        let body = r#"{"code":0,"data":{"positionList":[{"positionId":"1","symbol":"BTCUSDT","maxQty":"0.5","entryPrice":"60000","closePrice":"61000","side":"LONG","fee":"0.1","funding":"-0.2","realizedPNL":"102.9","mtime":1691382137448}],"total":1},"msg":"Success"}"#;
        let trades = parse_closed(&data_of(body).expect("data")).expect("closed");
        assert_eq!(trades.len(), 1);
        let trade = &trades[0];
        assert_eq!(trade.symbol, "BTCUSDT");
        assert_eq!(trade.side, Side::Buy);
        assert_eq!(trade.qty, 0.5);
        assert_eq!(trade.entry, 60000.0);
        assert_eq!(trade.exit, 61000.0);
        assert!((trade.profit - 102.6).abs() < 1e-9);
        assert_eq!(trade.closed_at, 1691382137);
    }

    #[test]
    fn marks_prefer_mark_price_and_fall_back_to_last() {
        let data = data_of(r#"{"code":0,"data":[{"symbol":"BTCUSDT","markPrice":"60100","lastPrice":"60000"},{"symbol":"ETHUSDT","lastPrice":"3000"}],"msg":"Success"}"#).expect("data");
        let marks = parse_marks(&data);
        assert_eq!(marks.get("BTCUSDT"), Some(&60100.0));
        assert_eq!(marks.get("ETHUSDT"), Some(&3000.0));
    }

    #[test]
    fn an_unsupported_network_is_refused() {
        let error = BitunixAccount::from_saved(Network::Testnet).err();
        assert!(matches!(error, Some(AccountError::Refused(_))));
        assert!(!Venue::Bitunix.has(Network::Demo));
    }
}

impl ReadOnlyAccount for BitunixAccount {
    fn venue(&self) -> Venue {
        Venue::Bitunix
    }

    fn network(&self) -> Network {
        self.network
    }

    fn key_mask(&self) -> String {
        exchange_keys::mask_key(&self.api_key)
    }

    fn snapshot(&self) -> Result<AccountSnapshot, AccountError> {
        BitunixAccount::snapshot(self)
    }

    fn closed_positions(&self) -> Result<Vec<ClosedPosition>, AccountError> {
        BitunixAccount::closed_positions(self)
    }

    fn positions(&self) -> Result<Vec<Position>, AccountError> {
        parse_positions(&self.get(POSITIONS_PATH, &[])?)
    }
}
