//! The cloud "Портфель" import: the one sheet it has. It shows what the phone's saved portfolio
//! will add — its assets, their purchases, the money they put in and the days they cover — and
//! imports them on one button. A pure view over a `CloudPreview`; the import flow does the reading
//! and the ledger write and reports a failure back through `CloudImportState::failed`.

use crate::i18n::{tr, tr_n};
use crate::model::portfolio::PortfolioCurrency;
use crate::model::portfolio::cloud::{CloudAssetSummary, CloudPreview};
use crate::model::portfolio::format::PortfolioValueFormatter;
use crate::ui::icons::Icon;
use crate::ui::kit::loading::LoadingIndicator;
use crate::ui::kit::matching;
use crate::ui::kit::sheet;
use crate::ui::kit::sheet_parts::{card_background, problem_card, status_dot};
use crate::ui::kit::time_text::date_at;
use crate::ui::portfolio::grid::{self, Col, Navigation, RowContext, TableSpec};
use crate::ui::portfolio::import_preview::warning_title;
use crate::ui::portfolio::table::paint_asset_icon;
use crate::ui::portfolio::transactions::{asset_icon_rect, asset_subtitle, paint_asset_lines};
use crate::ui::theme;
use crate::ui::{
    chart::picker_kit::{art, widgets},
    kit,
};
use eframe::egui::{self, Align2, Color32, Id, Rect, Sense, Ui, Vec2, pos2, vec2};

pub const SIZE: Vec2 = Vec2::new(720.0, 680.0);

#[derive(Default)]
pub struct CloudImportState {
    pub is_importing: bool,
    /// Why the ledger refused the import, shown in the sheet until it is closed.
    pub failure: Option<String>,
    selected: Option<usize>,
    navigation: Navigation,
}

impl CloudImportState {
    /// The host's answer to a failed `Import`: the sheet stays open with the reason.
    pub fn failed(&mut self, message: impl Into<String>) {
        self.is_importing = false;
        self.failure = Some(message.into());
    }
}

pub struct CloudImportInput<'a> {
    pub preview: &'a CloudPreview,
    pub utc_offset_secs: i64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CloudImportOutcome {
    Import,
    Cancel,
}

// MARK: Pure text

pub fn subtitle(preview: &CloudPreview) -> String {
    format!(
        "{} · {}",
        tr_n!(
            preview.transactions.len(),
            "{count} transaction",
            "{count} transactions"
        ),
        tr_n!(asset_count(preview), "{count} asset", "{count} assets")
    )
}

/// The assets that will hold purchases, not every ticker the backup lists.
pub fn asset_count(preview: &CloudPreview) -> usize {
    preview
        .assets
        .iter()
        .filter(|asset| asset.transactions > 0)
        .count()
}

pub fn can_import(preview: &CloudPreview, state: &CloudImportState) -> bool {
    preview.is_valid() && !preview.transactions.is_empty() && !state.is_importing
}

pub fn import_button_title(count: usize) -> String {
    tr_n!(
        count,
        "Import {count} Transaction",
        "Import {count} Transactions"
    )
}

pub fn skipped_note(count: usize) -> String {
    tr_n!(count, "{count} skipped", "{count} skipped")
}

/// "Feb 1, 2022 – Nov 21, 2026", the days the purchases cover.
pub fn period_text(preview: &CloudPreview, utc_offset_secs: i64) -> Option<String> {
    let (first, last) = preview.period()?;
    Some(tr!(
        "{first} – {last}",
        first = date_at(first, utc_offset_secs),
        last = date_at(last, utc_offset_secs)
    ))
}

/// The dollars the purchases put in.
pub fn invested_text(preview: &CloudPreview) -> String {
    PortfolioCurrency::Usd.format(preview.invested())
}

/// The mean distance between the file's prices and the market's, as the sheet writes a percentage.
pub fn deviation_text(preview: &CloudPreview) -> Option<String> {
    let deviation = preview.market.average_deviation?;
    Some(PortfolioValueFormatter::new(PortfolioCurrency::Usd, false).percent(deviation, 1))
}

