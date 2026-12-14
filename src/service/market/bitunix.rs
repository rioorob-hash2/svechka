//! Bitunix USDT-M perpetual candles and its market list. Public endpoints, no key.
//!
//! `/api/v1/futures/market/kline` answers up to 200 rows newest first as objects
//! `{open, high, low, close, quoteVol, baseVol, time}` (all numbers strings, `time` in ms), and
//! pages back with an exclusive `endTime` cursor. Refusals are HTTP 200 with a numeric `code`
//! other than 0 (`10005`/`10006` rate limits, `20015` an unknown market). Bitunix lists USDT-M
//! perpetuals only: ids are `BTCUSDT` with no suffix.

use super::candles::plan;
use super::catalog::Catalog;
use super::paging::Paging;
use super::search_rank::normalize;
use crate::model::market::bucket::next_bucket_start_ms;
use crate::model::{DataSource, InstrumentId, Kline, Timeframe};
use crate::service::net::http;
use crate::service::{MarketSource, ProviderError, SearchResult, rank_results};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::time::Duration;

pub(crate) const BASE_URL: &str = "https://fapi.bitunix.com";

pub struct Bitunix;

pub const BITUNIX: Bitunix = Bitunix;

/// 200 rows a request, 180 pages (a 22-minute chart of 500 candles is 55 pages), spaced for the
/// documented 10 requests per second per IP.
const PAGING: Paging = Paging {
    page: 200,
    max_candles: 36_000,
    pause: Duration::from_millis(120),
};

const fn native(count: u16, unit: crate::model::TimeUnit) -> Timeframe {
    match Timeframe::new(count, unit) {
        Ok(timeframe) => timeframe,
        Err(_) => panic!("a Bitunix native timeframe is out of range"),
    }
}

const MINUTE_3: Timeframe = native(3, crate::model::TimeUnit::Minute);
const HOUR_2: Timeframe = native(2, crate::model::TimeUnit::Hour);
const HOUR_6: Timeframe = native(6, crate::model::TimeUnit::Hour);
const DAY_3: Timeframe = native(3, crate::model::TimeUnit::Day);

/// Bitunix's REST `interval` and WebSocket kline channel suffix for a native candle length:
/// `1m` / `1min`, `1h` / `60min`, `1d` / `1day`, `1w` / `1week`, `1M` / `1month`.
fn table(timeframe: Timeframe) -> Option<(&'static str, &'static str)> {
    if !DataSource::Bitunix.natives().contains(&timeframe) {
        return None;
    }
    [
        (Timeframe::MINUTE_1, ("1m", "1min")),
        (MINUTE_3, ("3m", "3min")),
        (Timeframe::MINUTE_5, ("5m", "5min")),
        (Timeframe::MINUTE_15, ("15m", "15min")),
        (Timeframe::MINUTE_30, ("30m", "30min")),
        (Timeframe::HOUR_1, ("1h", "60min")),
        (HOUR_2, ("2h", "2h")),
        (Timeframe::HOUR_4, ("4h", "4h")),
        (HOUR_6, ("6h", "6h")),
        (Timeframe::HOUR_8, ("8h", "8h")),
        (Timeframe::HOUR_12, ("12h", "12h")),
        (Timeframe::DAY_1, ("1d", "1day")),
        (DAY_3, ("3d", "3day")),
        (Timeframe::WEEK_1, ("1w", "1week")),
        (Timeframe::MONTH_1, ("1M", "1month")),
    ]
    .into_iter()
    .find_map(|(length, names)| (length == timeframe).then_some(names))
}

/// Bitunix's REST `interval` for a candle length it serves itself.
pub(crate) fn interval(timeframe: Timeframe) -> Option<&'static str> {
    table(timeframe).map(|(rest, _)| rest)
}

/// The suffix of Bitunix's WebSocket kline channel (`market_kline_<suffix>`) for a native length.
pub(crate) fn socket_interval(timeframe: Timeframe) -> Option<&'static str> {
    table(timeframe).map(|(_, socket)| socket)
}

/// Bitunix's name of a market, `BTCUSDT`. `BTC/USDT`, `btc-usdt` and a bare `BTC` (USDT) are
/// accepted.
pub(crate) fn instrument_id(symbol: &str) -> String {
    InstrumentId::new(DataSource::Bitunix, symbol).canonical_symbol()
}

