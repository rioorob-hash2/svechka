//! The risk calculator's arithmetic: the Trade Risk Calculator bot's formulas, in `Decimal`.
//!
//! The bot (`bot/utils.py`) works in Python's `Decimal`; a binary float would round a position
//! size differently, so every value here is a [`Decimal`] too. The formulas are the bot's, one for
//! one:
//!
//! ```text
//! risk ($)        = deposit * risk_pct / 100
//! distance (%)    = |entry - stop| / entry * 100
//! position size   = risk / distance * 100
//! coins           = position / entry
//! margin          = position / leverage
//! liquidation     = entry * (1 ∓ 1/leverage ± MMR)   — futures only
//! take profit P&L = coins * |tp - entry|
//! R:R             = P&L / risk
//! ```
//!
//! Pure: no I/O, no egui, no store. The UI translates [`RiskError`] at the edge where it shows it.

#[cfg(test)]
mod tests;

use rust_decimal::Decimal;

/// Bybit's first maintenance-margin tier for USDT perpetuals (about 0.5% for BTC/ETH). The
/// exchange's rate depends on the pair and the position's size, so a liquidation is an estimate,
/// as the bot says.
pub const DEFAULT_MMR_PCT: Decimal = Decimal::from_parts(5, 0, 0, false, 1);

const HUNDRED: Decimal = Decimal::ONE_HUNDRED;
/// A stop closer than this to the entry is refused: the position size would explode.
const MIN_STOP_DISTANCE_PCT: Decimal = Decimal::from_parts(1, 0, 0, false, 2);
const MAX_LEVERAGE: u32 = 125;

/// A number the calculator could not read, or a trade the bot would refuse. The UI turns each into
/// the language in use; the variants carry no text so the message belongs to the interface.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RiskError {
    /// What was typed is not a plain decimal number (`12`, `12.5`, `12,5`).
    NotANumber,
    /// [`parse_int`] was given a number with a fraction.
    NotAnInteger,
    DepositNotPositive,
    /// `risk_pct` is outside `(0, 100]`.
    RiskOutOfRange,
    /// The entry or the stop is zero or below.
    PriceNotPositive,
    EntryEqualsStop,
    /// A futures leverage outside `1..=125`.
    LeverageOutOfRange,
    /// The maintenance-margin rate is outside `[0, 100)`.
    MmrOutOfRange,
    /// `|entry - stop| / entry` is below 0.01%.
    StopTooClose,
    TakeProfitNotPositive,
    TakeProfitEqualsEntry,
    /// A long's take-profit below the entry, or a short's above it.
    TakeProfitWrongSide,
    /// A number beyond `Decimal`'s range, or an operation that would leave it. The bot's Python
    /// `Decimal` is wider, but no position a chart can size needs it.
    OutOfRange,
}

/// How the trade is opened. Spot pays the whole position from the deposit and has no liquidation.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Instrument {
    #[default]
    Spot,
    Futures,
}

/// Which way the trade runs: the side the stop implies (`entry > stop` is long).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Direction {
    Long,
    Short,
}

/// One take-profit, worked from the entry as the bot does.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TakeProfit {
    pub price: Decimal,
    pub pnl_usd: Decimal,
    pub pnl_pct: Decimal,
    pub rr: Decimal,
}

/// Every input the bot's `calculate_trade` takes. `mmr_pct` defaults to [`DEFAULT_MMR_PCT`].
#[derive(Clone, Debug, PartialEq)]
pub struct TradeInput {
    pub deposit: Decimal,
    pub risk_pct: Decimal,
    pub entry: Decimal,
    pub stop: Decimal,
    pub leverage: u32,
    pub instrument: Instrument,
    pub mmr_pct: Decimal,
    pub tps: Vec<Decimal>,
}

impl Default for TradeInput {
    fn default() -> Self {
        Self {
            deposit: Decimal::ZERO,
            risk_pct: Decimal::ZERO,
            entry: Decimal::ZERO,
            stop: Decimal::ZERO,
            leverage: 1,
            instrument: Instrument::Spot,
            mmr_pct: DEFAULT_MMR_PCT,
            tps: Vec::new(),
        }
    }
}

