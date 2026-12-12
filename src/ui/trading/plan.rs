//! The ticket's plan for one trade: a stop and a ladder of targets, typed as percentages of the
//! entry, and the press that opens the whole thing at once.
//!
//! This is the editor only: it turns typed text into a [`DealPlan`](crate::service::market::deal_plan)
//! and draws what that plan comes to at the price the ticket would enter at. Placing it — the entry,
//! the stop and every rung — is the ticket's, one action.

use crate::i18n::{join_list, tr};
use crate::model::PriceFormat;
use crate::service::market::deal_plan::{DealPlan, MAX_RUNGS, Rung, Trail};
use crate::service::market::venue_account::Side;
use crate::ui::icons::Icon;
use crate::ui::kit;
use crate::ui::theme;
use crate::ui::trading::MIN_FIELD_WIDTH;
use eframe::egui;

/// The width of a field that holds a percent: "0.5" and "%" beside it, never a price.
const PERCENT_FIELD_WIDTH: f32 = 64.0;

/// The width of a rung's percent fields. A distance is one or two digits and a share is a percent of
/// the position: fields wider than that only push the price and the cross off the row.
const VALUE_FIELD_WIDTH: f32 = 68.0;

/// The width of the stop's price field: six digits and the decimals the tick asks for.
const PRICE_FIELD_WIDTH: f32 = 104.0;

/// The price a person typed as a stop, as a percentage of the entry on the stop's own side. `None`
/// when the text is not a number, or a price on the profit side, which is no stop at all. The
/// thousands separators this app prints are taken out, so a price may be pasted as it was read.
fn percent_of(side: Side, entry: f64, typed: &str) -> Option<f64> {
    if !(entry > 0.0) {
        return None;
    }
    let text: String = typed
        .chars()
        .filter(|glyph| !matches!(glyph, ' ' | ',' | '\u{a0}'))
        .collect();
    let price = text.parse::<f64>().ok().filter(|price| price.is_finite())?;
    let percent = match side {
        Side::Buy => (entry - price) / entry * 100.0,
        Side::Sell => (price - entry) / entry * 100.0,
    };
    (percent > 0.0).then_some(percent)
}

/// The setting the plan is kept in between launches: local to this Mac, like the ticket's other
/// choices, because a plan is how one person trades and not a thing to sync.
pub const PLAN_SETTING: &str = "bybit.dealPlan";

/// How many plans a person may keep as templates: enough for the shapes of trade one actually makes
/// and few enough that each one is still chosen on purpose, not scrolled past.
pub const MAX_TEMPLATES: usize = 4;

/// A whole plan kept under a name, so a shape of trade can be brought back without typing it again.
/// The text is kept as it was typed, like the plan itself: a template is a form, not an answer.
#[derive(Clone, Debug, PartialEq)]
pub struct Template {
    /// What the chip says: the stop and the rungs, read back from the plan it was saved from.
    pub name: String,
    pub stop: String,
    pub rows: Vec<PlanRow>,
    pub trail_on: bool,
    pub trail_rung: usize,
    pub trail_distance: String,
}

/// One rung as typed: how far from the entry it takes the position off, and how much of it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PlanRow {
    pub target: String,
    pub share: String,
}

impl PlanRow {
    fn rung(&self) -> Rung {
        let read = |text: &str| text.trim().parse::<f64>().ok().filter(|v| v.is_finite());
        Rung {
            target_percent: read(&self.target).unwrap_or(0.0),
            share_percent: read(&self.share).unwrap_or(0.0),
        }
    }
}

/// The plan as the panel keeps it between frames: text, because that is what a person types.
#[derive(Clone, Debug, PartialEq)]
pub struct PlanState {
    pub stop: String,
    pub rows: Vec<PlanRow>,
    /// Trailing after the fixed stop: off until the person asks for it.
    pub trail_on: bool,
    /// The rung the stop goes to break-even after, `0`-based; the first rung until a person says
    /// otherwise.
    pub breakeven_rung: usize,
    /// The rung the trailing stop starts at, `0`-based; a rung the plan loses falls back to the first.
    pub trail_rung: usize,
    /// The trailing distance behind the price, in percent.
    pub trail_distance: String,
    /// The plan was shown once and waits for the press that sends it: every edit under it
    /// withdraws it, so what goes to the exchange is what the person was shown.
    pub confirming: bool,
    /// The plans kept as templates, in the order they were saved.
    pub templates: Vec<Template>,
}

impl Default for PlanState {
    fn default() -> Self {
        Self {
            breakeven_rung: 0,
            stop: "3".to_owned(),
            rows: vec![
                PlanRow {
                    target: "2".to_owned(),
                    share: "34".to_owned(),
                },
                PlanRow {
                    target: "5".to_owned(),
                    share: "33".to_owned(),
                },
                PlanRow {
                    target: "15".to_owned(),
                    share: "33".to_owned(),
                },
            ],
            trail_on: false,
            trail_rung: 0,
            trail_distance: "1".to_owned(),
            confirming: false,
            templates: Vec::new(),
        }
    }
}

