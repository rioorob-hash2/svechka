//! The account panel under the chart: what the account holds across every market, not only the one
//! the chart shows.
//!
//! The ticket answers "how do I get in"; this answers "what am I in". A person with three positions
//! open should not have to click through three charts to find the one that is losing, and the panel
//! is wide — the whole width of the chart — because a positions table needs five columns to read.
//!
//! It draws; it sends nothing. Its owner carries out what a row asks for.

use crate::format;
use crate::i18n::tr;
use crate::service::market::venue_account::{AccountSnapshot, CoinBalance, OpenOrder, Position};
use crate::ui::icons::Icon;
use crate::ui::paper::grid::{self as grid, Col, col};
use crate::ui::theme;
use crate::ui::{kit, theme as theme_tokens};
use eframe::egui;

/// Which table the panel shows.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Tab {
    #[default]
    Positions,
    Orders,
    Balances,
}

impl Tab {
    const ALL: [Self; 3] = [Self::Positions, Self::Orders, Self::Balances];

    fn title(self) -> &'static str {
        match self {
            Self::Positions => tr!("Positions"),
            Self::Orders => tr!("Orders"),
            Self::Balances => tr!("Balances"),
        }
    }
}

/// The panel between frames: which table, which row a person is looking at, and whether it is open.
#[derive(Clone, Debug, Default)]
pub struct State {
    pub open: bool,
    pub tab: Tab,
    /// The market whose row is picked out: the one the chart is showing, or the one pressed last.
    pub selected: Option<String>,
}

/// What the panel asks its owner to do.
#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    /// Show this market on the chart.
    Focus(String),
    /// Close this market's position at the market, reduce-only.
    Close(String),
    /// Call one order off.
    Cancel { symbol: String, order_id: String },
}

/// The panel, drawn from the account's last answer. `None` draws the empty state: an account that
/// has not been read has nothing to show, and a table of zeros would be a lie.
pub fn show(
    ui: &mut egui::Ui,
    state: &mut State,
    snapshot: Option<&AccountSnapshot>,
    focused: Option<&str>,
) -> Option<Action> {
    let mut action = None;
    header(ui, state, snapshot);
    ui.add_space(6.0);
    match snapshot {
        Some(snapshot) => {
            egui::ScrollArea::vertical()
                .auto_shrink([false, false])
                .show(ui, |ui| match state.tab {
                    Tab::Positions => action = positions(ui, state, snapshot, focused),
                    Tab::Orders => action = orders(ui, snapshot),
                    Tab::Balances => action = balances(ui, snapshot),
                });
        }
        None => empty(ui),
    }
    action
}

/// The tabs, and how much is behind each of them.
fn header(ui: &mut egui::Ui, state: &mut State, snapshot: Option<&AccountSnapshot>) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        for tab in Tab::ALL {
            let count = match (tab, snapshot) {
                (Tab::Positions, Some(snapshot)) => snapshot.open_positions().len(),
                (Tab::Orders, Some(snapshot)) => working(snapshot).len(),
                (Tab::Balances, Some(snapshot)) => snapshot.held_coins().len(),
                _ => 0,
            };
            let label = if count > 0 {
                format!("{} · {count}", tab.title())
            } else {
                tab.title().to_owned()
            };
            if kit::choice_button(ui, &label, state.tab == tab, true).clicked() {
                state.tab = tab;
            }
        }
    });
}

/// The positions: every market the account is in, the nearest to the eye first being the one the
/// chart shows.
fn positions(
    ui: &mut egui::Ui,
    state: &mut State,
    snapshot: &AccountSnapshot,
    focused: Option<&str>,
) -> Option<Action> {
    let mut rows: Vec<&Position> = snapshot.open_positions();
    if rows.is_empty() {
        empty_hint(ui, tr!("No open positions"), tr!("A position appears here once a trade fills."));
        return None;
    }
    // The chart's own market first: the row a person is looking for is usually the one in front.
    rows.sort_by_key(|position| {
        let here = focused.is_some_and(|symbol| symbol == position.symbol);
        (!here, position.symbol.clone())
    });
    let cols: [Col; 6] = [
        col(tr!("Market"), 104.0, 1.0, false),
        col(tr!("Side"), 62.0, 0.0, false),
        col(tr!("Size"), 72.0, 1.0, true),
        col(tr!("Mark"), 92.0, 1.0, true),
        col(tr!("PnL"), 92.0, 1.0, true),
        col(tr!("Action"), 96.0, 0.0, true),
    ];
    let mut action = None;
    let mut picked: Option<String> = None;
    grid::show(ui, "account-positions", &cols, rows.len(), |ui, row, column| {
        let position = rows[row];
        let here = focused.is_some_and(|symbol| symbol == position.symbol);
        let primary = if here {
            theme::text_primary()
        } else {
            theme_tokens::text_secondary()
        };
        match column {
            0 => {
                grid::text_cell(ui, &position.symbol, primary);
            }
            1 => grid::tag(
                ui,
                &position.side_label(),
                if position.side.is_long() {
                    theme::UP
                } else {
                    theme::DOWN
                },
            ),
            2 => grid::figure(ui, &amount(position.size.abs()), primary),
            3 => grid::figure(ui, &format::price(position.mark_price), theme_tokens::text_secondary()),
            4 => grid::figure_bold(
                ui,
                &amount(position.unrealised_pnl),
                if position.unrealised_pnl < 0.0 {
                    theme::DOWN
                } else {
                    theme::UP
                },
            ),
            _ => {
                if kit::push_button(ui, None, tr!("Close"), true)
                    .on_hover_text(tr!("Close this position at the market"))
                    .clicked()
                {
                    action = Some(Action::Close(position.symbol.clone()));
                }
            }
        }
    });
    if let Some(symbol) = picked {
        state.selected = Some(symbol.clone());
        action = Some(Action::Focus(symbol));
    }
    action
}

