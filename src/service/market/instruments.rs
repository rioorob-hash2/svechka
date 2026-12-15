//! What a Bybit market will accept: the tick a price has to sit on and the lot step a size has to be
//! a multiple of, so that an order sheet can round what a person typed instead of the exchange
//! refusing it.
//!
//! The rules are published in `/v5/market/instruments-info`, a public endpoint that needs no key and
//! no signature: this module signs nothing, and takes only [`bybit_account`]'s host for the network
//! the sheet is set to. Bybit writes every number there as a string (`"0.10"`), and a field it does
//! not send is an unknown rule ([`TradingRules::default`], all zeros) rather than a limit of zero: a
//! sheet that rounds by an unknown step sends the numbers as typed, because a rule nobody read must
//! not refuse an order.
//!
//! Answers are cached for ten minutes per market and network. A sheet repaints every frame, and the
//! rules of a contract change when Bybit changes the contract, which is not between two frames.
//!
//! [`bybit_account`]: crate::service::market::bybit_account

use crate::i18n::tr;
use crate::lock::lock;
use crate::service::market::bybit_account;
use crate::service::market::venue_account::{Network, Venue};
use crate::service::net::http;
use serde_json::Value;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// How long an answer is reused before the market is asked again.
const CACHE_TTL: Duration = Duration::from_secs(600);

/// Where a market's rules are published: public, and signed by nobody.
const INSTRUMENTS_PATH: &str = "/v5/market/instruments-info";

// MARK: The rules

/// The numbers an order for one market has to respect. Every field is `0.0` when the rule is
/// unknown, which is why the whole set is [`Default`] when nothing was read.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct TradingRules {
    /// The increment a price has to be a multiple of, from the market's *price* filter (`0.10` for
    /// BTCUSDT).
    pub tick_size: f64,
    /// The increment a size has to be a multiple of, from the market's lot filter (`0.001` for
    /// BTCUSDT).
    pub qty_step: f64,
    /// The smallest order the market takes, in the market's base coin.
    pub min_qty: f64,
    /// The largest order the market takes, in the base coin. A market that sends none is unknown,
    /// not one that takes nothing.
    pub max_qty: f64,
}

impl TradingRules {
    /// The price rounded to the nearest tick. Pure: it reads no network and sends nothing.
    pub fn round_price(&self, price: f64) -> f64 {
        stepped(price, self.tick_size)
    }

    /// The size rounded to the nearest lot step. Pure, as [`Self::round_price`] is.
    pub fn round_qty(&self, qty: f64) -> f64 {
        stepped(qty, self.qty_step)
    }

    /// The size rounded *down* to the lot step: a share of something may not ask for more of it
    /// than it holds, and rounding a share up does exactly that. Pure.
    pub fn round_qty_down(&self, qty: f64) -> f64 {
        stepped_down(qty, self.qty_step)
    }

    /// Whether a size may be sent at all, at the rounded size the market would see. A bound of zero
    /// is a bound Bybit never sent, so unknown rules take any size: unknown is not forbidden.
    pub fn is_tradable_qty(&self, qty: f64) -> bool {
        let rounded = self.round_qty(qty);
        let under = self.min_qty > 0.0 && rounded < self.min_qty;
        let over = self.max_qty > 0.0 && rounded > self.max_qty;
        !under && !over
    }
}

/// `value` as a multiple of `step`, as a person reading the step would round it: the nearest one,
/// written with the step's own number of decimals.
fn stepped(value: f64, step: f64) -> f64 {
    // A step nobody read is no step at all, and neither is a number that cannot be rounded: the
    // value goes through as it was typed.
    if !(step.is_finite() && step > 0.0) || !value.is_finite() {
        return value;
    }
    let multiple = (value / step).round() * step;
    if !multiple.is_finite() {
        return value;
    }
    trimmed(multiple, step)
}

