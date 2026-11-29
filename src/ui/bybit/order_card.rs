//! The order card at the foot of the account page: what to send, a check, and only then the send.
//!
//! Two steps, and the second one is the only thing in Svechka that moves money: the card asks the
//! exchange whether the key may place this order (the "check"), shows exactly what will be sent,
//! and sends it only from a second press. A testnet account says so on the button's own line, and a
//! mainnet one says that too: the person should never have to remember which network they are on.
//!
//! The market defaults to the first open position's symbol, so the common order (closing a position)
//! needs no typing; a market with no symbols of its own gets an empty field and a placeholder.

use crate::i18n::tr;
use crate::service::market::bybit_trading::{BybitTrader, Kind, OrderAck, TradeRequest};
use crate::service::market::venue_account::{Network, Side, Venue};
use crate::service::work_queue::{self, Pending};
use crate::ui::icons::Icon;
use crate::ui::kit;
use crate::ui::theme;
use eframe::egui;

/// What the card remembers between frames, and what is in flight.
pub(super) struct OrderCard {
    pub(super) symbol: String,
    side: Side,
    kind: Kind,
    qty: String,
    price: String,
    reduce_only: bool,
    post_only: bool,
    /// The check in flight, and whether the last one passed.
    checking: Option<Pending<Result<(), String>>>,
    checked: bool,
    /// The send in flight.
    sending: Option<Pending<Result<OrderAck, String>>>,
    /// The last answer, and whether it was a failure.
    message: Option<(String, bool)>,
}

impl Default for OrderCard {
    fn default() -> Self {
        Self {
            symbol: String::new(),
            side: Side::Buy,
            kind: Kind::Limit,
            qty: String::new(),
            price: String::new(),
            reduce_only: false,
            post_only: false,
            checking: None,
            checked: false,
            sending: None,
            message: None,
        }
    }
}

impl OrderCard {
    /// Fills the market from the account when the person has not typed one: the first open
    /// position's symbol, which is the order most people place from here.
    pub(super) fn suggest_symbol(&mut self, symbol: &str) {
        if self.symbol.trim().is_empty() {
            self.symbol = symbol.to_owned();
        }
    }

    /// The order the fields describe, when they describe one: no network, no side effects.
    pub(super) fn request(&self) -> Option<TradeRequest> {
        let qty = number(&self.qty)?;
        let price = number(&self.price).unwrap_or(0.0);
        Some(TradeRequest {
            symbol: self.symbol.trim().to_owned(),
            side: self.side,
            kind: self.kind,
            qty,
            price,
            trigger_price: 0.0,
            take_profit: 0.0,
            stop_loss: 0.0,
            reduce_only: self.reduce_only,
            post_only: self.post_only && self.kind == Kind::Limit,
            client_id: String::new(),
        })
    }

    /// Draws the card. Returns whether the account should be read again (an order was sent or
    /// cancelled, so positions and orders moved).
    pub(super) fn show(&mut self, ui: &mut egui::Ui, venue: Venue, network: Network) -> bool {
        let ctx = ui.ctx().clone();
        let mut refresh = false;
        self.poll();
        ui.add_space(12.0);
        kit::card_frame(false).show(ui, |ui| {
            ui.set_width(ui.available_width());
            self.header(ui, venue, network);
            if venue != Venue::Bybit {
                return;
            }
            ui.add_space(10.0);
            self.fields(ui);
            ui.add_space(10.0);
            refresh |= self.actions(ui, &ctx, network);
            self.answer(ui, network);
        });
        refresh
    }

    fn header(&self, ui: &mut egui::Ui, venue: Venue, network: Network) {
        ui.horizontal(|ui| {
            ui.label(kit::text(
                tr!("Order"),
                kit::size::HEADLINE,
                kit::BOLD,
                theme::text_primary(),
            ));
            ui.add_space(8.0);
            kit::status_badge(ui, network.label(), kit::Tone::Neutral);
        });
        ui.add_space(4.0);
        ui.label(kit::text(
            if venue == Venue::Bybit {
                tr!("A check first, then the send: nothing leaves this page in one press.")
            } else {
                tr!("Orders are sent to Bybit only for now.")
            },
            kit::size::CAPTION + 0.5,
            kit::REGULAR,
            theme::text_secondary(),
        ));
    }