impl PlanState {
    /// The plan as the arithmetic reads it.
    pub fn plan(&self) -> DealPlan {
        let stop = self
            .stop
            .trim()
            .parse::<f64>()
            .ok()
            .filter(|v| v.is_finite());
        let trail = self.trail_on.then(|| Trail {
            activation_rung: self.trail_rung,
            distance_percent: self
                .trail_distance
                .trim()
                .parse::<f64>()
                .ok()
                .filter(|v| v.is_finite())
                .unwrap_or(0.0),
        });
        DealPlan {
            stop_percent: stop.unwrap_or(0.0),
            breakeven_rung: (self.breakeven_rung as u8).max(1),
            rungs: self.rows.iter().map(PlanRow::rung).collect(),
            trail,
        }
    }

    /// The plan as the settings keep it between launches: the text a person typed, not the numbers
    /// it reads as, so reopening the panel shows the plan it was left with.
    pub fn to_value(&self) -> serde_json::Value {
        serde_json::json!({
            "stop": self.stop,
            "rows": rows_value(&self.rows),
            "trailOn": self.trail_on,
            "trailRung": self.trail_rung,
            "breakevenRung": self.breakeven_rung,
            "trailDistance": self.trail_distance,
            "templates": self
                .templates
                .iter()
                .map(|template| serde_json::json!({
                    "name": template.name,
                    "stop": template.stop,
                    "rows": rows_value(&template.rows),
                    "trailOn": template.trail_on,
                    "trailRung": template.trail_rung,
                    "trailDistance": template.trail_distance,
                }))
                .collect::<Vec<_>>(),
        })
    }

    /// A plan read back from the settings. A record that cannot be read is the default plan rather
    /// than an empty one: a person who reopened the panel came for a plan, and the ticket's own is
    /// the one every trade starts from.
    pub fn from_value(value: &serde_json::Value) -> Self {
        let default = Self::default();
        let text = |name: &str| {
            value
                .get(name)
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned)
        };
        let rows = rows_of(value, MAX_RUNGS)
            .filter(|rows| !rows.is_empty())
            .unwrap_or(default.rows);
        let templates = value
            .get("templates")
            .and_then(serde_json::Value::as_array)
            .map(|templates| {
                templates
                    .iter()
                    .filter(|template| template.is_object())
                    .filter_map(|template| {
                        let rows = rows_of(template, MAX_RUNGS)?;
                        Some(Template {
                            name: template
                                .get("name")
                                .and_then(serde_json::Value::as_str)
                                .filter(|name| !name.trim().is_empty())
                                .map(str::to_owned)
                                .unwrap_or_else(|| name_of(&text_of(template, "stop"), &rows)),
                            stop: text_of(template, "stop"),
                            rows,
                            trail_on: template
                                .get("trailOn")
                                .and_then(serde_json::Value::as_bool)
                                .unwrap_or(false),
                            trail_rung: template
                                .get("trailRung")
                                .and_then(serde_json::Value::as_u64)
                                .unwrap_or(0) as usize,
                            trail_distance: text_of(template, "trailDistance"),
                        })
                    })
                    .take(MAX_TEMPLATES)
                    .collect()
            })
            .unwrap_or_default();
        Self {
            stop: text("stop").unwrap_or(default.stop),
            breakeven_rung: value
                .get("breakevenRung")
                .and_then(serde_json::Value::as_u64)
                .map(|rung| (rung as usize).min(rows.len().saturating_sub(1)))
                .unwrap_or(default.breakeven_rung),
            // A rung the record lost is a rung the trailing stop cannot start at.
            trail_rung: value
                .get("trailRung")
                .and_then(serde_json::Value::as_u64)
                .map(|rung| (rung as usize).min(rows.len().saturating_sub(1)))
                .unwrap_or(0),
            trail_on: value
                .get("trailOn")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(default.trail_on),
            trail_distance: text("trailDistance").unwrap_or(default.trail_distance),
            // The confirmation is this session's, not the record's: a plan is sent by a press a
            // person makes now, never by one made before the app was closed.
            confirming: false,
            rows,
            templates,
        }
    }

    /// The plan as it stands, kept as a template under the name its numbers make.
    pub fn snapshot(&self) -> Template {
        Template {
            name: name_of(&self.stop, &self.rows),
            stop: self.stop.clone(),
            rows: self.rows.clone(),
            trail_on: self.trail_on,
            trail_rung: self.trail_rung,
            trail_distance: self.trail_distance.clone(),
        }
    }

    /// Keeps the plan as it stands for later. A plan already kept is not saved twice: tapping the
    /// same shape back in adds nothing a person would want to choose between.
    pub fn save_template(&mut self) {
        if self.templates.len() >= MAX_TEMPLATES {
            return;
        }
        let template = self.snapshot();
        if self.templates.contains(&template) {
            return;
        }
        self.templates.push(template);
    }

    /// Brings a kept plan back into the editor. The confirmation goes with it: what is on the fields
    /// was not shown at this ticket, so it has to be pressed for again.
    pub fn apply_template(&mut self, index: usize) {
        let Some(template) = self.templates.get(index).cloned() else {
            return;
        };
        self.stop = template.stop;
        self.rows = template.rows;
        self.trail_on = template.trail_on;
        self.trail_rung = template.trail_rung.min(self.rows.len().saturating_sub(1));
        self.trail_distance = template.trail_distance;
        self.confirming = false;
    }

    /// Forgets a kept plan.
    pub fn remove_template(&mut self, index: usize) {
        if index < self.templates.len() {
            self.templates.remove(index);
        }
    }

    /// A rung was added, and the position is split between all of them evenly: two takes take half
    /// each, three a third and the remainder on the last. The ladder is a ladder of equal steps
    /// until a person types something else, which is the way a trade is thought about before it is
    /// sent.
    fn add_row(&mut self) {
        if self.rows.len() >= MAX_RUNGS {
            return;
        }
        self.rows.push(PlanRow {
            target: String::new(),
            share: String::new(),
        });
        self.split_evenly();
    }

    /// The position, taken off in equal parts by every rung the plan has. The last rung carries
    /// what the whole percent leaves, so the shares always add up to a hundred.
    fn split_evenly(&mut self) {
        let count = self.rows.len().max(1);
        let base = (100.0 / count as f64).floor();
        for (index, row) in self.rows.iter_mut().enumerate() {
            let share = if index + 1 == count {
                100.0 - base * (count - 1) as f64
            } else {
                base
            };
            row.share = format!("{share:.0}");
        }
    }
}

