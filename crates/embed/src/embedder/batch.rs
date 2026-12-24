// SPDX-License-Identifier: AGPL-3.0-only

//! The batch planner.
//!
//! The design (§9.3): pending chunks are sorted by token length, packed
//! into batches with `batch_tokens <= 8192` and `batch_size <= 64`, and
//! every row of a batch is right-padded to the **batch** maximum — not to
//! the global maximum. Padding to the global maximum would make a batch of
//! short chunks pay for the longest chunk in the whole run; padding to the
//! batch maximum saves 40–60% of the padded tokens, and attention cost is
//! roughly quadratic in length.
//!
//! The planner is a pure function over token lengths. That is deliberate:
//! it is the part of the embedding path that can be tested without a
//! model, without a runtime and without a corpus, and it is the part where
//! a bug costs the most (a bad plan is a slow index, and a wrong plan is
//! vectors computed against the wrong padding).

use alloc::vec::Vec;

/// The padded-token budget of one batch: `rows * longest_row <= 8192`.
pub const DEFAULT_BATCH_TOKENS: u32 = 8192;

/// The largest number of rows in one batch.
pub const DEFAULT_BATCH_SIZE: u32 = 64;

/// One batch of inputs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Batch {
    /// The indices of the inputs in this batch, in the order they were
    /// packed: shortest first.
    pub items: Vec<usize>,
    /// The length every row of the batch is padded to: the longest input in
    /// the batch.
    pub pad_len: usize,
}

impl Batch {
    /// How many rows the batch has.
    pub fn rows(&self) -> usize {
        self.items.len()
    }

    /// How many padded tokens the batch carries: the rows times the padding
    /// length. This is the number the budget is about.
    pub fn padded_tokens(&self) -> usize {
        self.rows() * self.pad_len
    }

    /// Whether the batch fits the budget.
    ///
    /// A single input longer than the budget cannot fit any budget — it
    /// is longer than the window the budget describes — and it is placed
    /// in a batch of its own, which this reports as *not* within budget.
    /// The caller truncates such an input before it reaches the planner.
    pub fn within_budget(&self, batch_tokens: u32) -> bool {
        (self.padded_tokens() as u64) <= u64::from(batch_tokens)
    }
}

