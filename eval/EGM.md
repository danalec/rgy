# eval

## Overview

The evaluation corpus, the query sets, and the harness that measures them.

The house rule is written down:

> A component is retained in the default path only if, on held-out queries
> never used for tuning, with host+date recorded and a passing >20% gate:
> quality (d-nDCG@10 >= +0.020 and d-MRR >= +0.020 with non-overlapping
> bootstrap 95% CIs, on >= 2 of 6 query sets, and no slice regressing by
> more than -0.010 nDCG@10), latency, cost and freshness.

This directory is the instrument that rule needs. Without one, "only keep
what the eval proves" is a slogan; with one, it is a command that says
KEEP or KILL and shows the numbers that decided it.

**There are TWO corpora here, and the difference between them is the
whole point.** `corpus/` is SYNTHETIC: generated text, written for this
repository, here so the harness is runnable and testable. A number measured
on it says the harness works; it says nothing about retrieval, and every
report says so in its header.

`real-corpus/` is REAL: **SciFact** from BEIR — 5,183 scientific
abstracts and the graded judgements (qrels) that ship with the benchmark.
The judgements are a THIRD PARTY's, which is the reason the corpus is
worth anything: a corpus whose grades were written by the same hand that
writes the system measures the system against itself. The real query sets
are partitioned by the vocabulary overlap they ACTUALLY have with their
targets — 120 keyword queries (mean 0.62) and 41 paraphrase queries (mean
0.12) — and the harness prints the overlap beside the table, so a set that
claims to be a paraphrase set and is not is visible in the report.

## Subdirectories & Boundaries

