//! Bybit's v5 REST, signed: what the account holds, what is resting in one market, and the three
//! writes the watcher makes — the position's protection set in one request, one order cancelled,
//! one order moved.
//!
//! Two things here must be right or nothing else is. The first is the signature: Bybit reads
//! `timestamp + api_key + recv_window + payload` back out of the request it receives and compares
//! the digest, so the payload has to be the query string of a read or the JSON body of a write
//! exactly as it goes on the wire, and the four pieces have to be in that order. The second is the
//! clock: a request is stamped with the exchange's own time, because Bybit refuses a timestamp
//! ahead of its server and this program runs on a machine nobody watches. The offset is read once
//! from `/v5/market/time` and read again when a request comes back refused for its time, so a clock
//! that drifts while the watcher runs does not stop it.
//!
//! A refusal is not a network failure. Bybit answers HTTP 200 and puts its verdict in the body's
//! `retCode`, so every answer is read for that code before a single number is believed; a code that
//! is not zero is an error whose sentence is the exchange's own `retMsg`, with the path that was
//! refused in front of it, because a person reading the log wants to know which request failed.
//!
//! What leaves this module is the watcher's own vocabulary ([`crate::types`]): a [`Position`] whose
//! size is positive and whose side says which way, an [`Order`] carrying the exchange's id and this
//! app's name. The judgement is made in [`crate::engine`], and a rule there should never have to
//! know a JSON field.

use crate::types::{Order, Position, Side};
use hmac::{Hmac, Mac};
use serde_json::{Value, json};
use sha2::Sha256;
use std::collections::HashMap;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// How long a request stays valid at Bybit's end, in milliseconds (`X-BAPI-RECV-WINDOW`). Generous
/// on purpose: the watcher signs on a machine whose clock is read a few seconds earlier, and the
/// window is what covers the time between the exchange's answer and the request signed with it.
const RECV_WINDOW_MS: u64 = 20_000;

/// The markets the watcher was written for: USDT perpetuals, and nothing else on the account.
const CATEGORY: &str = "linear";

/// How many orders one read of a market asks for — Bybit's own maximum for the endpoint.
const ORDER_LIMIT: usize = 50;

/// Where Bybit publishes its own time: public, signed by nobody, and the one request this client
/// makes without a timestamp of its own.
const TIME_PATH: &str = "/v5/market/time";
const POSITIONS_PATH: &str = "/v5/position/list";
const ORDERS_PATH: &str = "/v5/order/realtime";
const TRADING_STOP_PATH: &str = "/v5/position/trading-stop";
const CANCEL_PATH: &str = "/v5/order/cancel";
const AMEND_PATH: &str = "/v5/order/amend";
const INSTRUMENTS_PATH: &str = "/v5/market/instruments-info";
const CREATE_PATH: &str = "/v5/order/create";
const CLOSED_PATH: &str = "/v5/position/closed-pnl";

/// Bybit's code for a request whose time is outside the window — and, because the exchange tells
/// the three apart by nothing else, for a signature that does not match and a key it does not know
/// as well. It is the one refusal worth asking again with a freshly read clock; a request refused
/// twice is reported, never retried a third time.
const CLOCK_ERROR: i64 = 10_002;

/// What a request carries that the signature covers: the query string of a read, or the JSON body
/// of a write, exactly as it goes out.
#[derive(Clone, Copy)]
enum Payload<'a> {
    Query(&'a str),
    Body(&'a str),
}

impl Payload<'_> {
    fn text(&self) -> &str {
        match self {
            Self::Query(text) | Self::Body(text) => text,
        }
    }
}

/// A signed Bybit client for one network. Holds the key it signs with and the clock it signs
/// against, and nothing else that a person could be surprised to find in memory.
pub struct Client {
    /// The host every request goes to. `demo` and `mainnet` are separate networks with separate
    /// accounts: a key made on one opens nothing on the other.
    base: &'static str,
    agent: ureq::Agent,
    key: String,
    secret: String,
    /// The exchange's time minus this machine's, in milliseconds, once it has been read. `None`
    /// while no request has needed a timestamp yet, and again after one was refused for its time.
    offset: Option<i64>,
    /// The price step of each market already looked up. An instrument's rules do not change while
    /// the watcher runs, and a tick is needed for every stop it sets, so a market is asked once.
    markets: HashMap<String, Market>,
    ticks: HashMap<String, f64>,
}

impl Client {
    /// A client for one network: `demo` (api-demo.bybit.com) or `mainnet` (api.bybit.com).
    ///
    /// Nothing is sent from here. A key without a secret, or a network Bybit does not answer on, is
    /// refused now rather than as a "10002" on every request later, which would read as a broken
    /// key; the clock is read by the first request that needs a timestamp, so a client can be built
    /// while the exchange is unreachable.
    pub fn new(network: &str, key: String, secret: String) -> Result<Self, String> {
        let network = network.trim();
        let base = match network {
            "demo" => "https://api-demo.bybit.com",
            "mainnet" => "https://api.bybit.com",
            other => {
                return Err(format!(
                    "`{other}` is no Bybit network: `demo` or `mainnet`"
                ));
            }
        };
        if key.trim().is_empty() || secret.trim().is_empty() {
            return Err(format!(
                "{network}: the exchange needs both a key and its secret"
            ));
        }
        let agent = ureq::AgentBuilder::new()
            // A request the watcher waits on forever stops the whole loop of markets behind it;
            // ten seconds is longer than the exchange takes to answer and shorter than a person's
            // patience with a stop that has not moved yet.
            .timeout(Duration::from_secs(10))
            .build();
        Ok(Self {
            base,
            agent,
            key,
            secret,
            offset: None,
            markets: HashMap::new(),
            ticks: HashMap::new(),
        })
    }