/// The working orders, with a cross on each: the same cross the ticket puts on its own.
fn orders(ui: &mut egui::Ui, snapshot: &AccountSnapshot) -> Option<Action> {
    let rows = working(snapshot);
    if rows.is_empty() {
        empty_hint(ui, tr!("No working orders"), tr!("An order appears here until it fills or is called off."));
        return None;
    }
    let cols: [Col; 5] = [
        col(tr!("Market"), 104.0, 1.0, false),
        col(tr!("Side"), 62.0, 0.0, false),
        col(tr!("Price"), 92.0, 1.0, true),
        col(tr!("Quantity"), 84.0, 1.0, true),
        col(tr!("Action"), 44.0, 0.0, true),
    ];
    let mut action = None;
    grid::show(ui, "account-orders", &cols, rows.len(), |ui, row, column| {
        let order = rows[row];
        let primary = theme::text_primary();
        match column {
            0 => grid::text_cell(ui, &order.symbol, primary),
            1 => grid::tag(
                ui,
                &side_word(order),
                if order.side == crate::service::market::venue_account::Side::Buy {
                    theme::UP
                } else {
                    theme::DOWN
                },
            ),
            2 => grid::figure(
                ui,
                &if order.price > 0.0 {
                    format::price(order.price)
                } else {
                    "·".to_owned()
                },
                primary,
            ),
            3 => grid::figure(ui, &amount(order.qty), theme_tokens::text_secondary()),
            _ => {
                if kit::push_button(ui, Some(Icon::Xmark), "", true)
                    .on_hover_text(tr!("Call this order off"))
                    .clicked()
                {
                    action = Some(Action::Cancel {
                        symbol: order.symbol.clone(),
                        order_id: order.order_id.clone(),
                    });
                }
            }
        }
    });
    action
}

/// What the account holds, one row per coin worth one.
fn balances(ui: &mut egui::Ui, snapshot: &AccountSnapshot) -> Option<Action> {
    let rows: Vec<&CoinBalance> = snapshot.held_coins();
    if rows.is_empty() {
        empty_hint(ui, tr!("No balances"), tr!("Assets held in this account appear here."));
        return None;
    }
    let cols: [Col; 4] = [
        col(tr!("Asset"), 100.0, 1.0, false),
        col(tr!("Available"), 130.0, 1.0, true),
        col(tr!("On hold"), 120.0, 1.0, true),
        col(tr!("Total"), 120.0, 1.0, true),
    ];
    grid::show(ui, "account-balances", &cols, rows.len(), |ui, row, column| {
        let coin = rows[row];
        let primary = theme::text_primary();
        match column {
            0 => grid::text_cell(ui, &coin.coin, primary),
            1 => grid::figure(ui, &number(coin.available()), primary),
            2 => grid::figure(ui, &number(coin.locked), theme_tokens::text_secondary()),
            _ => grid::figure_bold(ui, &number(coin.wallet_balance), primary),
        }
    });
    None
}

fn working(snapshot: &AccountSnapshot) -> Vec<&OpenOrder> {
    snapshot
        .orders
        .iter()
        .filter(|order| order.order_status == "New" || order.order_status == "PartiallyFilled")
        .collect()
}

fn side_word(order: &OpenOrder) -> String {
    if order.side == crate::service::market::venue_account::Side::Buy {
        tr!("Buy").to_owned()
    } else {
        tr!("Sell").to_owned()
    }
}

/// A size or a profit with the decimals it has and no zeros behind them: `0.005`, `-1.58`.
fn amount(value: f64) -> String {
    let text = format!("{value:.6}");
    let trimmed = text.trim_end_matches('0').trim_end_matches('.');
    if trimmed == "-0" || trimmed.is_empty() {
        "0".to_owned()
    } else {
        trimmed.to_owned()
    }
}

