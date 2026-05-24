use serde::{Deserialize, Serialize};
use ts_rs::TS;

/// Hard limits enforced by the runtime regardless of agent decisions.
///
/// In unattended mode these are the safety net: when usage approaches the
/// budget we degrade (pipeline → blocking) to save tokens; on exhaustion
/// we halt and write a record for the user to review later.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, TS)]
pub struct Budget {
    pub max_tokens: u64,
    pub max_wall_clock_secs: u64,
    pub max_steps: u64,
    pub degrade_at_pct: u8,
}

impl Default for Budget {
    fn default() -> Self {
        Self {
            max_tokens: 1_000_000,
            max_wall_clock_secs: 60 * 60,
            max_steps: 500,
            degrade_at_pct: 80,
        }
    }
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

    pub fn should_degrade(&self, budget: &Budget) -> bool {
        self.pct_of(budget) >= budget.degrade_at_pct
    }

    pub fn exhausted(&self, budget: &Budget) -> bool {
        self.tokens_used >= budget.max_tokens
            || self.wall_clock_secs >= budget.max_wall_clock_secs
            || self.steps >= budget.max_steps
    }
}

fn ratio(used: u64, max: u64) -> u8 {
    if max == 0 {
        return 0;
    }
    let pct = (used as u128 * 100) / max as u128;
    pct.min(100) as u8
}