    /// The open positions of the account, entered markets only (size != 0).
    ///
    /// Bybit lists every perpetual the account could trade, so a market with no position in it
    /// still answers with a row of zeros; a row of zeros is not a position and has nowhere to put a
    /// stop.
    pub fn positions(&mut self) -> Result<Vec<Position>, String> {
        let query = format!("category={CATEGORY}&settleCoin=USDT&limit=200");
        let result = self.request(POSITIONS_PATH, Payload::Query(&query))?;
        positions_of(&result).map_err(|problem| format!("{POSITIONS_PATH}: {problem}"))
    }

    /// The resting orders of one market, ours and the person's alike (`client_id` empty for the
    /// person's own).
    ///
    /// `openOnly=0` asks for the orders that are still working. The watcher amends and cancels by
    /// id, so a filled or cancelled row would be an order it tried to move after the exchange had
    /// already finished with it.
    pub fn orders(&mut self, symbol: &str) -> Result<Vec<Order>, String> {
        let symbol = symbol.trim();
        let query = format!("category={CATEGORY}&symbol={symbol}&openOnly=0&limit={ORDER_LIMIT}");
        let result = self.request(ORDERS_PATH, Payload::Query(&query))?;
        orders_of(&result).map_err(|problem| format!("{ORDERS_PATH}: {problem}"))
    }

    /// The last trade that ended in this market, as the exchange books it: what it made after the
    /// fees, and the average prices it opened and closed at. This is what the message about a closed
    /// position is written from, so it says what the person earned rather than what the watcher
    /// remembered before the exit.
    pub fn closed_trade(&mut self, symbol: &str) -> Result<Option<ClosedTrade>, String> {
        let symbol = symbol.trim();
        let query = format!("category={CATEGORY}&symbol={symbol}&limit=1");
        let result = self.request(CLOSED_PATH, Payload::Query(&query))?;
        closed_of(&result).map_err(|problem| format!("{CLOSED_PATH}: {problem}"))
    }

    /// Sets the position's protection in ONE request: Bybit clears a field a request leaves out, so
    /// all four always go. A zero means "none".
    ///
    /// The take profit and the stop are held on the position, and each request is read as the whole
    /// of them rather than as a change to one: a level left out is a level the person's protection
    /// loses without anyone having decided that. So both go as numbers every time, and a zero is how
    /// the call says the position carries none.
    ///
    /// The trailing pair is the one exception, and it is why this body is written out by hand. Bybit
    /// takes `trailingStop` as a **price distance** and refuses a percentage as a malformed number
    /// (`retCode 10001`), and the two fields act only when they are present: their absence leaves a
    /// trailing stop the position already carries alone, which is what a later call that only moves
    /// the stop needs. A distance of zero is not "no trailing stop" either — it is a stop no
    /// distance behind the price — so the pair goes only when there is one to set.
    pub fn stop(
        &mut self,
        symbol: &str,
        take_profit: f64,
        stop_loss: f64,
        trailing: f64,
        activation: f64,
    ) -> Result<(), String> {
        let mut body = json!({
            "category": CATEGORY,
            "symbol": symbol.trim(),
            "tpslMode": "Full",
            "takeProfit": number_text(take_profit),
            "stopLoss": number_text(stop_loss),
        });
        if let Some(object) = body.as_object_mut()
            && trailing > 0.0
        {
            object.insert("trailingStop".to_owned(), json!(number_text(trailing)));
            // The price the distance starts following from is the trailing stop's own number: a
            // distance with no price follows from the moment it is set, which is not a moment
            // anybody asked for.
            if activation > 0.0 {
                object.insert("activePrice".to_owned(), json!(number_text(activation)));
            }
        }
        let body = body.to_string();
        self.request(TRADING_STOP_PATH, Payload::Body(&body))?;
        Ok(())
    }

    /// Cancels one working order.
    pub fn cancel(&mut self, symbol: &str, order_id: &str) -> Result<(), String> {
        let body = json!({
            "category": CATEGORY,
            "symbol": symbol.trim(),
            "orderId": order_id.trim(),
        })
        .to_string();
        self.request(CANCEL_PATH, Payload::Body(&body))?;
        Ok(())
    }