/// The numeric `code` of a Bitunix answer (the live API sends it as a number; a string is read
/// too for older answers).
pub(crate) fn code_of(value: &Value) -> Option<i64> {
    let code = value.get("code")?;
    code.as_i64()
        .or_else(|| code.as_str().and_then(|text| text.trim().parse().ok()))
}

/// Whether a Bitunix business code says to slow down: `10005` (too many requests) and `10006`
/// (request too frequently).
pub(crate) fn is_rate_limit(code: i64) -> bool {
    matches!(code, 10_005 | 10_006)
}

/// Bitunix's own message of a failed answer.
pub(crate) fn message_of(value: &Value) -> String {
    value
        .get("msg")
        .and_then(Value::as_str)
        .filter(|message| !message.is_empty())
        .unwrap_or("The request failed")
        .to_owned()
}

impl MarketSource for Bitunix {
    fn fetch_klines(
        &self,
        symbol: &str,
        timeframe: Timeframe,
        limit: u32,
    ) -> Result<Vec<Kline>, ProviderError> {
        let plan = plan(DataSource::Bitunix, timeframe)?;
        let requested = PAGING.requested(plan, limit as usize);
        if requested > PAGING.page {
            // More base candles than one request holds: page back from now.
            let end_ms = crate::clock::now_ms() + 1;
            return self.fetch_klines_range(symbol, timeframe, 0, end_ms, limit as usize);
        }
        let rows = fetch_page(&instrument_id(symbol), plan.base(), requested, None)?;
        Ok(plan.shape(rows, requested, limit as usize))
    }

    fn fetch_klines_range(
        &self,
        symbol: &str,
        timeframe: Timeframe,
        start_ms: i64,
        end_ms: i64,
        max: usize,
    ) -> Result<Vec<Kline>, ProviderError> {
        let plan = plan(DataSource::Bitunix, timeframe)?;
        let requested = PAGING.requested(plan, max);
        let id = instrument_id(symbol);
        let candles = PAGING.back(start_ms, end_ms, requested, |after, wanted| {
            // `endTime` excludes the candle opening at it; `after` is exclusive too.
            fetch_page(&id, plan.base(), wanted, Some(after))
        })?;
        Ok(plan.shape(candles, requested, max))
    }

    fn search_tickers(&self, query: &str) -> Result<Vec<SearchResult>, ProviderError> {
        // `BTC-USDT`, `btc/usdt` and `BTCUSDT` are one query.
        let needle = normalize(query);
        if needle.is_empty() {
            return Ok(Vec::new());
        }
        let pairs = CATALOG.get(download_pairs)?;
        let results = matching_pairs(&pairs, &needle);
        Ok(rank_results(results, query).into_iter().take(20).collect())
    }
}

/// A request, keeping Bitunix's HTTP refusals as the shared transport's own variants.
pub(crate) fn get(url: &str) -> Result<String, ProviderError> {
    http::get_text(url, &[], http::Retry::Transient).map_err(ProviderError::from)
}

fn fetch_page(
    id: &str,
    base: Timeframe,
    limit: usize,
    end_ms: Option<i64>,
) -> Result<Vec<Kline>, ProviderError> {
    let interval =
        interval(base).ok_or_else(|| ProviderError::unsupported(DataSource::Bitunix, base))?;
    let mut url = format!(
        "{BASE_URL}/api/v1/futures/market/kline?symbol={id}&interval={interval}&limit={limit}"
    );
    if let Some(end_ms) = end_ms {
        url.push_str(&format!("&endTime={end_ms}"));
    }
    parse_candles(&get(&url)?, base)
}

/// The `data` array of an answer, or Bitunix's own refusal as a [`ProviderError`].
fn data_rows(body: &str) -> Result<Vec<Value>, ProviderError> {
    let mut value: Value = serde_json::from_str(body).map_err(ProviderError::data)?;
    let code = code_of(&value).ok_or_else(|| ProviderError::data("expected a code"))?;
    if code != 0 {
        if is_rate_limit(code) {
            return Err(ProviderError::Network(http::Error::Status(429)));
        }
        if code == 10_001 {
            return Err(ProviderError::Network(http::Error::Status(503)));
        }
        return Err(ProviderError::other(format!(
            "Bitunix: {}",
            message_of(&value)
        )));
    }
    value
        .get_mut("data")
        .map(Value::take)
        .and_then(|data| match data {
            Value::Array(rows) => Some(rows),
            _ => None,
        })
        .ok_or_else(|| ProviderError::data("expected a data array"))
}