    fn fields(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_top(|ui| {
            ui.vertical(|ui| {
                kit::field(
                    ui,
                    "order-symbol",
                    tr!("Market"),
                    Some(tr!("The exchange's own name, such as BTCUSDT.")),
                    "BTCUSDT",
                    &mut self.symbol,
                    false,
                );
                kit::field(
                    ui,
                    "order-qty",
                    tr!("Quantity"),
                    Some(tr!("In the market's base coin, for example 0.001 BTC.")),
                    "0.001",
                    &mut self.qty,
                    false,
                );
            });
            ui.add_space(12.0);
            ui.vertical(|ui| {
                kit::segmented(
                    ui,
                    egui::Id::new("order-side"),
                    &[(Side::Buy, tr!("Buy")), (Side::Sell, tr!("Sell"))],
                    &mut self.side,
                );
                ui.add_space(6.0);
                kit::segmented(
                    ui,
                    egui::Id::new("order-kind"),
                    &[(Kind::Limit, tr!("Limit")), (Kind::Market, tr!("Market"))],
                    &mut self.kind,
                );
            });
            ui.add_space(12.0);
            ui.vertical(|ui| {
                let mut price = self.price.clone();
                kit::field(
                    ui,
                    "order-price",
                    tr!("Price"),
                    Some(if self.kind == Kind::Limit {
                        tr!("The most a buy pays, or the least a sell takes.")
                    } else {
                        tr!("A market order has no price.")
                    }),
                    "60000",
                    &mut price,
                    false,
                );
                self.price = price;
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.checkbox(&mut self.reduce_only, tr!("Reduce only"));
                    if self.kind == Kind::Limit {
                        ui.checkbox(&mut self.post_only, tr!("Post only"));
                    }
                });
            });
        });
    }

    fn actions(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, network: Network) -> bool {
        let busy = self.checking.as_ref().is_some_and(Pending::is_pending)
            || self.sending.as_ref().is_some_and(Pending::is_pending);
        let ready = self.request();
        let mut refresh = false;
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 10.0;
            if busy {
                ui.label(kit::text(
                    tr!("Talking to Bybit…"),
                    kit::size::CALLOUT,
                    kit::REGULAR,
                    theme::text_secondary(),
                ));
                return;
            }
            if kit::sheet_button(ui, tr!("Check"), false, ready.is_some()).clicked()
                && let Some(request) = &ready
            {
                self.checked = false;
                self.message = None;
                let network = network;
                let request = request.clone();
                self.checking = Some(work_queue::start(Some(ctx), move || {
                    BybitTrader::from_saved(network)
                        .and_then(|trader| trader.check(&request))
                        .map_err(|error| error.to_string())
                }));
            }
            // The send carries a warning sign, and only appears once the check has passed.
            if self.checked
                && let Some(request) = &ready
            {
                if kit::destructive_sheet_button(ui, Icon::TriangleFill, tr!("Send the order"))
                    .clicked()
                {
                    self.checked = false;
                    self.message = None;
                    let network = network;
                    let request = request.clone();
                    self.sending = Some(work_queue::start(Some(ctx), move || {
                        BybitTrader::from_saved(network)
                            .and_then(|trader| trader.place(&request))
                            .map_err(|error| error.to_string())
                    }));
                    refresh = true;
                }
                ui.label(kit::text(
                    summary(request, network),
                    kit::size::CALLOUT,
                    kit::REGULAR,
                    theme::text_secondary(),
                ));
            }
        });
        refresh
    }

    fn answer(&mut self, ui: &mut egui::Ui, network: Network) {
        if let Some((text, error)) = &self.message {
            ui.add_space(6.0);
            ui.label(kit::text(
                text.clone(),
                kit::size::CALLOUT,
                kit::REGULAR,
                if *error {
                    theme::ORANGE
                } else {
                    theme::text_primary()
                },
            ));
        }
        if network == Network::Mainnet {
            ui.add_space(6.0);
            ui.label(kit::text(
                tr!("This is Bybit mainnet: the order spends real money."),
                kit::size::CAPTION,
                kit::REGULAR,
                theme::ORANGE,
            ));
        }
    }

    /// Ends what answered: the check, the send. Whether an order reached the exchange, so the
    /// account behind the card is read again.
    fn poll(&mut self) -> bool {
        let mut sent = false;
        if let Some(answer) = self.checking.as_mut().and_then(|pending| pending.poll()) {
            self.checking = None;
            match answer {
                Ok(()) => {
                    self.checked = true;
                    self.message = Some((tr!("The order checks out.").to_owned(), false));
                }
                Err(error) => {
                    self.checked = false;
                    self.message = Some((error, true));
                }
            }
        }
        if let Some(answer) = self.sending.as_mut().and_then(|pending| pending.poll()) {
            self.sending = None;
            self.message = Some(match answer {
                Ok(ack) => {
                    sent = true;
                    (tr!("Order sent: {id}", id = ack.order_id).to_owned(), false)
                }
                Err(error) => (
                    tr!("The order was not sent: {error}", error = error).to_owned(),
                    true,
                ),
            });
        }
        sent
    }
}