    /// Moves one working order to another price, keeping its size.
    ///
    /// `qty` is the order's whole size, not the part of it that changes: Bybit amends an order by
    /// replacing the size it holds, so the size passed has to be the order's own one
    /// ([`Order::qty`]) or the ladder grows or shrinks with every step the price takes.
    pub fn amend(
        &mut self,
        symbol: &str,
        order_id: &str,
        qty: f64,
        price: f64,
    ) -> Result<(), String> {
        let body = json!({
            "category": CATEGORY,
            "symbol": symbol.trim(),
            "orderId": order_id.trim(),
            "qty": number_text(qty),
            "price": number_text(price),
        })
        .to_string();
        self.request(AMEND_PATH, Payload::Body(&body))?;
        Ok(())
    }

    /// The market's price step (tick size), from the instrument's rules; cached per market.
    ///
    /// A stop set between two steps is a stop the exchange rounds itself, and one it rounds the
    /// wrong way is a stop behind the market that closes the position the moment it is set. The
    /// step is the same for every price of a market, so it is read once and kept.
    /// The two steps a symbol is traded on: its price tick and its lot size. Everything the watcher
    /// places or moves is snapped to them, so the exchange keeps what it is sent.
    pub fn market(&mut self, symbol: &str) -> Result<Market, String> {
        let symbol = symbol.trim();
        if let Some(market) = self.markets.get(symbol) {
            return Ok(*market);
        }
        let query = format!("category={CATEGORY}&symbol={symbol}");
        let result = self.request(INSTRUMENTS_PATH, Payload::Query(&query))?;
        let market =
            steps_of(&result).map_err(|problem| format!("{INSTRUMENTS_PATH}: {problem}"))?;
        self.markets.insert(symbol.to_owned(), market);
        self.ticks.insert(symbol.to_owned(), market.tick);
        Ok(market)
    }

    /// Places one order and returns the id the exchange gave it. A limit, good until cancelled,
    /// with a client id the watcher can find it by later.
    pub fn place(&mut self, order: &NewOrder<'_>) -> Result<String, String> {
        let body = json!({
            "category": CATEGORY,
            "symbol": order.symbol.trim(),
            "side": order.side, 
            "orderType": "Limit",
            "qty": number_text(order.qty),
            "price": number_text(order.price),
            "timeInForce": "GTC",
            "reduceOnly": order.reduce_only,
            "orderLinkId": order.client_id.trim(),
        })
        .to_string();
        let result = self.request(CREATE_PATH, Payload::Body(&body))?;
        result
            .get("orderId")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .ok_or_else(|| format!("{CREATE_PATH}: no order id in the answer"))
    }

    /// The exchange's own time minus this machine's, in milliseconds, compensated on every request.
    ///
    /// Read from the exchange the first time it is asked for and read again by any request the
    /// exchange refused for its clock, so a machine that is seconds off still signs requests the
    /// exchange accepts. A client that has not asked yet asks here, which is the only place a clock
    /// that cannot be read is reported as an error: a request with no offset still goes out on this
    /// machine's time, because a clock nobody could read is not a reason to do nothing.
    pub fn offset_ms(&mut self) -> Result<i64, String> {
        if let Some(offset) = self.offset {
            return Ok(offset);
        }
        let offset = self.measure().map_err(Refusal::problem)?;
        self.offset = Some(offset);
        Ok(offset)
    }

    /// One signed request, answered with its `result`. The clock is read before the first request,
    /// and once more if the exchange says the time was wrong, so no caller has to know about
    /// either; a second refusal for the same reason is reported rather than retried again.
    fn request(&mut self, path: &str, payload: Payload<'_>) -> Result<Value, String> {
        if self.offset.is_none() {
            self.offset = self.measure().ok();
        }
        match self.attempt(path, payload) {
            Err(refusal) if refusal.code == Some(CLOCK_ERROR) => {
                // The clock drifted while the watcher was running: read it again and send the same
                // request once more, rather than report a failure the exchange did not have.
                self.offset = self.measure().ok();
                self.attempt(path, payload).map_err(Refusal::problem)
            }
            answer => answer.map_err(Refusal::problem),
        }
    }

    /// One request on the wire: signed with the compensated timestamp, sent, and read for the
    /// exchange's verdict before any of its numbers are believed.
    fn attempt(&self, path: &str, payload: Payload<'_>) -> Result<Value, Refusal> {
        let timestamp = self.timestamp();
        let headers = self
            .signed_headers(timestamp, payload)
            .ok_or_else(|| Refusal::unsigned(path))?;
        let url = format!("{}{path}", self.base);
        let outcome = match payload {
            Payload::Query(query) => {
                let mut request = self.agent.get(&format!("{url}?{query}"));
                for (name, value) in &headers {
                    request = request.set(name, value);
                }
                request.call()
            }
            // A write's body is signed exactly as it is sent, so it is serialised once, held in
            // one string, and handed to the exchange as that string.
            Payload::Body(body) => {
                let mut request = self
                    .agent
                    .post(&url)
                    .set("Content-Type", "application/json");
                for (name, value) in &headers {
                    request = request.set(name, value);
                }
                request.send_string(body)
            }
        };
        let (status, body) = match outcome {
            Ok(response) => {
                let status = response.status();
                let body = response
                    .into_string()
                    .map_err(|error| Refusal::unreachable(path, &error.to_string()))?;
                (status, body)
            }
            // Bybit answers a request it has read with HTTP 200 and a `retCode`; a status that is
            // not 200 comes from the edge in front of it. Its body is still worth reading, since
            // a refusal there sometimes carries the exchange's own sentence. A body that cannot be
            // read is not a reason to lose the status, which is all this refusal has.
            Err(ureq::Error::Status(status, response)) => {
                (status, response.into_string().unwrap_or_default())
            }
            Err(error) => return Err(Refusal::unreachable(path, &error.to_string())),
        };
        answer_of(path, status, &body)
    }

