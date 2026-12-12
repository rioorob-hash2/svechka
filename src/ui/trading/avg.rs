//! The averaging block under a position's take ladder: up to three plain limit orders that make the
//! position bigger, what the position becomes once the first of them fills, and when the adds still
//! standing are called off.
//!
//! This is the editor only: [`block`] draws the adds as they were typed and returns [`Action`] only
//! when the signed press under the confirmation is made. Placing the order, rebuilding the take
//! ladder at the new average and cancelling what stands are the panel owner's business, one action
//! each. The arithmetic is [`averaging`]'s and is never repeated here.

use crate::i18n::{join_list, tr, tr_n};
use crate::model::PriceFormat;
use crate::service::market::averaging::{self, AddOrder, Addition, CancelAt, MAX_ADDS, Refusal};
use crate::service::market::deal_plan::DealPlan;
use crate::service::market::instruments::TradingRules;
use crate::service::market::venue_account::Side;
use crate::ui::icons::Icon;
use crate::ui::kit;
use crate::ui::theme;
use crate::ui::trading::MIN_FIELD_WIDTH;
use eframe::egui;

/// The width of a row's price field: six digits and the decimals the tick asks for, as the ticket's
/// own price field is drawn.
const PRICE_FIELD_WIDTH: f32 = 104.0;

/// The width of a row's size field: a fraction of a coin, three or four places. Wider than that and
/// the price has no room beside it on the panel.
const SIZE_FIELD_WIDTH: f32 = 76.0;

/// The gap between the parts of a row, so the price, the size and the cross read as one line.
const GAP: f32 = 6.0;

/// One add as the panel keeps it between frames: text, because that is what a person types.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Row {
    pub price: String,
    pub qty: String,
}

impl Row {
    /// The row as the arithmetic reads it.
    fn add(&self) -> AddOrder {
        AddOrder {
            price: self.price.clone(),
            qty: self.qty.clone(),
        }
    }

    /// The numbers the press sends, as the arithmetic read them: a row the button acts on has both.
    fn numbers(&self) -> (f64, f64) {
        (
            read(&self.price).unwrap_or(0.0),
            read(&self.qty).unwrap_or(0.0),
        )
    }

    /// Whether anything was typed: an empty row is not an add, and its cross has nothing to clear.
    pub fn filled(&self) -> bool {
        !self.price.trim().is_empty() || !self.qty.trim().is_empty()
    }
}

/// A field's number, with the thousands separators this app prints taken out, so a price may be
/// pasted as it was read. `None` for text that is not a number: a row still being typed has no
/// price yet.
fn read(text: &str) -> Option<f64> {
    // One reader for every field: a comma is the decimal point a Russian keyboard has, and a
    // size typed as `0,003` is three thousandths — not three.
    crate::service::market::numbers::read(text)
}

/// The block as the panel keeps it between frames: the adds as typed, how many the plan has spent,
/// when the standing ones are called off, and the press that is one press away from sending.
#[derive(Clone, Debug, PartialEq)]
pub struct AvgState {
    pub rows: Vec<Row>,
    /// How many adds the position already carries: the exchange's count, not the block's own.
    pub used: usize,
    pub cancel_at: CancelAt,
    /// The row the confirmation shows, `0`-based: the first press has been made, and the signed
    /// press under the card is what places the order.
    pub confirming: Option<usize>,
    /// The adds standing on the exchange right now, for the line that says so.
    pub standing: usize,
}

impl Default for AvgState {
    fn default() -> Self {
        Self {
            rows: vec![Row::default(); MAX_ADDS],
            used: 0,
            cancel_at: CancelAt::Tp1,
            confirming: None,
            standing: 0,
        }
    }
}

impl AvgState {
    /// What the settings keep between launches: the cancellation the person chose and the adds
    /// typed so far.
    ///
    /// The rows are kept for the same reason the ticket's deal plan is: a ladder of adds is one
    /// plan a person works out away from the screen and types in over minutes, and the panel is
    /// closed and reopened around it. What the exchange knows is not kept — the count of adds
    /// already placed, the ones standing and the pressed confirmation are read from the position
    /// every frame, and no order is ever sent by a press made in a session that has ended.
    pub fn to_value(&self) -> serde_json::Value {
        serde_json::json!({
            "cancelAt": self.cancel_at.name(),
            "rows": self
                .rows
                .iter()
                .map(|row| serde_json::json!({ "price": row.price, "qty": row.qty }))
                .collect::<Vec<_>>(),
        })
    }