/// The rungs as the settings keep them: the text a person typed.
fn rows_value(rows: &[PlanRow]) -> Vec<serde_json::Value> {
    rows.iter()
        .map(|row| serde_json::json!({ "target": row.target, "share": row.share }))
        .collect()
}

/// The rungs of a plan or of a template, read back — at most `limit` of them. `None` when the record
/// has no list at all, which is not the same as a list of no rungs: a template without its ladder is
/// not a template.
fn rows_of(value: &serde_json::Value, limit: usize) -> Option<Vec<PlanRow>> {
    let rows = value.get("rows")?.as_array()?;
    Some(
        rows.iter()
            .filter(|row| row.is_object())
            .take(limit)
            .map(|row| PlanRow {
                target: text_of(row, "target"),
                share: text_of(row, "share"),
            })
            .collect(),
    )
}

/// One text field of a record, empty when it is not there.
fn text_of(value: &serde_json::Value, name: &str) -> String {
    value
        .get(name)
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

/// The name a kept plan is known by on its chip: its stop and its rungs, as they were typed, so the
/// chip says what pressing it brings back without a sheet of its own.
fn name_of(stop: &str, rows: &[PlanRow]) -> String {
    let stop = stop.trim();
    let targets: Vec<&str> = rows
        .iter()
        .map(|row| row.target.trim())
        .filter(|target| !target.is_empty())
        .collect();
    let ladder = if targets.is_empty() {
        "—".to_owned()
    } else {
        targets.join("/")
    };
    if stop.is_empty() {
        ladder
    } else {
        format!("{stop}% · {ladder}")
    }
}

/// What the plan editor asks for: the plan to open, when the second press was made, and whether its
/// press is offered at all. A block that is drawn but not ready says why in its own words.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Pressed {
    pub plan: Option<DealPlan>,
    pub ready: bool,
}

/// One part of the template editor: the ticket splits it across tabs, and `None` draws all of it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Section {
    /// The plans kept for reuse, and the press that keeps the one on the fields.
    Saved,
    /// Where the stop goes, as a percent of the entry and as a price.
    Stop,
    /// The take ladder: a distance and a share per rung.
    Takes,
    /// The trailing stop, and the rung it starts at.
    Trailing,
    /// What the plan says it will do, and the press that opens it.
    Send,
}