/// A finished calculation, every field the bot's `TradeResult` carries.
#[derive(Clone, Debug, PartialEq)]
pub struct TradeResult {
    pub instrument: Instrument,
    pub direction: Direction,
    pub deposit: Decimal,
    pub risk_pct: Decimal,
    pub max_loss_usd: Decimal,
    pub entry: Decimal,
    pub stop: Decimal,
    pub stop_distance_pct: Decimal,
    pub leverage: u32,
    pub position_size_usd: Decimal,
    pub position_size_coins: Decimal,
    pub margin_required: Decimal,
    /// The estimate, `None` for spot, which cannot be liquidated.
    pub liq_price: Option<Decimal>,
    pub liq_distance_pct: Option<Decimal>,
    /// The stop sits past the liquidation price: the exchange closes the trade before it fires.
    pub stop_beyond_liq: bool,
    pub tps: Vec<TakeProfit>,
}

/// The bot's `parse_decimal`: a plain number, a comma allowed as the decimal separator, spaces
/// ignored. Anything else is [`RiskError::NotANumber`].
pub fn parse_decimal(text: &str) -> Result<Decimal, RiskError> {
    let cleaned = text.trim().replace(' ', "");
    if !is_plain_number(&cleaned) {
        return Err(RiskError::NotANumber);
    }
    cleaned
        .replace(',', ".")
        .parse()
        .map_err(|_| RiskError::NotANumber)
}

/// The bot's `parse_int`: a whole number. Used for the leverage.
pub fn parse_int(text: &str) -> Result<i64, RiskError> {
    let value = parse_decimal(text)?;
    if value != value.trunc() {
        return Err(RiskError::NotAnInteger);
    }
    i64::try_from(value).map_err(|_| RiskError::NotAnInteger)
}

/// `^-?\d+([.,]\d+)?$`, as the bot's regular expression spells it.
fn is_plain_number(text: &str) -> bool {
    let unsigned = text.strip_prefix('-').unwrap_or(text);
    let mut parts = unsigned.split(['.', ',']);
    let Some(integer) = parts.next() else {
        return false;
    };
    if integer.is_empty() || !integer.bytes().all(|byte| byte.is_ascii_digit()) {
        return false;
    }
    match parts.next() {
        None => true,
        Some(fraction) => {
            !fraction.is_empty()
                && fraction.bytes().all(|byte| byte.is_ascii_digit())
                && parts.next().is_none()
        }
    }
}

/// The bot's `estimate_liquidation_price`: isolated margin, without fees, with the maintenance
/// rate taken out of the exchange's own cover.
///
/// ```text
/// LONG:  liq = entry * (1 - 1/leverage + mmr/100)
/// SHORT: liq = entry * (1 + 1/leverage - mmr/100)
/// ```
pub fn estimate_liquidation_price(
    entry: Decimal,
    leverage: u32,
    direction: Direction,
    mmr_pct: Decimal,
) -> Result<Decimal, RiskError> {
    if leverage == 0 {
        return Err(RiskError::LeverageOutOfRange);
    }
    if entry <= Decimal::ZERO {
        return Err(RiskError::PriceNotPositive);
    }
    let rate = divide(Decimal::ONE, Decimal::from(leverage))?;
    let offset = rate
        .checked_sub(divide(mmr_pct, HUNDRED)?)
        .ok_or(RiskError::OutOfRange)?;
    let factor = match direction {
        Direction::Long => Decimal::ONE.checked_sub(offset),
        Direction::Short => Decimal::ONE.checked_add(offset),
    }
    .ok_or(RiskError::OutOfRange)?;
    let liq = multiply(entry, factor)?;
    Ok(if liq > Decimal::ZERO {
        liq
    } else {
        Decimal::ZERO
    })
}

