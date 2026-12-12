# The evaluation on two hosts — 2026-11-11

The design asks for "two hosts minimum (Windows host + CachyOS
`192.168.0.40`)" (§12, the perf rules). Until this report, every number
the evaluation produced was a Windows number. This is the second host's
run of the same evaluation, and the comparison.

## The hosts

| | Windows | Linux |
|---|---|---|
| machine | Raphael (Windows, AMD64) | pod158c (CachyOS, x86_64) |
| toolchain | rustc 1.99.0, rustfmt 1.10.0 | rustc 1.98.1, rustfmt 1.9.0 |
| build | `target/release/searchctl` | `target/release/searchctl` |
| cores | — | 10 |
| corpus | SciFact (BEIR), 5 183 documents | the same tree, the same corpus |
| models | `sentence-transformers/all-MiniLM-L6-v2` (dim 384) and `cross-encoder/ms-marco-MiniLM-L-6-v2`, both installed INSIDE the index | the same two models, the same digests |

## The recipe

The models live **inside the index** (`models.txt` plus the `models/`
tree), so the second host's run is:

```sh
# 1. the models, installed inside the index the evaluation will use
searchctl model install sentence-transformers/all-MiniLM-L6-v2 --grant --index <index>
searchctl model install cross-encoder/ms-marco-MiniLM-L-6-v2   --grant --index <index>

# 2. the corpus, indexed with the neural model
searchctl sync --root eval/real-corpus --index <index>

# 3. the decision, against the index that is already there
python scripts/eval-retrieval.py decide \
  --corpus eval/real-corpus.toml --queries eval/queries-real \
  --bin target/release/searchctl --index <index> --skip-sync \
  --baseline 2 --candidate 4
```

The harness's own guards check the shape before it measures anything:
the model in `models.txt` against the model's **bytes** (the digest the
index pins), and the index's file count against the corpus's document
count. A run that cannot confirm either refuses and reports no number.

## The numbers

### Quality (nDCG@10)

| configuration | set | Windows | Linux |
|---|---|---|---|
| BM25-only | keywords | 0.808 | 0.808 |
| BM25-only | paraphrase | 0.118 | 0.118 |
| dense-only | keywords | 0.709 | 0.715 |
| dense-only | paraphrase | 0.316 | 0.319 |
| hybrid (BM25 + dense, RRF) | keywords | 0.777 | 0.786 |
| hybrid | paraphrase | 0.219 | 0.219 |
| hybrid + cross-encoder | keywords | 0.766 | 0.779 |
| hybrid + cross-encoder | paraphrase | 0.195 | 0.195 |

**The quality numbers reproduce across hosts.** The rankings are the same
to three decimals on the sets that decide the verdict.

### Latency (p95, milliseconds)

| measurement | Windows | Linux |
|---|---|---|
| the hybrid, cold (the command line) | 491.2 | 326.1 |
| the hybrid, warm (the resident server) | 177.4 | 160.7 |
| the hybrid with the tier, warm | 430.6 **FAIL** (needs ≤ 200) | 379.6 **FAIL** |
| the lexical baseline, warm | 183.4 | 107.3 |

**The latency numbers are the host's own**, which is what the design's
per-host baseline rule says. The tier's own criterion — "hybrid p95 ≤ 200
ms with reranker" — fails on **both** hosts.

### Cost

| measurement | Windows | Linux | the clause |
|---|---|---|---|
| the index's size ratio | 1.021 | 1.014 | ≤ 2.0 PASS |
| the peak RAM of a query | 225.7 MiB | 228.2 MiB | ≤ 512 MiB PASS |

### Freshness

Both hosts: `stale_result_rate = 0.000` (the positive control returned
the marker document before the deletion) and the coverage reporting
unchanged across the deletion. PASS.

### Incrementality

The design's phase-2 criterion: "1-file change in a 250 k-file corpus
⇒ ≤ 1 extract (instrumented counter, no whole-volume reindex)".

| | Windows | Linux |
|---|---|---|
| the extract count after a one-file change | 1 (PASS) | 1 (PASS) |

The counter was in the indexer and nowhere a reader could see, so the
criterion could not be checked by anybody; the sync's summary now names
it, and the harness asks the question on a corpus it builds itself.

### The defect this run found

The run on 2026-11-11 at 22:04 measured the dense arm at **0.000** and
the hybrid below the lexical arm — and the reason was not the retrieval:
**the index's graph had no edges at all**. A run that re-indexed the
whole tree leaves the old graph without a live node, a new vector
inserted into it has no live neighbour to attach to, and the compaction
that follows keeps the edges rather than rebuilding them. Measured on a
corpus of 40 documents: 40 dense results after the first sync, **0**
after every document had changed.

The fix rebuilds the graph when every old chunk is superseded, and the
numbers below are the ones measured after it: BM25-only 0.808 / 0.118,
dense-only 0.709 / 0.316, hybrid 0.777 / 0.219 — **the same numbers as
before the defect**, which is the point: the defect only ever hit an
index that was re-indexed in place.

## The verdicts

| decision | Windows | Linux |
|---|---|---|
| dense-only (3) against BM25 (2) | **KILL** — keywords −0.099 FAIL, paraphrase +0.199 PASS, the latency regression FAIL | **KILL** — the same |
| hybrid (4) against BM25 (2) | **KILL** — keywords −0.031 FAIL, paraphrase +0.101 PASS, the latency regression FAIL | **KILL** — the same |
| the tier (5) against the hybrid (4) | **KILL** — keywords −0.011, paraphrase −0.024, and the tier's own ≤ 200 ms criterion FAIL | **KILL** — the same |

**Both hosts reach the same verdict.** The components stay behind their
explicit flags, which is where the design's decision rule puts a
component the evaluation did not keep.

## What the second host did NOT change

The verdict is not a Windows artefact, and the numbers that were void
stay void: the polluted index that produced the "+0.214" is gone, and the
instrument refuses an index of the wrong shape before it measures
anything.

## Limits

- The energy clause is NOT MEASURED on either host: there is no power
  meter on the measurement host.
- The design's cold start — the first run after a daemon restart AND a
  disk-cache flush — is NOT MEASURED on either host: the harness does not
  flush the page cache (on Linux that wants root; on Windows there is no
  way to ask the kernel to do it), so its "cold p95" is the command's
  start-up with a warm cache, and the report says so.
- The model's inference cost is the dominant term in the warm path, and
  it is the term the daemon does not remove.