    /// The timestamp a request carries: this machine's clock with the exchange's offset taken off.
    /// Before the offset is known — the first request of a client whose clock read failed — this
    /// machine's own time goes out, which is what a machine with a good clock would send anyway.
    fn timestamp(&self) -> i64 {
        stamp(self.offset.unwrap_or(0), now_ms())
    }

    /// Bybit's own clock, as the offset against this machine's. `/v5/market/time` is public and
    /// signed by nobody, which is why this is the one request that needs no offset to make.
    fn measure(&self) -> Result<i64, Refusal> {
        let url = format!("{}{TIME_PATH}", self.base);
        let body = self
            .agent
            .get(&url)
            .call()
            .map_err(|error| Refusal::unreachable(TIME_PATH, &error.to_string()))?
            .into_string()
            .map_err(|error| Refusal::unreachable(TIME_PATH, &error.to_string()))?;
        let exchange = server_time_ms(&body)
            .ok_or_else(|| Refusal::malformed(TIME_PATH, "no time in the answer"))?;
        Ok(exchange - now_ms())
    }

    /// The `X-BAPI-*` headers of one request. The signature is derived here and never kept: it is
    /// good for the one window it was made for, and a kept one would be a signature for a request
    /// that has already been sent.
    fn signed_headers(
        &self,
        timestamp_ms: i64,
        payload: Payload<'_>,
    ) -> Option<Vec<(&'static str, String)>> {
        Some(vec![
            ("X-BAPI-API-KEY", self.key.clone()),
            ("X-BAPI-TIMESTAMP", timestamp_ms.to_string()),
            ("X-BAPI-RECV-WINDOW", RECV_WINDOW_MS.to_string()),
            (
                "X-BAPI-SIGN",
                signature(
                    &self.secret,
                    timestamp_ms,
                    &self.key,
                    RECV_WINDOW_MS,
                    payload,
                )?,
            ),
        ])
    }
}

/// The exchange's answer when it was not one: its own code and sentence, or the words of whatever
/// was in the way. The code is kept apart from the sentence because the one refusal worth asking
/// again about — a time outside the window — is told by its code, never by its text.
struct Refusal {
    /// Bybit's `retCode` when the exchange answered at all; nothing answered when it is `None`.
    code: Option<i64>,
    /// The sentence a person reads, with the path that was refused in front of it.
    problem: String,
}

impl Refusal {
    /// The exchange read the request and refused it: its `retCode` and its `retMsg`.
    fn rejected(path: &str, code: i64, message: &str) -> Self {
        Self {
            code: Some(code),
            problem: format!("{path}: {message}"),
        }
    }

    /// The answer is not the exchange's own: the status, and the first words of what came back. The
    /// body is cut because it is read by a person in a log, never parsed.
    fn unexpected(path: &str, status: u16, body: &str) -> Self {
        let words: String = body.trim().chars().take(160).collect();
        Self {
            code: None,
            problem: if words.is_empty() {
                format!("{path}: HTTP {status}")
            } else {
                format!("{path}: HTTP {status}: {words}")
            },
        }
    }

    /// Nothing answered at all, or what answered could not be read as an answer.
    fn unreachable(path: &str, error: &str) -> Self {
        Self {
            code: None,
            problem: format!("{path}: {error}"),
        }
    }

    /// The exchange answered, but not in the shape it documents.
    fn malformed(path: &str, problem: &str) -> Self {
        Self {
            code: None,
            problem: format!("{path}: {problem}"),
        }
    }

    /// The secret could not be a key for this hash, so nothing was sent: an HMAC key is a string of
    /// any length, and a secret this machine's hasher refuses is not one Bybit gave out.
    fn unsigned(path: &str) -> Self {
        Self::malformed(path, "the secret is not a key this machine's hasher takes")
    }

    fn problem(self) -> String {
        self.problem
    }
}

/// The text a request signs, in the order Bybit builds it: `timestamp + api_key + recv_window +
/// payload`. The payload is a read's query string or a write's JSON body, signed as it goes on the
/// wire and not as it might have been written.
fn signable(timestamp_ms: i64, key: &str, recv_window_ms: u64, payload: &str) -> String {
    format!("{timestamp_ms}{key}{recv_window_ms}{payload}")
}