/// Whether the file's prices are far enough from the market's to be worth a second look.
pub fn deviation_is_notable(preview: &CloudPreview) -> bool {
    preview
        .market
        .average_deviation
        .is_some_and(|deviation| deviation >= NOTABLE_DEVIATION)
}

/// A price this far from the market's own, on average, is worth the user's attention.
const NOTABLE_DEVIATION: f64 = 0.05;

/// What a row's second line says about its market.
pub fn market_subtitle(asset: &CloudAssetSummary) -> String {
    match &asset.asset {
        Some(market) => asset_subtitle(market),
        None => tr!("No market for this ticker").to_owned(),
    }
}

/// The dash a row shows where there is no figure.
fn dash() -> &'static str {
    "\u{2014}"
}

// MARK: View

const HEADER_PADDING: f32 = 24.0;
/// The footer's hairline, padding and 28 pt buttons.
const FOOTER_HEIGHT: f32 = 58.0;
const BAND_HEIGHT: f32 = 92.0;
const ROW_HEIGHT: f32 = 48.0;
/// The table keeps at least this tall, however many notices sit above it.
const TABLE_MIN_HEIGHT: f32 = 150.0;
/// The sheet that waits for the read: a header, one line and the footer.
const LOADING_WIDTH: f32 = 460.0;

/// The band's columns take these shares of its width: the period needs the most room, and the
/// figures never need more than a few digits.
const BAND_SHARES: [f32; 4] = [0.16, 0.14, 0.23, 0.47];

/// Asset, purchases, money in, days.
const COLUMNS: [Col; 4] = [
    Col::new(190.0, 260.0, false).unsortable(),
    Col::new(100.0, 110.0, false).unsortable(),
    Col::new(100.0, 110.0, true).unsortable(),
    Col::new(170.0, 200.0, false).unsortable(),
];

pub fn show(
    ctx: &egui::Context,
    state: &mut CloudImportState,
    input: &CloudImportInput,
) -> Option<CloudImportOutcome> {
    let mut outcome = None;
    let preview = input.preview;
    sheet::show(ctx, Id::new("portfolio-cloud-import"), SIZE.x, |ui| {
        ui.set_height(SIZE.y);
        let top = ui.cursor().top();
        ui.add_space(HEADER_PADDING);
        sheet::inset(ui, |ui| {
            widgets::header(
                ui,
                art::Scene::Portfolio,
                tr!("Import from Cloud \u{201c}Портфель\u{201d}"),
                &subtitle(preview),
            );
            ui.add_space(16.0);
            summary_band(ui, preview, input.utc_offset_secs);
            ui.add_space(10.0);
            history_line(ui, preview);
            ui.add_space(12.0);
            notices(ui, preview, state);
        });
        // `set_height` made the sheet's own rect SIZE.y tall, so measure from the cursor.
        let used = ui.cursor().top() - top;
        let height = (SIZE.y - used - FOOTER_HEIGHT - 16.0).max(TABLE_MIN_HEIGHT);
        sheet::inset(ui, |ui| {
            let (outer, _) =
                ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::hover());
            table(ui, outer, state, preview, input.utc_offset_secs);
        });
        ui.add_space(16.0);
        let importing = state.is_importing;
        sheet::footer_split(
            ui,
            |ui| status(ui, importing, preview),
            |ui| {
                let title = import_button_title(preview.transactions.len());
                if kit::footer_button(
                    ui,
                    &title,
                    kit::FooterButton::Primary,
                    can_import(preview, state),
                    170.0,
                )
                .clicked()
                {
                    state.is_importing = true;
                    state.failure = None;
                    outcome = Some(CloudImportOutcome::Import);
                }
                if kit::footer_button(
                    ui,
                    tr!("Cancel"),
                    kit::FooterButton::Secondary,
                    !state.is_importing,
                    0.0,
                )
                .clicked()
                {
                    outcome = Some(CloudImportOutcome::Cancel);
                }
            },
        );
    });
    if outcome.is_none()
        && !state.is_importing
        && ctx.input(|input| input.key_pressed(egui::Key::Escape))
    {
        outcome = Some(CloudImportOutcome::Cancel);
    }
    outcome
}

