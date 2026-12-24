// SPDX-License-Identifier: AGPL-3.0-only

//! The rerank budget.
//!
//! The design (§9.7): tier 2 reranks the top `K ∈ [20, 100]` candidates,
//! and the rerank has an 80 ms sub-budget of a 200 ms p95 total. When the
//! candidates do not fit the budget, `K` is reduced — "exceeding the 80 ms
//! sub-budget binary-searches K downward, then falls back to tier 1 with a
//! note in `--explain`".
//!
//! The rule this module implements is the first half of that sentence: the
//! **largest prefix** of the candidates whose estimated cost fits the
//! budget. The fallback is the caller's: this crate says how many pairs
//! fit, and the caller says in `--explain` that it reranked fewer than it
//! wanted.

/// The tier-2 sub-budget of the design: 80 ms of a 200 ms p95 total.
pub const DEFAULT_BUDGET_US: u64 = 80_000;

/// The cost of reranking one pair.
///
/// The estimate is a fixed cost per pair plus a cost per token, because a
/// cross-encoder's cost is dominated by the tokens it reads: a 512-token
/// pair is not the same work as a 32-token pair. The numbers are a
/// starting point, not a measurement — §11 is where they get measured,
/// and the caller may replace the model.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CostModel {
    /// The fixed cost of one pair, in microseconds.
    pub base_us: u32,
    /// The cost per token of the pair, in microseconds.
    pub per_token_us: u32,
}

impl Default for CostModel {
    fn default() -> Self {
        Self::DEFAULT
    }
}

impl CostModel {
    /// The starting cost model.
    ///
    /// These numbers are MEASURED, not guessed: a cross-encoder pair of
    /// about 120 tokens took 14.4 ms on the host that measured it (a
    /// pure-Rust ONNX engine, threaded, on an AMD64 laptop, 2026-11-11),
    /// and the budget's whole job is to keep the tier inside its 80 ms
    /// sub-budget. A model that guessed a hundredth of the real cost
    /// would let the tier spend twenty times the budget it was given, and
    /// the budget would be a decoration.
    ///
    /// The caller may replace the model for a machine or a model that
    /// differs; what the default must not be is an optimism.
    pub const DEFAULT: Self = Self {
        base_us: 2_500,
        per_token_us: 100,
    };

    /// The estimated cost of one pair, in microseconds.
    pub fn pair_cost(&self, query_tokens: usize, passage_tokens: usize) -> u32 {
        let tokens = query_tokens.saturating_add(passage_tokens);
        let per_token = tokens.min(u32::MAX as usize) as u32;
        self.base_us
            .saturating_add(self.per_token_us.saturating_mul(per_token))
    }
}

/// How many of the top candidates fit the budget.
///
/// `costs` is the estimated cost of each candidate, in the order the
/// candidates are ranked — the best candidate first. The answer is the
/// largest prefix whose total cost is within `budget_us`.
///
/// The rules:
///
/// * the prefix never exceeds the budget, whatever the costs are;
/// * it is the largest prefix that fits — one candidate short of the
///   budget is a candidate that was reranked for nothing;
/// * a cost of zero is a candidate that is free, and it is taken: the loop
///   is over a finite slice, so a free candidate cannot make it spin.
///
/// A candidate that does not fit ends the prefix: the candidates are
/// ranked, so reranking the tenth and skipping the ninth would reorder the
/// result set.
pub fn plan_rerank_budget(costs: &[u32], budget_us: u64) -> usize {
    let mut spent = 0u64;
    let mut taken = 0usize;
    for &cost in costs {
        let cost = u64::from(cost);
        if spent.saturating_add(cost) > budget_us {
            break;
        }
        spent += cost;
        taken += 1;
    }
    taken
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The prefix never exceeds the budget.
    #[test]
    fn the_budget_is_never_exceeded() {
        let costs = [10u32, 20, 30, 40];
        for budget in [0u64, 1, 9, 10, 30, 60, 99, 100, 1000] {
            let taken = plan_rerank_budget(&costs, budget);
            let spent: u64 = costs[..taken].iter().map(|&c| u64::from(c)).sum();
            assert!(spent <= budget, "{spent} > {budget} with {taken} taken");
        }
    }

    /// The prefix is the largest one that fits.
    #[test]
    fn the_largest_prefix_that_fits_is_taken() {
        let costs = [10u32, 20, 30, 40];
        assert_eq!(plan_rerank_budget(&costs, 0), 0);
        assert_eq!(plan_rerank_budget(&costs, 9), 0);
        assert_eq!(plan_rerank_budget(&costs, 10), 1);
        assert_eq!(plan_rerank_budget(&costs, 29), 1);
        assert_eq!(plan_rerank_budget(&costs, 30), 2);
        assert_eq!(plan_rerank_budget(&costs, 60), 3);
        assert_eq!(plan_rerank_budget(&costs, 100), 4);
        assert_eq!(plan_rerank_budget(&costs, 1_000), 4);
    }

    /// A free candidate is taken, and it does not make the loop spin.
    #[test]
    fn a_zero_cost_is_taken() {
        let costs = [0u32, 0, 5, 0];
        assert_eq!(plan_rerank_budget(&costs, 5), 4);
        assert_eq!(plan_rerank_budget(&costs, 4), 2);
        assert_eq!(plan_rerank_budget(&costs, 0), 2);
        assert_eq!(plan_rerank_budget(&[], 1_000), 0);
    }

    /// The plan is a prefix: it is never a hole in the middle.
    #[test]
    fn the_plan_is_a_prefix() {
        let costs = [100u32, 1, 100];
        let taken = plan_rerank_budget(&costs, 101);
        assert_eq!(taken, 2);
    }

    /// The cost model grows with the tokens and never overflows.
    #[test]
    fn the_cost_model_grows_with_the_tokens() {
        let model = CostModel::DEFAULT;
        let short = model.pair_cost(10, 20);
        let long = model.pair_cost(100, 200);
        assert!(long > short);
        assert_eq!(model.pair_cost(0, 0), model.base_us);
        // A pair with more tokens than fit in a u32 does not wrap around.
        let huge = model.pair_cost(usize::MAX, usize::MAX);
        assert!(huge >= model.base_us);
    }
}