/// `value` as the largest multiple of `step` that is not above it. The quotient carries a hair of
/// error in binary — `0.003 / 0.001` is `2.9999999999999996` — so a whole step that is already there
/// must not be floored away: the epsilon is far below any step and far above that error.
fn stepped_down(value: f64, step: f64) -> f64 {
    if !(step.is_finite() && step > 0.0) || !value.is_finite() {
        return value;
    }
    let multiple = ((value / step) + 1e-9).floor() * step;
    if !multiple.is_finite() {
        return value;
    }
    trimmed(multiple, step)
}

/// `multiple` shortened to the decimals `step` itself is written with. A tenth is not exact in
/// binary and neither is its multiple, so `60623.9` arrives as `60623.900000000001`; rounded to the
/// step's own places it is the number a person typed into the sheet.
fn trimmed(multiple: f64, step: f64) -> f64 {
    let text = format!("{step}");
    let Some((_, fraction)) = text.split_once('.') else {
        return multiple;
    };
    // Past fifteen places a power of ten is no longer a number this machine holds, and no exchange
    // writes a step down there: the multiple stands as it is.
    if fraction.len() > 15 {
        return multiple;
    }
    let scale = 10f64.powi(fraction.len() as i32);
    let shortened = (multiple * scale).round() / scale;
    if shortened.is_finite() {
        shortened
    } else {
        multiple
    }
}

// MARK: Reading the market

/// The rules of `symbol` on `network`, from the last ten minutes when they were read then. `symbol`
/// is Bybit's own name for the market (`BTCUSDT`); a market Bybit does not list is an error, never
/// a set of rules that take everything.
pub fn rules_for(symbol: &str, network: Network) -> Result<TradingRules, RulesError> {
    rules_for_venue(Venue::Bybit, symbol, network)
}

/// The rules of `symbol` on `venue` and `network`. Bybit keeps its own filter shape; Bitunix states
/// the decimals of price and size (`quotePrecision`, `basePrecision`) and a minimum trade volume,
/// from which the step is the power of ten of the decimals.
pub fn rules_for_venue(
    venue: Venue,
    symbol: &str,
    network: Network,
) -> Result<TradingRules, RulesError> {
    let symbol = symbol.trim();
    let now = Instant::now();
    if let Some(hit) = cached(venue, symbol, network, now) {
        return Ok(hit);
    }
    let rules = match venue {
        Venue::Bybit => fetch(symbol, network)?,
        Venue::Bitunix => fetch_bitunix(symbol, network)?,
        Venue::Binance | Venue::Okx => {
            return Err(RulesError::Data(
                "this exchange's trading rules are not read yet".to_owned(),
            ));
        }
    };
    store(venue, symbol, network, rules, now);
    Ok(rules)
}

fn fetch(symbol: &str, network: Network) -> Result<TradingRules, RulesError> {
    // A market's name is Bybit's own and carries nothing a query would have to escape: `BTCUSDT`,
    // `1000PEPEUSDT`.
    let url = format!(
        "{host}{INSTRUMENTS_PATH}?category=linear&symbol={symbol}",
        host = bybit_account::host(network)
    );
    let body = http::get_text(&url, &[], http::Retry::Transient)
        .map_err(|error| RulesError::Network(error.to_string()))?;
    parse_rules(&body)
}

