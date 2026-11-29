//! The "Портфель" app's cloud backup: the one portfolio it saves, read into the purchases a
//! Svechka portfolio records. Pure text in, preview out — nothing here reads the network or
//! touches the ledger; the import flow fetches the payload and the sheet shows the preview.
//!
//! An entry is one purchase: `invested` dollars bought at `buy_price` each, so its quantity is
//! `invested / buy_price`. Re-reading the same backup adds nothing: an entry whose asset, day,
//! price and quantity the portfolio already holds is left out, and the preview counts it.

use crate::i18n::{tr, tr_n};
use crate::model::portfolio::csv::{Mint, parse_iso8601};
use crate::model::portfolio::{
    PortfolioAsset, PortfolioCurrency, PortfolioSource, PortfolioTransaction,
    PortfolioTransactionType,
};
use serde::Deserialize;
use std::collections::HashMap;

/// The saved copy of one portfolio, as the cloud row's `payload` carries it.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct CloudPortfolio {
    #[serde(default)]
    pub version: u32,
    /// When the phone last saved it, epoch milliseconds.
    #[serde(default, rename = "savedAt")]
    pub saved_at: i64,
    #[serde(default)]
    pub assets: Vec<CloudAsset>,
}

/// One ticker in the backup: its purchases, and what the phone called it.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct CloudAsset {
    #[serde(default)]
    pub symbol: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub entries: Vec<CloudEntry>,
}

/// One purchase: an amount of money put in at a price.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct CloudEntry {
    /// The day it was made, `YYYY-MM-DD`.
    #[serde(default)]
    pub date: String,
    #[serde(default)]
    pub invested: f64,
    #[serde(default, rename = "buyPrice")]
    pub buy_price: f64,
    #[serde(default)]
    pub note: Option<String>,
}

/// The markets the backup's tickers import as, keyed by the upper-case ticker.
pub type Markets = HashMap<String, PortfolioAsset>;

/// The market's daily close per asset and day, keyed by the asset's key and the day's UTC
/// midnight. A day the history could not cover is simply absent: the import carries on without it.
pub type DailyCloses = HashMap<(String, i64), f64>;

/// An entry's date as the moment the purchase happened in the viewer's zone, epoch milliseconds.
pub type Timestamp = i64;

/// One whole day in milliseconds, the step of the daily closes and of an entry's own day.
pub const DAY_MS: i64 = 86_400_000;

/// Reads the row's `payload`. `Err` carries what the user should be told.
pub fn parse(payload: &str) -> Result<CloudPortfolio, String> {
    // A payload saved by the phone can carry a byte-order mark, which JSON itself does not allow.
    let text = payload.trim_start_matches('\u{feff}').trim();
    let cloud: CloudPortfolio = serde_json::from_str(text)
        .map_err(|_| tr!("This is not a cloud portfolio this app can read.").to_owned())?;
    if cloud.assets.is_empty() {
        return Err(tr!("The cloud portfolio holds no assets to import.").to_owned());
    }
    Ok(cloud)
}

impl CloudPortfolio {
    /// The distinct tickers in the backup, upper-cased and sorted.
    pub fn symbols(&self) -> Vec<String> {
        let mut symbols: Vec<String> = self
            .assets
            .iter()
            .map(|asset| ticker(&asset.symbol))
            .filter(|symbol| !symbol.is_empty())
            .collect();
        symbols.sort();
        symbols.dedup();
        symbols
    }

    /// Every entry in the backup.
    pub fn entry_count(&self) -> usize {
        self.assets.iter().map(|asset| asset.entries.len()).sum()
    }

    /// The first day a purchase was made under `symbol`, epoch milliseconds at UTC midnight: the
    /// day the history has to reach back to.
    pub fn first_day(&self, symbol: &str) -> Option<i64> {
        let wanted = ticker(symbol);
        self.assets
            .iter()
            .filter(|asset| ticker(&asset.symbol) == wanted)
            .flat_map(|asset| &asset.entries)
            .filter_map(|entry| day_of(&entry.date))
            .min()
    }
}

/// The key a ticker is matched by: its symbol upper-cased, as a portfolio stores tickers.
pub fn ticker(symbol: &str) -> String {
    symbol.trim().to_uppercase()
}

