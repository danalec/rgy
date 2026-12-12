# The evaluation corpus, the query sets, and the harness.

The house rule is written down:

> A component is retained in the default path only if, on held-out queries
> never used for tuning, with host+date recorded and a passing >20% gate:
> quality (d-nDCG@10 >= +0.020 and d-MRR >= +0.020 with non-overlapping
> bootstrap 95% CIs, on >= 2 of 6 query sets, and no slice regressing by
> more than -0.010 nDCG@10), latency, cost and freshness.

This directory is the instrument that rule needs. Without one, "only keep
what the eval proves" is a slogan; with one, it is a command that says
KEEP or KILL and shows the numbers that decided it.

## What is here

| path | what it is |
|---|---|
| `corpus.toml` | the corpus manifest: every document's path, its SHA-256 and its licence |
| `corpus/` | the documents themselves |
| `queries/keywords.toml` | the queries whose words ARE in the documents that answer them |
| `queries/paraphrase.toml` | the queries whose words are NOT — they say the same thing another way |
| `real-corpus.toml` | the REAL corpus's manifest: SciFact's documents, their SHA-256s and their licence |
| `real-corpus/` | the REAL documents: 5,183 scientific abstracts from BEIR's SciFact |
| `queries-real/keywords.toml` | the real keyword queries, and the graded judgements that come with them |
| `queries-real/paraphrase.toml` | the real paraphrase queries: 41 of them, with a mean vocabulary overlap of 0.12 |
| `build-real-corpus.py` | the builder that fetches SciFact and writes the manifest — the digests are over LF bytes, on every platform |
| `../scripts/eval-retrieval.py` | the harness: the six configurations, the metrics, the decision rule |

## Running it

```text
# the table
python scripts/eval-retrieval.py measure --bin target/debug/searchctl

# the decision, against a baseline
python scripts/eval-retrieval.py decide --bin target/debug/searchctl --baseline 2 --candidate 4
```

`decide` exits 0 when the candidate is KEPT and 1 when it is KILLED, so it
can be a CI gate.

## Two corpora: the synthetic one and the REAL one

`corpus/` is SYNTHETIC. It is generated text, written for this repository,
and it is here so the harness is runnable and testable. **A number measured
on it says the harness works; it says nothing about retrieval.** Every
report says so in its header, so a number cannot be quoted out of its
context.

`real-corpus/` is REAL: **SciFact** from BEIR — 5,183 scientific
abstracts, and the graded judgements (the qrels) that ship with the
benchmark. The judgements are a THIRD PARTY's, and that is the whole
point: a corpus whose grades were written by the same hand that writes the
system measures the system against itself. The queries are partitioned by
the overlap they ACTUALLY have with their target, and the harness prints
the overlap beside the table: 120 keyword queries (mean 0.62) and 41
paraphrase queries (mean 0.12).

To use another real corpus:

1. put its files under a root, with the licence each one carries;
2. list them in a manifest of the same shape, with the SHA-256 of each;
3. write the query sets with GRADED judgements — 3 for "about this", 2
   for "answers this", 1 for "about the subject", 0 for "does not answer
   this, and is graded so on purpose";
4. point the harness at it with `--corpus` and `--queries`.

Nothing else changes.

## The three ways a real measurement goes wrong

Each of these cost one wrong number, and each is now checked rather than
remembered:

- **The model must live INSIDE the index.** An index without a
  `models.txt` is not a degraded index — it is a DIFFERENT system: the CLI
  falls back to the built-in hashing embedder (`rgy-hash-v1`), the dense
  arm measures a distributional signal instead of a neural one, and the
  numbers collapse (measured on SciFact: dense-only nDCG@10 0.715 → 0.280,
  and the verdict flips from "quality passes" to "KILL"). Ask the index
  which model it holds: `rgy status --index <dir>` says "model:
  rgy-hash-v1" when the fallback is in use.
- **The build decides the latency, not the quality.** The same decision
  in a debug build failed the latency clause with a cold p95 of 2101 ms
  and carried the SAME quality numbers to the third decimal. Always pass
  `--bin target/release/searchctl` for a latency verdict: the harness's
  default is the debug binary, and a debug latency number fails the
  cold-start clause for a reason that has nothing to do with the product.
- **The corpus's bytes are the corpus's bytes.** The digests are over LF
  on every platform, and the builder writes LF explicitly: a checkout that
  rewrote the line endings would make the manifest refuse its own corpus
  on one host and not on another.

The full recipe, with the exact commands and the numbers each trap
produced, is in `.dev/EVAL-PROTOCOL.md`.

## The zero grades matter

A metric computed over only the relevant documents cannot say whether the
ranker put the irrelevant ones at the bottom, and that is most of what a
ranker is judged on. The grades of 0 are in the judgement set so the
metrics can see them.

## The paraphrase set is checked, not asserted

A "paraphrase" query that shares half its vocabulary with the document it
is supposed to paraphrase is not a paraphrase query: the lexical arm
answers it for the wrong reason, and the set measures nothing about
paraphrase.

So the harness **measures** the overlap between each query and its
target document and prints it beside the table. The keyword set is
expected to be near 1.00 and the paraphrase set near 0.00, and a
paraphrase set that has drifted is visible in the report rather than
quietly flattering the dense arm.

## The six configurations

| # | name | signals | rerank |
|---|---|---|---|
| 1 | exact-only | exact | — |
| 2 | bm25-only | lexical | — |
| 3 | dense-only | dense | — |
| 4 | bm25+dense+rrf | lexical+dense | — |
| 5 | hybrid+cross-encoder | lexical+dense | top 50 |
| 6 | hybrid+maxsim | lexical+dense | top 30 |

Configurations 5 and 6 are the same as 4 until a reranker is installed;
the ladder isolates each component's marginal contribution, and a tier
that cannot run is a tier that is measured as not running.

## The numbers the harness records

Recall@10, MRR and nDCG@10 per set and macro over the sets; the p95
latency; and the bootstrap 95% CI of the **difference** between two
configurations, over the queries.

The bootstrap is over the QUERIES, with the same resampled queries for
both configurations: the two answers to one query are paired, and an
unpaired bootstrap would measure the noise between two samples rather
than the difference between two systems. The seed is FIXED, so the same
queries and the same seed give the same interval — an interval that moves
between two runs of the same thing cannot rule on anything.

## The corpus is checked before anything is measured

The manifest's SHA-256 of every file is checked first. A corpus whose
files have moved is a corpus whose judgements may no longer hold, and a
measurement taken against it would be a number about nothing.