/// The plan editor. It draws the plan as it stands and returns it only when the person pressed the
/// button that sends it: the first press shows what the plan comes to at this ticket, the second —
/// signed with the warning triangle, as everywhere else in the panel — orders it.
pub fn block(
    ui: &mut egui::Ui,
    state: &mut PlanState,
    side: Side,
    entry: f64,
    size: f64,
    format: PriceFormat,
    enabled: bool,
    position_open: bool,
    section: Option<Section>,
) -> Pressed {
    // A tab shows one part of the editor; `None` draws the whole column, which is how the
    // gallery and the tests see it.
    let shows = |part: Section| section.is_none_or(|only| only == part);
    let before = state.plan();
    let plan = state.plan();
    let priced = plan.priced(side, entry);
    let refusal = plan.refuse();
    let ready = plan.is_ready() && enabled && !position_open && entry > 0.0 && size > 0.0;
    let risk = priced
        .stop
        .map(|stop| (size * (entry - stop)).abs())
        .unwrap_or(0.0);

    ui.add_space(8.0);
    ui.horizontal(|ui| {
        ui.label(kit::text(
            tr!("Trade template"),
            kit::size::CALLOUT + 1.0,
            kit::SEMIBOLD,
            theme::text_primary(),
        ));
        if let Some(stop) = priced.stop {
            ui.label(kit::text(
                tr!("stop {price}", price = format.format(stop)),
                kit::size::CAPTION + 0.5,
                kit::REGULAR,
                theme::DOWN,
            ));
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.label(kit::text(
                tr!(
                    "{shares}% off",
                    shares = format!("{:.0}", plan.taken_percent())
                ),
                kit::size::CAPTION + 0.5,
                kit::REGULAR,
                if plan.left_percent().abs() < 1e-9 {
                    theme::text_tertiary()
                } else {
                    theme::text_secondary()
                },
            ));
        });
    });

    if shows(Section::Saved) {
    // The plans kept for reuse: a chip per shape of trade, and the press that keeps the one on the
    // fields. The names are read out before the row is drawn, because the row is borrowed while it
    // draws and the list is changed after it.
    let kept: Vec<String> = state
        .templates
        .iter()
        .map(|template| template.name.clone())
        .collect();
    let mut apply = None;
    let mut remove = None;
    let mut keep = false;
    ui.add_space(6.0);
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        for (index, name) in kept.iter().enumerate() {
            if kit::sheet_button(ui, name, false, enabled)
                .on_hover_text(tr!("Apply this template"))
                .clicked()
            {
                apply = Some(index);
            }
            if kit::push_button(ui, Some(Icon::Xmark), "", enabled)
                .on_hover_text(tr!("Remove this template"))
                .clicked()
            {
                remove = Some(index);
            }
            ui.add_space(4.0);
        }
        if kept.len() < MAX_TEMPLATES
            && kit::accent_button(ui, None, tr!("Keep this template"), enabled).clicked()
        {
            keep = true;
        }
    });
    if keep {
        state.save_template();
    }
    if let Some(index) = apply {
        state.apply_template(index);
    }
    if let Some(index) = remove {
        state.remove_template(index);
    }
    }

    if shows(Section::Stop) {
    // The stop: a distance from the entry, typed in percent. It sits on the row's own field, and
    // what it is a percent of is said beside it rather than in a sentence under the block.
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        ui.label(kit::text(
            tr!("Stop"),
            kit::size::CAPTION + 0.5,
            kit::SEMIBOLD,
            theme::text_secondary(),
        ));
        kit::inline_field(ui, "plan-stop", "%", &mut state.stop, PERCENT_FIELD_WIDTH);
        ui.label(kit::text(
            tr!("% of the entry"),
            kit::size::CAPTION + 0.5,
            kit::REGULAR,
            theme::text_tertiary(),
        ));
        // The stop as a price: the same level, typed the way the exchange thinks. It always shows
        // what the percentage comes to at this entry; a price typed into it is what sets the
        // percentage, so a person who knows the level can give it and not do the arithmetic.
        let stop_price = priced.stop.map(|stop| format.format(stop));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let mut typed = stop_price.clone().unwrap_or_default();
            let field = kit::inline_field(
                ui,
                "plan-stop-price",
                tr!("price"),
                &mut typed,
                PRICE_FIELD_WIDTH,
            );
            if field.changed()
                && let Some(percent) = percent_of(side, entry, &typed)
            {
                state.stop = format!("{percent:.2}");
            }
        });
    });
    }

    if shows(Section::Takes) {
    // The rungs: as many as the person wants, each with its own distance and its own share.
    // A rung taken out is asked for inside the row and done after it: the row is borrowed by the
    // fields while it is drawn.
    let mut removed = None;
    let row_count = state.rows.len();
    for index in 0..row_count {
        // The rung's price is this row's own distance, not the n-th price of the rungs that happen
        // to be set: a row still being typed must not borrow its neighbour's price.
        let target = state.rows[index].rung().target_percent;
        let price = (target > 0.0 && entry > 0.0).then(|| DealPlan::level(side, entry, target));
        let price_width = price
            .map(|price| {
                kit::galley(
                    ui,
                    &format.format(price),
                    kit::size::CAPTION + 0.5,
                    kit::REGULAR,
                    theme::UP,
                    f32::INFINITY,
                )
                .size()
                .x
            })
            .unwrap_or(0.0);
        let row = &mut state.rows[index];
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            ui.label(kit::text(
                tr!("Take {number}", number = index + 1),
                kit::size::CAPTION + 0.5,
                kit::SEMIBOLD,
                theme::text_secondary(),
            ));
            let close = kit::push_button_width(ui, Some(Icon::Xmark), "");
            let label = kit::galley(
                ui,
                &tr!("Take {number}", number = index + 1),
                kit::size::CAPTION + 0.5,
                kit::SEMIBOLD,
                theme::text_secondary(),
                f32::INFINITY,
            )
            .size()
            .x;
            let fields = ui.available_width() - close - label - price_width - 5.0 * 6.0;
            // A percent is one or two digits: the fields take what that needs and the price and
            // the cross sit at the row's own end, where the eye looks for them.
            let width = (fields / 2.0).clamp(MIN_FIELD_WIDTH, VALUE_FIELD_WIDTH);
            kit::inline_field(
                ui,
                format!("plan-target-{index}"),
                "%",
                &mut row.target,
                width,
            );
            kit::inline_field(
                ui,
                format!("plan-share-{index}"),
                tr!("share").to_owned().as_str(),
                &mut row.share,
                width,
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                if row_count > 1 {
                    let response = kit::push_button(ui, Some(Icon::Xmark), "", true);
                    if response.on_hover_text(tr!("Remove this take")).clicked() {
                        removed = Some(index);
                    }
                }
                if let Some(price) = price {
                    ui.label(kit::text(
                        format.format(price),
                        kit::size::CAPTION + 0.5,
                        kit::REGULAR,
                        theme::UP,
                    ));
                }
            });
        });
    }
    if let Some(index) = removed {
        state.rows.remove(index);
        state.trail_rung = state.trail_rung.min(state.rows.len().saturating_sub(1));
        // The remaining takes share the position evenly again: a rung taken out of three leaves
        // two halves, not two thirds and a sliver with no target.
        state.split_evenly();
    }
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        if kit::push_button(ui, Some(Icon::Plus), tr!("Add a take"), true)
            .on_hover_text(tr!("Add another take to the ladder"))
            .clicked()
        {
            state.add_row();
        }
    });
    }

    if shows(Section::Trailing) {
    // Trailing: the exchange follows the price once a rung is reached. The rungs the trailing stop
    // may start at are the ones the plan has — an empty row is not a price.
    let starts: Vec<usize> = (0..state.rows.len())
        .filter(|index| state.rows[*index].rung().target_percent > 0.0)
        .collect();
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        let response = kit::switch(ui, &mut state.trail_on, tr!("Trailing stop"));
        if response.clicked() && state.trail_on {
            state.trail_rung = starts.first().copied().unwrap_or(0);
        }
        // The switch draws only itself: its words are a label of their own, as on the ticket.
        ui.label(kit::text(
            tr!("Trailing stop"),
            kit::size::CAPTION + 0.5,
            kit::SEMIBOLD,
            theme::text_secondary(),
        ));
        if state.trail_on {
            kit::inline_field(
                ui,
                "plan-trail",
                "%",
                &mut state.trail_distance,
                PERCENT_FIELD_WIDTH,
            );
            ui.label(kit::text(
                tr!("% behind"),
                kit::size::CAPTION + 0.5,
                kit::REGULAR,
                theme::text_tertiary(),
            ));
        }
    });
    if state.trail_on {
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            for index in &starts {
                let selected = state.trail_rung == *index;
                let label = tr!("from TP{number}", number = index + 1);
                if kit::choice_button(ui, &label, selected, true)
                    .on_hover_text(tr!(
                        "Start the trailing stop once this take's price is reached"
                    ))
                    .clicked()
                {
                    state.trail_rung = *index;
                }
            }
        });
    }
    }

    if shows(Section::Trailing) {
    // Break-even: the stop goes to the entry once a take has paid for the trade. The first rung
    // is often a small slice, so the person names the rung that is worth it.
    let rungs: Vec<usize> = (0..state.rows.len())
        .filter(|index| state.rows[*index].rung().target_percent > 0.0)
        .collect();
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        ui.label(kit::text(
            tr!("Break-even after"),
            kit::size::CAPTION + 0.5,
            kit::SEMIBOLD,
            theme::text_secondary(),
        ));
        for index in &rungs {
            let selected = state.breakeven_rung == *index;
            let label = tr!("TP{number}", number = index + 1);
            if kit::choice_button(ui, &label, selected, true).clicked() {
                state.breakeven_rung = *index;
            }
        }
    });
    }

    let mut pressed = Pressed { plan: None, ready };
    if shows(Section::Send) {
    if ready {
        hint(
            ui,
            tr!(
                "If the stop is hit: {loss} USDT.",
                loss = format!("{:.2}", risk)
            ),
        );
    }
    if position_open {
        hint(
            ui,
            tr!("A template opens a new trade: this market already holds a position.").to_owned(),
        );
    } else if let Some(reason) = refusal {
        hint(ui, reason.text());
    } else if !ready {
        hint(
            ui,
            if entry <= 0.0 || size <= 0.0 {
                tr!("The template enters at the market: fill the size in first.")
            } else {
                tr!("The template needs a key that may trade, and no order on its way.")
            }
            .to_owned(),
        );
    }

    // Any edit under the confirmation withdraws it: what is sent is what was shown.
    if state.plan() != before {
        state.confirming = false;
    }

    if !state.confirming {
        hint(
            ui,
            tr!("The template enters at the market, then sets the stop and its takes.").to_owned(),
        );
        let label = match side {
            Side::Buy => tr!("Open the long by the template"),
            Side::Sell => tr!("Open the short by the template"),
        };
        if kit::large_prominent_button(ui, &label, ready, ui.available_width()).clicked() && ready {
            state.confirming = true;
        }
        return pressed;
    }
    let summary = confirmation(&plan, side, entry, priced.stop, format, size);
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
        if kit::destructive_sheet_button(ui, Icon::Triangle, tr!("Send the template")).clicked() {
            state.confirming = false;
            pressed.plan = Some(plan);
        }
        if kit::sheet_button(ui, tr!("Cancel"), false, true).clicked() {
            state.confirming = false;
        }
    });
    }
    pressed
}