    /// A block read back from the settings. A row the record lost is an empty one, so the block
    /// always draws the three adds the plan allows.
    pub fn from_value(value: &serde_json::Value) -> Self {
        let mut rows: Vec<Row> = value
            .get("rows")
            .and_then(serde_json::Value::as_array)
            .map(|rows| {
                rows.iter()
                    .filter(|row| row.is_object())
                    .take(MAX_ADDS)
                    .map(|row| Row {
                        price: row
                            .get("price")
                            .and_then(serde_json::Value::as_str)
                            .unwrap_or_default()
                            .to_owned(),
                        qty: row
                            .get("qty")
                            .and_then(serde_json::Value::as_str)
                            .unwrap_or_default()
                            .to_owned(),
                    })
                    .collect()
            })
            .unwrap_or_default();
        rows.resize(MAX_ADDS, Row::default());
        Self {
            rows,
            cancel_at: CancelAt::parse(
                value
                    .get("cancelAt")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or_default(),
            ),
            ..Self::default()
        }
    }

    /// The row the press acts on: the first one anything was typed into. `None` while the block is
    /// still empty.
    pub fn first_filled(&self) -> Option<usize> {
        (0..self.rows.len()).find(|index| self.rows[*index].filled())
    }

    /// The first press: the row is shown in the confirmation and waits for the signed press under
    /// it. This press sends nothing.
    pub fn arm(&mut self, index: usize) {
        self.confirming = Some(index);
    }

    /// The row the confirmation shows, when it still shows one the block has. `None` once the card
    /// has been taken away.
    pub fn confirmed(&self) -> Option<usize> {
        self.confirming.filter(|index| *index < self.rows.len())
    }

    /// An edit under the confirmation withdraws it: what goes to the exchange is what the person
    /// was shown, never a number typed after it.
    pub fn edited(&mut self, before: &[Row]) {
        if self.rows.as_slice() != before {
            self.confirming = None;
        }
    }
}

/// What the block knows about the position it manages: the market's side and last price, the
/// position's own average, size and stop, and the plan whose takes the adds rebuild.
pub struct Input<'a> {
    pub side: Side,
    pub last: f64,
    pub entry: f64,
    pub size: f64,
    pub stop: f64,
    pub rules: TradingRules,
    pub format: PriceFormat,
    pub plan: &'a DealPlan,
    /// The panel may send an order: a key that may trade, and nothing on its way.
    pub enabled: bool,
    pub position_open: bool,
    /// The adds standing on the exchange right now, each with the id it can be called off by.
    pub standing: &'a [Standing],
}

/// One add standing on the exchange: what it would make the position, and how to name it when
/// calling it off.
#[derive(Clone, Debug, PartialEq)]
pub struct Standing {
    pub order_id: String,
    pub price: f64,
    pub qty: f64,
}

/// What the block asks its owner to do.
#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    /// Place one add as a plain limit on the position's own side, and call off whatever stands at
    /// `cancel_at`.
    Place {
        price: f64,
        qty: f64,
        cancel_at: CancelAt,
    },
    /// The person chose when the adds still standing are called off.
    CancelAt(CancelAt),
    /// Call off the adds standing on the exchange: one by its id, or all of them.
    Cancel { ids: Vec<String> },
}

/// What one add comes to once it fills: the position after it, the take ladder rebuilt at the new
/// average, or the reason the exchange would refuse it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Preview {
    pub refusal: Option<Refusal>,
    pub addition: Option<Addition>,
    /// The prices the takes move to, as [`averaging::ladder_prices`] gives them.
    pub takes: Vec<f64>,
}

impl Preview {
    /// Whether the add can be placed: both numbers read, the price on the position's own side, and
    /// the plan not yet spent.
    pub fn ready(&self) -> bool {
        self.refusal.is_none()
    }
}

/// One add's arithmetic: whether the market would take it, and what the position becomes when it
/// fills. Pure, and the same numbers the block draws and the press sends.
pub fn preview(input: &Input, used: usize, add: &AddOrder) -> Preview {
    if let Some(refusal) = averaging::refuse(input.side, input.last, input.size, used, add) {
        return Preview {
            refusal: Some(refusal),
            ..Preview::default()
        };
    }
    let addition = averaging::after_add(input.side, input.entry, input.size, input.stop, add);
    let takes = averaging::ladder_prices(input.plan, input.side, addition.entry, &input.rules);
    Preview {
        refusal: None,
        addition: Some(addition),
        takes,
    }
}

