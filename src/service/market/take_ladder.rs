//! A position's take profits as a ladder: several targets, each taking a share of the size off.
//!
//! An exchange holds one take profit per position, so a ladder is several reduce-only orders of the
//! position's own market — not a level the exchange knows about. This module is the arithmetic that
//! decides what each step would be worth before anything is sent: the size a share buys, the money
//! that size earns at its target, and the sum of the shares, which cannot exceed the position.
//!
//! Nothing here sends an order or reaches an exchange: it answers what the person is about to do.

/// One rung of a ladder: where it takes the position off and how much of it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Step {
    /// The price the rung sells at.
    pub price: f64,
    /// The share of the position it takes off, in percent.
    pub share: f64,
}

impl Step {
    /// A rung is used only when both of its numbers are real: an empty field is not a rung.
    pub fn is_set(self) -> bool {
        self.price > 0.0 && self.share > 0.0
    }
}

/// What one rung is worth: the size it takes off and the money it earns there.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rung {
    /// The rung as it was typed.
    pub step: Step,
    /// The size the rung takes off, in the market's own units.
    pub qty: f64,
    /// The money the taken-off size earns between `entry` and the rung's price.
    pub profit: f64,
    /// That money as a percentage of what the taken-off size cost at `entry`.
    pub percent: f64,
}

/// The ladder's own arithmetic: the rungs it holds, what they are worth, and whether their shares
/// fit inside one position.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Ladder {
    pub rungs: Vec<Rung>,
    /// The sum of the shares that are set, in percent.
    pub shares: f64,
    /// The money every rung earns if all of them are reached.
    pub profit: f64,
}

impl Ladder {
    /// Whether the shares fit: no more than one position's worth.
    pub fn fits(&self) -> bool {
        self.shares <= 100.0 + 1e-9
    }

    /// Whether a rung would be sent: its numbers are real, the shares fit, and the exchange's step
    /// can express the size it comes to.
    pub fn ready(&self, index: usize, is_tradable: impl Fn(f64) -> bool) -> bool {
        self.fits()
            && self
                .rungs
                .get(index)
                .is_some_and(|rung| is_tradable(rung.qty))
    }
}

/// The ladder of `steps` on a position of `size` entered at `entry`. A rung whose numbers are not
/// real is left out of the worth, but its typed share still counts against the position: a share a
/// person typed is money they meant to spend, and forgetting it would let the ladder overshoot.
pub fn ladder(steps: &[Step], entry: f64, size: f64) -> Ladder {
    let mut rungs = Vec::new();
    let mut shares = 0.0;
    for step in steps.iter().copied() {
        if !step.is_set() {
            continue;
        }
        shares += step.share;
        // A position is bought at one price; a rung above it earns, a rung below it loses, and the
        // sign is left in the number rather than hidden: a short's targets are below its entry.
        let qty = size * (step.share / 100.0);
        let profit = qty * (step.price - entry);
        let cost = qty * entry;
        rungs.push(Rung {
            step,
            qty,
            profit,
            percent: if cost > 0.0 {
                profit / cost * 100.0
            } else {
                0.0
            },
        });
    }
    let profit = rungs.iter().map(|rung| rung.profit).sum();
    Ladder {
        rungs,
        shares,
        profit,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn step(price: f64, share: f64) -> Step {
        Step { price, share }
    }

    #[test]
    fn a_rung_takes_its_share_and_earns_up_to_its_price() {
        // Half of a 0.2 long entered at 100, taken off at 110: a tenth of a coin, ten dollars on it.
        let plan = ladder(&[step(110.0, 50.0)], 100.0, 0.2);
        assert_eq!(plan.rungs.len(), 1);
        let rung = plan.rungs[0];
        assert!((rung.qty - 0.1).abs() < 1e-12);
        assert!((rung.profit - 1.0).abs() < 1e-12);
        assert!((rung.percent - 10.0).abs() < 1e-12);
        assert!((plan.shares - 50.0).abs() < 1e-12);
        assert!(plan.fits());
    }

    #[test]
    fn a_shorts_rungs_are_below_its_entry_and_earn_the_same_way() {
        // A short entered at 100 with a target at 90 earns ten percent of what it took on.
        let plan = ladder(&[step(90.0, 100.0)], 100.0, 1.0);
        let rung = plan.rungs[0];
        assert!((rung.profit - -10.0).abs() < 1e-12);
        assert!((rung.percent - -10.0).abs() < 1e-12);
    }

    #[test]
    fn every_rung_adds_to_the_ladders_worth() {
        let plan = ladder(
            &[step(110.0, 40.0), step(120.0, 30.0), step(130.0, 20.0)],
            100.0,
            1.0,
        );
        // 0.4 × 10 + 0.3 × 20 + 0.2 × 30 = 4 + 6 + 6.
        assert!((plan.profit - 16.0).abs() < 1e-12);
        assert!((plan.shares - 90.0).abs() < 1e-12);
        assert!(plan.fits());
    }

    #[test]
    fn a_rung_without_both_numbers_is_not_a_rung() {
        let plan = ladder(
            &[step(0.0, 50.0), step(110.0, 0.0), step(110.0, 25.0)],
            100.0,
            1.0,
        );
        assert_eq!(plan.rungs.len(), 1);
        assert!((plan.shares - 25.0).abs() < 1e-12);
    }

    #[test]
    fn shares_that_do_not_fit_inside_one_position_are_refused() {
        // Sixty and sixty is more than a position: the ladder says so before anything is sent.
        let plan = ladder(&[step(110.0, 60.0), step(120.0, 60.0)], 100.0, 1.0);
        assert!((plan.shares - 120.0).abs() < 1e-12);
        assert!(!plan.fits());
        assert!(!plan.ready(0, |_| true));
        // A hundred exactly is the whole position, and that fits.
        let whole = ladder(&[step(110.0, 60.0), step(120.0, 40.0)], 100.0, 1.0);
        assert!(whole.fits());
        assert!(whole.ready(1, |qty| qty > 0.0));
    }

    #[test]
    fn a_size_the_exchange_cannot_express_is_not_ready() {
        let plan = ladder(&[step(110.0, 1.0)], 100.0, 0.001);
        assert!(plan.fits());
        // A ten-thousandth of a coin is below the market's step of a thousandth.
        assert!(!plan.ready(0, |qty| qty >= 0.001));
        assert!(plan.ready(0, |qty| qty > 0.0));
    }
}