/// Candles of length `base`, oldest first.
fn parse_candles(body: &str, base: Timeframe) -> Result<Vec<Kline>, ProviderError> {
    let mut candles = data_rows(body)?
        .iter()
        .map(|row| parse_row(row, base))
        .collect::<Result<Vec<_>, _>>()?;
    candles.sort_by_key(|candle| candle.open_time);
    Ok(candles)
}

fn parse_row(row: &Value, base: Timeframe) -> Result<Kline, ProviderError> {
    let text = |key: &str| -> Result<&str, ProviderError> {
        row.get(key)
            .and_then(Value::as_str)
            .ok_or_else(|| ProviderError::data(format!("invalid field {key}")))
    };
    let number = |key: &str| -> Result<f64, ProviderError> {
        text(key)?
            .parse()
            .map_err(|_| ProviderError::data(format!("invalid field {key}")))
    };
    let open_time: i64 = text("time")?
        .parse()
        .map_err(|_| ProviderError::data("invalid timestamp"))?;
    Ok(Kline {
        open_time,
        close_time: next_bucket_start_ms(base, open_time) - 1,
        open: number("open")?,
        high: number("high")?,
        low: number("low")?,
        close: number("close")?,
        volume: number("baseVol")?,
    })
}

/// The listed USDT-M perpetuals whose name contains `needle` (letters and digits, upper case).
fn matching_pairs(pairs: &[Pair], needle: &str) -> Vec<SearchResult> {
    pairs
        .iter()
        .filter(|pair| normalize(&pair.id).contains(needle))
        .map(|pair| {
            SearchResult::new(DataSource::Bitunix, pair.id.clone(), pair.id.clone())
                .pair(pair.base.clone(), pair.quote.clone())
        })
        .collect()
}

/// One USDT-M perpetual from `/trading_pairs`: all the search needs of it.
#[derive(Clone, Debug, Deserialize, Serialize)]
struct Pair {
    id: String,
    base: String,
    quote: String,
}

/// Every open USDT-M perpetual, downloaded at most once a day.
static CATALOG: Catalog<Pair> = Catalog::new("catalog_bitunix");

/// Forgets the list held in memory (after the disk cache was cleared).
pub(in crate::service) fn clear_catalog() {
    CATALOG.clear_memory();
}

fn download_pairs() -> Result<Vec<Pair>, ProviderError> {
    parse_pairs(&get(&format!(
        "{BASE_URL}/api/v1/futures/market/trading_pairs"
    ))?)
}