/// HMAC-SHA256 of the text Bybit signs with the secret, as the lower case hex of `X-BAPI-SIGN`.
/// `None` when the secret is not a key this machine's hasher can take, which no secret Bybit gave
/// out makes happen.
fn signature(
    secret: &str,
    timestamp_ms: i64,
    key: &str,
    recv_window_ms: u64,
    payload: Payload<'_>,
) -> Option<String> {
    let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).ok()?;
    mac.update(signable(timestamp_ms, key, recv_window_ms, payload.text()).as_bytes());
    Some(hex(&mac.finalize().into_bytes()))
}

/// A digest as the exchange writes it, in lower case hex.
fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// This machine's clock in milliseconds since 1970. A clock set before 1970 reads as the epoch,
/// which the exchange refuses in its turn and reports; losing a panic over it would lose the
/// watcher instead.
fn now_ms() -> i64 {
    match SystemTime::now().duration_since(UNIX_EPOCH) {
        Ok(since) => i64::try_from(since.as_millis()).unwrap_or(i64::MAX),
        Err(_) => 0,
    }
}

/// A request's timestamp: this machine's time with the exchange's offset added, where the offset is
/// the exchange's clock minus this machine's. A machine twelve seconds fast is signed with the time
/// twelve seconds earlier, which is the time the exchange will accept; taking the offset off instead
/// would push the stamp twice as far ahead — the mistake a live run found, and the reason this is a
/// named function with a test.
fn stamp(offset_ms: i64, machine_ms: i64) -> i64 {
    machine_ms + offset_ms
}

/// Bybit's own time out of a time answer: `result.timeSecond` in whole seconds, or the top-level
/// `time` in milliseconds when the exchange sends one.
fn server_time_ms(body: &str) -> Option<i64> {
    let answer: Value = serde_json::from_str(body).ok()?;
    if answer.get("retCode").and_then(Value::as_i64) != Some(0) {
        return None;
    }
    if let Some(millis) = answer.get("time").and_then(Value::as_i64) {
        return Some(millis);
    }
    let seconds = answer
        .get("result")?
        .get("timeSecond")?
        .as_str()?
        .trim()
        .parse::<i64>()
        .ok()?;
    Some(seconds.saturating_mul(1_000))
}

/// The exchange's `result` out of the answer it sent, or the sentence it refused with. Bybit puts
/// its verdict in the body's `retCode` whatever it thinks of the request, so the body is what is
/// read; the status is only reported for a body that is not the exchange's own, since a page from
/// the edge in front of it says nothing useful by itself.
fn answer_of(path: &str, status: u16, body: &str) -> Result<Value, Refusal> {
    let answer: Value = match serde_json::from_str(body) {
        Ok(answer) => answer,
        Err(_) => return Err(Refusal::unexpected(path, status, body)),
    };
    match (status, answer.get("retCode").and_then(Value::as_i64)) {
        (200, Some(0)) => Ok(answer.get("result").cloned().unwrap_or(Value::Null)),
        // A code that is not zero is the exchange's own refusal, and its `retMsg` is the sentence
        // to act on.
        (_, Some(code)) if code != 0 => Err(Refusal::rejected(path, code, &message_of(&answer))),
        _ => Err(Refusal::unexpected(path, status, body)),
    }
}

/// The sentence of a refusal: the exchange's `retMsg`, or the least a person can be told when it
/// says nothing at all.
fn message_of(answer: &Value) -> String {
    answer
        .get("retMsg")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|message| !message.is_empty())
        .unwrap_or("the exchange refused the request")
        .to_owned()
}

/// The positions of an answer: the rows that have a size, which are the markets the account has
/// entered.
fn positions_of(result: &Value) -> Result<Vec<Position>, String> {
    let list = result
        .get("list")
        .and_then(Value::as_array)
        .ok_or_else(|| "the answer holds no list of positions".to_owned())?;
    let mut positions = Vec::new();
    for row in list {
        let size = number(row, "size");
        if size == 0.0 {
            continue;
        }
        let symbol = text(row, "symbol");
        let side = side_of(&text(row, "side")).map_err(|problem| format!("{symbol}: {problem}"))?;
        positions.push(Position {
            symbol,
            side,
            // The exchange states a position's size as a positive number and the side says which
            // way it is held; the watcher's own `Position` is written the same way.
            size: size.abs(),
            entry: number(row, "avgPrice"),
            mark: number(row, "markPrice"),
            stop: number(row, "stopLoss"),
            trailing: number(row, "trailingStop"),
            active_price: number(row, "activePrice"),
            take_profit: number(row, "takeProfit"),
        });
    }
    Ok(positions)
}

/// The resting orders of an answer: the working ones that carry a price.
///
/// Bybit calls an order `New` until it fills and `PartiallyFilled` while it is filling; everything
/// else — `Filled`, `Cancelled`, `Untriggered` — is an order there is nothing left to move. The
/// price is the second half of the rule: a position's own stop loss comes back among the open
/// orders as a Market order with no price at all, and the watcher never amends it, so it is not one
/// of the orders it works on.
fn orders_of(result: &Value) -> Result<Vec<Order>, String> {
    let list = result
        .get("list")
        .and_then(Value::as_array)
        .ok_or_else(|| "the answer holds no list of orders".to_owned())?;
    let mut orders = Vec::new();
    for row in list {
        let price = number(row, "price");
        if price <= 0.0 || !matches!(text(row, "orderStatus").as_str(), "New" | "PartiallyFilled") {
            continue;
        }
        orders.push(Order {
            order_id: text(row, "orderId"),
            // The name this app put on the order; an order the person placed has none, and one
            // without our name is never touched.
            client_id: text(row, "orderLinkId"),
            price,
            qty: number(row, "qty"),
            reduce_only: flag(row, "reduceOnly"),
        });
    }
    Ok(orders)
}

