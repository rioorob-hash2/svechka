//! The order ticket's fields, and the numbers they stand for.
//!
//! The tile that draws the ticket sits in the view layer and owns no arithmetic: this file turns what
//! a person typed into the size, the price and the total it means, and builds the request the sheet
//! would send. It holds no `egui`, opens no socket and starts no thread, so every number a ticket
//! stands for can be tested without a screen or a key.
//!
//! A field is text, because that is what a person types; it becomes a number where it is read, and on
//! the way it is put on the market's own tick or lot step ([`TradingRules`]), so that the exchange
//! does not refuse an order over its last decimal.
//!
//! One rule decides the size: a slider that was moved is in charge, and the field holds what the
//! slider wrote; a slider at rest leaves the field in charge. The two are never read together.
//!
//! What the exchange insists on — a size above zero, a price on a limit order, the smallest order the
//! market takes, a key with the trading permission — is [`TradeRequest::validate`]'s business and the
//! exchange's, not this ticket's. A [`Refusal`] here means only that a field cannot be read at all.

use crate::i18n::tr;
use crate::service::market::bybit_trading::{Kind, TradeRequest};
use crate::service::market::instruments::TradingRules;
use crate::service::market::venue_account::Side;

/// What a ticket may spend: the account's free money, and the leverage that money is spent with.
///
/// The two are one value because neither is an answer alone: a size is a share of the money *at*
/// the market's leverage (the margin the exchange holds is the value divided by it), and the risk
/// a ticket warns about is a share of the money, not of what the leverage would allow.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Budget {
    /// What the account can put into a position, in USDT.
    pub available: f64,
    /// The market's leverage, at least 1×: the exchange's own number, or 1× when it has not said,
    /// because a ticket never invents a leverage the person has not set.
    pub leverage: f64,
}

impl Budget {
    pub fn new(available: f64, leverage: Option<f64>) -> Self {
        Self {
            available,
            leverage: leverage
                .filter(|value| value.is_finite() && *value >= 1.0)
                .unwrap_or(1.0),
        }
    }

    /// What an order may be worth at the leverage: the money, times it. Nothing to spend is nothing
    /// to multiply.
    pub fn capacity(&self) -> f64 {
        if self.available > 0.0 {
            self.available * self.leverage
        } else {
            0.0
        }
    }
}

/// What a person typed into the ticket, and the numbers it stands for.
#[derive(Clone, Debug, PartialEq)]
pub struct OrderForm {
    pub side: Side,
    pub kind: Kind,
    /// Typed; rounded to the tick when read.
    pub price: String,
    /// Typed, in the base coin; rounded to the lot step when read.
    pub qty: String,
    /// Where the slider's thumb stands, 0..=100. It is what the slider last picked, written into
    /// `qty` at the moment it was picked: it is never a second authority over the size.
    pub percent: f64,
    pub reduce_only: bool,
    /// The protection fields are only read when `protection` is on, which is how the toggle is drawn
    /// ("Take profit / stop loss").
    pub protection: bool,
    pub take_profit: String,
    pub stop_loss: String,
}

impl Default for OrderForm {
    /// The ticket a tile opens with: a buy at a limit, every field empty and the slider at rest.
    ///
    /// Written out rather than derived because [`Kind`] has no default of its own, and the choice is
    /// the ticket's: a limit order is the one with a price to type and a total to show before it is
    /// sent.
    fn default() -> Self {
        Self {
            side: Side::Buy,
            kind: Kind::Limit,
            price: String::new(),
            qty: String::new(),
            percent: 0.0,
            reduce_only: false,
            protection: false,
            take_profit: String::new(),
            stop_loss: String::new(),
        }
    }
}

impl OrderForm {
    /// The number in `price`, rounded to the tick; zero for a market order, which has none.
    pub fn price_value(&self, rules: &TradingRules) -> f64 {
        // Text that is not a number is no price to draw with either, and the field keeps showing what
        // was typed; reading it as a refusal is `request`'s job, not a drawing one.
        self.read_price(rules).unwrap_or(0.0)
    }

