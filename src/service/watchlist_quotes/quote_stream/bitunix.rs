//! Bitunix's `ticker` channel on its public futures socket: the last trade, the rolling 24-hour
//! open, and the 24-hour base and quote volumes of each USDT-M perpetual. One subscribe request
//! names every market of a connection, at most 300 channels per connection. The socket is kept
//! alive with `{"op":"ping","ping":<Unix seconds>}`.

use super::StreamTick;
use crate::model::DataSource;
use crate::model::watchlist::quote::{SourceQuote, VolumeKind};
use crate::service::market::bitunix::instrument_id;
use crate::service::net::ws::{Keepalive, Session};
use crate::service::watchlist_quotes::provider::from_change_percent;
use serde_json::{Value, json};
use std::time::Duration;

const HOST: &str = "fapi.bitunix.com";

/// The most channel subscriptions one connection takes.
const CHANNELS_PER_CONNECTION: usize = 300;

/// The connections for `products`, one subscribe message each.
pub(super) fn sessions(products: &[String]) -> Vec<Session> {
    products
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
                        .map(|product| json!({"symbol": instrument_id(product), "ch": "ticker"}))
                        .collect::<Vec<_>>(),
                })
                .to_string(),
            ],
            // A thin market's ticker may be quiet for minutes: the pong says the socket is alive.
            max_data_silence: Duration::from_secs(600),
            keepalive: Keepalive::JsonPing,
        })
        .collect()
}

fn number(value: Option<&Value>) -> Option<f64> {
    match value? {
        Value::Number(number) => number.as_f64(),
        Value::String(text) => text.trim().parse().ok(),
        _ => None,
    }
}