/// A trade that ended, as the exchange books it: the profit after every fee, and the two averages it
/// went from and to.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ClosedTrade {
    pub profit: f64,
    pub entry: f64,
    pub exit: f64,
    pub qty: f64,
    pub side: String,
    pub closed_at_ms: i64,
}

/// The two steps a symbol is traded on, both as decimals: a price moves by `tick` and a size by
/// `qty_step`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Market {
    pub tick: f64,
    pub qty_step: f64,
}

/// The last trade that ended in a market out of a `closed-pnl` answer: the fields the exchange
/// writes as camelCase text, and no row at all when the market has never closed one.
fn closed_of(result: &Value) -> Result<Option<ClosedTrade>, String> {
    let list = result
        .get("list")
        .and_then(Value::as_array)
        .ok_or_else(|| "the answer holds no list of trades".to_owned())?;
    let Some(row) = list.first() else {
        return Ok(None);
    };
    Ok(Some(ClosedTrade {
        profit: number(row, "closedPnl"),
        entry: number(row, "avgEntryPrice"),
        exit: number(row, "avgExitPrice"),
        qty: number(row, "qty"),
        side: text(row, "side"),
        closed_at_ms: number(row, "updatedTime") as i64,
    }))
}

/// One order to place: a limit, good until cancelled.
pub struct NewOrder<'a> {
    pub symbol: &'a str,
    /// `Buy` or `Sell`, as the exchange spells it.
    pub side: &'a str,
    pub qty: f64,
    pub price: f64,
    pub reduce_only: bool,
    pub client_id: &'a str,
}

/// The two steps an instruments answer gives: the price tick and the lot size, both as decimals.
pub fn steps_of(result: &Value) -> Result<Market, String> {
    let step = |filter: &str, key: &str| -> Result<f64, String> {
        let text = result
            .get("list")
            .and_then(Value::as_array)
            .and_then(|list| list.first())
            .and_then(|row| row.get(filter))
            .and_then(|object| object.get(key))
            .and_then(Value::as_str)
            .ok_or_else(|| format!("the market has no {filter}.{key}"))?;
        let value: f64 = text
            .trim()
            .parse()
            .map_err(|_| format!("a {filter}.{key} that is not a number: {text}"))?;
        if value > 0.0 {
            Ok(value)
        } else {
            Err(format!("a {filter}.{key} of {value}"))
        }
    };
    Ok(Market {
        tick: step("priceFilter", "tickSize")?,
        qty_step: step("lotSizeFilter", "qtyStep")?,
    })
}



/// Which way a position is, as Bybit spells it. A word the watcher does not know is refused rather
/// than guessed at: the wrong way round is a stop on the wrong side of the market, which closes the
/// position the moment it is set.
fn side_of(word: &str) -> Result<Side, String> {
    match word {
        "Buy" => Ok(Side::Buy),
        "Sell" => Ok(Side::Sell),
        other => Err(format!("a side of `{other}`")),
    }
}

/// A field Bybit sends as text, trimmed; a field that is not there or is not text reads as empty.
fn text(row: &Value, field: &str) -> String {
    row.get(field)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_owned()
}

/// A number Bybit sends as text. An empty string means zero, which is how the exchange says a
/// position carries no stop or a conditional order no price, and a text that is not a number reads
/// as zero as well: the watcher then sees no protection where there is one, which is the safe way
/// round for the stop it is about to set.
fn number(row: &Value, field: &str) -> f64 {
    match row.get(field) {
        Some(Value::String(text)) => text.trim().parse().unwrap_or(0.0),
        Some(Value::Number(number)) => number.as_f64().unwrap_or(0.0),
        _ => 0.0,
    }
}

/// A yes or no Bybit sends as a JSON flag, as `0`/`1`, or as the words `true`/`false`: all three
/// shapes turn up across its endpoints, sometimes in the same answer.
fn flag(row: &Value, field: &str) -> bool {
    match row.get(field) {
        Some(Value::Bool(flag)) => *flag,
        Some(Value::Number(number)) => number.as_f64().unwrap_or(0.0) != 0.0,
        Some(Value::String(text)) => {
            let text = text.trim();
            text.eq_ignore_ascii_case("true") || text == "1"
        }
        _ => false,
    }
}

