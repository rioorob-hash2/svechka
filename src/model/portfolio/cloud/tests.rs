use super::*;
use crate::model::DataSource;
use std::collections::HashMap;

/// One real save of the phone's "Portфель": nine tickers and fifty-six purchases.
const BACKUP: &str = include_str!("data/portfolio-cloud-main.json");

fn backup() -> CloudPortfolio {
    parse(BACKUP).expect("the backup parses")
}

/// The markets the test apps knows: one Binance pair per ticker.
fn markets(symbols: &[&str]) -> Markets {
    symbols
        .iter()
        .map(|symbol| {
            (
                ticker(symbol),
                PortfolioAsset {
                    key: format!("Binance:{symbol}USDT"),
                    symbol: format!("{symbol}/USDT"),
                    name: format!("{symbol} coin"),
                    source: DataSource::Binance,
                    quote_currency: PortfolioCurrency::Usd,
                    metadata: HashMap::new(),
                },
            )
        })
        .collect()
}

fn every_market() -> Markets {
    markets(&[
        "BTC", "ETH", "TON", "OP", "SOL", "ARB", "LTC", "HYPE", "TWT",
    ])
}

/// A mint handing out ids 2, 3, 4… at a fixed moment.
fn run_with(
    cloud: &CloudPortfolio,
    markets: &Markets,
    closes: &DailyCloses,
    ledger: &[PortfolioTransaction],
) -> CloudPreview {
    let mut next = 1;
    let mut ids = move || {
        next += 1;
        next
    };
    preview(
        cloud,
        7,
        markets,
        closes,
        ledger,
        0,
        &mut Mint {
            now_ms: 1_000,
            next_id: &mut ids,
        },
    )
}

/// An import with no market history at all: the network was down, or no provider knew the market.
fn run(cloud: &CloudPortfolio, markets: &Markets, ledger: &[PortfolioTransaction]) -> CloudPreview {
    run_with(cloud, markets, &DailyCloses::new(), ledger)
}

fn summary<'a>(preview: &'a CloudPreview, symbol: &str) -> &'a CloudAssetSummary {
    preview
        .assets
        .iter()
        .find(|asset| asset.symbol == symbol)
        .unwrap_or_else(|| panic!("no {symbol} in the preview"))
}

#[test]
fn the_backup_reads_as_nine_assets_and_fifty_six_entries() {
    let cloud = backup();
    assert_eq!(cloud.version, 1);
    assert_eq!(cloud.saved_at, 1_795_243_750_449);
    assert_eq!(cloud.assets.len(), 9);
    assert_eq!(
        cloud.symbols(),
        [
            "ARB", "BTC", "ETH", "HYPE", "LTC", "OP", "SOL", "TON", "TWT"
        ]
    );
    assert_eq!(cloud.entry_count(), 56);
    let invested: f64 = cloud
        .assets
        .iter()
        .flat_map(|asset| &asset.entries)
        .map(|entry| entry.invested)
        .sum();
    assert!(
        (invested - 5_162.0).abs() < 1e-9,
        "every entry put in {invested}"
    );
}