/// The line beside the Send button: exactly what the exchange will be told.
fn summary(request: &TradeRequest, network: Network) -> String {
    let amount = format!("{} {}", number_text(request.qty), request.symbol.trim());
    match request.kind {
        Kind::Limit => tr!(
            "{side} {amount} at {price} · limit · {network}",
            side = request.side.label(),
            amount = amount,
            price = number_text(request.price),
            network = network.label()
        ),
        Kind::Market => tr!(
            "{side} {amount} at the market · {network}",
            side = request.side.label(),
            amount = amount,
            network = network.label()
        ),
    }
}

/// A field's text as a number, `None` when it is not one (or is negative).
fn number(text: &str) -> Option<f64> {
    let value: f64 = text.trim().replace(',', ".").parse().ok()?;
    (value.is_finite() && value >= 0.0).then_some(value)
}

fn number_text(value: f64) -> String {
    let text = format!("{value}");
    if text.contains(['e', 'E']) {
        format!("{value:.8}")
    } else {
        text
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn card() -> OrderCard {
        OrderCard {
            symbol: " BTCUSDT ".to_owned(),
            side: Side::Sell,
            kind: Kind::Limit,
            qty: "0.001".to_owned(),
            price: "60 000".replace(' ', ""),
            reduce_only: true,
            ..OrderCard::default()
        }
    }

    #[test]
    fn the_card_builds_the_order_its_fields_describe() {
        let request = card().request().expect("an order");
        assert_eq!(request.symbol, "BTCUSDT", "trimmed");
        assert_eq!(request.side, Side::Sell);
        assert_eq!(request.kind, Kind::Limit);
        assert_eq!(request.qty, 0.001);
        assert_eq!(request.price, 60_000.0);
        assert!(request.reduce_only);
        assert!(!request.post_only);
    }

    #[test]
    fn a_market_order_carries_no_price_and_cannot_be_post_only() {
        let market = OrderCard {
            kind: Kind::Market,
            post_only: true,
            price: String::new(),
            ..card()
        };
        let request = market.request().expect("an order");
        assert_eq!(request.kind, Kind::Market);
        assert_eq!(request.price, 0.0);
        assert!(!request.post_only, "post-only is a limit order's flag");
    }

    #[test]
    fn a_field_that_is_not_a_number_is_no_order_at_all() {
        for broken in ["", "soon", "-1", "0.5 BTC"] {
            let card = OrderCard {
                qty: broken.to_owned(),
                ..card()
            };
            assert!(card.request().is_none(), "{broken:?} made an order");
        }
        // A comma is what a Russian keyboard puts in a decimal.
        let card = OrderCard {
            qty: "0,5".to_owned(),
            ..card()
        };
        assert_eq!(card.request().expect("an order").qty, 0.5);
    }

    #[test]
    fn the_summary_says_side_size_price_and_network() {
        let request = card().request().expect("an order");
        let line = summary(&request, Network::Testnet);
        assert!(line.contains("Sell"), "{line}");
        assert!(line.contains("BTCUSDT"), "{line}");
        assert!(line.contains("60000"), "{line}");
        assert!(line.contains("Testnet"), "{line}");
        let market = OrderCard {
            kind: Kind::Market,
            ..card()
        }
        .request()
        .expect("an order");
        let line = summary(&market, Network::Mainnet);
        assert!(line.contains("market"), "{line}");
        assert!(line.contains("Mainnet"), "{line}");
    }

    #[test]
    fn the_market_is_filled_once_and_a_typed_one_stays() {
        let mut card = OrderCard::default();
        card.suggest_symbol("ETHUSDT");
        assert_eq!(card.symbol, "ETHUSDT");
        card.suggest_symbol("BTCUSDT");
        assert_eq!(card.symbol, "ETHUSDT", "the person's own typing is kept");
    }
}