    /// The size is the field and only the field. A slider writes what it picked into that field
    /// (`set_size_from_percent`), so what the ticket shows is what it sends — a slider that kept its
    /// own number made a typed size invisible and the ticket refused an order it was showing.
    pub fn qty_value(&self, rules: &TradingRules) -> f64 {
        // A field that cannot be read is no size at all, which is what a ticket with an empty one
        // shows before the person types.
        self.read_qty(rules).unwrap_or(0.0)
    }

    /// The order's value in USDT: its size at the price it is measured at.
    pub fn order_value(
        &self,
        rules: &TradingRules,
        budget: Budget,
        reference_price: f64,
    ) -> Option<f64> {
        self.sizing(rules, budget, reference_price)
            .map(|sizing| sizing.size * sizing.entry)
    }

    /// What the staged stop would cost, in USDT: the size × the distance from the entry to the stop.
    /// A stop that is not part of the order — the toggle off, or the field empty — is no risk this
    /// ticket can show.
    pub fn risk_usdt(
        &self,
        rules: &TradingRules,
        budget: Budget,
        reference_price: f64,
    ) -> Option<f64> {
        self.distance(rules, budget, reference_price, &self.stop_loss)
    }

    /// What the staged take profit would pay, by the same measure.
    pub fn reward_usdt(
        &self,
        rules: &TradingRules,
        budget: Budget,
        reference_price: f64,
    ) -> Option<f64> {
        self.distance(rules, budget, reference_price, &self.take_profit)
    }

    /// The risk as a percentage of what the account can spend: `0.4` for 0.4 %.
    pub fn risk_share(
        &self,
        rules: &TradingRules,
        budget: Budget,
        reference_price: f64,
    ) -> Option<f64> {
        let risk = self.risk_usdt(rules, budget, reference_price)?;
        (budget.available > 0.0).then(|| risk / budget.available * 100.0)
    }

    /// The take profit counted in risks: `2.3` for the "1 : 2.3" a ticket shows. `None` without both
    /// levels, or with the stop on the entry, where there is no risk to count against.
    pub fn reward_ratio(
        &self,
        rules: &TradingRules,
        budget: Budget,
        reference_price: f64,
    ) -> Option<f64> {
        let risk = self.risk_usdt(rules, budget, reference_price)?;
        let reward = self.reward_usdt(rules, budget, reference_price)?;
        (risk > 0.0).then(|| reward / risk)
    }

    /// The size the ticket would send, and the price it is measured at: a limit reads its own price,
    /// a market order is measured at `reference_price`. `None` while the fields do not describe an
    /// order at all — no size, or nothing to price it by.
    fn sizing(&self, rules: &TradingRules, budget: Budget, reference_price: f64) -> Option<Sizing> {
        let typed = self.price_value(rules);
        let entry = if typed > 0.0 { typed } else { reference_price };
        if !(entry.is_finite() && entry > 0.0) {
            return None;
        }
        let size = self.qty_value(rules);
        (size > 0.0).then_some(Sizing { size, entry })
    }

    /// The money between the entry and a staged level: `None` while that level is not part of the
    /// order, is not a number, or sits on the entry itself.
    fn distance(
        &self,
        rules: &TradingRules,
        budget: Budget,
        reference_price: f64,
        level: &str,
    ) -> Option<f64> {
        if !self.protection {
            return None;
        }
        let sizing = self.sizing(rules, budget, reference_price)?;
        let Entry::Number(level) = read(level) else {
            return None;
        };
        let distance = (sizing.entry - rules.round_price(level)).abs();
        (distance > 0.0).then(|| sizing.size * distance)
    }

    /// Sets `qty` from the slider: percent of what the budget buys, at `price`, rounded down to the
    /// lot step (rounding up would ask for money that is not there).
    pub fn set_size_from_percent(&mut self, rules: &TradingRules, budget: Budget, price: f64) {
        let size = self.size_from_percent(rules, budget, price);
        // The shortest text that reads back as this very number: the field is read again by
        // `qty_value`, and the size the slider wrote has to be the size the ticket then reads.
        self.qty = format!("{size}");
    }

