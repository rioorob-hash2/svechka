//! Reading the phone's "Портфель" backup and matching its tickers to markets the app can price,
//! then looking up the market's own close on each day a purchase was made.
//!
//! The row is fetched through Svechka Sync's session but sync itself stays off: the cloud copy is
//! only read. Reading, parsing, the market searches and the candle requests are all blocking, so
//! the import flow runs `read` on a worker; the pure conversion lives in `model::portfolio::cloud`.

use crate::i18n::tr;
use crate::model::portfolio::cloud::{CloudPortfolio, DAY_MS, DailyCloses, Markets, ticker};
use crate::model::portfolio::{PortfolioAsset, PortfolioCurrency, PortfolioTransaction};
use crate::service::portfolio::asset_auto_mapper;
use crate::service::portfolio::history;
use crate::sync::transport::supabase::portfolio;

/// The most daily-candle requests one import makes: one per ticker. A backup with more tickers
/// than this prices the first ones and leaves the rest without history rather than going on.
const MAX_HISTORY_REQUESTS: usize = 60;

/// What a worker brings back: the backup, the market each of its tickers imports as, and the
/// market's close on the days its purchases were made.
pub struct CloudReading {
    pub cloud: CloudPortfolio,
    pub markets: Markets,
    pub closes: DailyCloses,
}

pub fn needs_destination() -> &'static str {
    tr!("Select the destination portfolio before importing the cloud portfolio.")
}

pub fn nothing_saved() -> &'static str {
    tr!("There is no cloud portfolio to import for this account yet.")
}

/// A read that ended without an answer: the request failed in a way it could not report.
pub fn read_failed() -> &'static str {
    tr!("The cloud portfolio could not be read. Try again.")
}

/// Fetches the backup, finds a market for every ticker and prices its days. Blocking.
pub fn read(
    ledger: &[PortfolioTransaction],
    currency: PortfolioCurrency,
) -> Result<Option<CloudReading>, String> {
    let Some(state) = portfolio::load().map_err(|error| error.to_string())? else {
        return Ok(None);
    };
    let cloud = crate::model::portfolio::cloud::parse(&state.payload)?;
    let markets = markets_for(&cloud, ledger, currency);
    let closes = daily_closes(&cloud, &markets);
    Ok(Some(CloudReading {
        cloud,
        markets,
        closes,
    }))
}

/// A market for each ticker: the one the ledger already holds under the symbol, else one found on
/// the exchanges. A ticker with neither stays out of the map, and its purchases are left out of
/// the import with a warning naming it.
fn markets_for(
    cloud: &CloudPortfolio,
    ledger: &[PortfolioTransaction],
    currency: PortfolioCurrency,
) -> Markets {
    cloud
        .symbols()
        .into_iter()
        .filter_map(|symbol| {
            let market = held_market(&symbol, ledger)
                .or_else(|| asset_auto_mapper::resolve_live(&symbol, currency))?;
            Some((symbol, market))
        })
        .collect()
}

/// The asset the ledger holds under `symbol`, when it holds exactly one: two markets under the
/// same ticker are the user's to choose, and this import does not guess.
fn held_market(symbol: &str, ledger: &[PortfolioTransaction]) -> Option<PortfolioAsset> {
    let mut held: Vec<&PortfolioAsset> = Vec::new();
    for asset in ledger.iter().map(|transaction| &transaction.asset) {
        let same_ticker =
            asset.symbol.eq_ignore_ascii_case(symbol) || asset.display_ticker() == ticker(symbol);
        if same_ticker && !held.iter().any(|known| known.key == asset.key) {
            held.push(asset);
        }
    }
    match held.as_slice() {
        [only] => Some((*only).clone()),
        _ => None,
    }
}