/// One market's rules out of an `instruments-info` answer. The endpoint lists one market when it is
/// asked for one, so the first of the list is the market.
fn parse_rules(body: &str) -> Result<TradingRules, RulesError> {
    let value: Value =
        serde_json::from_str(body).map_err(|error| RulesError::Data(error.to_string()))?;
    let code = value
        .get("retCode")
        .and_then(Value::as_i64)
        .ok_or_else(|| RulesError::Data("expected a retCode".to_owned()))?;
    if code != 0 {
        let message = value
            .get("retMsg")
            .and_then(Value::as_str)
            .filter(|message| !message.is_empty())
            .unwrap_or("the request failed");
        return Err(RulesError::Rejected {
            code,
            message: message.to_owned(),
        });
    }
    let list = value
        .pointer("/result/list")
        .and_then(Value::as_array)
        .ok_or_else(|| RulesError::Data("expected a market list".to_owned()))?;
    let Some(market) = list.first() else {
        return Err(RulesError::Data(
            "the exchange lists no such market".to_owned(),
        ));
    };
    Ok(TradingRules {
        // A price goes on the *price* filter's tick. Some answers also carry a `tickSize` in the lot
        // filter (`"0.001"` beside BTCUSDT's `"0.10"`), and that one is the lot filter's own
        // increment: a price rounded by it is still refused, so it is read nowhere.
        tick_size: field(market, "priceFilter", "tickSize"),
        qty_step: field(market, "lotSizeFilter", "qtyStep"),
        min_qty: field(market, "lotSizeFilter", "minOrderQty"),
        max_qty: field(market, "lotSizeFilter", "maxOrderQty"),
    })
}

/// Bitunix's public `trading_pairs` for one market. The answer carries a business `code`, and the
/// market is the entry whose symbol matches (usually the only one asked for).
fn fetch_bitunix(symbol: &str, _network: Network) -> Result<TradingRules, RulesError> {
    let url = format!(
        "{}/api/v1/futures/market/trading_pairs?symbols={symbol}",
        crate::service::market::bitunix_account::HOST
    );
    let body = http::get_text(&url, &[], http::Retry::Transient)
        .map_err(|error| RulesError::Network(error.to_string()))?;
    parse_bitunix_rules(&body, symbol)
}

fn parse_bitunix_rules(body: &str, wanted: &str) -> Result<TradingRules, RulesError> {
    let value: Value =
        serde_json::from_str(body).map_err(|error| RulesError::Data(error.to_string()))?;
    let code = value
        .get("code")
        .and_then(Value::as_i64)
        .ok_or_else(|| RulesError::Data("expected a code".to_owned()))?;
    if code != 0 {
        let message = value
            .get("msg")
            .and_then(Value::as_str)
            .filter(|message| !message.is_empty())
            .unwrap_or("the request failed");
        return Err(RulesError::Rejected {
            code,
            message: message.to_owned(),
        });
    }
    let list = value
        .get("data")
        .and_then(Value::as_array)
        .ok_or_else(|| RulesError::Data("expected a market list".to_owned()))?;
    let market = list
        .iter()
        .find(|market| {
            market
                .get("symbol")
                .and_then(Value::as_str)
                .is_some_and(|symbol| symbol.eq_ignore_ascii_case(wanted))
        })
        .ok_or_else(|| RulesError::Data("the exchange lists no such market".to_owned()))?;
    let decimals = |name: &str| -> Option<u32> {
        market
            .get(name)
            .and_then(|value| match value {
                Value::Number(number) => number.as_u64().map(|n| n as u32),
                Value::String(text) => text.trim().parse::<u32>().ok(),
                _ => None,
            })
            .filter(|places| *places <= 18)
    };
    let number = |name: &str| -> f64 {
        market
            .get(name)
            .and_then(|value| match value {
                Value::String(text) => text.trim().parse::<f64>().ok(),
                Value::Number(number) => number.as_f64(),
                _ => None,
            })
            .filter(|value| value.is_finite() && *value >= 0.0)
            .unwrap_or(0.0)
    };
    Ok(TradingRules {
        tick_size: decimals("quotePrecision").map_or(0.0, |places| 10f64.powi(-(places as i32))),
        qty_step: decimals("basePrecision").map_or(0.0, |places| 10f64.powi(-(places as i32))),
        min_qty: number("minTradeVolume"),
        max_qty: number("maxLimitOrderVolume"),
    })
}