/// The averaging block. It draws the adds as they stand and returns an action only for a press a
/// person made on this frame: the first press shows what the first add makes of the position, and
/// the second — signed with the warning triangle, as everywhere else in the panel — places it.
pub fn block(ui: &mut egui::Ui, state: &mut AvgState, input: &Input) -> Option<Action> {
    // The plan allows three adds: a record that lost a row is filled in here, before anything is
    // drawn, so an added empty row is not read as an edit of the add above it.
    state.rows.resize(MAX_ADDS, Row::default());

    ui.add_space(8.0);
    headline(ui, state);

    // Every row's arithmetic, worked out before the fields borrow the rows they belong to.
    let previews: [Preview; MAX_ADDS] =
        std::array::from_fn(|index| preview(input, state.used, &state.rows[index].add()));

    // The adds as typed, and what a number typed under the confirmation would undo.
    let before = state.rows.clone();
    for index in 0..MAX_ADDS {
        row(ui, state, input, index, &previews[index]);
    }
    state.edited(&before);

    // The add the button acts on: the first one anything was typed into, once the market would
    // take it. Everything under the rows is said about this one add only.
    let first = state.first_filled().map(|index| (index, &previews[index]));
    let sendable = first.filter(|(_, shown)| shown.ready());
    let refusal = first
        .map(|(_, shown)| shown.refusal)
        .unwrap_or(Some(Refusal::Empty));
    let ready = input.enabled && input.position_open && sendable.is_some();
    let target = sendable.map(|(index, shown)| {
        let (price, qty) = state.rows[index].numbers();
        (index, price, qty, shown)
    });

    // What the first add makes of the position, in the words the confirmation repeats: the average,
    // the size, the risk the stop that stays where it is carries, and where the takes move to.
    if let Some((_, shown)) = sendable {
        preview_panel(ui, input, shown);
    }

    // The press. The first one only arms the button: a person who changed their mind has a card to
    // read, with the same numbers, before anything leaves the process.
    let mut action = None;
    ui.add_space(6.0);
    if !ready {
        state.confirming = None;
    }
    match target {
        Some((index, price, qty, shown)) if state.confirmed() == Some(index) => {
            let summary = preview_panel_lines(input, shown).join("\n");
            kit::notice_card(
                ui,
                Icon::InfoCircle,
                theme::text_secondary(),
                &summary,
                Some(tr!("Nothing has been sent yet.")),
                None,
            );
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                if kit::destructive_sheet_button(
                    ui,
                    Icon::Triangle,
                    tr!("Place the averaging order"),
                )
                .clicked()
                {
                    state.confirming = None;
                    action = Some(Action::Place {
                        price,
                        qty,
                        cancel_at: state.cancel_at,
                    });
                }
                if kit::sheet_button(ui, tr!("Cancel"), false, true).clicked() {
                    state.confirming = None;
                }
            });
        }
        _ => {
            let pressed = kit::large_prominent_button(
                ui,
                tr!("Add to the position"),
                ready,
                ui.available_width(),
            )
            .clicked();
            // The add is shown before it is sent: the first press arms, the press under the card
            // is the one that places the order.
            if let Some((index, ..)) = target
                && pressed
                && ready
            {
                state.arm(index);
            }
        }
    }
    if !input.enabled {
        hint(
            ui,
            tr!("Averaging needs a key that may trade, and no order on its way.").to_owned(),
        );
    } else if !input.position_open {
        hint(ui, Refusal::NoPosition.text());
    } else if let Some(reason) = refusal {
        hint(ui, reason.text());
    }

    // When the adds still standing are called off: the choice outlives the session, and the chosen
    // one is the prominent button, the way a ladder's rung is. The sentence is a line of its own so
    // the three choices keep one row on a narrow panel.
    ui.add_space(8.0);
    ui.label(kit::text(
        tr!("Call off the adds at"),
        kit::size::CAPTION + 0.5,
        kit::REGULAR,
        theme::text_secondary(),
    ));
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = GAP;
        for choice in [CancelAt::Tp1, CancelAt::Tp2, CancelAt::Never] {
            let selected = state.cancel_at == choice;
            if kit::choice_button(ui, cancel_label(choice), selected, true).clicked() {
                state.cancel_at = choice;
                action = Some(Action::CancelAt(choice));
            }
        }
    });

    // What already stands on the exchange, so the same add is not placed twice — and so it can be
    // called off, each by its own cross: an add left behind is money working at a price nobody
    // chose any more.
    if !input.standing.is_empty() {
        hint(
            ui,
            tr_n!(
                input.standing.len(),
                "{count} add stands on the exchange",
                "{count} adds stand on the exchange"
            ),
        );
        for add in input.standing {
            ui.horizontal(|ui| {
                let width = kit::push_button_width(ui, Some(Icon::Xmark), "");
                let label = kit::galley(
                    ui,
                    &format!(
                        "{} · {}",
                        crate::format::price(add.price),
                        crate::format::headline(add.qty, false)
                    ),
                    kit::size::CAPTION + 0.5,
                    kit::REGULAR,
                    theme::text_secondary(),
                    f32::INFINITY,
                );
                // The row ends where the panel does: the numbers are cut, the cross never is.
                ui.add_sized(
                    [ui.available_width() - width - ui.spacing().item_spacing.x, 20.0],
                    egui::Label::new(label).truncate(),
                );
                if kit::push_button(ui, Some(Icon::Xmark), "", input.enabled)
                    .on_hover_text(tr!("Call this add off"))
                    .clicked()
                {
                    action = Some(Action::Cancel {
                        ids: vec![add.order_id.clone()],
                    });
                }
            });
        }
        if input.standing.len() > 1
            && kit::push_button(ui, None, tr!("Call them all off"), input.enabled).clicked()
        {
            action = Some(Action::Cancel {
                ids: input.standing.iter().map(|add| add.order_id.clone()).collect(),
            });
        }
    }
    action
}