/// The sheet shown while the cloud row and its history are being read: reading a row and pricing
/// nine tickers takes a while, and a menu click that shows nothing looks broken. Returns whether
/// the user stopped waiting.
pub fn show_loading(ctx: &egui::Context) -> bool {
    let mut cancelled = false;
    sheet::show(
        ctx,
        Id::new("portfolio-cloud-import-loading"),
        LOADING_WIDTH,
        |ui| {
            ui.add_space(HEADER_PADDING);
            sheet::inset(ui, |ui| {
                widgets::header(
                    ui,
                    art::Scene::Portfolio,
                    tr!("Import from Cloud \u{201c}Портфель\u{201d}"),
                    tr!("Reading the cloud portfolio\u{2026}"),
                );
                ui.add_space(18.0);
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 10.0;
                    ui.add(LoadingIndicator::new().size(18.0));
                    ui.label(kit::text(
                        tr!("The saved copy and the market’s close on each purchase’s day."),
                        kit::size::BODY,
                        kit::REGULAR,
                        theme::text_secondary(),
                    ));
                });
                ui.add_space(18.0);
            });
            sheet::footer(ui, |ui| {
                if kit::footer_button(ui, tr!("Cancel"), kit::FooterButton::Secondary, true, 0.0)
                    .clicked()
                {
                    cancelled = true;
                }
            });
        },
    );
    if ctx.input(|input| input.key_pressed(egui::Key::Escape)) {
        cancelled = true;
    }
    cancelled
}

/// The four figures across the top: what comes in, how many assets take it, the money in, the days.
fn summary_band(ui: &mut Ui, preview: &CloudPreview, utc_offset_secs: i64) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), BAND_HEIGHT), Sense::hover());
    card_background(ui, rect, None);
    let inner = rect.shrink2(vec2(18.0, 14.0));
    let secondary = theme::text_secondary();
    let skipped = preview.skipped;
    let figures: [(&str, String, String); 4] = [
        (
            tr!("Transactions"),
            preview.transactions.len().to_string(),
            if skipped > 0 {
                skipped_note(skipped)
            } else {
                tr!("Every entry").to_owned()
            },
        ),
        (
            tr!("Assets"),
            asset_count(preview).to_string(),
            tr!("of {count} in the backup", count = preview.assets.len()),
        ),
        (
            tr!("Invested"),
            invested_text(preview),
            tr!("In USD").to_owned(),
        ),
        (
            tr!("Period"),
            period_text(preview, utc_offset_secs).unwrap_or_else(|| dash().to_owned()),
            String::new(),
        ),
    ];
    let mut left = inner.left();
    for (index, (caption, figure, note)) in figures.iter().enumerate() {
        let width = inner.width() * BAND_SHARES[index];
        if index > 0 {
            ui.painter().vline(
                left - 10.0,
                rect.top() + 16.0..=rect.bottom() - 16.0,
                egui::Stroke::new(1.0, theme::separator().gamma_multiply(0.7)),
            );
        }
        grid::put(
            ui,
            pos2(left, inner.top()),
            Align2::LEFT_TOP,
            caption,
            kit::size::CAPTION + 0.5,
            kit::REGULAR,
            secondary,
        );
        // Narrower than the space between two dividers, so a long date ends in an ellipsis
        // instead of running into the next figure.
        let figure = kit::galley(
            ui,
            figure,
            20.0,
            kit::SEMIBOLD,
            theme::text_primary(),
            width - 12.0,
        );
        ui.painter()
            .galley(pos2(left, inner.top() + 15.0), figure, Color32::PLACEHOLDER);
        if !note.is_empty() {
            let note = kit::galley(
                ui,
                note,
                kit::size::CAPTION + 0.5,
                kit::REGULAR,
                secondary,
                width - 12.0,
            );
            ui.painter().galley(
                pos2(left, inner.bottom() - 15.0),
                note,
                Color32::PLACEHOLDER,
            );
        }
        left += width;
    }
}