/// One asset's line in the preview.
#[derive(Clone, Debug, PartialEq)]
pub struct CloudAssetSummary {
    /// The ticker as the backup spells it.
    pub symbol: String,
    /// The name the phone gave it.
    pub title: String,
    /// The market its purchases import as; `None` when the app knows no market for the ticker.
    pub asset: Option<PortfolioAsset>,
    /// Entries in the backup.
    pub entries: usize,
    /// Purchases the import adds.
    pub transactions: usize,
    /// Dollars those purchases put in.
    pub invested: f64,
    pub first: Option<Timestamp>,
    pub last: Option<Timestamp>,
}

/// What a cloud import will add, and what it leaves out.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CloudPreview {
    pub transactions: Vec<PortfolioTransaction>,
    /// One line per asset in the backup, in its own order.
    pub assets: Vec<CloudAssetSummary>,
    pub errors: Vec<String>,
    pub warnings: Vec<String>,
    /// Entries in the backup.
    pub entries: usize,
    /// Entries left out, for any of the reasons in `warnings`.
    pub skipped: usize,
    /// How well the file's own prices agree with the market's, where history was found.
    pub market: MarketHistory,
}

/// What the history lookup could say about the purchases' prices.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MarketHistory {
    /// Purchases whose day had a market close.
    pub priced: usize,
    /// Purchases whose day had none: no history for that asset, or the request failed.
    pub unpriced: usize,
    /// The mean distance between the price paid and that day's close, as a fraction of the close
    /// (0.042 = 4.2%). `None` when no purchase got a close.
    pub average_deviation: Option<f64>,
}

impl CloudPreview {
    pub fn is_valid(&self) -> bool {
        self.errors.is_empty()
    }

    /// Dollars the purchases put in.
    pub fn invested(&self) -> f64 {
        self.assets.iter().map(|asset| asset.invested).sum()
    }

    /// The first and the last day a purchase lands on.
    pub fn period(&self) -> Option<(Timestamp, Timestamp)> {
        let first = self.assets.iter().filter_map(|asset| asset.first).min()?;
        let last = self.assets.iter().filter_map(|asset| asset.last).max()?;
        Some((first, last))
    }
}

/// A purchase as the repeat test reads it: the asset, the moment, the price and the quantity
/// together say that two entries are the same purchase.
struct Purchase {
    asset: String,
    timestamp: Timestamp,
    kind: PortfolioTransactionType,
    price: f64,
    quantity: f64,
}

/// Equal up to the float noise of a quantity computed as `invested / price`.
fn close(a: f64, b: f64) -> bool {
    (a - b).abs() <= 1e-9 * a.abs().max(b.abs()).max(1.0)
}

impl Purchase {
    fn of(transaction: &PortfolioTransaction) -> Self {
        Self {
            asset: transaction.asset.key.clone(),
            timestamp: transaction.timestamp,
            kind: transaction.kind,
            price: transaction.price.unwrap_or_default(),
            quantity: transaction.quantity,
        }
    }

    /// Whether `self` is the same purchase as `other`, whatever it is called.
    fn repeats(&self, other: &Self) -> bool {
        self.asset == other.asset
            && self.timestamp == other.timestamp
            && self.kind == other.kind
            && close(self.price, other.price)
            && close(self.quantity, other.quantity)
    }
}

/// "2025-11-24" as the day it names, epoch milliseconds at UTC midnight.
fn day_of(date: &str) -> Option<i64> {
    let date = date.trim();
    if date.is_empty() {
        return None;
    }
    let midnight = parse_iso8601(&format!("{date}T00:00:00Z"))?;
    Some(midnight.div_euclid(DAY_MS) * DAY_MS)
}

/// The entries that never reach the ledger, counted by what kept them out.
#[derive(Default)]
struct LeftOut {
    no_market: usize,
    no_amount: usize,
    no_date: usize,
    already_here: usize,
    tickers: Vec<String>,
}

impl LeftOut {
    fn total(&self) -> usize {
        self.no_market + self.no_amount + self.no_date + self.already_here
    }
}