/// The block's own name, how many adds the plan has spent, and how many it has in all: one line, so
/// the block keeps the height of the fields under it.
fn headline(ui: &mut egui::Ui, state: &AvgState) {
    ui.horizontal(|ui| {
        ui.label(kit::text(
            tr!("Averaging"),
            kit::size::CALLOUT + 1.0,
            kit::SEMIBOLD,
            theme::text_primary(),
        ));
        ui.label(kit::text(
            tr!("{used} of {max}", used = state.used, max = MAX_ADDS),
            kit::size::CAPTION + 0.5,
            kit::REGULAR,
            theme::text_tertiary(),
        ));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.label(kit::text(
                tr!("up to {max}", max = MAX_ADDS),
                kit::size::CAPTION + 0.5,
                kit::REGULAR,
                theme::text_tertiary(),
            ));
        });
    });
}

/// One add's row: its price, its size, the cross that clears it, and — once both numbers make an
/// add the market would take — the average it leads to, said in passing at the row's own end.
fn row(ui: &mut egui::Ui, state: &mut AvgState, input: &Input, index: usize, shown: &Preview) {
    let average = shown.addition.as_ref().map(|addition| {
        tr!(
            "average {entry}",
            entry = input.format.format(addition.entry)
        )
    });
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = GAP;
        let close = kit::push_button_width(ui, Some(Icon::Xmark), "");
        // The average the row leads to is measured, not guessed: the fields take what it leaves, so
        // the row ends where the panel does whatever the numbers come to.
        let noticed = average
            .as_ref()
            .map(|text| {
                kit::galley(
                    ui,
                    text,
                    kit::size::CAPTION + 0.5,
                    kit::REGULAR,
                    theme::text_tertiary(),
                    f32::INFINITY,
                )
                .size()
                .x
            })
            .unwrap_or(0.0);
        let fields = (ui.available_width() - close - noticed - 3.0 * GAP).max(0.0);
        // The price takes the wider part of the row: six digits and the tick's decimals against a
        // fraction of a coin.
        let price_width = (fields * 0.58).clamp(MIN_FIELD_WIDTH, PRICE_FIELD_WIDTH);
        let size_width = (fields - price_width).clamp(MIN_FIELD_WIDTH, SIZE_FIELD_WIDTH);
        let row = &mut state.rows[index];
        kit::inline_field(
            ui,
            format!("average-price-{index}"),
            tr!("price"),
            &mut row.price,
            price_width,
        );
        kit::inline_field(
            ui,
            format!("average-size-{index}"),
            tr!("size"),
            &mut row.qty,
            size_width,
        );
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = GAP;
            let filled = row.filled();
            if kit::push_button(ui, Some(Icon::Xmark), "", filled)
                .on_hover_text(tr!("Clear this add"))
                .clicked()
            {
                row.price.clear();
                row.qty.clear();
            }
            if let Some(average) = average {
                ui.label(kit::text(
                    average,
                    kit::size::CAPTION + 0.5,
                    kit::REGULAR,
                    theme::text_tertiary(),
                ));
            }
        });
    });
}