/// Plans the batches for a set of inputs.
///
/// `lengths` is the token length of every input, in input order. The plan
/// is a set of batches whose `items` are indices into `lengths`: every
/// input appears in exactly one batch, and inside a batch the inputs are
/// ordered by length.
///
/// The rules, in order:
///
/// 1. the inputs are sorted by length (ties keep the input order);
/// 2. a batch holds at most `batch_size` rows;
/// 3. a batch's padded size — `rows * longest row` — is at most
///    `batch_tokens`;
/// 4. a batch is closed only when the next input would break a rule, so
///    the batches are as full as the rules allow.
pub fn plan_batches(lengths: &[usize], batch_tokens: u32, batch_size: u32) -> Vec<Batch> {
    if lengths.is_empty() || batch_tokens == 0 || batch_size == 0 {
        return Vec::new();
    }

    let mut order: Vec<usize> = (0..lengths.len()).collect();
    order.sort_by(|&a, &b| lengths[a].cmp(&lengths[b]).then(a.cmp(&b)));

    let budget = u64::from(batch_tokens);
    let max_rows = u64::from(batch_size);
    let mut batches: Vec<Batch> = Vec::new();
    let mut current: Vec<usize> = Vec::new();
    let mut current_max = 0usize;

    for &index in &order {
        let length = lengths[index];
        let next_rows = current.len() as u64 + 1;
        let next_max = current_max.max(length);
        if !current.is_empty()
            && (next_rows > max_rows || next_rows.saturating_mul(next_max as u64) > budget)
        {
            batches.push(Batch {
                items: core::mem::take(&mut current),
                pad_len: current_max,
            });
            current_max = 0;
        }
        if current.is_empty() && (length as u64) > budget {
            // One input is longer than the whole budget: it cannot share a
            // batch with anything, and it cannot fit one either. It goes
            // in a batch of its own, and `Batch::within_budget` says so.
            batches.push(Batch {
                items: Vec::from([index]),
                pad_len: length,
            });
            continue;
        }
        current.push(index);
        current_max = current_max.max(length);
    }
    if !current.is_empty() {
        batches.push(Batch {
            items: current,
            pad_len: current_max,
        });
    }
    batches
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    /// Every input is planned exactly once.
    #[test]
    fn every_input_is_planned_once() {
        let lengths = [40usize, 12, 300, 7, 128, 64, 5, 512];
        let batches = plan_batches(&lengths, DEFAULT_BATCH_TOKENS, DEFAULT_BATCH_SIZE);
        let mut seen: Vec<usize> = Vec::new();
        for batch in &batches {
            seen.extend_from_slice(&batch.items);
        }
        seen.sort_unstable();
        assert_eq!(seen, vec![0, 1, 2, 3, 4, 5, 6, 7]);
    }

    /// A batch holds at most `batch_size` rows.
    #[test]
    fn the_batch_size_is_respected() {
        let lengths: [usize; 200] = [10; 200];
        let batches = plan_batches(&lengths, DEFAULT_BATCH_TOKENS, 16);
        for batch in &batches {
            assert!(batch.rows() <= 16);
        }
        assert!(batches.len() > 1);
    }

    /// The padded size of a batch stays inside the budget.
    #[test]
    fn the_padding_is_bounded() {
        let lengths = [40usize, 12, 300, 7, 128, 64, 5, 512, 511, 510];
        let batches = plan_batches(&lengths, DEFAULT_BATCH_TOKENS, DEFAULT_BATCH_SIZE);
        for batch in &batches {
            assert!(
                batch.within_budget(DEFAULT_BATCH_TOKENS),
                "{batch:?} exceeds the budget"
            );
            assert_eq!(batch.padded_tokens(), batch.rows() * batch.pad_len);
        }
    }

    /// A tight budget forces the batches apart, and the padded size never
    /// exceeds it.
    #[test]
    fn a_tight_budget_splits_the_batches() {
        let lengths = [100usize, 100, 100, 100];
        let batches = plan_batches(&lengths, 400, 64);
        assert_eq!(batches.len(), 1);
        assert_eq!(batches[0].rows(), 4);
        let batches = plan_batches(&lengths, 300, 64);
        assert_eq!(batches.len(), 2);
        assert_eq!(batches[0].rows(), 3);
        for batch in &batches {
            assert!(batch.within_budget(300));
        }
    }

    /// A row is padded to the **batch** maximum, not to the global one: a
    /// batch of short chunks does not pay for the longest chunk in the run.
    #[test]
    fn the_padding_is_to_the_batch_maximum() {
        let lengths = [10usize, 12, 14, 4096];
        let batches = plan_batches(&lengths, DEFAULT_BATCH_TOKENS, DEFAULT_BATCH_SIZE);
        let short = &batches[0];
        assert_eq!(short.rows(), 3);
        assert_eq!(short.pad_len, 14);
        assert_eq!(short.padded_tokens(), 42);
        let long = &batches[1];
        assert_eq!(long.pad_len, 4096);
    }

    /// Inside a batch the inputs are ordered by length, and the ties keep
    /// the input order.
    #[test]
    fn the_order_inside_a_batch_is_the_length_order() {
        let lengths = [40usize, 12, 300, 7, 128, 64, 5, 512];
        let batches = plan_batches(&lengths, DEFAULT_BATCH_TOKENS, DEFAULT_BATCH_SIZE);
        for batch in &batches {
            for pair in batch.items.windows(2) {
                let (a, b) = (pair[0], pair[1]);
                assert!(
                    lengths[a] < lengths[b] || (lengths[a] == lengths[b] && a < b),
                    "batch {batch:?} is not in length order"
                );
            }
        }
    }

    /// The batches are as full as the rules allow: a batch is closed only
    /// because the next input would break one of them.
    #[test]
    fn the_batches_are_full() {
        let lengths = [10usize, 11, 12, 13, 14, 15, 16, 17];
        let batches = plan_batches(&lengths, 64, 4);
        assert!(batches.len() > 1);
        for (i, batch) in batches.iter().enumerate() {
            let Some(next) = batches.get(i + 1) else {
                break;
            };
            let next_length = lengths[next.items[0]];
            let rows = batch.rows() as u64 + 1;
            let longest = batch.pad_len.max(next_length) as u64;
            assert!(
                rows > 4 || rows.saturating_mul(longest) > 64,
                "batch {i} could have taken one more input"
            );
        }
    }

    /// An input longer than the whole budget gets a batch of its own, and
    /// the batch says it does not fit.
    #[test]
    fn an_oversized_input_is_refused_by_the_budget() {
        let lengths = [10usize, 5000];
        let batches = plan_batches(&lengths, 1024, 64);
        let oversized = batches.last().expect("the oversized input is planned");
        assert_eq!(oversized.items, vec![1]);
        assert!(!oversized.within_budget(1024));
    }

    /// Nothing to plan is an empty plan, not a panic.
    #[test]
    fn an_empty_plan_is_empty() {
        assert!(plan_batches(&[], DEFAULT_BATCH_TOKENS, DEFAULT_BATCH_SIZE).is_empty());
        assert!(plan_batches(&[10], 0, DEFAULT_BATCH_SIZE).is_empty());
        assert!(plan_batches(&[10], DEFAULT_BATCH_TOKENS, 0).is_empty());
    }
}