/// Turns the backup into the purchases a portfolio records, given the market each ticker imports
/// as and the market's close on each day. Every entry that cannot be imported is left out and
/// counted, with the reason in a warning.
pub fn preview(
    cloud: &CloudPortfolio,
    portfolio_id: u64,
    markets: &Markets,
    closes: &DailyCloses,
    ledger: &[PortfolioTransaction],
    utc_offset_secs: i64,
    mint: &mut Mint,
) -> CloudPreview {
    let here: Vec<Purchase> = ledger
        .iter()
        .filter(|transaction| transaction.portfolio_id == portfolio_id)
        .map(Purchase::of)
        .collect();
    let mut purchases = here;
    let mut left_out = LeftOut::default();
    let mut deviations: Vec<f64> = Vec::new();
    let mut preview = CloudPreview {
        entries: cloud.entry_count(),
        ..CloudPreview::default()
    };

    for cloud_asset in &cloud.assets {
        let symbol = cloud_asset.symbol.trim().to_owned();
        let key = ticker(&symbol);
        let asset = markets.get(&key);
        if asset.is_none() && !key.is_empty() && !left_out.tickers.contains(&key) {
            left_out.tickers.push(key.clone());
        }
        let mut summary = CloudAssetSummary {
            symbol,
            title: cloud_asset.title.clone(),
            asset: asset.cloned(),
            entries: cloud_asset.entries.len(),
            transactions: 0,
            invested: 0.0,
            first: None,
            last: None,
        };
        for entry in &cloud_asset.entries {
            let Some(asset) = asset else {
                left_out.no_market += 1;
                continue;
            };
            let (amount, price) = (entry.invested, entry.buy_price);
            if !amount.is_finite() || !price.is_finite() || amount <= 0.0 || price <= 0.0 {
                left_out.no_amount += 1;
                continue;
            }
            let Some(day) = day_of(&entry.date) else {
                left_out.no_date += 1;
                continue;
            };
            // They bought it that day: the moment is that day's midnight where they are.
            let timestamp = day - utc_offset_secs * 1_000;
            let purchase = Purchase {
                asset: asset.key.clone(),
                timestamp,
                kind: PortfolioTransactionType::Buy,
                price,
                quantity: amount / price,
            };
            if purchases.iter().any(|known| known.repeats(&purchase)) {
                left_out.already_here += 1;
                continue;
            }
            let close = closes
                .get(&(asset.key.clone(), day))
                .copied()
                .filter(|close| close.is_finite() && *close > 0.0);
            match close {
                Some(close) => {
                    preview.market.priced += 1;
                    deviations.push((price - close).abs() / close);
                }
                None => preview.market.unpriced += 1,
            }
            preview.transactions.push(PortfolioTransaction {
                id: (mint.next_id)(),
                portfolio_id,
                asset: asset.clone(),
                kind: purchase.kind,
                quantity: purchase.quantity,
                price: Some(price),
                market_price_at: close,
                price_currency: PortfolioCurrency::Usd,
                fee: 0.0,
                fee_currency: PortfolioCurrency::Usd,
                timestamp,
                notes: entry.note.clone().unwrap_or_default(),
                source: PortfolioSource::Cloud,
                external_transaction_id: None,
                created_at: mint.now_ms,
                updated_at: mint.now_ms,
            });
            purchases.push(purchase);
            summary.transactions += 1;
            summary.invested += amount;
            summary.first = Some(
                summary
                    .first
                    .map_or(timestamp, |first| first.min(timestamp)),
            );
            summary.last = Some(summary.last.map_or(timestamp, |last| last.max(timestamp)));
        }
        preview.assets.push(summary);
    }

    preview.skipped = left_out.total();
    preview.market.average_deviation = average(&deviations);
    preview.warnings = warnings(&left_out);
    preview
}

/// The mean of `deviations`, or `None` when there are none.
fn average(deviations: &[f64]) -> Option<f64> {
    if deviations.is_empty() {
        return None;
    }
    Some(deviations.iter().sum::<f64>() / deviations.len() as f64)
}

/// What was left out, in the words the sheet shows.
fn warnings(left_out: &LeftOut) -> Vec<String> {
    let mut warnings = Vec::new();
    if left_out.already_here > 0 {
        warnings.push(tr_n!(
            left_out.already_here,
            "{count} entry is already in this portfolio",
            "{count} entries are already in this portfolio"
        ));
    }
    if left_out.no_amount > 0 {
        warnings.push(tr_n!(
            left_out.no_amount,
            "{count} entry has no amount or price and was left out",
            "{count} entries have no amount or price and were left out"
        ));
    }
    if left_out.no_date > 0 {
        warnings.push(tr_n!(
            left_out.no_date,
            "{count} entry has no date and was left out",
            "{count} entries have no date and were left out"
        ));
    }
    if left_out.no_market > 0 {
        warnings.push(tr_n!(
            left_out.no_market,
            "{count} entry for a ticker the app has no market for was left out: {tickers}",
            "{count} entries for tickers the app has no market for were left out: {tickers}",
            tickers = left_out.tickers.join(", ")
        ));
    }
    warnings
}

#[cfg(test)]
mod tests;