/// The numbers the first add makes, as sentences: the position after it and where the takes move
/// to. A plan without a rung rebuilds no ladder, so the takes' sentence is left out rather than
/// said with nothing in it.
fn preview_panel_lines(input: &Input, shown: &Preview) -> Vec<String> {
    let Some(addition) = &shown.addition else {
        return Vec::new();
    };
    let mut lines = vec![tr!(
        "After this add: average {entry}, size {size}, risk to the stop {risk} USDT.",
        entry = input.format.format(addition.entry),
        size = addition.size,
        risk = format!("{:.2}", addition.risk)
    )];
    if !shown.takes.is_empty() {
        let prices: Vec<String> = shown
            .takes
            .iter()
            .map(|price| input.format.format(*price))
            .collect();
        lines.push(tr!(
            "The takes move to {prices}.",
            prices = join_list(&prices)
        ));
    }
    lines
}

/// What the first add makes of the position, on the panel itself so it is read before the press
/// rather than after it.
fn preview_panel(ui: &mut egui::Ui, input: &Input, shown: &Preview) {
    let lines = preview_panel_lines(input, shown);
    if lines.is_empty() {
        return;
    }
    ui.add_space(6.0);
    kit::card_frame(false).show(ui, |ui| {
        ui.set_width(ui.available_width());
        for (number, line) in lines.into_iter().enumerate() {
            ui.label(kit::text(
                line,
                kit::size::CAPTION + 0.5,
                kit::REGULAR,
                if number == 0 {
                    theme::text_secondary()
                } else {
                    theme::text_tertiary()
                },
            ));
        }
    });
}

/// The cancellation's own word, as the sheet button that chooses it says it.
fn cancel_label(at: CancelAt) -> &'static str {
    match at {
        CancelAt::Tp1 => tr!("TP1"),
        CancelAt::Tp2 => tr!("TP2"),
        CancelAt::Never => tr!("never"),
    }
}

