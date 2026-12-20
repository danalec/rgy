# crates/embed/src/rerank

## Overview

The rerankers, the budget and the tier rule.

`null` is the default build: tier 1 is RRF fusion alone, and the fusion
belongs to the planner, so the null reranker is the tier-1 answer — it has
no tier to offer and it declines to score.

`cross_encoder` is tier 2, behind the `onnx` feature: the cross-encoder
over the top candidates, inside a budget. The crate owns the part that
bounds it — how many of the top candidates are reranked — and the host owns
the runtime that does the scoring.

The tier is MEASURED, and the measurement did not keep it: on the real
corpus (SciFact, release build, both models installed inside the index) the
tier's d-nDCG@10 against the same hybrid without it is **-0.017** on the
keyword set and **-0.012** on the paraphrase set, with overlapping 95%
CIs. It is behind `--rerank` and it stays there.

`budget` is that part, as a pure function: a per-pair cost and a budget in
microseconds in, a number of candidates out. `tier` is the rule that says
which tier a query is answered at.

## Interface

- `[null.rs:NullReranker]` — the reranker that always declines.
- `[cross_encoder.rs:CrossEncoderReranker]` — the tier-2 reranker; `new`
  takes the backend, the passage source and the card, `with_budget` takes
  the sub-budget and `K` too.
- `[cross_encoder.rs:CrossEncoderReranker::planned]` — how many of the
  candidates would be reranked, computed without reranking them, so the
  caller can put it in `--explain`.
- `[ltr_onnx.rs:NativeLtrReranker]` — clean-room `#![no_std]` ONNX runner (behind `onnx`)
  evaluating `assets/models/multilingual_ltr_v1.onnx` in sub-millisecond batch
  mode with exact `f32` parity against `rgy_core::ltr::MULTILINGUAL_V1`.
- `[budget.rs:plan_rerank_budget]` — the largest prefix of the candidates
  that fits the budget.
- `[budget.rs:CostModel]` — the estimate of what one pair costs.
- `[budget.rs:DEFAULT_BUDGET_US]` — the tier-2 sub-budget: 80 ms.
- `[tier.rs:select_tier]`, `[tier.rs:Tier]`, `[tier.rs:TierRequest]` — the
  tier rule and what the caller asked for.
- `[tier.rs:clamp_k]`, `[tier.rs:to_rerank_tier]` — the `K` clamp and the
  mapping onto the core's tier vocabulary.
- `[tier.rs:RERANK_K_MIN]`, `[tier.rs:RERANK_K_MAX]`,
  `[tier.rs:RERANK_K_DEFAULT]` — `K ∈ [20, 100]`, default 50.

## Invariants

- `[null.rs:NullReranker::score_pairs]` — the call is refused with
  `Unsupported` and the caller's buffer is left as it was.
- `[budget.rs:plan_rerank_budget]` — the prefix never exceeds the budget,
  whatever the costs are.
- `[budget.rs:plan_rerank_budget]` — the prefix is the largest one that
  fits; one candidate short of the budget is a candidate reranked for
  nothing.
- `[budget.rs:plan_rerank_budget]` — a cost of zero is a free candidate and
  it is taken; the loop is over a finite slice, so it cannot spin.
- `[budget.rs:plan_rerank_budget]` — the plan is a prefix: a candidate that
  does not fit ends it, because the candidates are ranked and reranking the
  tenth while skipping the ninth would reorder the result set.
- `[budget.rs:CostModel::pair_cost]` — the estimate grows with the tokens
  and never wraps around.
- `[tier.rs:select_tier]` — `--precision` is tier 3 whatever else was
  asked; `--rerank` is tier 2; everything else, including no flag at all,
  is tier 1.
- `[tier.rs:clamp_k]` — `K` stays in `[20, 100]`.
- `[cross_encoder.rs:CrossEncoderReranker::score_pairs]` — only a prefix is
  scored, and the candidates the budget did not reach keep the caller's
  scores.
- `[cross_encoder.rs:CrossEncoderReranker::score_pairs]` — a buffer that is
  too small is refused before anything is written.

## Side Effects

- None. The budget and the tier rule are pure; the reranker writes into the
  caller's buffer and calls the host's runtime, which is the host's
  business.

## Verification

- Run: `cargo test --workspace --no-fail-fast --locked`