/// How many purchases have the market's own price for their day, and how far the file's prices sit
/// from it: the two figures that say whether the ledger's prices can be trusted.
fn history_line(ui: &mut Ui, preview: &CloudPreview) {
    let market = &preview.market;
    if market.priced == 0 && market.unpriced == 0 {
        return;
    }
    let secondary = theme::text_secondary();
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        if market.priced == 0 {
            status_dot(
                ui,
                theme::text_tertiary(),
                &tr_n!(
                    market.unpriced,
                    "{count} purchase has no market history",
                    "{count} purchases have no market history"
                ),
                kit::REGULAR,
                secondary,
            );
            return;
        }
        status_dot(
            ui,
            theme::UP,
            &tr_n!(
                market.priced,
                "{count} purchase has the market’s price for its day",
                "{count} purchases have the market’s price for their day"
            ),
            kit::MEDIUM,
            theme::text_primary(),
        );
        if market.unpriced > 0 {
            ui.label(kit::text(
                &tr_n!(
                    market.unpriced,
                    "{count} without history",
                    "{count} without history"
                ),
                kit::size::BODY,
                kit::REGULAR,
                secondary,
            ));
        }
        if let Some(percent) = deviation_text(preview) {
            let color = if deviation_is_notable(preview) {
                theme::REPLAY
            } else {
                secondary
            };
            ui.label(kit::text(
                &tr!(
                    "Average {percent} from the file’s prices",
                    percent = percent
                ),
                kit::size::BODY,
                kit::REGULAR,
                color,
            ));
        }
    });
}

fn notices(ui: &mut Ui, preview: &CloudPreview, state: &CloudImportState) {
    if !preview.errors.is_empty() {
        problem_card(
            ui,
            Icon::XmarkOctagonFill,
            theme::DOWN,
            &tr_n!(
                preview.errors.len(),
                "{count} problem requires attention",
                "{count} problems require attention"
            ),
            Some(tr!("Fix the source data and import again.")),
            &preview.errors,
            84.0,
        );
        ui.add_space(8.0);
    }
    if let Some(failure) = &state.failure {
        problem_card(
            ui,
            Icon::TriangleFill,
            theme::DOWN,
            tr!("Import failed"),
            Some(&tr!(
                "{message}\n\nNo transactions were imported.",
                message = failure
            )),
            &[],
            0.0,
        );
        ui.add_space(8.0);
    }
    if !preview.warnings.is_empty() {
        problem_card(
            ui,
            Icon::TriangleFill,
            theme::REPLAY,
            &warning_title(preview.warnings.len()),
            Some(tr!("Warnings don't block the import.")),
            &preview.warnings,
            64.0,
        );
        ui.add_space(8.0);
    }
}

/// One row per asset in the backup, as the Transactions table draws an asset.
fn table(
    ui: &mut Ui,
    outer: Rect,
    state: &mut CloudImportState,
    preview: &CloudPreview,
    utc_offset_secs: i64,
) {
    grid::paint_frame(ui, outer);
    let rows = &preview.assets;
    if rows.is_empty() {
        return;
    }
    let headers: Vec<String> = [
        tr!("Asset"),
        tr!("Transactions"),
        tr!("Invested"),
        tr!("Period"),
    ]
    .iter()
    .map(|title| (*title).to_owned())
    .collect();
    let formatter = PortfolioValueFormatter::new(PortfolioCurrency::Usd, false);
    let output = grid::show_table(
        ui,
        outer,
        &TableSpec {
            id: "portfolio-cloud-import",
            columns: &COLUMNS,
            headers: &headers,
            row_height: ROW_HEIGHT,
            count: rows.len(),
            sorted: None,
            selected: state.selected,
            has_footer: false,
        },
        &mut state.navigation,
        |ui, row| asset_row(ui, &rows[row.index], row, &formatter, utc_offset_secs),
    );
    if let Some(index) = output.row_clicked.or(output.moved_to) {
        state.selected = Some(index);
    }
}