    /// The request the sheet would send, or the reason it cannot be built: a field that is not a
    /// number. Everything the exchange must accept (a quantity above zero, a price for a limit,
    /// post-only only on a limit, the minimum size) is checked by [`TradeRequest::validate`], and
    /// is NOT repeated here.
    /// `reference_price` is the price a *market* order's size is measured at: a limit reads its
    /// own, and a market has none but still needs one to turn a share of the wallet into coins.
    pub fn request(
        &self,
        rules: &TradingRules,
        budget: Budget,
        reference_price: f64,
        symbol: &str,
        client_id: &str,
    ) -> Result<TradeRequest, Refusal> {
        let price = self.read_price(rules)?;
        let sized_at = if price > 0.0 { price } else { reference_price };
        let qty = self.read_qty(rules)?;
        let (take_profit, stop_loss) = if self.protection {
            // A protection price sits on the same tick as the order's own: the exchange rounds
            // nothing for the sheet, so both are rounded here or both are refused.
            (
                protection_value(&self.take_profit, rules)?,
                protection_value(&self.stop_loss, rules)?,
            )
        } else {
            (0.0, 0.0)
        };
        Ok(TradeRequest {
            symbol: symbol.trim().to_owned(),
            side: self.side,
            kind: self.kind,
            qty,
            price,
            trigger_price: 0.0,
            take_profit,
            stop_loss,
            reduce_only: self.reduce_only,
            // The ticket has no post-only switch: an order sent from it is an ordinary one.
            post_only: false,
            client_id: client_id.trim().to_owned(),
        })
    }

    /// The order's price, or the refusal of a limit price that is not a number. Nothing typed is no
    /// price yet, and whether a limit may be sent without one is [`TradeRequest::validate`]'s rule.
    fn read_price(&self, rules: &TradingRules) -> Result<f64, Refusal> {
        match self.kind {
            // A market order is priced by the book, not by the ticket: the field is not read at all,
            // so whatever stands in it cannot refuse the order.
            Kind::Market => Ok(0.0),
            Kind::Limit => match read(&self.price) {
                Entry::Unset => Ok(0.0),
                Entry::Number(value) => Ok(rules.round_price(value)),
                Entry::Wrong => Err(Refusal::Price),
            },
        }
    }

    /// The order's size, or the refusal of a quantity that is not a number. Only a typed size can be
    /// unreadable: the one the slider wrote is a number by construction.
    fn read_qty(&self, rules: &TradingRules) -> Result<f64, Refusal> {
        match read(&self.qty) {
            Entry::Number(value) => Ok(rules.round_qty(value)),
            // Nothing typed is no size to send, and text that is not a number is no size either:
            // the field has to hold a quantity either way, so both are the one refusal.
            Entry::Unset | Entry::Wrong => Err(Refusal::Quantity),
        }
    }

    /// `percent` of what the budget buys at `price`, as a number of the base coin: the free money,
    /// times the market's leverage, divided by the price.
    fn size_from_percent(&self, rules: &TradingRules, budget: Budget, price: f64) -> f64 {
        let size = (budget.capacity() * self.percent / 100.0) / price;
        // A limit order whose price is not filled in yet divides the money by nothing, and a number
        // that is not one has no size either: zero is what the field shows, and the missing price is
        // the exchange's to refuse.
        if !size.is_finite() {
            return 0.0;
        }
        floor_to_step(size, rules)
    }
}

/// The share of the account above which a ticket's risk is worth a warning, in per cent.
pub const RISK_WARNING_SHARE: f64 = 2.0;

/// The size a ticket would send and the price every figure under it is measured at.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Sizing {
    size: f64,
    entry: f64,
}

/// Why the ticket cannot be read at all.
#[derive(Clone, Debug, PartialEq)]
pub enum Refusal {
    /// The quantity field is not a number (or is negative).
    Quantity,
    /// The price field is not a number, for a limit order.
    Price,
    /// A take profit or a stop that is not a number.
    Protection,
}

impl Refusal {
    /// The sentence the tile shows beside the field, in the language in use.
    pub fn text(&self) -> String {
        match self {
            Self::Quantity => tr!("The quantity is not a number.").to_owned(),
            Self::Price => tr!("The price is not a number.").to_owned(),
            Self::Protection => tr!("The take profit or the stop loss is not a number.").to_owned(),
        }
    }
}

// MARK: Reading a field

/// A field as the ticket reads it.
enum Entry {
    /// Nothing typed. A limit order with no price is a price the exchange's own rule refuses
    /// ([`TradeRequest::validate`]), while text in the field is a typo this module refuses: telling
    /// the two apart is what keeps the ticket from inventing a price.
    Unset,
    Number(f64),
    /// Text that is not a number: a space inside it, a letter, a minus.
    Wrong,
}