/// A coin's amount with the decimals it has: two for money, more for a size.
fn number(value: f64) -> String {
    if value == 0.0 {
        "0".to_owned()
    } else if value.abs() >= 1.0 {
        format!("{value:.2}")
    } else {
        amount(value)
    }
}

fn empty(ui: &mut egui::Ui) {
    empty_hint(
        ui,
        tr!("The account has not been read yet"),
        tr!("The positions, orders and balances appear here once the account answers."),
    );
}

fn empty_hint(ui: &mut egui::Ui, title: &str, hint: &str) {
    ui.add_space(18.0);
    ui.vertical_centered(|ui| {
        ui.label(kit::text(title, kit::size::BODY, kit::MEDIUM, theme_tokens::text_secondary()));
        ui.label(kit::text(hint, kit::size::CAPTION, kit::REGULAR, theme_tokens::text_tertiary()));
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::service::market::venue_account::{
        ApiKeyInfo, CoinBalance, OpenOrder, Side, Venue, WalletBalance,
    };

    fn snapshot() -> AccountSnapshot {
        let position = |symbol: &str, side: Side, size: f64, entry: f64, mark: f64, pnl: f64| {
            Position {
                symbol: symbol.to_owned(),
                side,
                size,
                avg_price: entry,
                mark_price: mark,
                unrealised_pnl: pnl,
                ..Position::default()
            }
        };
        let order = |symbol: &str, side: Side, price: f64, qty: f64, status: &str| OpenOrder {
            symbol: symbol.to_owned(),
            order_id: format!("{symbol}-{price}"),
            side,
            price,
            qty,
            order_status: status.to_owned(),
            ..OpenOrder::default()
        };
        AccountSnapshot {
            venue: Venue::Bybit,
            network: Default::default(),
            wallet: WalletBalance {
                total_equity: 1_179.69,
                total_wallet_balance: 1_179.69,
                total_available_balance: Some(1_150.0),
                coins: vec![
                    CoinBalance {
                        coin: "USDT".to_owned(),
                        wallet_balance: 1_179.69,
                        equity: 1_179.69,
                        usd_value: 1_179.69,
                        available_to_withdraw: None,
                        locked: 28.69,
                    },
                    CoinBalance {
                        coin: "BTC".to_owned(),
                        wallet_balance: 0.005,
                        equity: 0.005,
                        usd_value: 237.5,
                        available_to_withdraw: None,
                        locked: 0.005,
                    },
                ],
            },
            positions: vec![
                position("BTCUSDT", Side::Sell, -0.005, 47_480.68, 47_512.4, -1.58),
                position("ETHUSDT", Side::Buy, 0.25, 2_980.5, 2_991.2, 2.68),
                position("SOLUSDT", Side::Buy, 3.0, 141.2, 140.05, -3.45),
            ],
            orders: vec![
                order("BTCUSDT", Side::Sell, 48_396.6, 0.003, "New"),
                order("BTCUSDT", Side::Buy, 46_531.1, 0.001, "PartiallyFilled"),
                order("ETHUSDT", Side::Buy, 2_950.0, 0.2, "Filled"),
            ],
            api_key: ApiKeyInfo::default(),
            fetched_at_ms: 0,
        }
    }

    /// The panel as it will read: a table per tab, drawn against a mock account so the shape can be
    /// looked at without an exchange.
    #[test]
    fn gallery_of_the_account_panel() {
        use crate::ui::render_tests::{Screen, gallery_dir};
        use crate::ui::theme::AppTheme;
        if gallery_dir().is_none() {
            return;
        }
        let _restore = theme::RestoreDefaultTheme;
        let account = snapshot();
        for (suffix, app_theme) in [
            ("dark", AppTheme::Dark),
            ("light", AppTheme::Light),
            ("navy", AppTheme::Navy),
        ] {
            for (name, tab) in [
                ("positions", Tab::Positions),
                ("orders", Tab::Orders),
                ("balances", Tab::Balances),
            ] {
                let mut screen = Screen::new(egui::vec2(1_100.0, 260.0));
                theme::apply(&screen.ctx, app_theme);
                let mut state = State {
                    open: true,
                    tab,
                    selected: None,
                };
                let mut last = None;
                for frame in 0..2 {
                    let output = screen.run(Vec::new(), |ui| {
                        ui.painter()
                            .rect_filled(ui.max_rect(), 0.0, theme::background());
                        egui::Frame::new().inner_margin(10.0).show(ui, |ui| {
                            ui.set_min_width(1_060.0);
                            let _ = show(ui, &mut state, Some(&account), Some("BTCUSDT"));
                        });
                    });
                    if frame == 1 {
                        last = Some(output);
                    }
                }
                if let Some(output) = last {
                    screen.save(&format!("account-{name}-{suffix}"), output);
                }
            }
        }
    }
}