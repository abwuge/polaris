//! Local, deterministic action selection. The caller owns evidence semantics,
//! permission and units. A positive score is never authorization to act.
//!
//! Independent observations are additive. Replays and correlated observations
//! in one group contribute only their strongest remaining signal.
use std::{collections::HashMap, hash::Hash, time::Duration};

/// Decay a positive finite weight by a non-negative number of half-lives.
/// Non-positive or non-finite weights collapse to zero; negative elapsed
/// halvings cannot amplify the weight.
pub fn decay(weight: f64, halvings: f64) -> f64 {
    if !weight.is_finite() || weight <= 0.0 || !halvings.is_finite() {
        return 0.0;
    }
    weight * (-halvings.max(0.0)).exp2()
}

#[derive(Clone, Copy, Debug)]
pub struct Signal {
    pub weight: f64,
    pub observed_at: i64,
    pub half_life: Duration,
}

impl Signal {
    /// UTC seconds. A clock moving backwards cannot amplify an observation.
    pub fn at(self, now: i64) -> f64 {
        if self.half_life.is_zero() {
            return 0.0;
        }
        let age = now.saturating_sub(self.observed_at).max(0) as f64;
        decay(self.weight, age / self.half_life.as_secs_f64())
    }
}

pub fn independent_support<K: Eq + Hash>(
    now: i64,
    signals: impl IntoIterator<Item = (K, Signal)>,
) -> f64 {
    let mut strongest = HashMap::<K, f64>::new();
    for (group, signal) in signals {
        let current = strongest.entry(group).or_default();
        *current = current.max(signal.at(now));
    }
    // Stable accumulation, independent of SQL row and map iteration order.
    let mut weights: Vec<_> = strongest.into_values().collect();
    weights.sort_unstable_by(f64::total_cmp);
    weights.into_iter().sum()
}

/// Compare the expected gain with resistance and the cost of the action, in
/// the same units. The surplus fraction is available for graded effort, not a
/// probability. For example, an idle-work scheduler could supply decaying
/// user interest as gain and current load plus interruption risk as cost.
#[derive(Clone, Copy, Debug)]
pub struct Opportunity {
    pub gain: f64,
    pub cost: f64,
}

impl Opportunity {
    pub fn intensity(self) -> f64 {
        if self.gain.is_finite()
            && self.cost.is_finite()
            && self.cost >= 0.0
            && self.gain > self.cost
        {
            (self.gain - self.cost) / self.gain
        } else {
            0.0
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeated_observations_are_not_independent() {
        assert_eq!(decay(2.0, 0.0), 2.0);
        assert_eq!(decay(2.0, -3.0), 2.0);
        assert_eq!(decay(2.0, 1.0), 1.0);
        assert_eq!(decay(2.0, 2.0), 0.5);
        assert_eq!(decay(f64::NAN, 1.0), 0.0);
        assert_eq!(decay(2.0, f64::NAN), 0.0);
        assert_eq!(decay(-1.0, 1.0), 0.0);

        let old = Signal {
            weight: 2.,
            observed_at: 0,
            half_life: Duration::from_secs(10),
        };
        let fresh = Signal {
            weight: 1.25,
            observed_at: 10,
            ..old
        };
        assert_eq!(old.at(-10), 2.);
        assert_eq!(old.at(10), 1.);
        assert_eq!(
            independent_support(10, [(1, old), (1, fresh), (1, fresh), (2, old)]),
            2.25
        );
        assert_eq!(old.at(i64::MAX), 0.);
        assert_eq!(
            Signal {
                half_life: Duration::ZERO,
                ..old
            }
            .at(0),
            0.
        );
    }

    #[test]
    fn a_different_domain_can_choose_both_whether_and_how_much() {
        let interest = Signal {
            weight: 4.,
            observed_at: 100,
            half_life: Duration::from_secs(60),
        };
        let effort = |time, interruption| {
            Opportunity {
                gain: interest.at(time),
                cost: interruption,
            }
            .intensity()
        };
        assert_eq!(effort(100, 5.), 0.);
        assert_eq!(effort(100, 1.), 0.75);
        assert_eq!(effort(160, 1.), 0.5);
        assert_eq!(effort(220, 1.), 0.);
        assert_eq!(effort(100, f64::NAN), 0.);
        assert_eq!(effort(100, -1.), 0.);
    }
}