/// The bot's `calculate_trade`: the position a deposit and a risk buy between two prices.
pub fn calculate_trade(input: &TradeInput) -> Result<TradeResult, RiskError> {
    if input.deposit <= Decimal::ZERO {
        return Err(RiskError::DepositNotPositive);
    }
    if input.risk_pct <= Decimal::ZERO || input.risk_pct > HUNDRED {
        return Err(RiskError::RiskOutOfRange);
    }
    if input.entry <= Decimal::ZERO || input.stop <= Decimal::ZERO {
        return Err(RiskError::PriceNotPositive);
    }
    if input.entry == input.stop {
        return Err(RiskError::EntryEqualsStop);
    }
    if input.leverage == 0
        || (input.instrument == Instrument::Futures && input.leverage > MAX_LEVERAGE)
    {
        return Err(RiskError::LeverageOutOfRange);
    }
    if input.mmr_pct < Decimal::ZERO || input.mmr_pct >= HUNDRED {
        return Err(RiskError::MmrOutOfRange);
    }

    let max_loss_usd = divide(multiply(input.deposit, input.risk_pct)?, HUNDRED)?;
    let stop_distance_pct = multiply(
        divide(subtract(input.entry, input.stop)?.abs(), input.entry)?,
        HUNDRED,
    )?;
    if stop_distance_pct < MIN_STOP_DISTANCE_PCT {
        return Err(RiskError::StopTooClose);
    }

    let position_size_usd = multiply(divide(max_loss_usd, stop_distance_pct)?, HUNDRED)?;
    let position_size_coins = divide(position_size_usd, input.entry)?;
    let margin_required = divide(position_size_usd, Decimal::from(input.leverage))?;
    let direction = if input.entry > input.stop {
        Direction::Long
    } else {
        Direction::Short
    };

    let mut liq_price = None;
    let mut liq_distance_pct = None;
    let mut stop_beyond_liq = false;
    if input.instrument == Instrument::Futures {
        let liq =
            estimate_liquidation_price(input.entry, input.leverage, direction, input.mmr_pct)?;
        liq_price = Some(liq);
        liq_distance_pct = Some(multiply(
            divide(subtract(input.entry, liq)?.abs(), input.entry)?,
            HUNDRED,
        )?);
        stop_beyond_liq = match direction {
            Direction::Long => input.stop <= liq,
            Direction::Short => input.stop >= liq,
        };
    }

    let mut tps = Vec::with_capacity(input.tps.len());
    for &price in &input.tps {
        if price <= Decimal::ZERO {
            return Err(RiskError::TakeProfitNotPositive);
        }
        if price == input.entry {
            return Err(RiskError::TakeProfitEqualsEntry);
        }
        if (direction == Direction::Long && price < input.entry)
            || (direction == Direction::Short && price > input.entry)
        {
            return Err(RiskError::TakeProfitWrongSide);
        }
        let delta = subtract(price, input.entry)?.abs();
        let pnl_usd = multiply(position_size_coins, delta)?;
        let pnl_pct = multiply(divide(delta, input.entry)?, HUNDRED)?;
        let rr = if max_loss_usd > Decimal::ZERO {
            divide(pnl_usd, max_loss_usd)?
        } else {
            Decimal::ZERO
        };
        tps.push(TakeProfit {
            price,
            pnl_usd,
            pnl_pct,
            rr,
        });
    }

    Ok(TradeResult {
        instrument: input.instrument,
        direction,
        deposit: input.deposit,
        risk_pct: input.risk_pct,
        max_loss_usd,
        entry: input.entry,
        stop: input.stop,
        stop_distance_pct,
        leverage: input.leverage,
        position_size_usd,
        position_size_coins,
        margin_required,
        liq_price,
        liq_distance_pct,
        stop_beyond_liq,
        tps,
    })
}

fn multiply(left: Decimal, right: Decimal) -> Result<Decimal, RiskError> {
    left.checked_mul(right).ok_or(RiskError::OutOfRange)
}

fn divide(left: Decimal, right: Decimal) -> Result<Decimal, RiskError> {
    left.checked_div(right).ok_or(RiskError::OutOfRange)
}

fn subtract(left: Decimal, right: Decimal) -> Result<Decimal, RiskError> {
    left.checked_sub(right).ok_or(RiskError::OutOfRange)
}