/// What the plan will send, in the words the rest of the panel confirms an order in: the entry at
/// the market, the stop, and every take with its price.
fn confirmation(
    plan: &DealPlan,
    side: Side,
    entry: f64,
    stop: Option<f64>,
    format: PriceFormat,
    size: f64,
) -> String {
    let mut lines = vec![tr!(
        "{side} {size} at the market · stop {stop}",
        side = side.label(),
        size = format!("{size}"),
        stop = stop.map(|stop| format.format(stop)).unwrap_or_default()
    )];
    let prices: Vec<String> = plan
        .rungs
        .iter()
        .filter(|rung| rung.target_percent > 0.0)
        .map(|rung| format.format(DealPlan::level(side, entry, rung.target_percent)))
        .collect();
    if !prices.is_empty() {
        lines.push(tr!("Takes: {prices}", prices = join_list(&prices)));
    }
    if let Some(trail) = &plan.trail {
        let activation = plan
            .rungs
            .get(trail.activation_rung)
            .map(|rung| rung.target_percent)
            .unwrap_or(0.0);
        lines.push(tr!(
            "The trailing stop follows {distance} behind the price from {activation}.",
            distance = format.format(entry * trail.distance_percent / 100.0),
            activation = format.format(DealPlan::level(side, entry, activation))
        ));
    }
    lines.join("\n")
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

    #[test]
    fn a_plan_is_saved_and_read_back_as_it_was_typed() {
        let mut plan = PlanState::default();
        plan.stop = "2.5".to_owned();
        plan.rows[1].share = "40".to_owned();
        plan.trail_on = true;
        plan.trail_rung = 1;
        plan.trail_distance = "0.8".to_owned();
        let value = plan.to_value();
        assert_eq!(PlanState::from_value(&value), plan);
    }

    #[test]
    fn a_saved_plan_that_lost_its_record_is_the_ticket_s_own() {
        // A record from another build, or one a person has since made nonsense of: the panel opens
        // on the plan every trade starts from rather than on an empty editor.
        let default = PlanState::default();
        for broken in [
            serde_json::json!({}),
            serde_json::json!({ "rows": [] }),
            serde_json::json!({ "rows": "no" }),
            serde_json::json!({ "stop": 3 }),
        ] {
            let plan = PlanState::from_value(&broken);
            assert_eq!(plan.rows.len(), default.rows.len(), "{broken}");
            assert_eq!(plan.stop, default.stop, "{broken}");
        }
    }

    #[test]
    fn a_plan_cannot_be_read_past_the_rungs_it_may_have() {
        let rows: Vec<serde_json::Value> = (0..MAX_RUNGS + 4)
            .map(|index| serde_json::json!({ "target": index.to_string(), "share": "1" }))
            .collect();
        let plan = PlanState::from_value(&serde_json::json!({
            "rows": rows,
            "trailRung": 99,
        }));
        assert_eq!(plan.rows.len(), MAX_RUNGS);
        // A trailing stop at a rung the record did not keep starts at the last one it has.
        assert_eq!(plan.trail_rung, MAX_RUNGS - 1);
    }

    #[test]
    fn the_editor_s_numbers_are_the_plan_s_numbers() {
        let mut state = PlanState::default();
        state.stop = "3".to_owned();
        state.rows = vec![
            PlanRow {
                target: "2".to_owned(),
                share: "34".to_owned(),
            },
            PlanRow {
                target: "5".to_owned(),
                share: "33".to_owned(),
            },
            PlanRow {
                target: "15".to_owned(),
                share: "33".to_owned(),
            },
        ];
        state.trail_on = true;
        state.trail_distance = "1".to_owned();
        state.trail_rung = 0;
        let plan = state.plan();
        assert!(plan.is_ready());
        assert_eq!(plan.stop_percent, 3.0);
        assert_eq!(plan.rungs.len(), 3);
        assert_eq!(plan.trail.expect("a trailing stop").distance_percent, 1.0);
        // A half-typed distance is not a rung and not zero percent either: the plan refuses it
        // rather than sending a ladder quietly missing a take.
        state.rows[0].target = "2 %".to_owned();
        assert_eq!(
            state.plan().refuse(),
            Some(crate::service::market::deal_plan::Refusal::RungWithoutTarget)
        );
        assert_eq!(state.plan().rungs.len(), 3);
    }

    /// The ladder divides the position evenly as it grows and shrinks: two takes half each, three a
    /// third and the remainder on the last, four a quarter each — and the shares always add up to a
    /// hundred.
    #[test]
    fn the_position_is_split_between_the_takes_evenly() {
        let mut state = PlanState::default();
        let mut shares = |state: &PlanState| -> Vec<String> {
            state.rows.iter().map(|row| row.share.clone()).collect()
        };
        // Three takes as the panel opens them: a third each, the remainder on the last.
        state.split_evenly();
        assert_eq!(shares(&state), vec!["33", "33", "34"]);
        assert_eq!(state.plan().taken_percent(), 100.0);
        state.add_row();
        assert_eq!(shares(&state), vec!["25", "25", "25", "25"]);
        state.add_row();
        assert_eq!(shares(&state), vec!["20", "20", "20", "20", "20"]);
        // A rung taken out shares the position between the ones that are left.
        state.rows.remove(0);
        state.split_evenly();
        assert_eq!(shares(&state), vec!["25", "25", "25", "25"]);
    }

    /// A stop typed as a price is the same level as a percentage of the entry, on the stop's own
    /// side: the exchange's numbers, with this app's thousands separators taken out.
    #[test]
    fn a_stop_typed_as_a_price_becomes_its_percentage() {
        assert_eq!(percent_of(Side::Buy, 100_000.0, "97 000"), Some(3.0));
        assert_eq!(percent_of(Side::Buy, 100_000.0, "97,000"), Some(3.0));
        assert_eq!(percent_of(Side::Sell, 100_000.0, "103,000"), Some(3.0));
        // The stop is always the other side of the entry from the takes.
        assert_eq!(percent_of(Side::Buy, 100_000.0, "103,000"), None);
        assert_eq!(percent_of(Side::Sell, 100_000.0, "97,000"), None);
        // Text that is not a price is no stop either, and nothing divides by a zero entry.
        assert_eq!(percent_of(Side::Buy, 100_000.0, "abc"), None);
        assert_eq!(percent_of(Side::Buy, 0.0, "95,000"), None);
    }

    #[test]
    fn the_button_is_on_only_for_a_plan_that_can_be_sent() {
        use crate::ui::render_tests::Screen;

        fn draw(
            screen: &mut Screen,
            state: &mut PlanState,
            size: f64,
            enabled: bool,
            position_open: bool,
        ) -> bool {
            let mut ready = false;
            screen.run(Vec::new(), |ui| {
                // The panel's own inner margin, so what this test draws is the panel's width.
                ready = egui::Frame::new()
                    .inner_margin(12.0)
                    .show(ui, |ui| {
                        block(
                            ui,
                            state,
                            Side::Buy,
                            90_000.0,
                            size,
                            PriceFormat::AUTO,
                            enabled,
                            position_open,
                            None,
                        )
                    })
                    .inner
                    .ready;
            });
            ready
        }

        let mut screen = Screen::new(egui::vec2(360.0, 760.0));
        let mut state = PlanState::default();
        assert!(
            draw(&mut screen, &mut state, 0.01, true, false),
            "a ready plan"
        );
        assert!(
            !draw(&mut screen, &mut state, 0.01, false, false),
            "no key to trade with"
        );
        assert!(
            !draw(&mut screen, &mut state, 0.01, true, true),
            "the market already holds a position"
        );
        // A plan with no stop is no plan, and the press stays off.
        let stop = std::mem::take(&mut state.stop);
        assert!(!draw(&mut screen, &mut state, 0.01, true, false), "no stop");
        state.stop = stop;
        // A half-typed distance is a plan still being written, not a plan to send.
        state.rows[0].target = "2 %".to_owned();
        assert!(
            !draw(&mut screen, &mut state, 0.01, true, false),
            "half-typed"
        );
        state.rows[0].target = "2".to_owned();
        // A position with no size under it is nothing to take off.
        assert!(!draw(&mut screen, &mut state, 0.0, true, false), "no size");
    }

    /// The block as a person sees it, in both themes, with the trailing stop on:
    /// `DEGENVIEW_GALLERY_DIR=<dir> cargo test --lib gallery_of_the_trade_plan -- --ignored`.
    #[test]
    #[ignore = "writes images for a person to look at"]
    fn gallery_of_the_trade_plan() {
        use crate::ui::render_tests::{Screen, gallery_dir};
        use crate::ui::theme::AppTheme;
        if gallery_dir().is_none() {
            return;
        }
        let _restore = theme::RestoreDefaultTheme;
        for (suffix, app_theme) in [("dark", AppTheme::Dark), ("light", AppTheme::Light)] {
            let mut screen = Screen::new(egui::vec2(360.0, 760.0));
            theme::apply(&screen.ctx, app_theme);
            let mut state = PlanState::default();
            state.trail_on = true;
            // Two shapes already kept, so the row shows the chips a person would press.
            state.save_template();
            state.stop = "1.5".to_owned();
            state.rows = vec![
                PlanRow {
                    target: "1".to_owned(),
                    share: "50".to_owned(),
                },
                PlanRow {
                    target: "3".to_owned(),
                    share: "50".to_owned(),
                },
            ];
            state.save_template();
            state.stop = "3".to_owned();
            state.rows = vec![
                PlanRow {
                    target: "2".to_owned(),
                    share: "34".to_owned(),
                },
                PlanRow {
                    target: "5".to_owned(),
                    share: "33".to_owned(),
                },
                PlanRow {
                    target: "15".to_owned(),
                    share: "33".to_owned(),
                },
            ];
            // The editor as it opens, and the same plan after its first press.
            for (name, confirming) in [("trade-plan", false), ("trade-plan-confirm", true)] {
                state.confirming = confirming;
                let mut last = None;
                for frame in 0..2 {
                    let output = screen.run(Vec::new(), |ui| {
                        ui.painter()
                            .rect_filled(ui.max_rect(), 0.0, theme::background());
                        // The panel's own inner margin around the block.
                        egui::Frame::new().inner_margin(12.0).show(ui, |ui| {
                            block(
                                ui,
                                &mut state,
                                Side::Buy,
                                90_000.0,
                                0.01,
                                PriceFormat::AUTO,
                                true,
                                false,
                                None,
                            );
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

    /// A plan kept as a template comes back whole: the stop, every rung as it was typed, and the
    /// trailing stop's rung and distance.
    #[test]
    fn a_kept_plan_comes_back_whole() {
        let mut state = PlanState::default();
        state.stop = "2.5".to_owned();
        state.rows = vec![
            PlanRow {
                target: "1.5".to_owned(),
                share: "50".to_owned(),
            },
            PlanRow {
                target: "4".to_owned(),
                share: "50".to_owned(),
            },
        ];
        state.trail_on = true;
        state.trail_rung = 1;
        state.trail_distance = "0.8".to_owned();
        state.save_template();
        // The editor moves on: another shape is typed over the fields.
        state.stop = "9".to_owned();
        state.rows = vec![PlanRow {
            target: "20".to_owned(),
            share: "100".to_owned(),
        }];
        state.trail_on = false;
        assert_eq!(state.templates.len(), 1);
        assert_eq!(state.templates[0].name, "2.5% · 1.5/4");
        state.apply_template(0);
        assert_eq!(state.stop, "2.5");
        assert_eq!(state.rows.len(), 2);
        assert_eq!(state.rows[1].target, "4");
        assert!(state.trail_on);
        assert_eq!(state.trail_rung, 1);
        assert_eq!(state.trail_distance, "0.8");
    }

    /// The kept plans travel through the settings record, an older record has none and is not broken
    /// by that, and a template whose ladder is gone is not offered as a chip.
    #[test]
    fn the_kept_plans_travel_through_the_record() {
        let mut state = PlanState::default();
        state.save_template();
        let read = PlanState::from_value(&state.to_value());
        assert_eq!(read.templates, state.templates);
        let old = serde_json::json!({ "stop": "3", "rows": [{ "target": "2", "share": "100" }] });
        assert!(PlanState::from_value(&old).templates.is_empty());
        let broken = serde_json::json!({ "templates": [{ "name": "x" }] });
        assert!(PlanState::from_value(&broken).templates.is_empty());
    }

    /// Four shapes are enough to choose between: the fifth is not kept, and the same shape twice is
    /// kept once.
    #[test]
    fn the_kept_plans_stop_at_four_and_are_not_repeated() {
        let mut state = PlanState::default();
        state.save_template();
        state.save_template();
        assert_eq!(state.templates.len(), 1, "the same plan twice is one chip");
        for stop in ["4", "5", "6", "7"] {
            state.stop = stop.to_owned();
            state.save_template();
        }
        assert_eq!(state.templates.len(), MAX_TEMPLATES);
        state.remove_template(0);
        assert_eq!(state.templates.len(), MAX_TEMPLATES - 1);
        assert_eq!(state.templates[0].name, "4% · 2/5/15");
    }
}