fn asset_row(
    ui: &mut Ui,
    asset: &CloudAssetSummary,
    row: &RowContext,
    formatter: &PortfolioValueFormatter,
    utc_offset_secs: i64,
) {
    let cells = row.cells;
    let primary = theme::text_primary();
    let icon = asset_icon_rect(cells[0]);
    let ticker = match &asset.asset {
        Some(market) => {
            paint_asset_icon(ui, icon, market);
            market.display_ticker()
        }
        None => {
            matching::placeholder_icon(ui, icon, &asset.symbol);
            asset.symbol.to_uppercase()
        }
    };
    paint_asset_lines(ui, cells[0], &ticker, &market_subtitle(asset));
    grid::figure(
        ui,
        cells[1],
        &COLUMNS[1],
        &asset.transactions.to_string(),
        if asset.transactions > 0 {
            primary
        } else {
            theme::text_tertiary()
        },
    );
    grid::figure(
        ui,
        cells[2],
        &COLUMNS[2],
        &if asset.transactions > 0 {
            formatter.money(asset.invested)
        } else {
            dash().to_owned()
        },
        primary,
    );
    let period = match (asset.first, asset.last) {
        (Some(first), Some(last)) => tr!(
            "{first} – {last}",
            first = date_at(first, utc_offset_secs),
            last = date_at(last, utc_offset_secs)
        ),
        _ => dash().to_owned(),
    };
    grid::cell_text(
        ui,
        cells[3],
        &COLUMNS[3],
        &period,
        kit::size::CAPTION + 0.5,
        kit::REGULAR,
        if asset.transactions > 0 {
            theme::text_secondary()
        } else {
            theme::text_tertiary()
        },
    );
}