fn hint(ui: &mut egui::Ui, text: String) {
    ui.label(kit::text(
        text,
        kit::size::CAPTION + 0.5,
        kit::REGULAR,
        theme::text_tertiary(),
    ));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::service::market::deal_plan::{Rung, Trail};

    /// The market the block is drawn on: a tenth of a dollar on a BTC/USDT perpetual.
    fn rules() -> TradingRules {
        TradingRules {
            tick_size: 0.1,
            qty_step: 0.001,
            min_qty: 0.001,
            max_qty: 100.0,
        }
    }

    /// A deal plan with its stop three percent below the entry and takes at two, five and fifteen.
    fn plan() -> DealPlan {
        DealPlan {
            stop_percent: 3.0,
            breakeven: Some(1),
            rungs: vec![
                Rung {
                    target_percent: 2.0,
                    share_percent: 34.0,
                },
                Rung {
                    target_percent: 5.0,
                    share_percent: 33.0,
                },
                Rung {
                    target_percent: 15.0,
                    share_percent: 33.0,
                },
            ],
            trail: None::<Trail>,
        }
    }

    /// A long of 0.006 at 47 363 with the stop at 45 942, and the market at 47 000.
    fn input(plan: &DealPlan) -> Input<'_> {
        Input {
            side: Side::Buy,
            last: 47_000.0,
            entry: 47_363.0,
            size: 0.006,
            stop: 45_942.0,
            rules: rules(),
            format: PriceFormat::AUTO,
            plan,
            enabled: true,
            position_open: true,
            standing: &[],
        }
    }

    fn add(price: &str, qty: &str) -> AddOrder {
        AddOrder {
            price: price.to_owned(),
            qty: qty.to_owned(),
        }
    }

    /// An add is a price and a size, the price on the side the position can be made bigger at: a
    /// half-typed row and a price the market has already passed are refused in the arithmetic's own
    /// words, so the panel can say why without inventing a reason of its own.
    #[test]
    fn an_add_is_refused_with_nothing_typed_or_with_a_price_the_market_has_passed() {
        let plan = plan();
        let input = input(&plan);
        assert_eq!(
            preview(&input, 0, &add("", "0.006")).refusal,
            Some(Refusal::Empty)
        );
        assert_eq!(
            preview(&input, 0, &add("46 000", "")).refusal,
            Some(Refusal::Empty)
        );
        // A long is added to below the market: 47 100 is a price it has already passed.
        assert_eq!(
            preview(&input, 0, &add("47 100", "0.006")).refusal,
            Some(Refusal::WrongSide)
        );
        assert_eq!(preview(&input, 0, &add("46 000", "0.006")).refusal, None);
        // A plan that has spent its adds takes no more, whatever is typed into the row.
        assert_eq!(
            preview(&input, MAX_ADDS, &add("46 000", "0.006")).refusal,
            Some(Refusal::TooMany)
        );
        // A short is added to above the market, so a price below it is the one that is refused.
        let short = Input {
            side: Side::Sell,
            entry: 47_300.0,
            stop: 48_700.0,
            ..input
        };
        assert_eq!(
            preview(&short, 0, &add("46 900", "0.006")).refusal,
            Some(Refusal::WrongSide)
        );
        assert_eq!(preview(&short, 0, &add("47 400", "0.006")).refusal, None);
    }

    /// The preview of 0.006 @ 46 000 on the long: the mean of the two entries, the size the
    /// position grows to, what the stop that stays where it is costs at that size, and the plan's
    /// own ladder at the new average — no price of the panel's own making.
    #[test]
    fn the_preview_says_what_the_position_becomes_after_the_first_add() {
        let plan = plan();
        let input = input(&plan);
        let shown = preview(&input, 0, &add("46 000", "0.006"));
        assert_eq!(shown.refusal, None);
        let addition = shown.addition.clone().expect("the position after the add");
        assert!((addition.entry - 46_681.5).abs() < 1e-9, "{addition:?}");
        assert!((addition.size - 0.012).abs() < 1e-12, "{addition:?}");
        assert!((addition.risk - 8.874).abs() < 1e-9, "{addition:?}");
        assert_eq!(
            shown.takes,
            averaging::ladder_prices(&plan, Side::Buy, addition.entry, &input.rules)
        );
        assert_eq!(shown.takes, vec![47_615.1, 49_015.6, 53_683.7]);
        // The sentences are the panel's and the confirmation's: the average they name is the one
        // the arithmetic gave, in the words of the language in use.
        let lines = preview_panel_lines(&input, &shown);
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert!(
            lines[0].contains(&input.format.format(addition.entry)),
            "{lines:?}"
        );
    }

    /// A block opens on three empty adds, the adds called off at the first take, and nothing armed:
    /// the count the exchange has and the ones standing come from the position, not from a default.
    #[test]
    fn the_block_opens_on_three_empty_adds() {
        let state = AvgState::default();
        assert_eq!(state.rows.len(), MAX_ADDS);
        assert!(state.rows.iter().all(|row| !row.filled()));
        assert_eq!(state.cancel_at, CancelAt::Tp1);
        assert_eq!(state.used, 0);
        assert_eq!(state.standing, 0);
        assert_eq!(state.confirmed(), None);
        assert_eq!(state.first_filled(), None);
    }

    /// The first press arms the card, and a number typed under it takes the card away: what would
    /// be sent is what the person was shown.
    #[test]
    fn the_first_press_shows_the_add_and_an_edit_withdraws_it() {
        let mut state = AvgState::default();
        state.rows[0].price = "46 000".to_owned();
        state.rows[0].qty = "0.006".to_owned();
        assert_eq!(state.first_filled(), Some(0));
        let before = state.rows.clone();
        state.arm(0);
        assert_eq!(state.confirmed(), Some(0));
        // A frame that changed nothing keeps the card on show.
        state.edited(&before);
        assert_eq!(state.confirmed(), Some(0));
        // A size typed under the confirmation is a different order: the card goes.
        state.rows[0].qty = "0.007".to_owned();
        state.edited(&before);
        assert_eq!(state.confirmed(), None);
    }

    /// The cancellation is a setting and outlives the session; the adds typed into the rows are
    /// kept with it, and what the exchange knows is read again every frame.
    #[test]
    fn the_cancel_choice_and_the_typed_adds_are_saved_and_read_back() {
        let mut state = AvgState::default();
        state.cancel_at = CancelAt::Never;
        state.rows[1].price = "46 000".to_owned();
        state.rows[1].qty = "0.006".to_owned();
        let value = state.to_value();
        let read = AvgState::from_value(&value);
        assert_eq!(read.cancel_at, CancelAt::Never);
        assert_eq!(read.rows, state.rows);
        // A press is this session's, never the record's.
        assert_eq!(read.confirmed(), None);
    }

    /// A record from another build, or one made nonsense of: the block opens on its three empty
    /// adds and the adds called off at the first take, not on an editor with no rows.
    #[test]
    fn a_saved_record_that_cannot_be_read_is_three_empty_adds() {
        for broken in [
            serde_json::json!({}),
            serde_json::json!({ "rows": [] }),
            serde_json::json!({ "rows": "no" }),
            serde_json::json!({ "rows": [{}, 3], "cancelAt": 5 }),
        ] {
            let state = AvgState::from_value(&broken);
            assert_eq!(state.rows.len(), MAX_ADDS, "{broken}");
            assert!(state.rows.iter().all(|row| !row.filled()), "{broken}");
            assert_eq!(state.cancel_at, CancelAt::Tp1, "{broken}");
        }
    }

    /// Drawn as a person sees it and left alone: no press, so nothing is sent, and no card is shown
    /// before one.
    #[test]
    fn the_block_sends_nothing_without_its_second_press() {
        use crate::ui::render_tests::Screen;

        let mut screen = Screen::new(egui::vec2(360.0, 760.0));
        let plan = plan();
        let input = input(&plan);
        let mut state = AvgState::default();
        state.rows[0].price = "46 000".to_owned();
        state.rows[0].qty = "0.006".to_owned();
        for frame in 0..2 {
            let mut action = None;
            screen.run(Vec::new(), |ui| {
                // The panel's own inner margin, so what this test draws is the panel's width.
                egui::Frame::new().inner_margin(12.0).show(ui, |ui| {
                    action = block(ui, &mut state, &input);
                });
            });
            assert!(action.is_none(), "nothing was pressed on frame {frame}");
            assert_eq!(state.confirmed(), None, "the card is not shown unbidden");
        }
    }

    /// The block as a person sees it, in both themes, before and after its first press:
    /// `DEGENVIEW_GALLERY_DIR=<dir> cargo test --lib gallery_of_the_averaging_block -- --ignored`.
    #[test]
    #[ignore = "writes images for a person to look at"]
    fn gallery_of_the_averaging_block() {
        use crate::ui::render_tests::{Screen, gallery_dir};
        use crate::ui::theme::AppTheme;
        if gallery_dir().is_none() {
            return;
        }
        let _restore = theme::RestoreDefaultTheme;
        let plan = plan();
        let input = input(&plan);
        for (suffix, app_theme) in [("dark", AppTheme::Dark), ("light", AppTheme::Light)] {
            let mut screen = Screen::new(egui::vec2(360.0, 760.0));
            theme::apply(&screen.ctx, app_theme);
            let mut state = AvgState::default();
            state.rows[0].price = "46 000".to_owned();
            state.rows[0].qty = "0.006".to_owned();
            state.rows[1].price = "45 200".to_owned();
            state.rows[1].qty = "0.008".to_owned();
            state.standing = 1;
            // The block as it opens, and the same add after its first press.
            for (name, confirming) in [("averaging", None), ("averaging-confirm", Some(0usize))] {
                state.confirming = confirming;
                let mut last = None;
                for frame in 0..2 {
                    let output = screen.run(Vec::new(), |ui| {
                        ui.painter()
                            .rect_filled(ui.max_rect(), 0.0, theme::background());
                        // The panel's own inner margin around the block.
                        egui::Frame::new().inner_margin(12.0).show(ui, |ui| {
                            let _ = block(ui, &mut state, &input);
                        });
                    });
                    if frame == 1 {
                        last = Some(output);
                    }
                }
                if let Some(output) = last {
                    screen.save(&format!("{name}-{suffix}"), output);
                }
            }
        }
    }
}
