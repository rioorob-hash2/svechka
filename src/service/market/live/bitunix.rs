//! Bitunix's `market_kline_<interval>` channels on its public futures socket.
//!
//! One subscribe request carries every market of a connection (at most 300 channels per
//! connection, as the venue documents). Bitunix sends the gateway time `ts` and only the OHLCV
//! fields of the forming bar, with no candle open time; the parser therefore anchors each bar on
//! the bucket of the first message that opens it. A message can arrive just after the boundary:
//! the closing tick of the previous bar keeps its open and its growing volume, so it stays with
//! that bar, and the next bar (a new open or a reset volume) starts the current bucket. The socket
//! is kept alive with `{"op":"ping","ping":<Unix seconds>}`.

use crate::lock::lock;
use crate::model::market::bucket::{bucket_start_ms, next_bucket_start_ms};
use crate::model::{Kline, Timeframe};
use crate::service::market::bitunix::{instrument_id, socket_interval};
use crate::service::net::ws::{Keepalive, Session};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;

const HOST: &str = "fapi.bitunix.com";

/// The most channel subscriptions one connection takes.
const CHANNELS_PER_CONNECTION: usize = 300;

/// The connections for `symbols`; `None` when Bitunix has no interval of `base`.
pub(super) fn sessions(symbols: &[String], base: Timeframe) -> Option<Vec<Session>> {
    let channel = format!("market_kline_{}", socket_interval(base)?);
    Some(
        symbols
            .chunks(CHANNELS_PER_CONNECTION)
            .map(|chunk| Session {
                url: format!("wss://{HOST}/public/"),
                host: HOST.to_owned(),
                port: 443,
                subscribe: vec![
                    json!({
                        "op": "subscribe",
                        "args": chunk
                            .iter()
                            .map(|symbol| json!({"symbol": instrument_id(symbol), "ch": channel}))
                            .collect::<Vec<_>>(),
                    })
                    .to_string(),
                ],
                // A thin market may be quiet for minutes; the pong answers say the socket is alive.
                max_data_silence: Duration::from_secs(600),
                keepalive: Keepalive::JsonPing,
            })
            .collect(),
    )
}

/// The latest bar and the gateway time it arrived with, per market.
#[derive(Clone)]
struct Seen {
    kline: Kline,
    ts: i64,
}

/// Stateful kline parser for one candle length: the push carries no candle open time, so the
/// previous bar of each market decides whether a message continues it or opens the next one.
pub(super) struct KlineParser {
    base: Timeframe,
    channel: String,
    seen: Mutex<HashMap<String, Seen>>,
}

impl KlineParser {
    pub(super) fn new(base: Timeframe) -> Option<Self> {
        let channel = format!("market_kline_{}", socket_interval(base)?);
        Some(Self {
            base,
            channel,
            seen: Mutex::new(HashMap::new()),
        })
    }