fn read(text: &str) -> Entry {
    let text = text.trim();
    if text.is_empty() {
        return Entry::Unset;
    }
    match number(text) {
        Some(value) => Entry::Number(value),
        None => Entry::Wrong,
    }
}

/// The number in `text`, or `None` when it is not one. What a person types is taken as typed: the
/// edges may carry spaces, a leading `+` is a plus, and a comma stands for the decimal point,
/// because that is the key a Russian keyboard has. A space *inside* the number is a typo rather than
/// a thousands separator: guessing which spaces were meant as grouping would accept `1 2` as 12.
fn number(text: &str) -> Option<f64> {
    // The one reader every field that takes a number uses: a comma is a decimal point for a size
    // (`0,003`) and grouping for a price (`46,000`), told apart by what each can only mean.
    crate::service::market::numbers::read(text)
}

/// A protection price off its field, on the tick, or the refusal of a field that is not a number.
/// Whether a protection price should exist at all, and above zero, is the exchange's rule.
fn protection_value(text: &str, rules: &TradingRules) -> Result<f64, Refusal> {
    match read(text) {
        Entry::Unset => Ok(0.0),
        Entry::Number(value) => Ok(rules.round_price(value)),
        Entry::Wrong => Err(Refusal::Protection),
    }
}

/// `value` written as the largest number of lot steps it covers: the slider rounds down, because a
/// size rounded up asks for more money than the account holds. [`TradingRules::round_qty`] then
/// writes the multiple the way it writes a typed size, with the step's own decimals.
fn floor_to_step(value: f64, rules: &TradingRules) -> f64 {
    let step = rules.qty_step;
    // A step nobody read is no step at all: the size stands as the money worked it out.
    if !(step.is_finite() && step > 0.0) {
        return value;
    }
    rules.round_qty((value / step).floor() * step)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::service::market::bybit_trading::TRADE_PERMISSION;
    use crate::service::market::venue_account::ApiKeyInfo;

    /// The rules of a contract with a tick of a tenth and a lot of a thousandth, as BTCUSDT has.
    fn rules() -> TradingRules {
        TradingRules {
            tick_size: 0.10,
            qty_step: 0.001,
            min_qty: 0.001,
            max_qty: 100.0,
        }
    }

    fn ticket() -> OrderForm {
        OrderForm {
            price: "60623,8".to_owned(),
            qty: "0.001".to_owned(),
            ..OrderForm::default()
        }
    }

    /// A key that may trade the contract markets, and nothing more.
    fn trading_key() -> ApiKeyInfo {
        ApiKeyInfo {
            permissions: vec![TRADE_PERMISSION.to_owned()],
            ..ApiKeyInfo::default()
        }
    }

    /// A thousand USDT and no leverage the exchange told us about: the money alone.
    fn money() -> Budget {
        Budget::new(1_000.0, None)
    }

    /// A thousand USDT at a market that stands at `leverage`.
    fn leveraged(leverage: f64) -> Budget {
        Budget::new(1_000.0, Some(leverage))
    }

    fn request(form: &OrderForm) -> Result<TradeRequest, Refusal> {
        form.request(&rules(), money(), 0.0, " BTCUSDT ", " svechka-1 ")
    }

    #[test]
    fn a_typed_size_rounds_to_the_lot_step() {
        let form = OrderForm {
            qty: "12.3456".to_owned(),
            ..ticket()
        };
        assert_eq!(form.qty_value(&rules()), 12.346);
        let form = OrderForm {
            qty: "12.3454".to_owned(),
            ..ticket()
        };
        assert_eq!(form.qty_value(&rules()), 12.345);
        // The request carries the rounded size, not the one that was typed.
        assert_eq!(request(&ticket()).expect("an order").qty, 0.001);
    }

    #[test]
    fn a_comma_is_the_decimal_point_and_the_edges_and_a_plus_are_read() {
        let form = OrderForm {
            qty: " 0,5 ".to_owned(),
            ..ticket()
        };
        assert_eq!(form.qty_value(&rules()), 0.5);
        let form = OrderForm {
            qty: "+0.25".to_owned(),
            ..ticket()
        };
        assert_eq!(form.qty_value(&rules()), 0.25);
        // A comma in the price too, put on the tick like any other.
        let form = OrderForm {
            price: " +60000,04 ".to_owned(),
            ..ticket()
        };
        assert_eq!(form.price_value(&rules()), 60_000.0);
    }

    #[test]
    fn a_space_groups_thousands_in_threes_and_is_a_typo_otherwise() {
        // The panel writes a price as `60 623.8`, so the same text typed back is a number.
        for typed in ["0,006", "0.25"] {
            let form = OrderForm {
                qty: typed.to_owned(),
                ..ticket()
            };
            assert!(request(&form).is_ok(), "{typed:?}");
        }
        // A group that is not three digits long is a typo, not a number.
        for typed in ["1 2", "soon", "-1"] {
            let form = OrderForm {
                qty: typed.to_owned(),
                ..ticket()
            };
            assert_eq!(request(&form), Err(Refusal::Quantity), "{typed:?}");
        }
        for typed in ["60 62.8", "soon", "-1"] {
            let form = OrderForm {
                price: typed.to_owned(),
                ..ticket()
            };
            assert_eq!(request(&form), Err(Refusal::Price), "{typed:?}");
        }
        // A price the panel writes itself reads back as the same price.
        let form = OrderForm {
            price: "60 623.8".to_owned(),
            ..ticket()
        };
        assert!(request(&form).is_ok(), "the panel's own spelling");
    }

    #[test]
    fn a_share_of_the_money_is_spent_at_the_market_s_leverage() {
        // A hundred per cent at 10× is the whole money times ten: 10 000 USDT, 0.1649… of a coin,
        // and the ticket floors that to a whole lot rather than ask for money that is not there.
        let mut form = ticket();
        form.percent = 100.0;
        form.set_size_from_percent(&rules(), leveraged(10.0), 60_623.8);
        assert_eq!(form.qty, "0.164");
        // Without a leverage the exchange has told us, a share is a share of the money itself: the
        // ticket never multiplies by a number nobody set.
        let mut plain = ticket();
        plain.percent = 100.0;
        plain.set_size_from_percent(&rules(), money(), 60_623.8);
        assert_eq!(plain.qty, "0.016");
        assert_eq!(money().leverage, 1.0);
        // A leverage of nonsense is the money alone as well.
        assert_eq!(Budget::new(1_000.0, Some(0.0)).leverage, 1.0);
        assert_eq!(Budget::new(1_000.0, Some(f64::NAN)).capacity(), 1_000.0);
    }

    #[test]
    fn the_risk_stays_a_share_of_the_account_however_much_the_leverage_buys() {
        // The same ticket at 10× holds ten times the size, so ten times the money is at risk: the
        // share the ticket warns about is of the account, never of what the margin allows.
        let mut form = OrderForm {
            percent: 100.0,
            protection: true,
            stop_loss: "60000".to_owned(),
            ..ticket()
        };
        // What the slider picked is the field's number from then on, and that number is the size
        // at every leverage: the margin needed changes, the money at risk does not.
        form.set_size_from_percent(&rules(), money(), 60_623.8);
        let share = form
            .risk_share(&rules(), leveraged(10.0), 0.0)
            .expect("a share");
        let plain = form.risk_share(&rules(), money(), 0.0).expect("a share");
        assert!((share - plain).abs() < 1e-9, "{share} against {plain}");
        // A thousand USDT account, a coin bought at 60 623.8 with a stop at 60 000: the risk is
        // about ten USDT, which is a shade over one per cent of the account.
        assert!((plain - 1.03).abs() < 0.05, "{plain}");
    }

    #[test]
    fn the_slider_writes_its_size_into_the_field_and_the_field_is_what_is_read() {
        let mut form = ticket();
        form.percent = 50.0;
        // Half of 1000 USDT at 60 623.8 is 0.00824… of a coin: eight lots, and not the ninth.
        form.set_size_from_percent(&rules(), money(), 60_623.8);
        assert_eq!(form.qty, "0.008");
        assert_eq!(form.qty_value(&rules()), 0.008);
        // A size typed after the slider moved is the size the ticket sends: where the thumb stands
        // is a memory of what it picked, not a second number the ticket works from.
        form.qty = "0.5".to_owned();
        assert_eq!(form.qty_value(&rules()), 0.5);
        // And the slider takes over again the moment it is moved.
        form.set_size_from_percent(&rules(), money(), 60_623.8);
        assert_eq!(form.qty_value(&rules()), 0.008);
    }

    #[test]
    fn the_total_is_the_size_times_the_price_and_none_without_one() {
        let total = ticket()
            .order_value(&rules(), money(), 0.0)
            .expect("a total");
        assert!((total - 60.6238).abs() < 1e-9, "{total}");
        // A limit whose price is not filled in has nothing to multiply.
        let unpriced = OrderForm {
            price: String::new(),
            ..ticket()
        };
        assert_eq!(unpriced.order_value(&rules(), money(), 0.0), None);
        // Neither has an order with no size.
        let empty = OrderForm {
            qty: String::new(),
            ..ticket()
        };
        assert_eq!(empty.order_value(&rules(), money(), 0.0), None);
    }

    #[test]
    fn a_market_order_is_measured_at_the_price_it_is_given() {
        // A market order has no price of its own: the chart's last price sizes it and gives it a
        // value, which is what a ticket shows before the press.
        let market = OrderForm {
            kind: Kind::Market,
            price: String::new(),
            qty: "0.002".to_owned(),
            ..ticket()
        };
        let value = market
            .order_value(&rules(), money(), 60_623.8)
            .expect("a value");
        assert!((value - 121.2476).abs() < 1e-9, "{value}");
        // Without one there is nothing to measure by, and a zero would read as a value of nothing.
        assert_eq!(market.order_value(&rules(), money(), 0.0), None);
    }

    #[test]
    fn the_stop_is_the_size_times_its_distance_from_the_entry() {
        let form = OrderForm {
            protection: true,
            stop_loss: "60000".to_owned(),
            take_profit: "62000".to_owned(),
            ..ticket()
        };
        // One thousandth of a coin, 623.8 USDT from 60 623.8 down to 60 000: 0.6238 USDT.
        let risk = form.risk_usdt(&rules(), money(), 0.0).expect("a risk");
        assert!((risk - 0.6238).abs() < 1e-9, "{risk}");
        // The take is the same measure the other way: 1 376.2 USDT of distance, 1.3762 USDT.
        let reward = form.reward_usdt(&rules(), money(), 0.0).expect("a reward");
        assert!((reward - 1.3762).abs() < 1e-9, "{reward}");
        // And the ratio between them, which is what a person reads as "1 : 2.2".
        let ratio = form.reward_ratio(&rules(), money(), 0.0).expect("a ratio");
        assert!((ratio - 2.2061).abs() < 1e-3, "{ratio}");
        // The risk is a share of what the account can spend: 0.06238 % of 1 000.
        let share = form.risk_share(&rules(), money(), 0.0).expect("a share");
        assert!((share - 0.06238).abs() < 1e-9, "{share}");
    }

    #[test]
    fn a_stop_is_a_risk_a_short_takes_too() {
        // A stop above the entry is the same money on a sell as one below it on a buy.
        let form = OrderForm {
            side: Side::Sell,
            protection: true,
            stop_loss: "61247.6".to_owned(),
            ..ticket()
        };
        let risk = form.risk_usdt(&rules(), money(), 0.0).expect("a risk");
        assert!((risk - 0.6238).abs() < 1e-9, "{risk}");
    }

    #[test]
    fn a_ticket_without_both_levels_has_no_risk_and_no_ratio() {
        let typed = OrderForm {
            protection: true,
            stop_loss: "60000".to_owned(),
            ..ticket()
        };
        assert!(typed.risk_usdt(&rules(), money(), 0.0).is_some());
        // The toggle off says the exchange is never told about the level: no risk to count.
        assert_eq!(
            OrderForm {
                protection: false,
                ..typed.clone()
            }
            .risk_usdt(&rules(), money(), 0.0),
            None
        );
        // A take on its own has no risk to be counted against.
        assert_eq!(typed.reward_ratio(&rules(), money(), 0.0), None);
        // A stop on the entry is no distance at all.
        assert_eq!(
            OrderForm {
                stop_loss: "60623.8".to_owned(),
                ..typed.clone()
            }
            .risk_usdt(&rules(), money(), 0.0),
            None
        );
        // And a field that is not a number is no level, as everywhere else on the ticket.
        assert_eq!(
            OrderForm {
                stop_loss: "soon".to_owned(),
                ..typed
            }
            .risk_usdt(&rules(), money(), 0.0),
            None
        );
    }

    #[test]
    fn a_market_order_ignores_the_price_field_and_carries_zero() {
        for typed in ["60000", "soon", ""] {
            let form = OrderForm {
                kind: Kind::Market,
                price: typed.to_owned(),
                ..ticket()
            };
            let order = request(&form).expect("an order");
            assert_eq!(order.price, 0.0, "{typed:?}");
            assert_eq!(order.kind, Kind::Market);
            assert_eq!(order.qty, 0.001, "the size is still the ticket's own");
        }
        assert_eq!(
            OrderForm {
                kind: Kind::Market,
                price: "60000".to_owned(),
                ..ticket()
            }
            .price_value(&rules()),
            0.0
        );
    }

    #[test]
    fn the_protection_fields_reach_the_request_only_when_the_toggle_is_on() {
        let off = OrderForm {
            take_profit: "62000".to_owned(),
            stop_loss: "58000".to_owned(),
            ..ticket()
        };
        let order = request(&off).expect("an order");
        assert_eq!(order.take_profit, 0.0);
        assert_eq!(order.stop_loss, 0.0);

        let on = OrderForm {
            protection: true,
            take_profit: "62000,5".to_owned(),
            stop_loss: " 58000 ".to_owned(),
            ..off
        };
        let order = request(&on).expect("an order");
        assert_eq!(order.take_profit, 62_000.5);
        assert_eq!(order.stop_loss, 58_000.0);

        // A protection field that is not a number refuses the whole ticket, and only while it is
        // read: the toggle off says the exchange is never told about it.
        let broken = OrderForm {
            stop_loss: "soon".to_owned(),
            ..on.clone()
        };
        assert_eq!(request(&broken), Err(Refusal::Protection));
        assert!(
            request(&OrderForm {
                protection: false,
                ..broken
            })
            .is_ok()
        );
    }

    #[test]
    fn a_limit_with_no_price_builds_the_request_and_leaves_the_refusal_to_validate() {
        let form = OrderForm {
            price: String::new(),
            ..ticket()
        };
        let order = request(&form).expect("a request to check, not a price to invent");
        assert_eq!(order.price, 0.0);
        assert_eq!(order.symbol, "BTCUSDT", "trimmed");
        assert_eq!(order.client_id, "svechka-1", "trimmed");
        let error = order
            .validate(&trading_key())
            .expect_err("a key that may trade, and an order with no price");
        assert!(error.to_string().contains("price"), "{error}");
    }

    #[test]
    fn an_empty_quantity_and_a_negative_one_are_the_one_refusal() {
        for typed in ["", "   ", "-1"] {
            let form = OrderForm {
                qty: typed.to_owned(),
                ..ticket()
            };
            assert_eq!(request(&form), Err(Refusal::Quantity), "{typed:?}");
        }
    }

    #[test]
    fn a_market_order_sends_the_size_in_the_field_and_needs_no_price_for_it() {
        // The slider turns money into a size at a price, and a market order's price is the book's:
        // a ticket that asked for 50% of the account here has no size to send, and the exchange's own
        // check is the one that says so.
        let form = OrderForm {
            kind: Kind::Market,
            percent: 50.0,
            ..ticket()
        };
        // The number in the field is the order: a share of the money cannot be turned into a
        // size without a price, and the person's own typed size needs none.
        let order = request(&form).expect("a request");
        assert_eq!(order.qty, 0.001);
        assert!(order.validate(&trading_key()).is_ok());
    }

    #[test]
    fn every_refusal_says_what_is_wrong() {
        let texts: Vec<String> = [Refusal::Quantity, Refusal::Price, Refusal::Protection]
            .iter()
            .map(Refusal::text)
            .collect();
        for text in &texts {
            assert!(text.contains("not a number"), "{text}");
        }
        assert_eq!(
            texts.iter().collect::<std::collections::HashSet<_>>().len(),
            3,
            "each refusal says which field it is about: {texts:?}"
        );
    }
}