/// A number as Bybit writes one: the shortest text that reads back as the same value. Rust writes
/// a float without an exponent, which is the form the exchange takes, and a value that is not a
/// number goes as the words it is rather than as a zero, so the exchange refuses the request
/// instead of the watcher quietly moving a stop to nothing.
fn number_text(value: f64) -> String {
    format!("{value}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn client() -> Client {
        Client::new("demo", "TESTKEY".to_owned(), "SvechkaTestSecret".to_owned())
            .expect("a demo client")
    }

    /// The trade the message about a closed position is written from: a row as the exchange sends it,
    /// and no row at all for a market that has never closed one.
    #[test]
    fn a_closed_trade_is_read_from_the_exchanges_own_row() {
        let body = serde_json::json!({
            "retCode": 0,
            "result": {"list": [{
                "symbol": "HYPEUSDT",
                "side": "Sell",
                "qty": "4.89",
                "avgEntryPrice": "61.069",
                "avgExitPrice": "61.23",
                "closedPnl": "-0.7912",
                "updatedTime": "1797165000000"
            }]}
        });
        let trade = closed_of(&body["result"]).expect("an answer").expect("a trade");
        assert_eq!(trade.side, "Sell");
        assert!((trade.profit + 0.7912).abs() < 1e-9, "a loss stays negative");
        assert!((trade.entry - 61.069).abs() < 1e-9);
        assert!((trade.exit - 61.23).abs() < 1e-9);
        assert_eq!(trade.closed_at_ms, 1_797_165_000_000);
    }

    #[test]
    fn a_market_that_never_closed_a_trade_has_no_row_to_read() {
        let body = serde_json::json!({"retCode": 0, "result": {"list": []}});
        assert_eq!(closed_of(&body["result"]).expect("an answer"), None);
    }

    fn header<'a>(headers: &'a [(&'static str, String)], name: &str) -> &'a str {
        headers
            .iter()
            .find(|(header, _)| *header == name)
            .map(|(_, value)| value.as_str())
            .expect("the header")
    }

    /// The digest Bybit computes for the request it receives, spelled out from the pieces the
    /// exchange's documentation names. Written by hand here so that the test says what the text is,
    /// rather than asking the code under test to agree with itself.
    fn expected(secret: &str, text: &str) -> String {
        let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).expect("any key length");
        mac.update(text.as_bytes());
        hex(&mac.finalize().into_bytes())
    }

    /// The text a request signs is the timestamp, the key, the window and the payload, run together
    /// with nothing between them and in that order. The expectation here is built from those four
    /// pieces in the order the exchange builds them, which is the whole point: the exchange only
    /// ever says "signature error", so a request whose pieces are in another order fails here where
    /// the reason can be read, and not on a server nobody is watching.
    #[test]
    fn a_signature_is_the_timestamp_the_key_the_window_and_the_payload_in_that_order() {
        let secret = "SvechkaTestSecret";
        let key = "TESTKEY";
        let timestamp = 1_781_000_000_123_i64;
        let body = r#"{"category":"linear","symbol":"BTCUSDT","takeProfit":"47000"}"#;

        let signed = signature(secret, timestamp, key, RECV_WINDOW_MS, Payload::Body(body))
            .expect("a signature");
        assert_eq!(
            signed,
            expected(secret, &format!("{timestamp}{key}{RECV_WINDOW_MS}{body}"))
        );
        // Sixty-four hex characters is one SHA-256 digest, which is what the exchange compares.
        assert_eq!(signed.len(), 64, "{signed}");

        // The window is part of the text, not a header the exchange takes on trust: leaving it out
        // gives a digest the exchange would refuse, so this catches a signature that forgot it.
        assert_ne!(signed, expected(secret, &format!("{timestamp}{key}{body}")));
    }

    /// A read is signed with its query string and a write with its JSON body, each exactly as it
    /// goes on the wire; the same request sent with the other payload text is a different
    /// signature. The headers that carry it are the four the exchange reads.
    #[test]
    fn a_read_is_signed_with_its_query_and_a_write_with_its_body() {
        let client = client();
        let timestamp = 1_781_000_000_123_i64;
        let query = "category=linear&symbol=BTCUSDT";
        let body = r#"{"category":"linear","symbol":"BTCUSDT"}"#;
        let read = client
            .signed_headers(timestamp, Payload::Query(query))
            .expect("the read's headers");
        let write = client
            .signed_headers(timestamp, Payload::Body(body))
            .expect("the write's headers");
        let text = |payload: &str| format!("{timestamp}TESTKEY{RECV_WINDOW_MS}{payload}");

        assert_eq!(
            header(&read, "X-BAPI-SIGN"),
            expected("SvechkaTestSecret", &text(query))
        );
        assert_eq!(
            header(&write, "X-BAPI-SIGN"),
            expected("SvechkaTestSecret", &text(body))
        );
        assert_ne!(
            header(&read, "X-BAPI-SIGN"),
            header(&write, "X-BAPI-SIGN"),
            "a read and a write with different payloads cannot share a signature"
        );
        assert_eq!(header(&read, "X-BAPI-API-KEY"), "TESTKEY");
        assert_eq!(header(&read, "X-BAPI-TIMESTAMP"), "1781000000123");
        assert_eq!(header(&read, "X-BAPI-RECV-WINDOW"), "20000");
        assert_eq!(header(&write, "X-BAPI-TIMESTAMP"), "1781000000123");
    }

    /// Every request is stamped with this machine's clock plus the exchange's offset, where the
    /// offset is the exchange's own time minus this machine's. A machine twelve seconds fast signs
    /// with the exchange's time, not with a time twelve seconds ahead of it — the live run this
    /// function is named after found the sign inverted, and Bybit refused the stamp for it.
    #[test]
    fn a_timestamp_is_the_local_clock_corrected_by_the_exchange() {
        // The exchange is a second and a half behind this machine: the stamp comes out earlier.
        assert_eq!(stamp(-1_500, 1_781_000_000_000), 1_780_999_998_500);
        // The exchange is two seconds ahead: the stamp comes out later.
        assert_eq!(stamp(2_000, 1_781_000_000_000), 1_781_000_002_000);
        assert_eq!(stamp(0, 1_781_000_000_000), 1_781_000_000_000);

        // The time a header carries is the compensated one, not the machine's.
        let mut client = client();
        client.offset = Some(-1_500);
        let before = now_ms();
        let stamped = client.timestamp();
        let after = now_ms();
        assert!(
            (before - 1_500..=after - 1_500).contains(&stamped),
            "{stamped} is not between {} and {}",
            before - 1_500,
            after - 1_500
        );
    }

    /// A market with no position in it still answers with a row: Bybit lists every perpetual the
    /// account can trade, entered or not, and only the entered ones are positions the watcher may
    /// move a stop on. The fields Bybit leaves empty — a market with no stop carries `""` — read as
    /// zero rather than as a stop at the price nobody named.
    #[test]
    fn the_positions_are_the_entered_markets_only() {
        let result: Value = serde_json::from_str(
            r#"{"list":[
                {"symbol":"BTCUSDT","side":"Buy","size":"0.012","avgPrice":"46800","markPrice":"47200",
                 "stopLoss":"45400","trailingStop":"0","takeProfit":"53760"},
                {"symbol":"ETHUSDT","side":"Sell","size":"0.5","avgPrice":"3000.5","markPrice":"2980",
                 "stopLoss":"","trailingStop":"12","takeProfit":""},
                {"symbol":"SOLUSDT","side":"","size":"0","avgPrice":"0","markPrice":"180",
                 "stopLoss":"","trailingStop":"","takeProfit":""}
            ]}"#,
        )
        .expect("an answer");
        let positions = positions_of(&result).expect("positions");
        assert_eq!(positions.len(), 2, "{positions:?}");
        assert_eq!(positions[0].symbol, "BTCUSDT");
        assert_eq!(positions[0].side, Side::Buy);
        assert_eq!(positions[0].size, 0.012);
        assert_eq!(positions[0].entry, 46_800.0);
        assert_eq!(positions[0].mark, 47_200.0);
        assert_eq!(positions[0].stop, 45_400.0);
        assert_eq!(positions[0].take_profit, 53_760.0);
        assert_eq!(positions[0].trailing, 0.0);
        assert_eq!(positions[1].side, Side::Sell);
        assert_eq!(positions[1].stop, 0.0, "an empty stop is no stop");
        assert_eq!(positions[1].take_profit, 0.0);
        assert_eq!(positions[1].trailing, 12.0);
    }

    /// The resting orders are the working ones with a price on them. A position's own stop loss is
    /// among the open orders as a Market order without a price, and a filled row is history: the
    /// watcher amends and cancels by id, so an order it cannot move must not be handed to it as one
    /// it can. The person's own order stays, with no name of ours on it.
    #[test]
    fn the_resting_orders_are_the_priced_working_ones() {
        let result: Value = serde_json::from_str(
            r#"{"list":[
                {"orderId":"take-1","orderLinkId":"svechka-1-t1","price":"47736","qty":"0.004",
                 "reduceOnly":true,"orderType":"Limit","orderStatus":"New"},
                {"orderId":"take-2","orderLinkId":"svechka-1-t2","price":"49140","qty":"0.003",
                 "reduceOnly":true,"orderType":"Limit","orderStatus":"PartiallyFilled"},
                {"orderId":"stop-loss","orderLinkId":"","price":"","qty":"0","reduceOnly":true,
                 "orderType":"Market","orderStatus":"Untriggered"},
                {"orderId":"finished","orderLinkId":"svechka-1-t3","price":"53820","qty":"0.005",
                 "reduceOnly":true,"orderType":"Limit","orderStatus":"Filled"},
                {"orderId":"person","orderLinkId":"","price":"45500","qty":"0.002",
                 "reduceOnly":false,"orderType":"Limit","orderStatus":"New"}
            ]}"#,
        )
        .expect("an answer");
        let orders = orders_of(&result).expect("orders");
        let ids: Vec<&str> = orders.iter().map(|order| order.order_id.as_str()).collect();
        assert_eq!(ids, ["take-1", "take-2", "person"], "{orders:?}");
        assert_eq!(orders[0].client_id, "svechka-1-t1");
        assert_eq!(orders[0].price, 47_736.0);
        assert_eq!(orders[0].qty, 0.004);
        assert!(orders[0].reduce_only);
        assert_eq!(
            orders[2].client_id, "",
            "the person's own has no name of ours"
        );
    }
}