    pub(super) fn parse(&self, text: &str) -> Option<(String, Kline)> {
        let value: Value = serde_json::from_str(text).ok()?;
        if value.get("ch").and_then(Value::as_str) != Some(self.channel.as_str()) {
            return None;
        }
        let symbol = value.get("symbol")?.as_str()?.to_uppercase();
        let ts = value.get("ts")?.as_i64()?;
        let data = value.get("data")?;
        let price = |key: &str| data.get(key)?.as_str()?.parse::<f64>().ok();
        let open = price("o")?;
        let high = price("h")?;
        let low = price("l")?;
        let close = price("c")?;
        let volume = price("b")?;
        if [open, high, low, close, volume]
            .iter()
            .any(|number| !number.is_finite())
        {
            return None;
        }
        let current_bucket = bucket_start_ms(self.base, ts);
        let mut seen = lock(&self.seen);
        let open_time = match seen.get(&symbol) {
            Some(previous) => {
                let last = &previous.kline;
                if current_bucket < last.open_time {
                    // A late message of a bucket the market has already moved past.
                    return None;
                }
                let same_open = open == last.open;
                let grew = volume >= last.volume;
                let last_before_rollover =
                    previous.ts < next_bucket_start_ms(self.base, last.open_time);
                if !same_open && current_bucket == last.open_time {
                    // Another bar's open inside the bucket of the forming bar: a late closing
                    // tick of the bar before it, not an update of this one.
                    return None;
                }
                if same_open && grew && (current_bucket == last.open_time || last_before_rollover) {
                    // The same forming bar, or its closing tick arriving just after the boundary.
                    last.open_time
                } else {
                    // A new bar: the session is already in the next bucket, or the open/volume
                    // changed inside it.
                    current_bucket.max(last.open_time)
                }
            }
            None => current_bucket,
        };
        let kline = Kline {
            open_time,
            close_time: next_bucket_start_ms(self.base, open_time) - 1,
            open,
            high,
            low,
            close,
            volume,
        };
        seen.insert(
            symbol.clone(),
            Seen {
                kline: kline.clone(),
                ts,
            },
        );
        Some((symbol, kline))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_connection_takes_at_most_three_hundred_channels_in_one_subscribe_request() {
        let symbols: Vec<String> = (0..301).map(|index| format!("COIN{index}USDT")).collect();
        let connections = sessions(&symbols, Timeframe::MINUTE_1).unwrap();
        assert_eq!(connections.len(), 2);
        assert_eq!(connections[0].url, "wss://fapi.bitunix.com/public/");
        assert_eq!(connections[0].keepalive, Keepalive::JsonPing);
        assert_eq!(connections[0].subscribe.len(), 1);
        let first: Value = serde_json::from_str(&connections[0].subscribe[0]).unwrap();
        assert_eq!(first["op"], "subscribe");
        assert_eq!(first["args"].as_array().unwrap().len(), 300);
        assert_eq!(
            first["args"][0],
            json!({"symbol": "COIN0USDT", "ch": "market_kline_1min"})
        );
        let second: Value = serde_json::from_str(&connections[1].subscribe[0]).unwrap();
        assert_eq!(second["args"].as_array().unwrap().len(), 1);
        assert_eq!(
            second["args"][0],
            json!({"symbol": "COIN300USDT", "ch": "market_kline_1min"})
        );
    }

    #[test]
    fn every_native_has_a_channel_and_other_lengths_have_none() {
        assert_eq!(socket_interval(Timeframe::MINUTE_1), Some("1min"));
        for (text, channel) in [
            ("3m", "3min"),
            ("30m", "30min"),
            ("1h", "60min"),
            ("2h", "2h"),
            ("4h", "4h"),
            ("1D", "1day"),
            ("3D", "3day"),
            ("1W", "1week"),
            ("1M", "1month"),
        ] {
            let base = Timeframe::parse(text).unwrap();
            let connection = sessions(&["BTCUSDT".into()], base).unwrap().remove(0);
            let message: Value = serde_json::from_str(&connection.subscribe[0]).unwrap();
            assert_eq!(message["args"][0]["ch"], format!("market_kline_{channel}"));
        }
        for text in ["1s", "45s", "2m", "7m", "22m", "3h", "5D", "3M", "1Y"] {
            let base = Timeframe::parse(text).unwrap();
            assert!(sessions(&["BTCUSDT".into()], base).is_none(), "{text}");
        }
    }

    // Captured live from wss://fapi.bitunix.com/public/ on 2026-12-14, BTCUSDT one-minute.
    const SNAPSHOT: &str = r#"{"ch":"market_kline_1min","symbol":"BTCUSDT","ts":1797270777658,"data":{"o":"46687.2","c":"46683.7","h":"46705.8","l":"46683.6","b":"6.5397","q":"305328.05741"}}"#;
    const UPDATE: &str = r#"{"ch":"market_kline_1min","symbol":"BTCUSDT","ts":1797270778370,"data":{"o":"46687.2","c":"46680.6","h":"46705.8","l":"46680.6","b":"6.8311","q":"318931.56615"}}"#;
    const OLD_FINAL: &str = r#"{"ch":"market_kline_1min","symbol":"BTCUSDT","ts":1797270780269,"data":{"o":"46687.2","c":"46680.5","h":"46705.8","l":"46680.5","b":"6.8709","q":"320789.45119"}}"#;
    const NEW_BAR: &str = r#"{"ch":"market_kline_1min","symbol":"BTCUSDT","ts":1797270780269,"data":{"o":"46680.5","c":"46680.5","h":"46680.5","l":"46680.5","b":"0","q":"0"}}"#;

    #[test]
    fn a_snapshot_and_its_updates_fill_the_forming_bar() {
        let parser = KlineParser::new(Timeframe::MINUTE_1).unwrap();
        let (symbol, first) = parser.parse(SNAPSHOT).expect("snapshot");
        assert_eq!(symbol, "BTCUSDT");
        assert_eq!(first.open_time, 1_797_270_720_000);
        assert_eq!(first.close_time, 1_797_270_779_999);
        assert_eq!(
            (first.open, first.high, first.low, first.close, first.volume),
            (46687.2, 46705.8, 46683.6, 46683.7, 6.5397)
        );
        let (_, second) = parser.parse(UPDATE).expect("update");
        assert_eq!(second.open_time, first.open_time);
        assert_eq!(second.close, 46680.6);
        assert_eq!(second.volume, 6.8311);
        assert_eq!(second.high, 46705.8, "the running high is kept");
    }

    #[test]
    fn a_closing_tick_after_the_boundary_stays_on_the_old_bar_and_the_next_bar_opens_the_new_bucket()
     {
        let parser = KlineParser::new(Timeframe::MINUTE_1).unwrap();
        parser.parse(SNAPSHOT).unwrap();
        parser.parse(UPDATE).unwrap();
        // The final tick of the 17:52 bar arrives at 17:53:00.269: same open, higher volume.
        let (_, old_final) = parser.parse(OLD_FINAL).expect("old final");
        assert_eq!(old_final.open_time, 1_797_270_720_000);
        assert_eq!(old_final.close, 46680.5);
        assert_eq!(old_final.volume, 6.8709);
        // The 17:53 bar opens at once with volume 0: a new bucket.
        let (_, new_bar) = parser.parse(NEW_BAR).expect("new bar");
        assert_eq!(new_bar.open_time, 1_797_270_780_000);
        assert_eq!(new_bar.close_time, 1_797_270_839_999);
        assert_eq!(new_bar.open, 46680.5);
        assert_eq!(new_bar.volume, 0.0);
        // A later tick of the new bar stays on the new bar.
        let next = r#"{"ch":"market_kline_1min","symbol":"BTCUSDT","ts":1797270780920,"data":{"o":"46680.5","c":"46681.0","h":"46681.0","l":"46680.5","b":"0.2","q":"9336.1"}}"#;
        let (_, later) = parser.parse(next).unwrap();
        assert_eq!(later.open_time, 1_797_270_780_000);
        assert_eq!(later.close, 46681.0);
        assert_eq!(later.volume, 0.2);
    }

    #[test]
    fn a_new_bar_with_the_same_open_is_recognised_by_its_reset_volume() {
        let parser = KlineParser::new(Timeframe::MINUTE_1).unwrap();
        let one = r#"{"ch":"market_kline_1min","symbol":"BTCUSDT","ts":1797270777000,"data":{"o":"100","c":"101","h":"101","l":"100","b":"5","q":"0"}}"#;
        let two = r#"{"ch":"market_kline_1min","symbol":"BTCUSDT","ts":1797270780100,"data":{"o":"100","c":"100.5","h":"100.5","l":"100","b":"0","q":"0"}}"#;
        let (_, last) = parser.parse(one).unwrap();
        assert_eq!(last.open_time, 1_797_270_720_000);
        let (_, opened) = parser.parse(two).unwrap();
        assert_eq!(opened.open_time, 1_797_270_780_000);
        assert_eq!(opened.volume, 0.0);
    }

    #[test]
    fn stale_messages_are_ignored_after_the_market_moved_on() {
        let parser = KlineParser::new(Timeframe::MINUTE_1).unwrap();
        parser.parse(SNAPSHOT).unwrap();
        parser.parse(UPDATE).unwrap();
        parser.parse(OLD_FINAL).unwrap();
        parser.parse(NEW_BAR).unwrap();
        assert!(parser.parse(OLD_FINAL).is_none());
    }

    #[test]
    fn acknowledgements_pongs_other_channels_and_malformed_messages_are_not_candles() {
        let parser = KlineParser::new(Timeframe::MINUTE_1).unwrap();
        for ignored in [
            r#"{"op":"connect","ts":1,"data":{"result":true}}"#,
            r#"{"op":"ping","pong":1797270777,"ping":1797270780}"#,
            r#"{"ch":"ticker","symbol":"BTCUSDT","ts":1797270777658,"data":{"s":"BTCUSDT","la":"46683.7"}}"#,
            r#"{"ch":"market_kline_5min","symbol":"BTCUSDT","ts":1797270777658,"data":{"o":"1","c":"1","h":"1","l":"1","b":"1"}}"#,
            r#"{"ch":"market_kline_1min","symbol":"BTCUSDT","ts":1797270777658,"data":{}}"#,
            r#"{"ch":"market_kline_1min","symbol":"BTCUSDT","ts":1797270777658,"data":{"o":"x","c":"1","h":"1","l":"1","b":"1"}}"#,
            r#"{"ch":"market_kline_1min","symbol":"BTCUSDT","ts":1797270777658,"data":{"o":"1","c":"1","h":"1","l":"1","b":"NaN"}}"#,
            "not json",
        ] {
            assert!(parser.parse(ignored).is_none(), "{ignored}");
        }
    }
}