/// A number Bybit writes as a string. A field it does not send, or one that is not a number, reads
/// as zero, which is unknown: nothing a network answer controls is allowed to panic here.
fn field(market: &Value, filter: &str, name: &str) -> f64 {
    market
        .get(filter)
        .and_then(|filter| filter.get(name))
        .and_then(Value::as_str)
        .and_then(|text| text.trim().parse::<f64>().ok())
        .filter(|number| number.is_finite() && *number >= 0.0)
        .unwrap_or(0.0)
}

// MARK: The cache

/// One market's answer, and when it arrived.
struct Cached {
    venue: Venue,
    symbol: String,
    network: Network,
    at: Instant,
    rules: TradingRules,
}

/// One entry per market and network. A person opens a sheet for a handful of markets, so a list is
/// cheaper than a map and needs no hashing; [`store`] keeps it that short.
static CACHE: Mutex<Vec<Cached>> = Mutex::new(Vec::new());

/// Whether an answer taken at `at` may still be used at `now`.
fn is_fresh(at: Instant, now: Instant) -> bool {
    now.saturating_duration_since(at) < CACHE_TTL
}

fn cached(venue: Venue, symbol: &str, network: Network, now: Instant) -> Option<TradingRules> {
    lock(&CACHE)
        .iter()
        .find(|entry| {
            entry.venue == venue
                && entry.network == network
                && entry.symbol == symbol
                && is_fresh(entry.at, now)
        })
        .map(|entry| entry.rules)
}

/// Keeps the answer, replacing the one for the same market. A stale answer is no answer: dropping it
/// here is the whole of the list's upkeep, so it holds only the markets still in use and never grows
/// with every market a session happened to open.
fn store(venue: Venue, symbol: &str, network: Network, rules: TradingRules, now: Instant) {
    let mut cache = lock(&CACHE);
    cache.retain(|entry| {
        is_fresh(entry.at, now)
            && !(entry.venue == venue && entry.network == network && entry.symbol == symbol)
    });
    cache.push(Cached {
        venue,
        symbol: symbol.to_owned(),
        network,
        at: now,
        rules,
    });
}

/// Drops every cached answer, so the next read asks the exchange: a market's rules change when Bybit
/// changes the contract, and a test has no network to ask.
#[cfg(test)]
pub fn forget() {
    lock(&CACHE).clear();
}

// MARK: Errors

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RulesError {
    /// A request the exchange understood and refused, with its own code and reason.
    Rejected { code: i64, message: String },
    /// An answer this app cannot read: a body that is not JSON, one without the market asked for,
    /// or one with no rules on it.
    Data(String),
    /// The exchange could not be reached at all.
    Network(String),
}

impl std::fmt::Display for RulesError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Rejected { code, message } => f.write_str(&tr!(
                "The exchange refused the request ({code}): {message}",
                code = code,
                message = message
            )),
            Self::Data(error) => f.write_str(&tr!(
                "The exchange sent an answer Svechka could not read: {error}",
                error = error
            )),
            Self::Network(error) => f.write_str(&tr!(
                "The exchange could not be reached: {error}",
                error = error
            )),
        }
    }
}

impl std::error::Error for RulesError {}

#[cfg(test)]
mod tests {
    use super::*;