/// The footer's leading side: busy while importing, else what will be added and what stays out.
fn status(ui: &mut Ui, importing: bool, preview: &CloudPreview) {
    ui.spacing_mut().item_spacing.x = 6.0;
    if importing {
        ui.add(LoadingIndicator::new().size(14.0));
        ui.label(kit::text(
            tr!("Adding the transactions\u{2026}"),
            kit::size::BODY,
            kit::REGULAR,
            theme::text_secondary(),
        ));
        return;
    }
    let count = preview.transactions.len();
    status_dot(
        ui,
        if count > 0 {
            theme::UP
        } else {
            theme::text_tertiary()
        },
        &tr_n!(
            count,
            "{count} transaction to import",
            "{count} transactions to import"
        ),
        kit::MEDIUM,
        theme::text_primary(),
    );
    if preview.skipped > 0 {
        ui.add_space(10.0);
        status_dot(
            ui,
            theme::text_tertiary(),
            &skipped_note(preview.skipped),
            kit::REGULAR,
            theme::text_secondary(),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::DataSource;
    use crate::model::portfolio::PortfolioAsset;
    use crate::model::portfolio::cloud::CloudAssetSummary;
    use crate::model::portfolio::csv::parse_iso8601;
    use std::collections::HashMap;

    fn market(symbol: &str) -> PortfolioAsset {
        PortfolioAsset {
            key: format!("Binance:{symbol}USDT"),
            symbol: format!("{symbol}/USDT"),
            name: format!("{symbol} coin"),
            source: DataSource::Binance,
            quote_currency: PortfolioCurrency::Usd,
            metadata: HashMap::new(),
        }
    }

    fn day(date: &str) -> i64 {
        parse_iso8601(&format!("{date}T00:00:00Z")).unwrap()
    }

    fn purchase() -> crate::model::portfolio::PortfolioTransaction {
        crate::model::portfolio::PortfolioTransaction {
            id: 1,
            portfolio_id: 1,
            asset: market("BTC"),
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

    fn asset(
        symbol: &str,
        market: Option<PortfolioAsset>,
        transactions: usize,
        invested: f64,
        first: Option<i64>,
        last: Option<i64>,
    ) -> CloudAssetSummary {
        CloudAssetSummary {
            symbol: symbol.into(),
            title: format!("{symbol} coin"),
            asset: market,
            entries: transactions.max(1),
            transactions,
            invested,
            first,
            last,
        }
    }

    /// Two assets that import and one ticker the app has no market for.
    fn preview() -> CloudPreview {
        CloudPreview {
            transactions: Vec::new(),
            assets: vec![
                asset(
                    "BTC",
                    Some(market("BTC")),
                    2,
                    1_000.0,
                    Some(day("2024-01-02")),
                    Some(day("2024-01-02")),
                ),
                asset(
                    "ETH",
                    Some(market("ETH")),
                    1,
                    200.0,
                    Some(day("2025-03-04")),
                    Some(day("2025-03-04")),
                ),
                asset("XYZ", None, 0, 0.0, None, None),
            ],
            entries: 4,
            skipped: 1,
            ..CloudPreview::default()
        }
    }

    #[test]
    fn the_sheet_counts_what_it_will_add() {
        let preview = preview();
        assert_eq!(subtitle(&preview), "0 transactions · 2 assets");
        assert_eq!(asset_count(&preview), 2);
        assert_eq!(invested_text(&preview), "$1,200.00");
        assert_eq!(import_button_title(1), "Import 1 Transaction");
        assert_eq!(import_button_title(0), "Import 0 Transactions");
        assert_eq!(skipped_note(2), "2 skipped");
        assert_eq!(
            period_text(&preview, 0).unwrap(),
            "Jan 2, 2024 – Mar 4, 2025"
        );
        assert_eq!(
            market_subtitle(&preview.assets[2]),
            "No market for this ticker"
        );
        assert_eq!(market_subtitle(&preview.assets[0]), "BTC coin");
    }

    #[test]
    fn importing_needs_something_to_add_and_no_import_running() {
        let mut preview = preview();
        let state = CloudImportState::default();
        assert!(!can_import(&preview, &state), "no transactions yet");
        preview.transactions.push(purchase());
        assert!(can_import(&preview, &state));
        assert_eq!(subtitle(&preview), "1 transaction · 2 assets");
        let busy = CloudImportState {
            is_importing: true,
            ..CloudImportState::default()
        };
        assert!(!can_import(&preview, &busy), "one import at a time");
        assert!(!can_import(
            &CloudPreview::default(),
            &CloudImportState::default()
        ));
    }

    #[test]
    fn the_history_says_how_close_the_files_prices_are_to_the_market() {
        use crate::model::portfolio::cloud::MarketHistory;
        let mut preview = preview();
        assert_eq!(
            deviation_text(&preview),
            None,
            "no history, nothing claimed"
        );
        assert!(!deviation_is_notable(&preview));
        preview.market = MarketHistory {
            priced: 54,
            unpriced: 2,
            average_deviation: Some(0.0421),
        };
        assert_eq!(deviation_text(&preview).as_deref(), Some("4.2%"));
        assert!(!deviation_is_notable(&preview), "under five percent");
        preview.market.average_deviation = Some(0.0734);
        assert_eq!(deviation_text(&preview).as_deref(), Some("7.3%"));
        assert!(deviation_is_notable(&preview));
    }

    #[test]
    fn a_failure_reopens_the_sheet_with_the_reason() {
        let mut state = CloudImportState {
            is_importing: true,
            ..CloudImportState::default()
        };
        state.failed("Insufficient holdings");
        assert!(!state.is_importing);
        assert_eq!(state.failure.as_deref(), Some("Insufficient holdings"));
    }
}