#[test]
fn every_purchase_imports_as_a_buy_of_invested_over_price() {
    let cloud = backup();
    let preview = run(&cloud, &every_market(), &[]);
    assert!(preview.is_valid());
    assert_eq!(preview.entries, 56);
    assert_eq!(
        preview.transactions.len(),
        54,
        "two entries put nothing in (a withdrawal) and are left out"
    );
    assert_eq!(preview.skipped, 2);
    assert_eq!(preview.market.priced, 0, "nothing was asked for");
    assert_eq!(preview.market.unpriced, 54);
    assert_eq!(preview.market.average_deviation, None);
    let invested = preview.invested();
    assert!(
        (invested - 5_362.0).abs() < 1e-9,
        "the purchases put in {invested}"
    );
    let (first, last) = preview.period().expect("a period");
    assert_eq!(first, day_of("2022-02-01").unwrap());
    assert_eq!(last, day_of("2026-11-21").unwrap());
    assert_eq!(summary(&preview, "BTC").transactions, 16);
    assert_eq!(summary(&preview, "ETH").transactions, 6, "ETH-4 is a sale");
    assert_eq!(summary(&preview, "SOL").transactions, 3, "SOL-5 is a sale");
    assert_eq!(summary(&preview, "TWT").transactions, 1);
    assert_eq!(
        summary(&preview, "ETH").entries - summary(&preview, "ETH").transactions,
        1,
        "the sale is left out"
    );

    let btc = preview
        .transactions
        .iter()
        .find(|transaction| transaction.asset.display_ticker() == "BTC")
        .expect("a BTC purchase");
    assert_eq!(btc.portfolio_id, 7);
    assert_eq!(btc.kind, PortfolioTransactionType::Buy);
    assert_eq!(btc.price, Some(81_102.0));
    assert_eq!(btc.price_currency, PortfolioCurrency::Usd);
    assert_eq!(btc.fee, 0.0);
    assert_eq!(btc.source, PortfolioSource::Cloud);
    assert_eq!(btc.asset.key, "Binance:BTCUSDT");
    assert_eq!(btc.timestamp, day_of("2025-11-24").unwrap());
    assert_eq!(
        btc.market_price_at, None,
        "no history was asked for, so nothing is claimed"
    );
    assert!(
        (btc.quantity - 50.0 / 81_102.0).abs() < 1e-15,
        "{}",
        btc.quantity
    );
    assert!(
        preview
            .warnings
            .iter()
            .any(|warning| warning.contains("2 entries have no amount or price")),
        "{:?}",
        preview.warnings
    );
}

#[test]
fn the_same_backup_twice_adds_nothing() {
    let cloud = backup();
    let once = run(&cloud, &every_market(), &[]);
    let twice = run(&cloud, &every_market(), &once.transactions);
    assert!(twice.transactions.is_empty(), "nothing is bought twice");
    assert_eq!(twice.skipped, 56);
    assert_eq!(
        twice.warnings,
        [
            "54 entries are already in this portfolio".to_owned(),
            "2 entries have no amount or price and were left out".to_owned(),
        ]
    );
    assert_eq!(twice.invested(), 0.0);
    assert_eq!(summary(&twice, "BTC").transactions, 0);
    assert_eq!(summary(&twice, "BTC").entries, 16);
}

#[test]
fn another_portfolio_holding_the_same_purchases_does_not_block_the_import() {
    let cloud = backup();
    let mut elsewhere = run(&cloud, &every_market(), &[]).transactions;
    for transaction in &mut elsewhere {
        transaction.portfolio_id = 99;
    }
    let preview = run(&cloud, &every_market(), &elsewhere);
    assert_eq!(preview.transactions.len(), 54);
    assert!(
        preview
            .warnings
            .iter()
            .any(|warning| warning.contains("no amount or price"))
    );
}

#[test]
fn a_ticker_with_no_market_is_left_out_by_name() {
    let cloud = backup();
    let markets = markets(&["BTC", "ETH", "TON", "OP", "SOL", "ARB", "LTC", "HYPE"]);
    let preview = run(&cloud, &markets, &[]);
    assert_eq!(preview.transactions.len(), 53, "TWT has no market");
    assert_eq!(preview.skipped, 3);
    assert_eq!(summary(&preview, "TWT").transactions, 0);
    assert!(summary(&preview, "TWT").asset.is_none());
    assert!(
        preview
            .warnings
            .iter()
            .any(|warning| warning.contains("1 entry for a ticker") && warning.contains("TWT")),
        "{:?}",
        preview.warnings
    );
}