fn parse_pairs(body: &str) -> Result<Vec<Pair>, ProviderError> {
    Ok(data_rows(body)?
        .iter()
        .filter(|row| row.get("symbolStatus").and_then(Value::as_str) == Some("OPEN"))
        .filter_map(|row| {
            let field = |key: &str| row.get(key)?.as_str().filter(|text| !text.is_empty());
            let quote = field("quote")?;
            if !quote.eq_ignore_ascii_case("USDT") {
                return None;
            }
            Some(Pair {
                id: field("symbol")?.to_owned(),
                base: field("base")?.to_owned(),
                quote: quote.to_owned(),
            })
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::market::bucket::Grid;

    const NATIVE_4H: &str = include_str!("fixtures/bitunix/btcusdt_4h.json");
    const NATIVE_1H: &str = include_str!("fixtures/bitunix/btcusdt_1h.json");
    const TICKERS: &str = include_str!("fixtures/bitunix/tickers_btcusdt_ethusdt.json");

    #[test]
    fn every_native_has_its_interval_and_socket_name_and_nothing_else_does() {
        let intervals: Vec<(&str, &str)> = DataSource::Bitunix
            .natives()
            .iter()
            .map(|native| table(*native).expect("a native has an interval"))
            .collect();
        assert_eq!(
            intervals,
            [
                ("1m", "1min"),
                ("3m", "3min"),
                ("5m", "5min"),
                ("15m", "15min"),
                ("30m", "30min"),
                ("1h", "60min"),
                ("2h", "2h"),
                ("4h", "4h"),
                ("6h", "6h"),
                ("8h", "8h"),
                ("12h", "12h"),
                ("1d", "1day"),
                ("3d", "3day"),
                ("1w", "1week"),
                ("1M", "1month"),
            ]
        );
        for other in ["1s", "2m", "7m", "10s", "2D", "2W", "3M", "1Y"] {
            assert_eq!(interval(Timeframe::parse(other).unwrap()), None, "{other}");
            assert_eq!(
                socket_interval(Timeframe::parse(other).unwrap()),
                None,
                "{other}"
            );
        }
    }

    fn base_of(timeframe: &str) -> (String, usize) {
        let plan = plan(DataSource::Bitunix, Timeframe::parse(timeframe).unwrap()).unwrap();
        (
            interval(plan.base()).unwrap().to_owned(),
            plan.base_count(500),
        )
    }

    #[test]
    fn other_lengths_fold_the_coarsest_native_that_nests() {
        assert_eq!(base_of("1h"), ("1h".to_owned(), 500));
        assert_eq!(base_of("22m"), ("1m".to_owned(), 501 * 22));
        assert_eq!(base_of("45m"), ("15m".to_owned(), 501 * 3));
        assert_eq!(base_of("3h"), ("1h".to_owned(), 501 * 3));
        assert_eq!(base_of("3D"), ("3d".to_owned(), 500));
        assert_eq!(base_of("2D"), ("1d".to_owned(), 501 * 2));
        assert_eq!(base_of("3M"), ("1M".to_owned(), 501 * 3));
        assert_eq!(base_of("1Y"), ("1M".to_owned(), 501 * 12));
    }

    #[test]
    fn symbols_are_bitunix_ids() {
        assert_eq!(instrument_id("btcusdt"), "BTCUSDT");
        assert_eq!(instrument_id("ETH/USDT"), "ETHUSDT");
        assert_eq!(instrument_id("sol"), "SOLUSDT");
        assert_eq!(instrument_id("1000pepeusdt"), "1000PEPEUSDT");
    }

    #[test]
    fn fixture_rows_come_newest_first_and_leave_oldest_first() {
        let candles = parse_candles(NATIVE_4H, Timeframe::HOUR_4).expect("valid fixture");
        assert_eq!(candles.len(), 20);
        assert!(
            candles
                .windows(2)
                .all(|pair| pair[0].open_time < pair[1].open_time)
        );
        let first = candles.first().unwrap();
        let last = candles.last().unwrap();
        assert_eq!(first.open_time, 1_796_976_000_000);
        assert_eq!(first.close_time, 1_796_990_399_999);
        assert_eq!(last.open_time, 1_797_249_600_000);
        assert!(candles.iter().all(|candle| {
            candle.open > 0.0
                && candle.high >= candle.open.max(candle.close)
                && candle.low <= candle.open.min(candle.close)
                && candle.volume > 0.0
        }));
        // The fixture's first row (newest) parses its strings into numbers.
        let newest = &candles[19];
        assert!((newest.open - 46875.1).abs() < 1e-9);
        assert!((newest.high - 47277.3).abs() < 1e-9);
        assert!((newest.low - 46563.5).abs() < 1e-9);
        assert!((newest.close - 46976.8).abs() < 1e-9);
        assert!((newest.volume - 7514.1).abs() < 1e-9);
    }

    /// A four-hour chart cut from native one-hour candles matches the venue's own four-hour
    /// candles in open, high, low, close and volume, bar for bar.
    #[test]
    fn folded_4h_from_native_1h_matches_native_4h() {
        let native = parse_candles(NATIVE_4H, Timeframe::HOUR_4).expect("4h fixture");
        let hours = parse_candles(NATIVE_1H, Timeframe::HOUR_1).expect("1h fixture");
        let folded = Grid::Utc.fold(&hours, Timeframe::HOUR_4, false);
        let folded_by_open: std::collections::BTreeMap<i64, Kline> = folded
            .into_iter()
            .map(|candle| (candle.open_time, candle))
            .collect();
        assert_eq!(native.len(), 20);
        for bar in &native {
            let made = folded_by_open
                .get(&bar.open_time)
                .unwrap_or_else(|| panic!("no folded bar at {}", bar.open_time));
            assert_eq!(made.close_time, bar.close_time, "{}", bar.open_time);
            for (name, left, right) in [
                ("open", made.open, bar.open),
                ("high", made.high, bar.high),
                ("low", made.low, bar.low),
                ("close", made.close, bar.close),
            ] {
                assert!(
                    (left - right).abs() <= right.abs().max(1.0) * 1e-9,
                    "{} {name}: folded {left} vs native {right}",
                    bar.open_time
                );
            }
            let expected_volume = bar.volume;
            assert!(
                (made.volume - expected_volume).abs() <= expected_volume.abs().max(1.0) * 1e-9,
                "{} volume: folded {} vs native {expected_volume}",
                bar.open_time,
                made.volume
            );
        }
    }

    #[test]
    fn a_month_closes_when_the_next_calendar_month_opens() {
        // 2026-02-01 00:00 UTC in a Bitunix-shaped row.
        let row = serde_json::json!({
            "open": "1", "high": "2", "low": "0.5", "close": "1.5",
            "quoteVol": "4", "baseVol": "3", "time": "1769904000000"
        });
        let candle = parse_row(&row, Timeframe::MONTH_1).expect("row");
        // 2026-03-01 00:00 UTC, less a millisecond: February has 28 days.
        assert_eq!(candle.close_time, 1_772_323_200_000 - 1);
    }

    #[test]
    fn business_errors_map_to_rate_limits_transient_or_refusals() {
        for code in [10_005, 10_006] {
            let body = format!(r#"{{"code":{code},"msg":"Too many requests","data":null}}"#);
            let error = parse_candles(&body, Timeframe::HOUR_1).unwrap_err();
            assert!(error.is_rate_limited(), "{code}: {error}");
            assert!(error.is_transient(), "{code}: {error}");
        }
        let network = r#"{"code":10001,"msg":"Network Error","data":null}"#;
        let error = parse_candles(network, Timeframe::HOUR_1).unwrap_err();
        assert!(!error.is_rate_limited());
        assert!(error.is_transient());

        let refused = r#"{"code":20015,"msg":"this Futures is not allowed to trade.","data":null}"#;
        let error = parse_candles(refused, Timeframe::HOUR_1).unwrap_err();
        assert_eq!(
            error,
            ProviderError::other("Bitunix: this Futures is not allowed to trade.")
        );
        assert!(!error.is_rate_limited());
        assert!(!error.is_transient());

        assert!(parse_candles("not json", Timeframe::HOUR_1).is_err());
        assert!(parse_candles(r#"{"code":0}"#, Timeframe::HOUR_1).is_err());
        assert!(parse_candles(r#"{"msg":"no code"}"#, Timeframe::HOUR_1).is_err());
        let bad_field = r#"{"code":0,"data":[{"open":"x","high":"1","low":"1","close":"1","baseVol":"1","time":"1700000000000"}]}"#;
        assert!(parse_candles(bad_field, Timeframe::HOUR_1).is_err());
    }

    #[test]
    fn the_catalog_keeps_only_open_usdt_perpetuals() {
        let body = r#"{"code":0,"data":[
            {"symbol":"BTCUSDT","base":"BTC","quote":"USDT","symbolStatus":"OPEN","isApiSupported":true},
            {"symbol":"BTCUSD","base":"BTC","quote":"USD","symbolStatus":"OPEN","isApiSupported":true},
            {"symbol":"ETHUSDC","base":"ETH","quote":"USDC","symbolStatus":"OPEN","isApiSupported":true},
            {"symbol":"OLDUSDT","base":"OLD","quote":"USDT","symbolStatus":"STOP","isApiSupported":true},
            {"symbol":"SOONUSDT","base":"SOON","quote":"USDT","symbolStatus":"PREVIEW","isApiSupported":true},
            {"symbol":"NOQUOTE","base":"X","quote":"","symbolStatus":"OPEN","isApiSupported":true}
        ]}"#;
        let pairs = parse_pairs(body).expect("pairs");
        assert_eq!(pairs.len(), 1);
        assert_eq!(
            (
                pairs[0].id.as_str(),
                pairs[0].base.as_str(),
                pairs[0].quote.as_str()
            ),
            ("BTCUSDT", "BTC", "USDT")
        );
        assert!(parse_pairs("not json").is_err());
    }

    #[test]
    fn a_pair_is_found_however_it_is_separated() {
        let pairs = vec![
            Pair {
                id: "BTCUSDT".into(),
                base: "BTC".into(),
                quote: "USDT".into(),
            },
            Pair {
                id: "ETHUSDT".into(),
                base: "ETH".into(),
                quote: "USDT".into(),
            },
        ];
        for query in ["btcusdt", "BTC-USDT", "btc/usdt", "BTC USDT"] {
            let found = matching_pairs(&pairs, &normalize(query));
            assert_eq!(found.len(), 1, "{query}");
            assert_eq!(found[0].symbol, "BTCUSDT");
            assert_eq!(found[0].market(), crate::model::exchange::Market::Perpetual);
        }
        assert_eq!(matching_pairs(&pairs, "BTC").len(), 1);
        assert_eq!(matching_pairs(&pairs, "USDT").len(), 2);
        assert!(matching_pairs(&pairs, "DOGE").is_empty());
    }

    #[test]
    fn ticker_fixture_carries_last_open_and_volumes() {
        let value: Value = serde_json::from_str(TICKERS).expect("fixture");
        assert_eq!(code_of(&value), Some(0));
        let rows = value.get("data").and_then(Value::as_array).expect("rows");
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["symbol"], "BTCUSDT");
        assert!(rows[0]["last"].as_str().is_some());
        assert!(rows[0]["open"].as_str().is_some());
        assert!(rows[0]["baseVol"].as_str().is_some());
        assert!(rows[0]["quoteVol"].as_str().is_some());
    }

    #[test]
    fn a_request_wider_than_the_paging_is_capped_before_it_is_folded() {
        // 500 candles of 1,439 minutes is 720,939 one-minute candles; paging reaches 36,000.
        let wide = plan(DataSource::Bitunix, Timeframe::parse("1439m").unwrap()).unwrap();
        assert_eq!(PAGING.requested(wide, 500), PAGING.max_candles);
        let hour = plan(DataSource::Bitunix, Timeframe::HOUR_1).unwrap();
        assert_eq!(PAGING.requested(hour, 500), 500);
    }

    /// Run with `cargo test --lib bitunix::tests::live -- --ignored --nocapture`.
    #[test]
    #[ignore = "needs the network"]
    fn live_bitunix_serves_candles_pairs_and_folds() {
        let hits = BITUNIX.search_tickers("btc").expect("search");
        assert!(hits.iter().any(|hit| hit.symbol == "BTCUSDT"));
        assert!(hits.iter().all(|hit| hit.source == DataSource::Bitunix));
        for native in DataSource::Bitunix.natives() {
            let candles = BITUNIX
                .fetch_klines("BTCUSDT", *native, 20)
                .unwrap_or_else(|error| panic!("{native}: {error}"));
            assert!(!candles.is_empty(), "{native}");
            assert!(
                candles
                    .windows(2)
                    .all(|pair| pair[0].open_time < pair[1].open_time),
                "{native}"
            );
            // Stay well inside the documented 10 requests per second while walking every native.
            std::thread::sleep(std::time::Duration::from_millis(200));
        }
        // More than one request: 250 hourly candles are two pages, spaced by the paging pause.
        let hours = BITUNIX
            .fetch_klines("BTCUSDT", Timeframe::HOUR_1, 250)
            .expect("paged candles");
        assert_eq!(hours.len(), 250);
        // A folded length: 50 bars of 22 minutes are 1,122 one-minute candles, paged back.
        let folded = BITUNIX
            .fetch_klines("BTCUSDT", Timeframe::parse("22m").unwrap(), 50)
            .expect("folded candles");
        assert_eq!(folded.len(), 50);
        // A time range: the newest 24 hourly bars inside the last two days.
        let end_ms = crate::clock::now_ms();
        let start_ms = end_ms - 48 * 3_600_000;
        let ranged = BITUNIX
            .fetch_klines_range("BTCUSDT", Timeframe::HOUR_1, start_ms, end_ms, 24)
            .expect("ranged candles");
        assert_eq!(ranged.len(), 24);
        assert!(
            ranged
                .iter()
                .all(|bar| bar.open_time >= start_ms && bar.open_time < end_ms)
        );
        let error = BITUNIX
            .fetch_klines("NOPEUSDT", Timeframe::HOUR_1, 5)
            .unwrap_err();
        assert_eq!(
            error,
            ProviderError::other("Bitunix: this Futures is not allowed to trade.")
        );
    }

}