    /// The documented answer of `instruments-info` for a linear perpetual, written from Bybit's
    /// specification of the endpoint rather than captured from a call: every number is a string, the
    /// price tick sits in the price filter and the lot in the lot filter.
    const DOCUMENTED: &str = r#"{"retCode":0,"retMsg":"OK","result":{"category":"linear","list":[{
        "symbol":"BTCUSDT","contractType":"LinearPerpetual","status":"Trading",
        "baseCoin":"BTC","quoteCoin":"USDT","settleCoin":"USDT",
        "launchTime":"1584230400000","deliveryTime":"0","deliveryFeeRate":"",
        "priceScale":"2","fundingInterval":480,
        "leverageFilter":{"minLeverage":"1","maxLeverage":"100.00","leverageStep":"0.01"},
        "priceFilter":{"minPrice":"0.50","maxPrice":"999999.00","tickSize":"0.10"},
        "lotSizeFilter":{"maxOrderQty":"100.000","minOrderQty":"0.001","qtyStep":"0.001",
            "postOnlyMaxOrderQty":"100.000","maxMktOrderQty":"50.000","minNotionalValue":"5"},
        "unifiedMarginTrade":true,"copyTrading":"both",
        "upperFundingRate":"0.00375","lowerFundingRate":"-0.00375","isPreListing":false
    }],"nextPageCursor":""},"retExtInfo":{},"time":1672716249315}"#;

    // MARK: Reading a market

    #[test]
    fn the_documented_answer_gives_the_tick_and_the_lot() {
        let rules = parse_rules(DOCUMENTED).expect("rules");
        assert_eq!(
            rules,
            TradingRules {
                tick_size: 0.10,
                qty_step: 0.001,
                min_qty: 0.001,
                max_qty: 100.0,
            }
        );
    }

    /// An answer can carry a `tickSize` of the lot filter too, and it is not the price tick: rounded
    /// by `0.001` a price is still refused where the price tick is `0.10`.
    #[test]
    fn a_price_goes_on_the_price_filters_tick_and_not_the_lots() {
        let body = r#"{"retCode":0,"result":{"list":[{
            "symbol":"BTCUSDT",
            "priceFilter":{"tickSize":"0.10"},
            "lotSizeFilter":{"tickSize":"0.001","qtyStep":"0.001",
                "minOrderQty":"0.001","maxOrderQty":"100"}
        }]}}"#;
        let rules = parse_rules(body).expect("rules");
        assert_eq!(rules.tick_size, 0.10);
        assert_eq!(rules.round_price(60_623.87), 60_623.9);
    }

    #[test]
    fn a_field_bybit_does_not_send_is_unknown_and_never_a_panic() {
        let body = r#"{"retCode":0,"result":{"list":[{
            "symbol":"ETHUSDT",
            "priceFilter":{"tickSize":""},
            "lotSizeFilter":{"qtyStep":"0.01","minOrderQty":"abc"}
        }]}}"#;
        let rules = parse_rules(body).expect("rules");
        assert_eq!(rules.tick_size, 0.0, "an empty string is not a tick");
        assert_eq!(rules.qty_step, 0.01);
        assert_eq!(rules.min_qty, 0.0, "a number that is not one is unknown");
        assert_eq!(rules.max_qty, 0.0, "the field is absent");
        // An unknown rule leaves the sheet's own numbers alone.
        assert_eq!(rules.round_price(3_000.456), 3_000.456);
    }

    #[test]
    fn a_refusal_an_empty_list_and_a_bad_body_are_errors_of_this_module() {
        let refused = r#"{"retCode":10001,"retMsg":"params error: symbol invalid","result":{}}"#;
        assert_eq!(
            parse_rules(refused),
            Err(RulesError::Rejected {
                code: 10_001,
                message: "params error: symbol invalid".to_owned(),
            })
        );
        let message = parse_rules(refused).unwrap_err().to_string();
        assert!(message.contains("10001"), "{message}");
        assert!(message.contains("symbol invalid"), "{message}");

        for body in [
            // The market is not listed.
            r#"{"retCode":0,"result":{"list":[]}}"#,
            // No list at all.
            r#"{"retCode":0,"result":{}}"#,
            // No `retCode`, and no JSON.
            r#"{"result":{}}"#,
            "not json",
            "",
        ] {
            assert!(
                matches!(parse_rules(body), Err(RulesError::Data(_))),
                "{body}"
            );
        }
    }

    #[test]
    fn bitunix_decimal_precisions_become_the_tick_and_the_lot_step() {
        let body = r#"{"code":0,"data":[{"symbol":"BTCUSDT","base":"BTC","quote":"USDT","minTradeVolume":"0.0001","maxLimitOrderVolume":"100000","basePrecision":4,"quotePrecision":1,"maxLeverage":125,"symbolStatus":"OPEN"},{"symbol":"ETHUSDT","base":"ETH","quote":"USDT","minTradeVolume":"0.01","maxLimitOrderVolume":"5000","basePrecision":2,"quotePrecision":2}],"msg":"Success"}"#;
        let rules = parse_bitunix_rules(body, "BTCUSDT").expect("rules");
        assert!((rules.tick_size - 0.1).abs() < 1e-12);
        assert!((rules.qty_step - 0.0001).abs() < 1e-12);
        assert_eq!(rules.min_qty, 0.0001);
        assert_eq!(rules.max_qty, 100_000.0);
        assert_eq!(rules.round_price(60_623.84), 60_623.8);
        assert_eq!(rules.round_qty_down(0.01234), 0.0123);
        let eth = parse_bitunix_rules(body, "ETHUSDT").expect("rules");
        assert!((eth.tick_size - 0.01).abs() < 1e-12);
        // Another symbol asked for is not silently answered with the first one's rules.
        assert!(matches!(
            parse_bitunix_rules(body, "SOLUSDT"),
            Err(RulesError::Data(_))
        ));
        assert_eq!(
            parse_bitunix_rules(
                r#"{"code":20015,"data":null,"msg":"This futures is not supported"}"#,
                "BTCUSDT"
            ),
            Err(RulesError::Rejected {
                code: 20_015,
                message: "This futures is not supported".to_owned(),
            })
        );
    }

    #[test]
    fn a_failure_to_reach_the_exchange_reads_as_one() {
        let message = RulesError::Network("connection refused".to_owned()).to_string();
        assert!(message.contains("could not be reached"), "{message}");
        assert!(message.contains("connection refused"), "{message}");
    }

    // MARK: Rounding

    #[test]
    fn a_price_rounds_to_the_tick_it_has_to_sit_on() {
        let rules = TradingRules {
            tick_size: 0.10,
            ..TradingRules::default()
        };
        assert_eq!(rules.round_price(60_623.87), 60_623.9);
        assert_eq!(rules.round_price(60_623.84), 60_623.8);
        // A price already on the tick stays there, exactly.
        assert_eq!(rules.round_price(60_623.9), 60_623.9);
        // A tick of a whole unit, as the coarser markets have.
        let coarse = TradingRules {
            tick_size: 1.0,
            ..TradingRules::default()
        };
        assert_eq!(coarse.round_price(60_623.5), 60_624.0);
    }

    #[test]
    fn a_size_rounds_to_the_lot_step() {
        let rules = TradingRules {
            qty_step: 0.001,
            min_qty: 0.001,
            max_qty: 100.0,
            ..TradingRules::default()
        };
        assert_eq!(rules.round_qty(12.3456), 12.346);
        assert_eq!(rules.round_qty(12.3454), 12.345);
        assert_eq!(rules.round_qty(0.5), 0.5);
        // Small enough to round away entirely.
        assert_eq!(rules.round_qty(0.00049), 0.0);
    }

    /// A share of a holding may not ask for more of it than it holds: it is floored, and a step
    /// that is already there is not floored away.
    #[test]
    fn a_share_rounds_down_to_the_lot_step() {
        let rules = TradingRules {
            qty_step: 0.001,
            min_qty: 0.001,
            max_qty: 100.0,
            ..TradingRules::default()
        };
        assert_eq!(rules.round_qty_down(0.0034), 0.003);
        assert_eq!(rules.round_qty_down(0.0033), 0.003);
        assert_eq!(rules.round_qty_down(0.003), 0.003, "a whole step stays");
        assert_eq!(rules.round_qty_down(0.0019999), 0.001);
        assert_eq!(rules.round_qty_down(0.0009), 0.0);
        // Unknown rules leave the number alone, as every other read of them does.
        assert_eq!(TradingRules::default().round_qty_down(0.00049), 0.00049);
    }

    #[test]
    fn a_size_that_rounds_below_the_minimum_may_not_be_sent() {
        let rules = TradingRules {
            qty_step: 0.001,
            min_qty: 0.001,
            max_qty: 100.0,
            ..TradingRules::default()
        };
        assert!(!rules.is_tradable_qty(0.00049), "rounds to nothing");
        assert!(rules.is_tradable_qty(0.001), "the smallest order there is");
        assert!(rules.is_tradable_qty(0.0014), "rounds up to the minimum");
        assert!(!rules.is_tradable_qty(100.001), "above the largest order");
        assert!(rules.is_tradable_qty(100.0), "the largest order there is");
    }

    #[test]
    fn unknown_rules_leave_a_number_as_it_was_typed() {
        let rules = TradingRules::default();
        assert_eq!(rules.round_price(60_623.87), 60_623.87);
        assert_eq!(rules.round_qty(0.00049), 0.00049);
        assert!(rules.is_tradable_qty(0.00049), "unknown is not forbidden");
        // A minimum without a step is still a rule to honour: the size is not rounded, and it is
        // below what the market takes.
        let no_step = TradingRules {
            min_qty: 0.001,
            ..TradingRules::default()
        };
        assert!(!no_step.is_tradable_qty(0.00049));
        assert!(no_step.is_tradable_qty(0.001));
    }

    // MARK: The cache

    #[test]
    fn an_answer_is_reused_for_ten_minutes_and_forgotten_on_asking() {
        let start = Instant::now();
        assert!(is_fresh(start, start));
        assert!(is_fresh(start, start + Duration::from_secs(599)));
        assert!(!is_fresh(start, start + CACHE_TTL));

        let rules = TradingRules {
            tick_size: 0.1,
            ..TradingRules::default()
        };
        forget();
        store(Venue::Bybit, "BTCUSDT", Network::Mainnet, rules, start);
        assert_eq!(
            cached(
                Venue::Bybit,
                "BTCUSDT",
                Network::Mainnet,
                start + Duration::from_secs(1)
            ),
            Some(rules)
        );
        // Another network, and another market, are answers of their own.
        assert_eq!(
            cached(Venue::Bybit, "BTCUSDT", Network::Testnet, start),
            None
        );
        assert_eq!(
            cached(Venue::Bybit, "ETHUSDT", Network::Mainnet, start),
            None
        );
        assert_eq!(
            cached(Venue::Bybit, "BTCUSDT", Network::Mainnet, start + CACHE_TTL),
            None
        );

        // One market has one entry, and the newer answer is the one it keeps.
        store(
            Venue::Bybit,
            "BTCUSDT",
            Network::Mainnet,
            TradingRules::default(),
            start,
        );
        assert_eq!(
            cached(Venue::Bybit, "BTCUSDT", Network::Mainnet, start),
            Some(TradingRules::default())
        );

        forget();
        assert_eq!(
            cached(Venue::Bybit, "BTCUSDT", Network::Mainnet, start),
            None
        );
    }

    // MARK: The boundary

    /// The one request this module makes. A scan of the production part of the file counts the
    /// endpoint, so a second one cannot be added without this test saying so.
    #[test]
    fn this_module_asks_only_the_instruments_list() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let text = std::fs::read_to_string(root.join("src/service/market/instruments.rs"))
            .expect("a source file");
        // A checkout's line endings are not the code's: Windows writes CRLF.
        let (production, _) = text.split_once("\n#[cfg(test)]").unwrap_or((&text, ""));
        let paths: Vec<String> = production
            .match_indices("\"/v5/market/")
            .map(|(at, _)| {
                production[at + 1..]
                    .split('"')
                    .next()
                    .unwrap_or_default()
                    .to_owned()
            })
            .collect();
        assert_eq!(paths, [INSTRUMENTS_PATH], "{paths:?}");
    }
}