#[test]
fn an_entry_without_a_date_never_reaches_the_ledger() {
    let cloud = CloudPortfolio {
        assets: vec![CloudAsset {
            symbol: "btc".into(),
            title: "Bitcoin".into(),
            entries: vec![
                CloudEntry {
                    date: "".into(),
                    invested: 10.0,
                    buy_price: 2.0,
                    ..CloudEntry::default()
                },
                CloudEntry {
                    date: "not a date".into(),
                    invested: 10.0,
                    buy_price: 2.0,
                    ..CloudEntry::default()
                },
                CloudEntry {
                    date: "2026-01-31".into(),
                    invested: 10.0,
                    buy_price: 2.0,
                    note: Some("sold the bike".into()),
                    ..CloudEntry::default()
                },
            ],
        }],
        ..CloudPortfolio::default()
    };
    let preview = run(&cloud, &markets(&["BTC"]), &[]);
    assert_eq!(preview.transactions.len(), 1);
    let transaction = &preview.transactions[0];
    assert_eq!(transaction.quantity, 5.0);
    assert_eq!(transaction.notes, "sold the bike");
    assert_eq!(
        summary(&preview, "btc").asset.as_ref().unwrap().key,
        "Binance:BTCUSDT"
    );
    assert_eq!(
        preview.warnings,
        ["2 entries have no date and were left out".to_owned()]
    );
}

#[test]
fn a_purchase_takes_the_markets_close_for_its_own_day() {
    let cloud = backup();
    let markets = every_market();
    let btc = markets["BTC"].clone();
    let mut closes = DailyCloses::new();
    // Two of BTC's days: one paid exactly at the close, one paid twice the close.
    for (date, close) in [("2025-11-24", 81_102.0), ("2026-01-08", 49_220.0)] {
        closes.insert((btc.key.clone(), day_of(date).unwrap()), close);
    }
    let preview = run_with(&cloud, &markets, &closes, &[]);
    assert_eq!(preview.market.priced, 2);
    assert_eq!(preview.market.unpriced, 52);
    assert!(
        (preview.market.average_deviation.unwrap() - 0.5).abs() < 1e-9,
        "{:?}",
        preview.market.average_deviation
    );
    let close_on = |date: &str| {
        preview
            .transactions
            .iter()
            .find(|transaction| {
                transaction.asset.key == btc.key && transaction.timestamp == day_of(date).unwrap()
            })
            .and_then(|transaction| transaction.market_price_at)
    };
    assert_eq!(close_on("2025-11-24"), Some(81_102.0));
    assert_eq!(close_on("2026-01-08"), Some(49_220.0));
    assert_eq!(close_on("2026-05-28"), None, "a day the history missed");
}

#[test]
fn a_purchase_is_stamped_at_its_own_local_midnight() {
    let cloud = backup();
    let mut next = 1;
    let mut ids = move || {
        next += 1;
        next
    };
    let offset = 3 * 3_600;
    let preview = preview(
        &cloud,
        7,
        &every_market(),
        &DailyCloses::new(),
        &[],
        offset,
        &mut Mint {
            now_ms: 0,
            next_id: &mut ids,
        },
    );
    let btc = preview
        .transactions
        .iter()
        .find(|transaction| transaction.timestamp + offset * 1_000 == day_of("2025-11-24").unwrap())
        .expect("the 2025-11-24 purchase");
    assert_eq!(
        btc.timestamp,
        day_of("2025-11-24").unwrap() - offset * 1_000
    );
}

#[test]
fn a_payload_that_is_not_a_backup_says_so_instead_of_importing_nothing() {
    assert_eq!(
        parse("{}").unwrap_err(),
        "The cloud portfolio holds no assets to import."
    );
    assert_eq!(
        parse("<html>").unwrap_err(),
        "This is not a cloud portfolio this app can read."
    );
}

#[test]
fn a_byte_order_mark_is_not_part_of_the_backup() {
    assert_eq!(parse(&format!("\u{feff}{BACKUP}")).unwrap(), backup());
    assert_eq!(parse(&format!("\n  {BACKUP}\n")).unwrap(), backup());
}