/// `{"ch":"ticker","symbol":"BTCUSDT","ts":1797270777659,"data":{"s":"BTCUSDT","o":"47902",
/// "la":"46683.7","h":"48155","l":"46478.8","b":"40622.2817","q":"1920773884.83845",
/// "r":"-2.5433176068"}}`. The opening price `o` is the rolling 24-hour reference, the same one
/// the REST ticker calls `open`; `q` is the 24-hour turnover in the quote currency (USDT),
/// `b` the base volume.
pub(super) fn parse_tick(text: &str) -> Option<StreamTick> {
    let value: Value = serde_json::from_str(text).ok()?;
    if value.get("ch")?.as_str()? != "ticker" {
        return None;
    }
    let data = value.get("data")?;
    let product_id = data.get("s")?.as_str()?.to_uppercase();
    let price = number(data.get("la")).filter(|price| price.is_finite() && *price > 0.0)?;
    let mut quote = SourceQuote {
        price,
        previous_day_price: number(data.get("o")).filter(|open| open.is_finite() && *open > 0.0),
        ..SourceQuote::default()
    };
    if quote.previous_day_price.is_none() {
        quote = from_change_percent(price, number(data.get("r")));
    }
    if let Some(turnover) = number(data.get("q")).filter(|value| value.is_finite()) {
        quote.volume_24h = Some(turnover);
        quote.volume_kind = Some(VolumeKind::QuoteCurrency);
    } else if let Some(units) = number(data.get("b")).filter(|value| value.is_finite()) {
        quote.volume_24h = Some(units);
        quote.volume_kind = Some(VolumeKind::Base);
    }
    quote.timestamp_ms = value.get("ts").and_then(Value::as_i64);
    Some(StreamTick {
        source: DataSource::Bitunix,
        product_id,
        quote,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_product_is_subscribed_in_one_request_per_connection_of_three_hundred() {
        let products: Vec<String> = (0..301).map(|index| format!("COIN{index}USDT")).collect();
        let connections = sessions(&products);
        assert_eq!(connections.len(), 2);
        assert_eq!(connections[0].url, "wss://fapi.bitunix.com/public/");
        assert_eq!(connections[0].keepalive, Keepalive::JsonPing);
        assert_eq!(connections[0].subscribe.len(), 1);
        let first: Value = serde_json::from_str(&connections[0].subscribe[0]).unwrap();
        assert_eq!(first["op"], "subscribe");
        assert_eq!(first["args"].as_array().unwrap().len(), 300);
        assert_eq!(
            first["args"][0],
            json!({"symbol": "COIN0USDT", "ch": "ticker"})
        );
        let second: Value = serde_json::from_str(&connections[1].subscribe[0]).unwrap();
        assert_eq!(second["args"].as_array().unwrap().len(), 1);
        assert_eq!(
            second["args"][0],
            json!({"symbol": "COIN300USDT", "ch": "ticker"})
        );
        let one = sessions(&["btc/usdt".into()]);
        let message: Value = serde_json::from_str(&one[0].subscribe[0]).unwrap();
        assert_eq!(
            message["args"][0],
            json!({"symbol": "BTCUSDT", "ch": "ticker"})
        );
    }

    #[test]
    fn parses_a_ticker_with_the_rolling_24h_open_and_quote_turnover() {
        // Captured live from wss://fapi.bitunix.com/public/ on 2026-12-14.
        let text = r#"{"ch":"ticker","symbol":"BTCUSDT","ts":1797270777659,"data":{"s":"BTCUSDT","o":"47902","la":"46683.7","h":"48155","l":"46478.8","b":"40622.2817","q":"1920773884.83845","r":"-2.5433176068"}}"#;
        let tick = parse_tick(text).expect("tick");
        assert_eq!(tick.source, DataSource::Bitunix);
        assert_eq!(tick.product_id, "BTCUSDT");
        assert_eq!(tick.quote.price, 46_683.7);
        assert_eq!(tick.quote.previous_day_price, Some(47_902.0));
        assert_eq!(tick.quote.timestamp_ms, Some(1_797_270_777_659));
        assert_eq!(
            (tick.quote.volume_24h, tick.quote.volume_kind),
            (Some(1_920_773_884.83845), Some(VolumeKind::QuoteCurrency))
        );
    }

    #[test]
    fn a_missing_open_falls_back_to_the_change_percent_and_a_missing_quote_volume_to_base() {
        let text = r#"{"ch":"ticker","symbol":"ETHUSDT","ts":1,"data":{"s":"ETHUSDT","la":"102","r":"2","b":"2000"}}"#;
        let tick = parse_tick(text).expect("tick");
        assert_eq!(tick.product_id, "ETHUSDT");
        let previous = tick.quote.previous_day_price.expect("a reference");
        assert!((previous - 100.0).abs() < 1e-9);
        assert_eq!(
            (tick.quote.volume_24h, tick.quote.volume_kind),
            (Some(2_000.0), Some(VolumeKind::Base))
        );
        let wild = r#"{"ch":"ticker","symbol":"ETHUSDT","ts":1,"data":{"s":"ETHUSDT","la":"1","r":"-100"}}"#;
        assert_eq!(parse_tick(wild).unwrap().quote.previous_day_price, None);
    }

    #[test]
    fn acknowledgements_pongs_and_other_channels_are_not_ticks() {
        for ignored in [
            r#"{"op":"connect","ts":1,"data":{"result":true}}"#,
            r#"{"op":"ping","pong":1797270777,"ping":1797270780}"#,
            r#"{"ch":"market_kline_1min","symbol":"BTCUSDT","ts":1,"data":{"o":"1","h":"1","l":"1","c":"1","b":"1"}}"#,
            r#"{"ch":"tickers","ts":1,"data":[{"s":"BTCUSDT","la":"1","o":"1","q":"1"}]}"#,
            r#"{"ch":"ticker","symbol":"BTCUSDT","ts":1,"data":{"s":"BTCUSDT","la":"0","o":"1"}}"#,
            r#"{"ch":"ticker","symbol":"BTCUSDT","ts":1,"data":{"s":"BTCUSDT","la":"x","o":"1"}}"#,
            r#"{"ch":"ticker","symbol":"BTCUSDT","ts":1,"data":{}}"#,
            "not json",
        ] {
            assert!(parse_tick(ignored).is_none(), "{ignored}");
        }
    }
}