/// The market's close on each day a purchase was made: one daily-candle request per ticker, from
/// its first purchase through now, so a backup of nine tickers costs nine requests and never one
/// per purchase. A provider that fails, or a ticker it does not know, leaves its days without a
/// close — the import goes on and the preview counts them.
fn daily_closes(cloud: &CloudPortfolio, markets: &Markets) -> DailyCloses {
    let mut closes = DailyCloses::new();
    let now = crate::clock::now_ms();
    for symbol in cloud.symbols().into_iter().take(MAX_HISTORY_REQUESTS) {
        let Some(asset) = markets.get(&symbol) else {
            continue;
        };
        let Some(first) = cloud.first_day(&symbol) else {
            continue;
        };
        for bar in history::daily_bars(asset, first, now) {
            let day = bar.open_time.div_euclid(DAY_MS) * DAY_MS;
            if bar.close > 0.0 && bar.close.is_finite() {
                closes.insert((asset.key.clone(), day), bar.close);
            }
        }
    }
    closes
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::DataSource;
    use std::collections::HashMap;

    fn transaction(key: &str, symbol: &str) -> PortfolioTransaction {
        PortfolioTransaction {
            id: 1,
            portfolio_id: 1,
            asset: PortfolioAsset {
                key: key.into(),
                symbol: symbol.into(),
                name: String::new(),
                source: DataSource::Binance,
                quote_currency: PortfolioCurrency::Usd,
                metadata: HashMap::new(),
            },
            kind: crate::model::portfolio::PortfolioTransactionType::Buy,
            quantity: 1.0,
            price: Some(1.0),
            market_price_at: None,
            price_currency: PortfolioCurrency::Usd,
            fee: 0.0,
            fee_currency: PortfolioCurrency::Usd,
            timestamp: 0,
            notes: String::new(),
            source: crate::model::portfolio::PortfolioSource::Cloud,
            external_transaction_id: None,
            created_at: 0,
            updated_at: 0,
        }
    }

    #[test]
    fn a_held_ticker_is_read_from_the_ledger_whatever_its_pair_is() {
        let ledger = [
            transaction("Binance:BTCUSDT", "BTC/USDT"),
            transaction("Coinbase:ETH-USD", "ETH/USD"),
            transaction("Coinbase:ETH-EUR", "ETH/EUR"),
        ];
        assert_eq!(
            held_market("BTC", &ledger).unwrap().key,
            "Binance:BTCUSDT",
            "one market under the ticker"
        );
        assert!(
            held_market("ETH", &ledger).is_none(),
            "two markets are the user's choice, not this import's"
        );
        assert!(held_market("DOGE", &ledger).is_none());
    }

    #[test]
    fn a_ticker_is_matched_by_its_base_not_only_its_label() {
        let ledger = [transaction("Alpaca (IEX):AAPL", "AAPL — Apple Inc.")];
        assert_eq!(
            held_market("AAPL", &ledger).unwrap().key,
            "Alpaca (IEX):AAPL"
        );
    }

    #[test]
    fn the_history_reaches_back_to_a_tickers_first_purchase() {
        let cloud = crate::model::portfolio::cloud::parse(include_str!(
            "../../model/portfolio/cloud/data/portfolio-cloud-main.json"
        ))
        .expect("the phone's backup");
        assert_eq!(
            cloud.first_day("TON"),
            Some(crate::model::portfolio::csv::parse_iso8601("2022-02-01T00:00:00Z").unwrap())
        );
        assert_eq!(cloud.first_day("TWT").map(|day| day > 0), Some(true));
        assert_eq!(cloud.first_day("DOGE"), None);
    }

    /// Asks the real exchanges for the backup's nine tickers: the numbers the report quotes.
    /// `cargo test --lib -- --ignored the_market_history_of_a_real_backup`.
    #[test]
    #[ignore = "asks the exchanges"]
    fn the_market_history_of_a_real_backup() {
        use crate::model::portfolio::cloud::preview;
        use crate::model::portfolio::csv::Mint;

        let cloud = crate::model::portfolio::cloud::parse(include_str!(
            "../../model/portfolio/cloud/data/portfolio-cloud-main.json"
        ))
        .expect("the phone's backup");
        let markets: Markets = cloud
            .symbols()
            .into_iter()
            .map(|symbol| {
                let market = asset_auto_mapper::resolve_live(&symbol, PortfolioCurrency::Usd)
                    .unwrap_or_else(|| panic!("no market for {symbol}"));
                (symbol, market)
            })
            .collect();
        let closes = daily_closes(&cloud, &markets);
        let mut next = 1;
        let mut ids = move || {
            next += 1;
            next
        };
        let preview = preview(
            &cloud,
            1,
            &markets,
            &closes,
            &[],
            0,
            &mut Mint {
                now_ms: 0,
                next_id: &mut ids,
            },
        );
        let (priced, unpriced) = (preview.market.priced, preview.market.unpriced);
        let average = preview.market.average_deviation.unwrap_or_default() * 100.0;
        println!(
            "history: {priced} of {} purchases priced, {unpriced} without, average deviation \
             {average:.2}%, {} daily closes over {} request(s)",
            priced + unpriced,
            closes.len(),
            markets.len()
        );
        for asset in &cloud.assets {
            let Some(market) = markets.get(&ticker(&asset.symbol)) else {
                println!("{}: no market", asset.symbol);
                continue;
            };
            let days: Vec<i64> = asset
                .entries
                .iter()
                .filter(|entry| entry.invested > 0.0 && entry.buy_price > 0.0)
                .filter_map(|entry| {
                    crate::model::portfolio::csv::parse_iso8601(&format!(
                        "{}T00:00:00Z",
                        entry.date
                    ))
                })
                .collect();
            let missing = days
                .iter()
                .filter(|day| !closes.contains_key(&(market.key.clone(), **day)))
                .count();
            if missing > 0 {
                println!(
                    "{} ({}): {missing} of {} days without a close",
                    asset.symbol,
                    market.key,
                    days.len()
                );
            }
        }
        assert_eq!(preview.transactions.len(), 54);
        assert_eq!(
            priced + unpriced,
            54,
            "every imported purchase is either priced or counted as unpriced"
        );
    }
}