- `corpus/` — the documents themselves, and the manifest that names them. It
  is **data**, out of the contract scope (`.egmrc`'s `scope`), so it carries
  no contract of its own: a contract inside a corpus would be a file the
  corpus's manifest does not list, and the index would then hold more records
  than the corpus has documents — which the harness refuses to measure.

## Interface

- `corpus.toml` — the corpus manifest: every document's path, its SHA-256
  and its licence.
- `queries/keywords.toml` — the queries whose words ARE in the documents
  that answer them.
- `queries/paraphrase.toml` — the queries whose words are NOT.
- `queries/structured.toml` — the queries asked on the knowledge surface.
- `real-corpus.toml` — the REAL corpus's manifest, of the same shape.
- `real-corpus/` — the REAL documents (SciFact).
- `queries-real/keywords.toml`, `queries-real/paraphrase.toml` — the REAL
  query sets, with the third party's graded judgements.
- `build-real-corpus.py` — the builder that fetches SciFact and writes the
  manifest. It writes the documents with LF **explicitly**, on every
  platform, because the manifest's digests are over bytes.
- `../scripts/eval-retrieval.py` — the harness: the six configurations, the
  metrics, the decision rule.

## Invariants

- `[../scripts/eval-retrieval.py]` — the rule has FOUR clauses and the
  instrument measures all four: quality, latency, cost and freshness. A
  clause that is not measured says `NOT MEASURED` and the reason, so its
  absence is a decision and not an oversight.
- `[../scripts/eval-retrieval.py]` — the MODEL GUARD refuses to measure
  when the index's `models.txt` and the status's model disagree: the dense
  arm would measure the wrong signal, and a number about another system
  is worse than no number. The report header names the model the dense arm
  used, so a number can never be read without it.
- `[../scripts/eval-retrieval.py]` — the MODEL DIGEST GUARD hashes the
  installed weights and refuses when they do not hash to the digest the
  index's own `models.txt` pins. The ids can agree, the status can agree
  and the weights can still not be the model the index claims to hold --
  a model that was corrupted, truncated or replaced makes every number in
  the report a number about garbage, and the harness would not know.
- `[../scripts/eval-retrieval.py]` — the evaluation runs on BOTH hosts.
  The design asks for two hosts minimum, and the recipe is in
  `eval/2026-11-11_CROSS_HOST_REPORT.md`: the models are installed INSIDE
  the index (`models.txt` plus the `models/` tree), the corpus is synced
  with `--root eval/real-corpus --index <dir>`, and the harness is then
  asked for the same decision with `--skip-sync`. The quality numbers
  reproduce across hosts (the rankings are the same to three decimals on
  the sets that decide the verdict) and the latency numbers are the
  host's own, which is what the design's per-host rule says. Measured
  2026-11-11: Windows and the CachyOS box reach the SAME verdict, and
  the tier's own criterion (≤ 200 ms of warm p95) fails on both
  (430.6 ms and 379.6 ms).
- `[../scripts/eval-retrieval.py]` — the INCREMENTALITY probe measures the
  design's phase-2 criterion: "1-file change in a 250 k-file corpus ⇒
  ≤ 1 extract (instrumented counter, no whole-volume reindex)". The
  counter was in the indexer and nowhere a reader could see, so the
  criterion could not be checked by anybody; the sync's summary now
  names the extract count (in the text and in the JSON), and the probe
  asks the question on a corpus it builds itself — sync, change ONE
  file, sync again, and read how many files the second run extracted.
  The probe's corpus is small on purpose: the criterion is about what a
  change costs, not about how big the corpus is.
- `[../scripts/eval-retrieval.py]` — the SHAPE GUARD refuses to measure an
  index whose file count is not the corpus's document count. An index that
  holds the corpus more than once computes its lexical statistics over
  all the copies -- the document frequency, the average document length --
  so the ranking it gives is not the ranking of the corpus. Measured on
  2026-11-11: a SciFact index built that way measured the BM25 baseline
  at nDCG@10 0.501 where a clean index gives 0.808, and the dense arm
  appeared to win by +0.214 when it had won nothing.
- `[../scripts/eval-retrieval.py]` — the WARM p95 is MEASURED, against a
  resident server (`searchctl serve`): the index, the model and the graph
  are opened ONCE and every question goes down the same pipe, so the
  number is what a reader waits for when the model is already in memory.
  The answer is the same `rgy.result.v1` document the command line's
  `--json` writes, so the warm number and the cold number are about the
  same thing. The spread is printed next to the p95 — a p95 without the
  spread is a rumour.
- `[../scripts/eval-retrieval.py]` — the warm measurement runs the
  CONFIGURATION's flags, not the mode alone: a configuration that adds
  the rerank tier runs the tier, and a warm number that left the tier out
  would be a number about a different system than the one the cold
  numbers measured.
- `[../scripts/eval-retrieval.py]` — the design's own criterion for the
  rerank tier ("hybrid p95 ≤ 200 ms with reranker", phase 4) is CHECKED
  where the number lives: the warm p95, on the configuration that has
  the tier. A criterion that only fired on the tier's own configuration
  would be a criterion that never fired; and a criterion observed by
  hand is a criterion the next run does not enforce.
- `[../scripts/eval-retrieval.py]` — the LATENCY clause names what it
  measured: the command line's per-invocation start-up, with the page
  cache WARM. The design's own cold start — the first run after a daemon
  restart AND a disk-cache flush — is NOT MEASURED (the harness does not
  flush the page cache), and the report says so in the verdict rather
  than letting a warm number carry a cold name: the design's words are
  "a 'cold' measurement with a hot page cache is a warm measurement with
  a different label". The warm p95 — the resident daemon's — is the
  number the resident server answers, and the two are printed together:
  a gate that is not measured is not a gate that is passed.
- `[../scripts/eval-retrieval.py]` — the COST clause measures the index's
  bytes on disk (the model's, the vector segment's and the rest), the
  ratio `total / (total - vector_segment_bytes)` against the design's 2x,
  and the peak resident memory of a query process against the RAM
  ceiling. The energy half stays `NOT MEASURED`: there is no power meter
  on the measurement host.
- `[../scripts/eval-retrieval.py]` — the FRESHNESS clause is measured by a
  controlled deletion probe: a corpus the probe builds itself in a
  temporary directory, a positive control (the marker document must be
  returned before the deletion, or the probe cannot prove it
  disappeared), and then the deletion and the re-sync. The number is
  reported as coming from a CONTROLLED corpus, not from the corpus under
  evaluation.
- `[../scripts/eval-retrieval.py]` — the verdict names the clause that
  killed the candidate, and its exit codes are 0 for KEEP, 1 for KILL and
  2 for a refusal or a harness failure.
- `[../scripts/eval-retrieval.py]` — `--self-test` runs the harness's own
  pure logic over fixtures it builds itself, with no corpus and no
  binary, and prints one line per case and a count. It exits non-zero if
  a case fails.
- `[corpus.toml]` — the manifest's SHA-256 of every file is CHECKED before
  anything is measured. A corpus whose files have moved is a corpus whose
  judgements may no longer hold, and a measurement taken against it would
  be a number about nothing.
- `[corpus.toml]` — the files are the SAME BYTES on every disk. The
  `.gitattributes` rules name `*.md` and `*.txt` as LF, because a hash is a
  hash of bytes and a checkout that rewrote the endings would make the
  corpus's own manifest refuse it on one host and not on another.
- `[build-real-corpus.py]` — the real corpus's documents are written with LF
  on every platform, whatever the platform writes. Git normalises them in
  the index, so digests taken over CRLF bytes name a file a fresh checkout
  does not have — the corpus was correct on the machine that built it and
  wrong everywhere else, which is the failure mode the digests exist to
  catch.
- `[queries/paraphrase.toml]` — the queries share NO content word with the
  documents they are supposed to paraphrase, and the harness MEASURES the
  overlap and prints it beside the table. A "paraphrase" query that shares
  half its vocabulary is answered by the lexical arm for the wrong reason.
- `[queries/keywords.toml]` — the judgements include grades of ZERO. A
  metric computed over only the relevant documents cannot say whether the
  ranker put the irrelevant ones at the bottom, and that is most of what a
  ranker is judged on.
- `[../scripts/eval-retrieval.py]` — the bootstrap is over the QUERIES,
  with the same resampled queries for both configurations: the two answers
  to one query are paired, and an unpaired bootstrap would measure the
  noise between two samples rather than the difference between two
  systems. The seed is FIXED, so the same queries and the same seed give
  the same interval.
- `[../scripts/eval-retrieval.py]` — the host and the date are recorded
  beside every number, because "a measurement without host+date is a
  rumour", and so is the BUILD, because the build decides the latency and
  not the quality: the same decision in a debug build failed the latency
  clause with a cold p95 of 2101 ms and carried the SAME quality numbers
  to the third decimal.
- `[../scripts/eval-retrieval.py]` — a latency verdict is a verdict about a
  RELEASE build, so the run passes `--bin target/release/searchctl`. The
  harness's default is the debug binary, and a debug latency number fails
  the cold-start clause for a reason that has nothing to do with the
  product.

## Side Effects

- None. The harness reads the corpus and writes an index under `.dev/`.

## Verification

- Run: `cargo test --workspace --no-fail-fast --locked`

The harness itself is run by hand, and by the CI job:

```text
python scripts/eval-retrieval.py measure --bin target/debug/searchctl
python scripts/eval-retrieval.py decide --bin target/debug/searchctl --baseline 2 --candidate 4
```
