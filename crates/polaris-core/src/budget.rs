use serde::{Deserialize, Serialize};
use ts_rs::TS;

/// Optional user-selected task limits. None means no Polaris-imposed limit.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, TS)]
#[serde(deny_unknown_fields)]
pub struct Budget {
    #[serde(deserialize_with = "crate::settings::required_option")]
    pub max_tokens: Option<u64>,
    #[serde(deserialize_with = "crate::settings::required_option")]
    pub max_wall_clock_secs: Option<u64>,
    #[serde(deserialize_with = "crate::settings::required_option")]
    pub max_steps: Option<u64>,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, TS)]
pub struct BudgetUsage {
    pub tokens_used: u64,
    pub wall_clock_secs: u64,
    pub steps: u64,
}

impl BudgetUsage {
    pub fn pct_of(&self, budget: &Budget) -> u8 {
        let ratios = [
            ratio(self.tokens_used, budget.max_tokens),
            ratio(self.wall_clock_secs, budget.max_wall_clock_secs),
            ratio(self.steps, budget.max_steps),
        ];
        ratios.into_iter().fold(0u8, u8::max)
    }

    pub fn exhausted(&self, budget: &Budget) -> bool {
        budget.max_tokens.is_some_and(|max| self.tokens_used >= max)
            || budget
                .max_wall_clock_secs
                .is_some_and(|max| self.wall_clock_secs >= max)
            || budget.max_steps.is_some_and(|max| self.steps >= max)
    }
}

fn ratio(used: u64, max: Option<u64>) -> u8 {
    let Some(max) = max else {
        return 0;
    };
    if max == 0 {
        return 100;
    }
    let pct = (used as u128 * 100) / max as u128;
    pct.min(100) as u8
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_explicit_limits_stop_a_task() {
        let usage = BudgetUsage {
            tokens_used: 2_000_000,
            wall_clock_secs: 7200,
            steps: 600,
        };
        assert!(!usage.exhausted(&Budget::default()));
        assert_eq!(usage.pct_of(&Budget::default()), 0);
        for budget in [
            Budget {
                max_tokens: Some(2_000_000),
                ..Budget::default()
            },
            Budget {
                max_wall_clock_secs: Some(7200),
                ..Budget::default()
            },
            Budget {
                max_steps: Some(600),
                ..Budget::default()
            },
        ] {
            assert!(usage.exhausted(&budget));
            assert_eq!(usage.pct_of(&budget), 100);
        }
    }
}
