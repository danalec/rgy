#!/usr/bin/env python3
"""Measure the retrieval quality of the six configurations, and decide.

The house rule is written down, and this script is the instrument it
needs:

    A component is retained in the default path only if, on held-out
    queries never used for tuning, with host+date recorded and a passing
    >20% gate:

    1. Quality: d-nDCG@10 >= +0.020 and d-MRR >= +0.020 with
       non-overlapping bootstrap 95% CIs, on >= 2 of 6 query sets, and no
       slice regresses by more than -0.010 nDCG@10.
    2. Latency: hybrid p95 <= 200 ms and no >20% p95 regression.
    3. Cost: index size <= 2x tier-1, RAM within the ceiling.
    4. Freshness: stale_result_rate == 0 and coverage reporting
       unchanged.

"A component is kept only if the eval proves it" is not a rule a reader
can follow without an instrument, and an instrument that reports a
number nobody can compare is not one. So this script:

  * runs the SIX configurations over the query sets and reports
    Recall@10, MRR and nDCG@10 for each, per set and macro;
  * bootstraps the DIFFERENCE between two configurations over the
    queries, so the CI belongs to the delta and not to the two numbers
    separately;
  * applies the decision rule -- all four clauses -- and says which
    clause it kept or killed the candidate on;
  * measures the COST clause on the index itself (the size split and
    the ratio, the peak RAM of a query process) and the FRESHNESS
    clause with a controlled deletion probe on a corpus the probe
    builds itself;
  * refuses to measure when the index's model list contradicts what
    the status reports, because the dense arm would then measure the
    wrong signal;
  * records the HOST and the DATE beside every number, because "a
    measurement without host+date is a rumour";
  * checks the corpus manifest's SHA-256 before it measures anything,
    because a corpus whose files have moved is a corpus whose judgements
    may no longer hold.

A number that was not measured is never printed: every absence says
NOT MEASURED and the reason.

    # measure and print the table
    python scripts/eval-retrieval.py measure --bin target/debug/searchctl

    # decide: is the hybrid worth keeping over BM25 alone?
    python scripts/eval-retrieval.py decide --bin target/debug/searchctl \\
        --baseline 2 --candidate 4

    # prove the harness's own pure logic, on fixtures it builds itself
    python scripts/eval-retrieval.py --self-test

The corpus this measures is SYNTHETIC by default, and the report says so
in its own header. A number taken on synthetic text says the harness
works; it says nothing about retrieval. The rule is the opposite of the
one above: a component is kept only if it helps on a REAL corpus, and
this corpus can never be that.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import math
import os
import platform
import random
import subprocess
import sys
import tempfile
import time
import tomllib
from dataclasses import dataclass, field
from pathlib import Path

# The six configurations, in the ladder's order. The SIGNALS column says
# which arms run, and the RERANK column says which tier follows.
#
# Why the ladder: without #1-#3 a gain in #4-#6 cannot be attributed.
# A hybrid that beats BM25 might be beating it because of the dense arm,
# or because of the fusion, or because of the candidate width.
CONFIGS: list[dict] = [
    {"id": 1, "name": "exact-only", "flags": [], "signals": "exact", "rerank": "-"},
    {"id": 2, "name": "bm25-only", "flags": ["--lexical"], "signals": "lexical", "rerank": "-"},
    {"id": 3, "name": "dense-only", "flags": ["--semantic"], "signals": "dense", "rerank": "-"},
    {"id": 4, "name": "bm25+dense+rrf", "flags": ["--hybrid"], "signals": "lexical+dense", "rerank": "-"},
    {"id": 5, "name": "hybrid+cross-encoder", "flags": ["--hybrid", "--rerank", "--rerank-top", "50"], "signals": "lexical+dense", "rerank": "top 50"},
    {"id": 6, "name": "hybrid+maxsim", "flags": ["--hybrid", "--rerank", "--rerank-top", "30"], "signals": "lexical+dense", "rerank": "top 30"},
]

# The decision rule's numbers.
EFFECT_NDCG = 0.020
EFFECT_MRR = 0.020
SLICE_FLOOR = -0.010
BOOTSTRAP_RESAMPLES = 10_000
BOOTSTRAP_SEED = 20261110

# The LATENCY rule has two numbers, and they measure two different paths.
#
# The harness drives the COMMAND LINE, and the command line is a cold
# path: it reads the index, it opens the process, and -- when a model is
# installed -- it loads the model and infers its shapes. The design's own
# number for that is "cold start < 1 s".
#
# The design's 200 ms is the WARM path, and the warm path is the resident
# daemon's: the daemon holds the model and the index, and a query there
# costs a few milliseconds. The harness does NOT measure the daemon, so it
# does not claim the warm number either -- a gate that is not measured is
# not a gate that is passed.
COLD_P95_MS = 1000.0
LATENCY_REGRESSION = 0.20

# What the latency number IS, in the words the report uses.
#
# The harness drives the COMMAND LINE, so every query it measures pays the
# process start, the index load and -- when a model is installed -- the
# model's ninety megabytes and its shape inference. That is the cold
# start of the COMMAND, and it is what the clause rules on.
#
# It is NOT the design's cold start: the design's is "the first run after
# a daemon restart AND a disk-cache flush", and the harness does not flush
# the page cache (on Linux that wants root; on Windows there is no way to
# ask the kernel to do it). So the report names the measurement it made,
# and says out loud that the flushed-cache cold start was not measured.
#
# The design's own words: "a 'cold' measurement with a hot page cache is
# a warm measurement with a different label". A report that calls this
# number "cold" without saying so is exactly that.
COLD_LABEL = "cold p95 (the command line's per-invocation start-up, page cache warm)"
COLD_START_NOTE = (
    "the design's cold start -- the first run after a daemon restart AND a "
    "disk-cache flush -- is NOT MEASURED: the harness does not flush the page "
    "cache, so its number is the command's start-up with a warm cache"
)

# The design's own criterion for the rerank tier: "hybrid p95 <= 200 ms with
# reranker" (phase 4), and the risky assumption it protects -- "the reranker
# stays under 200 ms p95". The warm path is where that number lives, so this
# is where it is checked.
#
# It applies to the configuration that HAS the tier: the tier is what costs
# the milliseconds, and a criterion that only fired on the tier's own
# configuration would be a criterion that never fired.
WARM_P95_MS = 200.0

# The COST clause's numbers. The index is a set of SEGMENT files under
# <index>/seg/ whose names carry their kind (`...-Vector-...` is the dense
# arm's marginal cost on disk; everything else is tier-1), plus the model
# bytes under <index>/models/ and the store's own files. The ratio the
# clause rules on is total / (total - vector_segment_bytes), and it fails
# above 2.0.
COST_RATIO_MAX = 2.0
RAM_CEILING_MB_DEFAULT = 512

# The model the CLI falls back to when the index holds no model: the
# built-in hashing embedder. Its id is what `searchctl status` reports.
HASHING_MODEL_ID = "rgy-hash-v1"

# The freshness probe's marker term: a token no other document carries,
# so a result that names the deleted document is unambiguous.
FRESHNESS_MARKER = "zzqxmarker"


# ---- the corpus and the queries --------------------------------------------


@dataclass
class Document:
    path: str
    sha256: str
    licence: str


@dataclass
class Corpus:
    root: Path
    name: str
    synthetic: bool
    note: str
    documents: list[Document]


@dataclass
class Query:
    text: str
    cls: str
    judgements: dict[str, int]


@dataclass
class QuerySet:
    name: str
    note: str
    queries: list[Query]


@dataclass
class Measurement:
    """One configuration's answer to one query set."""

    config: int
    set_name: str
    recall: float
    mrr: float
    ndcg: float
    latency_ms: float
    per_query: list[tuple[float, float, float]] = field(default_factory=list)


@dataclass
class DecideContext:
    """What the cost and freshness clauses need beside the measurements."""

    binary: Path
    index: Path
    corpus: Corpus
    sets: list[QuerySet]
    ram_ceiling_mb: int


def load_corpus(path: Path) -> Corpus:
    with path.open("rb") as handle:
        raw = tomllib.load(handle)
    section = raw.get("corpus", {})
    root = (path.parent / section.get("root", "corpus")).resolve()
    documents = [
        Document(
            path=entry["path"],
            sha256=entry.get("sha256", ""),
            licence=entry.get("licence", section.get("licence", "")),
        )
        for entry in raw.get("file", [])
    ]
    return Corpus(
        root=root,
        name=section.get("name", "corpus"),
        synthetic=bool(section.get("synthetic", False)),
        note=section.get("note", ""),
        documents=documents,
    )


def load_query_sets(directory: Path) -> list[QuerySet]:
    sets: list[QuerySet] = []
    for path in sorted(directory.glob("*.toml")):
        with path.open("rb") as handle:
            raw = tomllib.load(handle)
        section = raw.get("set", {})
        queries = [
            Query(
                text=entry["text"],
                cls=entry.get("class", "keyword"),
                judgements={
                    judgement["path"]: int(judgement.get("grade", 0))
                    for judgement in entry.get("judgements", [])
                },
            )
            for entry in raw.get("query", [])
        ]
        sets.append(QuerySet(name=section.get("name", path.stem), note=section.get("note", ""), queries=queries))
    return sets


def check_corpus(corpus: Corpus) -> list[str]:
    """The manifest's hashes, checked.

    A corpus whose files have moved is a corpus whose judgements may no
    longer hold, and a measurement taken against it would be a number
    about nothing. The check is here so the harness refuses rather than
    reports.
    """
    problems: list[str] = []
    for document in corpus.documents:
        path = corpus.root / document.path
        if not path.exists():
            problems.append(f"{document.path}: missing")
            continue
        if not document.sha256 or document.sha256 == "PLACEHOLDER":
            problems.append(f"{document.path}: no sha256 recorded")
            continue
        digest = hashlib.sha256(path.read_bytes()).hexdigest()
        if digest != document.sha256:
            problems.append(f"{document.path}: sha256 {digest[:12]} != {document.sha256[:12]}")
    return problems


# ---- the metrics -----------------------------------------------------------


def recall_at_10(grades: list[int], relevant: set[str]) -> float:
    """`len(top10 & R) / len(R)`, R = the documents graded 2 or better.

    A query with nothing relevant has no recall to measure: it is not a
    zero, it is undefined, and it is left out of the average rather than
    counted as a failure.
    """
    if not relevant:
        return math.nan
    return len(relevant.intersection(grades[:10])) / len(relevant)


def reciprocal_rank(grades: list[int], relevant: set[str]) -> float:
    """`1/rank` of the first relevant document, the rank capped at 100."""
    for index, path in enumerate(grades[:100]):
        if path in relevant:
            return 1.0 / (index + 1)
    return 0.0


def ndcg_at_10(grades: list[int], judged: dict[str, int]) -> float:
    """`DCG = sum((2^g - 1)/log2(i+1))` over the top ten, divided by the ideal.

    The ideal is the same ten documents in their best possible order, so
    the measure is 1.0 for a perfect ranking and 0.0 for one that put
    nothing relevant in front.
    """
    gain = [2 ** judged.get(path, 0) - 1 for path in grades[:10]]
    dcg = sum(g / math.log2(index + 2) for index, g in enumerate(gain))
    ideal = sorted((2 ** g - 1 for g in judged.values()), reverse=True)[:10]
    idcg = sum(g / math.log2(index + 2) for index, g in enumerate(ideal))
    if idcg <= 0:
        return math.nan
    return dcg / idcg


# ---- running the configurations --------------------------------------------


def run_query(
    binary: Path,
    root: Path,
    index: Path,
    flags: list[str],
    text: str,
    surface: str = "retrieval",
    strict: bool = False,
) -> tuple[list[str], float]:
    """One query, and how long it took.

    The latency is the WALL CLOCK from the spawn to the last byte of
    stdout, which is what a reader waits for.

    The SURFACE says which question is being asked: the retrieval path
    ("which text contains these words") or the knowledge path ("which
    files are about the same thing"). They are different questions with
    different answers, and a harness that ran both on the same question
    would measure nothing.

    STRICT is for the freshness probe: the CLI answers 0 when it found
    results and 1 when it found none, and any other exit is an error --
    an errored query is not an empty answer, and reading it as one would
    print a stale rate that was never measured.
    """
    started = time.perf_counter()
    completed = subprocess.run(
        [
            str(binary),
            *flags,
            text,
            "--root",
            str(root),
            "--index",
            str(index),
            "--json",
            "--limit",
            "50",
        ],
        capture_output=True,
        text=True,
        check=False,
    )
    elapsed = (time.perf_counter() - started) * 1000.0
    if strict and completed.returncode not in (0, 1):
        raise RuntimeError(
            f"the query exited {completed.returncode}: {completed.stderr.strip() or completed.stdout.strip()}"
        )
    paths: list[str] = []
    for line in completed.stdout.splitlines():
        line = line.strip()
        if not line:
            continue
        try:
            document = json.loads(line)
        except json.JSONDecodeError:
            continue
        if document.get("schema") != "rgy.result.v1":
            continue
        for result in document.get("results", []):
            paths.append(result.get("path", ""))
    return paths, elapsed


def warm_query(
    server: "Server",
    text: str,
    mode: str,
    limit: int = 50,
) -> tuple[list[str], float]:
    """One question, asked of a RESIDENT server, and how long it took.

    The latency is the wall clock from writing the request to reading the
    answer's last byte -- what a reader waits for. The server is already
    open, so this is the WARM path: the index, the model and the graph are
    in memory and the question costs a fraction of what it costs the
    command line.

    The answer is the same document the command line's `--json` writes --
    the `rgy.result.v1` schema -- so the two paths are measured on the
    same thing and a warm number is not a number about a different
    system.
    """
    request = {"op": "retrieve", "q": text, "mode": mode, "limit": limit}
    started = time.perf_counter()
    line = server.ask(json.dumps(request))
    elapsed = (time.perf_counter() - started) * 1000.0
    paths: list[str] = []
    try:
        document = json.loads(line)
    except json.JSONDecodeError:
        return paths, elapsed
    if document.get("schema") != "rgy.result.v1":
        return paths, elapsed
    for result in document.get("results", []):
        paths.append(result.get("path", ""))
    return paths, elapsed


class Server:
    """A resident retrieval server: `searchctl serve`, over a pipe.

    The process is opened ONCE and every question goes down the same
    pipe. That is the whole point of the measurement: the command line
    pays the store, the lexical segment, the model and the graph on every
    invocation, and this pays them once.
    """

    def __init__(
        self,
        binary: Path,
        root: Path,
        index: Path,
        mode: str,
        extra_flags: list[str] | None = None,
    ) -> None:
        self.mode = mode
        self.process = subprocess.Popen(
            [
                str(binary),
                "serve",
                "--root",
                str(root),
                "--index",
                str(index),
                f"--{mode}",
                *(extra_flags or []),
            ],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            bufsize=1,
        )

    def ask(self, request: str) -> str:
        assert self.process.stdin is not None
        assert self.process.stdout is not None
        self.process.stdin.write(request + "\n")
        self.process.stdin.flush()
        line = self.process.stdout.readline()
        if not line:
            raise RuntimeError("the resident server closed its answer")
        return line.strip()

    def close(self) -> None:
        try:
            if self.process.stdin is not None:
                self.process.stdin.close()
            self.process.wait(timeout=10)
        except Exception:
            self.process.kill()


def warm_flags(config_id: int) -> list[str]:
    """The flags a configuration's resident server runs with, minus the mode.

    The mode is the server's own flag (`--lexical`, `--semantic`,
    `--hybrid`); the REST of the configuration's flags -- the rerank tier
    and its budget -- are the server's too, because a warm number that
    left the tier out would be a number about a different system than
    the one the cold numbers measured.
    """
    for config in CONFIGS:
        if config["id"] == config_id:
            return [
                flag
                for flag in config["flags"]
                if flag not in ("--lexical", "--semantic", "--hybrid")
            ]
    return []


def warm_mode(config_id: int) -> str:
    """The mode a configuration's resident server answers in.

    The wire's name, and it is the configuration's own: the lexical arm
    alone is `lexical`, the dense arm alone is `semantic`, and the fused
    one is `hybrid`.
    """
    for config in CONFIGS:
        if config["id"] == config_id:
            for flag in config["flags"]:
                if flag in ("--lexical", "--semantic", "--hybrid"):
                    return flag.removeprefix("--")
    return "lexical"


def measure_warm(
    binary: Path,
    corpus: Corpus,
    sets: list[QuerySet],
    index: Path,
    config_id: int,
    mode: str,
    extra_flags: list[str] | None = None,
) -> tuple[float, list[float]]:
    """The warm p95 of one configuration, against a resident server.

    Returns the p95 and every measurement, so the report can show the
    spread next to the number: a p95 without the spread is a rumour.

    The server runs with the CONFIGURATION's flags, not with the mode
    alone: a configuration that adds the rerank tier runs the tier, and
    a warm number that left the tier out would be a number about a
    different system than the one the cold numbers measured.
    """
    extra_flags = extra_flags or []
    server = Server(binary, corpus.root, index, mode, extra_flags)
    times: list[float] = []
    try:
        for query_set in sets:
            for query in query_set.queries:
                _paths, elapsed = warm_query(server, query.text, mode)
                times.append(elapsed)
    finally:
        server.close()
    if not times:
        return 0.0, times
    return percentile(times, 95), times


def flags_for(config: dict, surface: str) -> list[str]:
    """The flags a configuration runs with, for a given surface.

    The knowledge surface has ONE configuration: the structured query is
    asked on the knowledge index, and there is no lexical-only version of
    it to compare against -- the question is a different question.
    """
    if surface == "structured":
        return ["--structured"]
    return list(config["flags"])


def relative(path: str, root: Path) -> str:
    """The path as the corpus manifest spells it.

    The judgements are written as corpus-relative paths, and the results
    come back as the platform's own spelling. Two spellings of one file
    are two strings, and a judgement that never matches is a measurement
    of nothing.
    """
    try:
        return str(Path(path).resolve().relative_to(root.resolve())).replace(os.sep, "/")
    except ValueError:
        return path.replace(os.sep, "/")


STOPWORDS = {
    # The function words. The core's tokenizer drops these before the
    # index sees them, so the harness must drop them too: a word the
    # index ignores cannot be a word that carries the answer.
    "a", "about", "above", "after", "again", "against", "all", "also", "am", "an",
    "and", "any", "are", "as", "at", "back", "be", "because", "been", "before",
    "being", "below", "between", "both", "but", "by", "can", "cannot", "could",
    "did", "do", "does", "doing", "done", "down", "during", "each", "few",
    "for", "from", "further", "had", "has", "have", "having", "he", "her",
    "here", "hers", "him", "his", "how", "i", "if", "in", "into", "is", "it",
    "its", "itself", "just", "me", "more", "most", "my", "no", "nor", "not",
    "now", "of", "off", "on", "once", "one", "only", "or", "other", "our",
    "ours", "out", "over", "own", "same", "she", "should", "so", "some",
    "such", "than", "that", "the", "their", "theirs", "them", "then", "there",
    "these", "they", "this", "those", "through", "to", "too", "under", "until",
    "up", "upon", "us", "very", "was", "we", "were", "what", "when", "where",
    "which", "while", "who", "whom", "why", "will", "with", "within", "would",
    "you", "your", "yours",
}


def content_words(text: str) -> set[str]:
    """The words that carry meaning, lowercased.

    The stopwords are the same list the core's tokenizer uses, so the
    corpus and the index agree about which words are noise.
    """
    words = {w for w in "".join(c if c.isalnum() or c in "._-" else " " for c in text.lower()).split()}
    return {w.strip("._-") for w in words if w not in STOPWORDS and len(w.strip("._-")) > 2}


def vocabulary_overlap(query: Query, corpus: Corpus) -> float:
    """How much of the query's vocabulary the target document shares.

    A paraphrase set is supposed to share NO content words with the
    documents that answer it. If it shares some, then the lexical arm
    answers the query for the wrong reason -- it found the words rather
    than the meaning -- and the set measures nothing about paraphrase.

    So the overlap is MEASURED and printed, and a set that claims to be a
    paraphrase set but shares half its vocabulary with its targets is
    visible in the report.
    """
    target_words: set[str] = set()
    for path, grade in query.judgements.items():
        if grade < 2:
            continue
        document = corpus.root / path
        if document.exists():
            target_words |= content_words(document.read_text(encoding="utf-8", errors="replace"))
    if not target_words:
        return math.nan
    asked = content_words(query.text)
    if not asked:
        return math.nan
    return len(asked & target_words) / len(asked)


def measure(binary: Path, corpus: Corpus, sets: list[QuerySet], index: Path) -> list[Measurement]:
    measurements: list[Measurement] = []
    for config in CONFIGS:
        for query_set in sets:
            # A structured set is asked on the knowledge surface, and only
            # the structured configuration answers it: the question is a
            # different question, and the ladder of retrieval configurations
            # has no answer to it.
            structured = query_set.name == "structured"
            if structured and config["id"] != 4:
                continue
            per_query: list[tuple[float, float, float]] = []
            latencies: list[float] = []
            for query in query_set.queries:
                relevant = {p for p, g in query.judgements.items() if g >= 2}
                paths, elapsed = run_query(
                    binary,
                    corpus.root,
                    index,
                    flags_for(config, "structured" if structured else "retrieval"),
                    query.text,
                    "structured" if structured else "retrieval",
                )
                graded = [relative(p, corpus.root) for p in paths]
                per_query.append(
                    (
                        recall_at_10(graded, relevant),
                        reciprocal_rank(graded, relevant),
                        ndcg_at_10(graded, query.judgements),
                    )
                )
                latencies.append(elapsed)
            measurements.append(
                Measurement(
                    config=config["id"],
                    set_name=query_set.name,
                    recall=macro(per_query, 0),
                    mrr=macro(per_query, 1),
                    ndcg=macro(per_query, 2),
                    latency_ms=percentile(latencies, 95),
                    per_query=per_query,
                )
            )
    return measurements


def macro(per_query: list[tuple[float, float, float]], index: int) -> float:
    """The mean over the queries, skipping the undefined ones.

    A query with no relevant document has no recall and no nDCG: those
    are undefined, not zero. Averaging a zero in would say the ranker
    failed at a question that was not asked.
    """
    values = [q[index] for q in per_query if not math.isnan(q[index])]
    if not values:
        return math.nan
    return sum(values) / len(values)


def percentile(values: list[float], fraction: float) -> float:
    if not values:
        return math.nan
    ordered = sorted(values)
    # The empirical percentile of the sorted distribution: the nearest
    # rank, the way a measurement of a finite sample is taken.
    index = min(len(ordered) - 1, max(0, math.ceil(fraction * len(ordered)) - 1))
    return ordered[index]


# ---- the bootstrap ----------------------------------------------------------


def bootstrap_delta(
    base: Measurement, candidate: Measurement, resamples: int = BOOTSTRAP_RESAMPLES
) -> tuple[float, float, float]:
    """The 95% CI of `candidate - base`, over the queries.

    The bootstrap is over the QUERIES: the same resampled queries for
    both configurations, because the two answers to one query are paired
    and an unpaired bootstrap would measure the noise between two
    samples rather than the difference between two systems.

    The seed is FIXED: the same queries and the same seed give the same
    interval, and an interval that moves between two runs of the same
    thing cannot rule on anything.
    """
    count = min(len(base.per_query), len(candidate.per_query))
    if count == 0:
        return (math.nan, math.nan, math.nan)
    generator = random.Random(BOOTSTRAP_SEED)
    ndcg_deltas: list[float] = []
    mrr_deltas: list[float] = []
    for _ in range(resamples):
        picks = [generator.randrange(count) for _ in range(count)]
        base_ndcg = [base.per_query[i][2] for i in picks if not math.isnan(base.per_query[i][2])]
        cand_ndcg = [candidate.per_query[i][2] for i in picks if not math.isnan(candidate.per_query[i][2])]
        if base_ndcg and cand_ndcg:
            ndcg_deltas.append(sum(cand_ndcg) / len(cand_ndcg) - sum(base_ndcg) / len(base_ndcg))
        base_mrr = [base.per_query[i][1] for i in picks]
        cand_mrr = [candidate.per_query[i][1] for i in picks]
        mrr_deltas.append(sum(cand_mrr) / len(cand_mrr) - sum(base_mrr) / len(base_mrr))
    if not ndcg_deltas:
        return (math.nan, math.nan, math.nan)
    ndcg_deltas.sort()
    mrr_deltas.sort()
    point_ndcg = macro(candidate.per_query, 2) - macro(base.per_query, 2)
    point_mrr = macro(candidate.per_query, 1) - macro(base.per_query, 1)
    return (
        point_ndcg,
        ndcg_deltas[int(0.025 * len(ndcg_deltas))],
        ndcg_deltas[int(0.975 * len(ndcg_deltas)) - 1],
    ), (
        point_mrr,
        mrr_deltas[int(0.025 * len(mrr_deltas))],
        mrr_deltas[int(0.975 * len(mrr_deltas)) - 1],
    )


# ---- the model guard --------------------------------------------------------
#
# The index root holds `models.txt` (one model per line: id, dimension,
# digest, path -- tab separated) and `models/` with the model bytes, and
# the CLI says which model an index actually uses. A `models.txt` that
# names a model while the status reports another one is an index whose
# stored vectors were made by something else -- measured on 2026-11-11,
# an index whose model.id said all-MiniLM-L6-v2 while its vectors were
# 256-dimension hashing vectors: the dense arm measured the hashing
# embedder and reported it as the neural arm, and the verdict flipped on
# a number about another system. So a contradiction is a REFUSAL, not a
# warning: the instrument does not report a number it knows is about
# another system.


def parse_models_txt(text: str) -> list[dict]:
    """Read a models.txt store.

    One model per line, tab separated: id, dimension, digest, path. A
    line that is not a record is SKIPPED, not fatal -- the CLI's own
    reader skips it the same way, and one bad line does not throw the
    other models away.
    """
    models: list[dict] = []
    for line in text.splitlines():
        if not line.strip():
            continue
        parts = line.split("\t")
        if len(parts) < 4:
            continue
        model_id, dim, digest, path = parts[0], parts[1], parts[2], "\t".join(parts[3:])
        try:
            dim = int(dim)
        except ValueError:
            continue
        if not model_id:
            continue
        models.append({"id": model_id, "dim": dim, "digest": digest, "path": path})
    return models


def model_consistency(model_ids: list[str], status_model: str | None) -> str:
    """What the index's model list and the status's model say together.

    "agree": the status's model is one the index holds. "contradiction":
    the index holds models and the status names one it does not hold --
    the dense arm would measure the wrong signal. "absent": the index
    holds no model, so the dense arm is the built-in hashing embedder.
    "unconfirmed": the index holds models but the status did not answer,
    so nothing can be confirmed.
    """
    if not model_ids:
        return "absent"
    if status_model is None:
        return "unconfirmed"
    return "agree" if status_model in model_ids else "contradiction"


def status_json(binary: Path, index: Path) -> dict | None:
    """`searchctl status --index <index> --json`, as a document.

    None when the binary did not answer with one: an absence is reported
    as an absence, never guessed.
    """
    completed = subprocess.run(
        [str(binary), "status", "--index", str(index), "--json"],
        capture_output=True,
        text=True,
        check=False,
    )
    if completed.returncode != 0:
        return None
    for line in completed.stdout.splitlines():
        line = line.strip()
        if not line:
            continue
        try:
            document = json.loads(line)
        except json.JSONDecodeError:
            continue
        if isinstance(document, dict):
            return document
    return None


def model_digest_problems(models: list[dict]) -> list[str]:
    """The installed models' BYTES, against the digests the index pins.

    The index's `models.txt` names the digest of the weights it installed,
    and the digest is what makes the vectors reproducible: the same bytes
    under another card are the same model, and bytes that do not hash to
    the pinned digest are not the model the index claims to hold.

    A model that was corrupted, truncated by a full disk or replaced by
    another file's bytes makes EVERY number in the report a number about
    garbage, and the harness would not know -- the ids still agree, the
    status still names the model, and the retrieval still answers. So the
    harness hashes the weights and refuses when they do not match.

    The weights' file name is the tree's own (`model.onnx`, the name the
    registry pins for both models), and the path in `models.txt` is the
    model's directory.
    """
    problems: list[str] = []
    for model in models:
        directory = Path(model.get("path", ""))
        # The digest is written as `sha256:<hex>`; a bare hex is accepted
        # too, because the prefix is a spelling and the hex is the fact.
        expected = (model.get("digest") or model.get("sha256") or "").strip().lower()
        if expected.startswith("sha256:"):
            expected = expected[len("sha256:") :]
        weights = directory / "model.onnx"
        if not weights.exists():
            problems.append(f"{model.get('id', '?')}: the weights are missing at {weights}")
            continue
        if not expected:
            problems.append(
                f"{model.get('id', '?')}: the index pins no digest for the weights, "
                f"so there is nothing to check them against"
            )
            continue
        digest = hashlib.sha256(weights.read_bytes()).hexdigest()
        if digest != expected:
            problems.append(
                f"{model.get('id', '?')}: the weights hash to {digest}, "
                f"not the pinned {expected}"
            )
    return problems


def model_guard(binary: Path, index: Path, require_neural: bool) -> tuple[int, str | None]:
    """Check the index's model before anything is measured.

    Returns (exit code, the header line naming the dense arm). A
    contradiction -- or an unconfirmable model list -- refuses with
    exit 2 and names both sides on stderr.
    """
    models_path = index / "models.txt"
    models: list[dict] = []
    if models_path.exists():
        try:
            models = parse_models_txt(models_path.read_text(encoding="utf-8", errors="replace"))
        except OSError:
            models = []
    status = status_json(binary, index)
    status_model = status.get("model") if isinstance(status, dict) else None
    verdict = model_consistency([m["id"] for m in models], status_model)
    if verdict == "contradiction":
        held = ", ".join(m["id"] for m in models)
        print(
            f"REFUSED: the index at {index} holds these models in models.txt: {held}; "
            f"but `searchctl status --index {index} --json` reports the model in use is "
            f"\"{status_model}\". The dense arm would measure the wrong signal "
            f"(the status's model, not the installed one), so the harness refuses to "
            f"measure and reports no number.",
            file=sys.stderr,
        )
        return 2, None
    if verdict == "unconfirmed":
        held = ", ".join(m["id"] for m in models)
        print(
            f"REFUSED: the index at {index} holds these models in models.txt: {held}, "
            f"but `searchctl status` did not answer, so the model in use cannot be "
            f"confirmed against the index's own list. The dense arm would measure an "
            f"unconfirmed signal, so the harness refuses to measure.",
            file=sys.stderr,
        )
        return 2, None
    if verdict == "absent":
        if require_neural:
            print(
                f"REFUSED: --require-neural-model is set and the index at {index} holds "
                f"no models.txt, so the dense arm is the built-in hashing embedder "
                f"({HASHING_MODEL_ID}) -- a distributional signal, not a neural one.",
                file=sys.stderr,
            )
            return 2, None
        header = (
            f"dense arm: the built-in hashing embedder ({HASHING_MODEL_ID}) -- "
            f"a distributional signal, not a neural one (the index holds no models.txt)"
        )
        if status_model and status_model != HASHING_MODEL_ID:
            header += f'; status reports "{status_model}"'
        return 0, header
    # The BYTES. The ids agree and the status agrees, and the weights are
    # still not the model the index says they are -- so the dense arm's
    # numbers would be a number about whatever is in that file.
    problems = model_digest_problems(models)
    if problems:
        print(
            f"REFUSED: the index at {index} holds model weights that do not hash to "
            f"the digests its own models.txt pins: "
            + "; ".join(problems)
            + ". Every number the dense arm would produce is a number about those "
            "bytes, so the harness refuses to measure and reports no number.",
            file=sys.stderr,
        )
        return 2, None
    return 0, f"dense arm: {status_model} (held in {models_path} and reported by status)"


def corpus_shape_guard(
    status: dict | None, corpus: Corpus, index: Path
) -> tuple[int, str | None]:
    """Check that the index holds the corpus ONCE.

    An index that holds the same corpus twice -- the same files under two
    roots, two path spellings, two identities -- has twice the file
    records, and its lexical statistics (the document frequency, the
    average document length) are computed over all of them: every term's
    frequency is a multiple of what it should be, and the ranking the
    baseline gives is not the ranking of the corpus.

    Measured on 2026-11-11: a SciFact index built that way measured the
    BM25 baseline at nDCG@10 **0.501** where a clean index gives
    **0.808**, and the dense arm appeared to win by **+0.214** when it
    had won nothing.

    So the harness REFUSES to measure an index whose file count is not
    the corpus's document count. A refusal, not a warning: the number
    would be about the index, not about the retrieval.

    A binary that does not report the count cannot be checked, and that
    is said out loud rather than treated as a pass.
    """
    wanted = len(corpus.documents)
    if status is None:
        print(
            "note: the index did not answer the status, so its shape could not be "
            "confirmed; the numbers below are about an index of an unknown shape",
        )
        return 0, None
    if "files" not in status:
        print(
            "note: this binary does not report the index's file count, so the shape "
            "of the index could not be confirmed against the corpus",
        )
        return 0, None
    files = int(status.get("files") or 0)
    chunks = int(status.get("chunks") or 0)
    if files == wanted:
        line = f"index: {files} files, {chunks} chunks -- the corpus, once"
        return 0, line
    print(
        f"REFUSED: the index at {index} holds {files} "
        f"file records and the corpus has {wanted} documents. An index that holds "
        f"the corpus more than once computes its lexical statistics over all the "
        f"copies -- the document frequency and the average document length -- so "
        f"the ranking it gives is not the ranking of the corpus, and the number "
        f"would be about the index rather than about the retrieval. Rebuild the "
        f"index over the corpus's own root and measure that.",
        file=sys.stderr,
    )
    return 2, None


# ---- the cost clause's pure arithmetic --------------------------------------


def cost_ratio(total_bytes: int, vector_bytes: int) -> float | None:
    """`total_index_bytes / (total_index_bytes - vector_segment_bytes)`.

    The dense arm's marginal cost on disk is the VECTOR segment; tier-1
    is everything else, so the ratio says how many times the whole index
    is of its tier-1 part. No vector segment means the ratio is 1.0 --
    the dense arm cost nothing on disk. An empty index has no ratio to
    report, and None is what says so.
    """
    if total_bytes <= 0:
        return None
    return total_bytes / (total_bytes - vector_bytes)


def index_size_split(index: Path) -> dict:
    """The index's bytes, split the way the clause reads them.

    Every regular file under the index root counts (all generations, the
    WAL, the manifest -- the design's `du`). The split is: the model's
    bytes under <index>/models/, the vector segment's bytes under
    <index>/seg/ (the segment names carry their kind, `...-Vector-...`),
    and the rest.
    """
    total = model_bytes = vector_bytes = 0
    for dirpath, _dirnames, filenames in os.walk(index):
        for name in filenames:
            path = Path(dirpath) / name
            try:
                if not path.is_file():
                    continue
                size = path.stat().st_size
            except OSError:
                continue
            total += size
            parts = path.relative_to(index).parts
            if parts and parts[0] == "models":
                model_bytes += size
            elif parts and parts[0] == "seg" and "-Vector-" in name:
                vector_bytes += size
    return {
        "total": total,
        "model": model_bytes,
        "vector": vector_bytes,
        "rest": total - model_bytes - vector_bytes,
        "ratio": cost_ratio(total, vector_bytes),
    }


def stale_rate(stale_count: int, total_results: int) -> float:
    """`stale / results`. No results means no stale results: 0.0, not a
    division by zero -- an empty answer contains nothing stale."""
    if total_results <= 0:
        return 0.0
    return stale_count / total_results


def coverage_reporting(before: dict | None, after: dict | None) -> tuple[bool | None, int | None, str]:
    """Whether the coverage REPORTING changed between two status answers.

    The clause is about the reporting, not the value: a deletion moves
    coverage_permille and should, so the value is reported as a delta and
    the clause reads the shape -- the same schema and the same fields in
    `freshness`. None on either side means the status did not answer, and
    that is reported as not measured.
    """
    if not isinstance(before, dict) or not isinstance(after, dict):
        return None, None, "the status did not answer on one side"
    freshness_before = before.get("freshness") or {}
    freshness_after = after.get("freshness") or {}
    unchanged = before.get("schema") == after.get("schema") and set(freshness_before) == set(freshness_after)
    delta = None
    if "coverage_permille" in freshness_before and "coverage_permille" in freshness_after:
        delta = freshness_after["coverage_permille"] - freshness_before["coverage_permille"]
    note = "the status reports the same fields" if unchanged else "the status reports different fields"
    return unchanged, delta, note


# ---- the cost clause's RAM measurement --------------------------------------
#
# The peak resident memory of a query process, against the ceiling. It is
# measured in a HELPER process whose only children are the candidate's
# queries: `resource.getrusage(RUSAGE_CHILDREN)` is a running maximum over
# the reaped children, so sampling it around the queries is exact only
# where those queries are the only children -- in the main harness the
# sync and the other configurations' queries are children too, and their
# peaks would be attributed to the candidate. On Windows the exact way is
# a job object: CreateJobObjectW + AssignProcessToJobObject +
# QueryInformationJobObject(JobObjectExtendedLimitInformation) answers
# PeakJobMemoryUsed for the assigned children; if the assignment is
# refused, the fallback samples GetProcessMemoryInfo's PeakWorkingSetSize
# while the child runs. If neither is available the harness prints NOT
# MEASURED with the reason -- a fabricated zero is worse than an honest
# absence.


def _peak_unix(binary: Path, root: Path, index: Path, flags: list[str], texts: list[str]) -> tuple[int | None, str | None]:
    import resource

    # ru_maxrss is KiB on Linux and BYTES on macOS; the conversion is the
    # platform's, not ours.
    unit = 1024 if sys.platform.startswith("linux") else 1
    peak = 0
    for text in texts:
        proc = subprocess.Popen(
            [str(binary), *flags, text, "--root", str(root), "--index", str(index), "--json", "--limit", "50"],
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        )
        # Linux: VmHWM is the peak and it is monotone, so polling it while
        # the child runs catches the peak even when the child exits between
        # two polls.
        if sys.platform.startswith("linux"):
            while proc.poll() is None:
                try:
                    with open(f"/proc/{proc.pid}/status", encoding="utf-8") as handle:
                        for line in handle:
                            if line.startswith("VmHWM:"):
                                peak = max(peak, int(line.split()[1]) * 1024)
                                break
                except (OSError, ValueError):
                    pass
                time.sleep(0.02)
        proc.wait()
    # Sampled around the candidate's queries: inside this helper the only
    # children are the queries, so the running maximum is theirs.
    after = resource.getrusage(resource.RUSAGE_CHILDREN).ru_maxrss
    peak = max(peak, after * unit)
    if peak <= 0:
        return None, "neither /proc nor getrusage could measure the query process"
    return peak, None


def _peak_windows(binary: Path, root: Path, index: Path, flags: list[str], texts: list[str]) -> tuple[int | None, str | None]:
    import ctypes
    from ctypes import wintypes

    class PROCESS_MEMORY_COUNTERS(ctypes.Structure):
        _fields_ = [
            ("cb", wintypes.DWORD),
            ("PageFaultCount", wintypes.DWORD),
            ("PeakWorkingSetSize", ctypes.c_size_t),
            ("WorkingSetSize", ctypes.c_size_t),
            ("QuotaPeakPagedPoolUsage", ctypes.c_size_t),
            ("QuotaPagedPoolUsage", ctypes.c_size_t),
            ("QuotaPeakNonPagedPoolUsage", ctypes.c_size_t),
            ("QuotaNonPagedPoolUsage", ctypes.c_size_t),
            ("PagefileUsage", ctypes.c_size_t),
            ("PeakPagefileUsage", ctypes.c_size_t),
        ]

    class JOBOBJECT_BASIC_LIMIT_INFORMATION(ctypes.Structure):
        _fields_ = [
            ("PerProcessUserTimeLimit", ctypes.c_int64),
            ("PerJobUserTimeLimit", ctypes.c_int64),
            ("LimitFlags", wintypes.DWORD),
            ("MinimumWorkingSetSize", ctypes.c_size_t),
            ("MaximumWorkingSetSize", ctypes.c_size_t),
            ("ActiveProcessLimit", wintypes.DWORD),
            ("Affinity", ctypes.c_size_t),
            ("PriorityClass", wintypes.DWORD),
            ("SchedulingClass", wintypes.DWORD),
        ]

    class IO_COUNTERS(ctypes.Structure):
        _fields_ = [
            ("ReadOperationCount", ctypes.c_uint64),
            ("WriteOperationCount", ctypes.c_uint64),
            ("OtherOperationCount", ctypes.c_uint64),
            ("ReadTransferCount", ctypes.c_uint64),
            ("WriteTransferCount", ctypes.c_uint64),
            ("OtherTransferCount", ctypes.c_uint64),
        ]

    class JOBOBJECT_EXTENDED_LIMIT_INFORMATION(ctypes.Structure):
        _fields_ = [
            ("BasicLimitInformation", JOBOBJECT_BASIC_LIMIT_INFORMATION),
            ("IoInfo", IO_COUNTERS),
            ("ProcessMemoryLimit", ctypes.c_size_t),
            ("JobMemoryLimit", ctypes.c_size_t),
            ("PeakProcessMemoryUsed", ctypes.c_size_t),
            ("PeakJobMemoryUsed", ctypes.c_size_t),
        ]

    JOB_OBJECT_EXTENDED_LIMIT_INFORMATION = 9
    PROCESS_ALL_ACCESS = 0x1F0FFF
    PROCESS_QUERY_INFORMATION = 0x1000

    k32 = ctypes.WinDLL("kernel32", use_last_error=True)
    psapi = ctypes.WinDLL("psapi", use_last_error=True)
    k32.CreateJobObjectW.restype = wintypes.HANDLE
    k32.CreateJobObjectW.argtypes = [wintypes.LPCWSTR, wintypes.LPCWSTR]
    k32.OpenProcess.restype = wintypes.HANDLE
    k32.OpenProcess.argtypes = [wintypes.DWORD, wintypes.BOOL, wintypes.DWORD]
    k32.AssignProcessToJobObject.argtypes = [wintypes.HANDLE, wintypes.HANDLE]
    k32.QueryInformationJobObject.argtypes = [
        wintypes.HANDLE,
        wintypes.DWORD,
        ctypes.c_void_p,
        wintypes.DWORD,
        ctypes.POINTER(wintypes.DWORD),
    ]
    k32.CloseHandle.argtypes = [wintypes.HANDLE]

    job = k32.CreateJobObjectW(None, None)
    if not job:
        return None, "CreateJobObjectW did not answer"
    peak = 0
    assigned_any = False
    try:
        for text in texts:
            proc = subprocess.Popen(
                [str(binary), *flags, text, "--root", str(root), "--index", str(index), "--json", "--limit", "50"],
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
            )
            handle = k32.OpenProcess(PROCESS_ALL_ACCESS, False, proc.pid)
            assigned = False
            if handle:
                assigned = bool(k32.AssignProcessToJobObject(job, handle))
                k32.CloseHandle(handle)
            if assigned:
                assigned_any = True
                proc.wait()
            else:
                # The job refused the child: fall back to sampling
                # PeakWorkingSetSize while it runs.
                while proc.poll() is None:
                    probe = k32.OpenProcess(PROCESS_QUERY_INFORMATION, False, proc.pid)
                    if probe:
                        counters = PROCESS_MEMORY_COUNTERS()
                        counters.cb = ctypes.sizeof(counters)
                        if psapi.GetProcessMemoryInfo(probe, ctypes.byref(counters), counters.cb):
                            peak = max(peak, int(counters.PeakWorkingSetSize))
                        k32.CloseHandle(probe)
                    time.sleep(0.02)
                proc.wait()
        if assigned_any:
            info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION()
            if k32.QueryInformationJobObject(
                job, JOB_OBJECT_EXTENDED_LIMIT_INFORMATION, ctypes.byref(info), ctypes.sizeof(info), None
            ):
                peak = max(peak, int(info.PeakJobMemoryUsed))
            else:
                return None, "QueryInformationJobObject did not answer"
    finally:
        k32.CloseHandle(job)
    if peak <= 0:
        return None, "neither the job object nor GetProcessMemoryInfo could measure the query process"
    return peak, None


def _peak_rss_of_queries(
    binary: Path, root: Path, index: Path, flags: list[str], texts: list[str]
) -> tuple[int | None, str | None]:
    if os.name == "nt":
        return _peak_windows(binary, root, index, flags, texts)
    return _peak_unix(binary, root, index, flags, texts)


def measure_peak_ram(
    binary: Path, root: Path, index: Path, flags: list[str], texts: list[str]
) -> tuple[int | None, str | None]:
    """Run the candidate's queries in a helper process; report the peak RSS.

    The helper is this same script in `ram-probe` mode, so the only
    children the getrusage sample can see are the queries themselves.
    """
    if not texts:
        return None, "no query to run"
    # The `=` form matters: a flags value starts with `--`, and argparse
    # would read it as an option, not as the value.
    command = [
        sys.executable,
        os.path.abspath(__file__),
        "ram-probe",
        f"--bin={binary}",
        f"--root={root}",
        f"--index={index}",
        "--flags=" + "\x1f".join(flags),
        "--queries=" + "\x1f".join(texts),
    ]
    try:
        completed = subprocess.run(command, capture_output=True, text=True, check=False, timeout=600)
    except (OSError, subprocess.TimeoutExpired) as exc:
        return None, f"the RAM probe could not run: {exc}"
    for line in completed.stdout.splitlines():
        line = line.strip()
        if not line.startswith("peak_rss_bytes="):
            continue
        rest = line[len("peak_rss_bytes="):]
        if rest.startswith("0"):
            reason = rest.split("reason=", 1)[1] if "reason=" in rest else "no measurement"
            return None, reason
        try:
            return int(rest), None
        except ValueError:
            return None, "the RAM probe printed a number it could not parse"
    return None, f"the RAM probe printed nothing (exit {completed.returncode})"


# ---- the freshness clause's controlled deletion probe -----------------------
#
# The clause is about the MECHANISM -- a deleted document must stop
# answering -- and the mechanism is the same code whatever corpus it runs
# on, so the probe builds its own three-document corpus in a temporary
# directory and never touches the corpus under evaluation or the user's
# files. The positive control comes first: a probe that cannot see the
# marker document cannot prove it disappeared.


def _names_document(result_path: str, document: Path) -> bool:
    """Whether a result's path is that document, in either spelling."""
    a = os.path.normcase(os.path.normpath(os.path.abspath(result_path)))
    b = os.path.normcase(os.path.normpath(os.path.abspath(str(document))))
    if a == b:
        return True
    return Path(a).name == Path(b).name and Path(a).parent.name == Path(b).parent.name


def incrementality_probe(binary: Path) -> dict:
    """Does a one-file change extract ONE file?

    The design's phase-2 criterion: "1-file change in a 250 k-file corpus
    ⇒ ≤ 1 extract (instrumented counter, no whole-volume reindex)".

    The counter exists in the indexer; until now nobody could READ it, so
    the criterion could not be checked by anybody. The sync's summary
    names the extract count, and this probe asks the question on a
    corpus it builds itself: sync, change ONE file, sync again, and read
    how many files the second run extracted.

    The corpus is small on purpose: the criterion is about what a change
    costs, not about how big the corpus is, and a small corpus makes the
    probe fast and its failure unambiguous.

    Returns a dict; `ok` is False with `error` set when the probe could
    not run end to end (a harness failure, not a candidate failure).
    """
    result: dict = {
        "ok": False,
        "error": None,
        "extracted": None,
        "unchanged": None,
        "files": None,
    }
    with tempfile.TemporaryDirectory(prefix="rgy-incremental-") as td:
        try:
            root = Path(td) / "corpus"
            root.mkdir(parents=True)
            index = Path(td) / "idx"
            for i in range(8):
                (root / f"doc{i}.txt").write_text(
                    f"document {i} talks about quantum flux capacitors and kubernetes "
                    f"ingress controllers and tls certificates\n",
                    encoding="utf-8",
                )

            def sync() -> tuple[bool, dict | None, str]:
                completed = subprocess.run(
                    [
                        str(binary),
                        "sync",
                        "--root",
                        str(root),
                        "--index",
                        str(index),
                        "--json",
                    ],
                    capture_output=True,
                    text=True,
                    check=False,
                )
                document = None
                for line in completed.stdout.splitlines():
                    line = line.strip()
                    if not line:
                        continue
                    try:
                        candidate = json.loads(line)
                    except json.JSONDecodeError:
                        continue
                    if candidate.get("schema") == "rgy.sync.v1":
                        document = candidate
                return completed.returncode == 0, document, completed.stderr.strip()

            ok, _document, err = sync()
            if not ok:
                result["error"] = f"the probe's first sync failed: {err}"
                return result
            # ONE file changes.
            (root / "doc3.txt").write_text(
                "document 3 talks about quantum flux capacitors and kubernetes ingress "
                "controllers and tls certificates, and now also about kafka\n",
                encoding="utf-8",
            )
            ok, document, err = sync()
            if not ok:
                result["error"] = f"the probe's second sync failed: {err}"
                return result
            if not document or "extracted" not in document:
                result["error"] = (
                    "the sync did not report how many files it extracted, so the "
                    "criterion cannot be checked: the counter has to be on the wire "
                    "for anyone to read it"
                )
                return result
            result["extracted"] = int(document["extracted"])
            result["unchanged"] = int(document.get("files", 0)) - result["extracted"]
            result["files"] = int(document.get("files", 0))
            result["ok"] = True
            return result
        except OSError as exc:
            result["error"] = f"the probe could not run: {exc}"
            return result


def freshness_probe(binary: Path) -> dict:
    """The controlled deletion experiment.

    Returns a dict; `ok` is False with `error` set when the probe could
    not run end to end (a harness failure, not a candidate failure).
    """
    result: dict = {
        "ok": False,
        "error": None,
        "positive_control": None,
        "results_before": 0,
        "stale_before": 0,
        "results_after": 0,
        "stale_after": 0,
        "stale_rate": None,
        "status_before": None,
        "status_after": None,
        "coverage_unchanged": None,
        "coverage_delta": None,
    }
    # The context manager removes the tree on the way out, success or
    # failure: the probe leaves nothing behind.
    with tempfile.TemporaryDirectory(prefix="rgy-freshness-") as td:
        try:
            root = Path(td) / "corpus"
            root.mkdir(parents=True)
            index = Path(td) / "idx"
            marker_doc = root / "alpha.txt"
            marker_doc.write_text(
                f"the {FRESHNESS_MARKER} document talks about quantum flux capacitors "
                f"and other distinctive text found only in this file\n",
                encoding="utf-8",
            )
            (root / "beta.txt").write_text(
                "ordinary text about nginx tls certificates and handshakes\n", encoding="utf-8"
            )
            (root / "gamma.txt").write_text(
                "ordinary text about kafka partitions and replication factors\n", encoding="utf-8"
            )

            def sync() -> tuple[bool, str]:
                completed = subprocess.run(
                    [str(binary), "sync", "--root", str(root), "--index", str(index)],
                    capture_output=True,
                    text=True,
                    check=False,
                )
                return completed.returncode == 0, completed.stderr.strip()

            # The probe queries with --lexical: the lexical segment is where
            # a deleted document's postings live, and the clause is about
            # the tombstone mechanism, not one arm. Strict: exit 1 means
            # "no results" and is a real answer; anything else is not.
            def query() -> list[str]:
                paths, _ = run_query(binary, root, index, ["--lexical"], FRESHNESS_MARKER, strict=True)
                return paths

            ok, err = sync()
            if not ok:
                result["error"] = f"the probe's first sync failed: {err}"
                return result
            result["status_before"] = status_json(binary, index)
            before = query()
            result["results_before"] = len(before)
            result["stale_before"] = sum(1 for p in before if _names_document(p, marker_doc))
            result["positive_control"] = result["stale_before"] > 0
            if not result["positive_control"]:
                result["error"] = (
                    f"the positive control failed: the query for {FRESHNESS_MARKER} returned "
                    f"{len(before)} result(s) and none named the marker document; a probe "
                    f"that cannot see the document cannot prove it disappeared"
                )
                return result
            marker_doc.unlink()
            ok, err = sync()
            if not ok:
                result["error"] = f"the probe's second sync (after the deletion) failed: {err}"
                return result
            result["status_after"] = status_json(binary, index)
            after = query()
            result["results_after"] = len(after)
            result["stale_after"] = sum(1 for p in after if _names_document(p, marker_doc))
            result["stale_rate"] = stale_rate(result["stale_after"], result["results_after"])
            unchanged, delta, _note = coverage_reporting(result["status_before"], result["status_after"])
            result["coverage_unchanged"] = unchanged
            result["coverage_delta"] = delta
            result["ok"] = True
            return result
        except OSError as exc:
            result["error"] = f"the probe could not run: {exc}"
            return result
        except RuntimeError as exc:
            result["error"] = f"the probe's query failed: {exc}"
            return result


# ---- the report ------------------------------------------------------------


def host_and_date() -> str:
    return f"{platform.node()} / {platform.system()} {platform.machine()} / {time.strftime('%Y-%m-%d')}"


def config_of(config_id: int) -> dict:
    for config in CONFIGS:
        if config["id"] == config_id:
            return config
    raise SystemExit(f"no configuration {config_id}")


def render_table(measurements: list[Measurement]) -> str:
    lines = [
        "| config | signals | rerank | set | Recall@10 | MRR | nDCG@10 | p95 ms |",
        "|---|---|---|---|---|---|---|---|",
    ]
    for measurement in measurements:
        config = config_of(measurement.config)
        lines.append(
            f"| {config['id']} {config['name']} | {config['signals']} | {config['rerank']} "
            f"| {measurement.set_name} | {fmt(measurement.recall)} | {fmt(measurement.mrr)} "
            f"| {fmt(measurement.ndcg)} | {measurement.latency_ms:.1f} |"
        )
    return "\n".join(lines)


def fmt(value: float) -> str:
    return "n/a" if math.isnan(value) else f"{value:.3f}"


def decide(measurements: list[Measurement], base_id: int, candidate_id: int, ctx: DecideContext) -> int:
    """The written decision rule, applied -- all four clauses.

    A component is kept when the quality rule holds AND the other rules
    are not violated. The rule is written down so that the answer is the
    same whoever runs it, and the verdict says which clause killed the
    candidate.
    """
    print(f"decision: config {candidate_id} against config {base_id}")
    print(f"host: {host_and_date()}")
    print()
    kept_sets = 0
    regressed = False
    skipped_sets = 0
    for query_set in sorted({m.set_name for m in measurements}):
        base = next(
            (m for m in measurements if m.config == base_id and m.set_name == query_set),
            None,
        )
        candidate = next(
            (m for m in measurements if m.config == candidate_id and m.set_name == query_set),
            None,
        )
        if base is None or candidate is None:
            # A configuration that does not answer a set cannot be compared
            # on it. The lexical arm does not answer the structured set --
            # that is the question's shape, not a defect -- and a missing
            # measurement is not a zero: a zero would be a claim.
            skipped_sets += 1
            print(f"  {query_set}:")
            print("    not comparable (a configuration does not answer this set)")
            print()
            continue
        (ndcg_point, ndcg_low, ndcg_high), (mrr_point, mrr_low, mrr_high) = bootstrap_delta(base, candidate)
        quality = ndcg_point >= EFFECT_NDCG and mrr_point >= EFFECT_MRR
        separated = ndcg_low > 0.0 and mrr_low > 0.0
        no_slice_floor = ndcg_point >= SLICE_FLOOR
        print(f"  {query_set}:")
        print(f"    d-nDCG@10 {ndcg_point:+.3f}  95% CI [{ndcg_low:+.3f}, {ndcg_high:+.3f}]")
        print(f"    d-MRR     {mrr_point:+.3f}  95% CI [{mrr_low:+.3f}, {mrr_high:+.3f}]")
        print(f"    quality {'PASS' if quality else 'FAIL'} (needs >= {EFFECT_NDCG:+.3f} on both)")
        print(f"    CIs separated {'PASS' if separated else 'FAIL'}")
        print(f"    slice floor {'PASS' if no_slice_floor else 'FAIL'} (needs >= {SLICE_FLOOR:+.3f})")
        if quality and separated and no_slice_floor:
            kept_sets += 1
        if ndcg_point < SLICE_FLOOR:
            regressed = True
        print()
    # The LATENCY clause, on the path the harness measures.
    #
    # The harness drives the command line, and that is the COLD path: the
    # process starts, the index opens, and a model that is installed is
    # loaded and its shapes inferred. The design's number for the cold
    # path is "cold start < 1 s", and the warm path's 200 ms belongs to
    # the resident daemon, which this harness does not drive -- so the
    # warm number is reported as NOT MEASURED rather than as a pass.
    def worst_latency(config_id: int) -> float:
        times = [m.latency_ms for m in measurements if m.config == config_id]
        return max(times) if times else 0.0

    candidate_latency = worst_latency(candidate_id)
    base_latency = worst_latency(base_id)
    cold_ok = candidate_latency <= COLD_P95_MS
    no_regression = candidate_latency <= base_latency * (1.0 + LATENCY_REGRESSION)
    print("  latency:")
    print(f"    {COLD_LABEL} {candidate_latency:.1f} ms  {'PASS' if cold_ok else 'FAIL'} (needs <= {COLD_P95_MS:.0f} ms)")
    print(
        f"    regression {candidate_latency:.1f} ms vs {base_latency:.1f} ms  "
        f"{'PASS' if no_regression else 'FAIL'} (needs <= +{LATENCY_REGRESSION:.0%})"
    )
    # The cold start, in the design's sense: the FIRST run, with the page
    # cache flushed. The harness cannot flush the cache on every host, and
    # a cold number with a hot page cache is a warm number with a
    # different label -- so what the harness measured is named, and the
    # thing it did not measure is said out loud.
    print(f"    {COLD_START_NOTE}")
    # The WARM path: the resident server, which holds the model and the
    # index, and whose question costs a fraction of the command line's.
    # This is the measurement the cold numbers cannot stand in for -- the
    # cold number pays the model's load on EVERY query.
    warm_ok = True
    warm_line = "warm p95 (the daemon's) NOT MEASURED: the harness drives the command line"
    try:
        warm_candidate, warm_times = measure_warm(
            ctx.binary,
            ctx.corpus,
            ctx.sets,
            ctx.index,
            candidate_id,
            warm_mode(candidate_id),
            warm_flags(candidate_id),
        )
        warm_base, warm_base_times = measure_warm(
            ctx.binary,
            ctx.corpus,
            ctx.sets,
            ctx.index,
            base_id,
            warm_mode(base_id),
            warm_flags(base_id),
        )
    except (OSError, RuntimeError, AssertionError) as e:
        warm_line = (
            f"warm p95 (the daemon's) NOT MEASURED: the resident server could not be "
            f"driven ({e})"
        )
    else:
        warm_line = (
            f"warm p95 (the daemon's) {warm_candidate:.1f} ms "
            f"(the baseline's {warm_base:.1f} ms; {len(warm_times)} questions, "
            f"spread {min(warm_times):.1f}..{max(warm_times):.1f} ms)"
        )
        # The design's own criterion for the rerank tier, checked where the
        # number lives: the warm path.
        if "--rerank" in warm_flags(candidate_id):
            warm_ok = warm_candidate <= WARM_P95_MS
            warm_line += (
                f"  {'PASS' if warm_ok else 'FAIL'} "
                f"(the design's criterion for the tier: needs <= {WARM_P95_MS:.0f} ms)"
            )
    print(f"    {warm_line}")
    print()
    # The COST clause, measured on the index the harness just used.
    print("  cost:")
    mib = 1 << 20
    split = index_size_split(ctx.index)
    ratio = split["ratio"]
    if split["total"] <= 0:
        print(f"    index size NOT MEASURED: the index at {ctx.index} holds no bytes")
    else:
        print(
            f"    index size: total {split['total']} bytes ({split['total'] / mib:.1f} MiB) = "
            f"models {split['model']} B ({split['model'] / mib:.1f} MiB) + "
            f"vector segment {split['vector']} B ({split['vector'] / mib:.1f} MiB) + "
            f"rest {split['rest']} B ({split['rest'] / mib:.1f} MiB)"
        )
        if ratio is None:
            print("    ratio NOT MEASURED: the index holds no bytes to divide")
        else:
            print(
                f"    ratio = total_index_bytes / (total_index_bytes - vector_segment_bytes) = "
                f"{split['total']} / ({split['total']} - {split['vector']}) = {ratio:.3f}  "
                f"{'PASS' if ratio <= COST_RATIO_MAX else 'FAIL'} (needs <= {COST_RATIO_MAX:.1f})"
            )
    candidate = config_of(candidate_id)
    probe_flags = flags_for(candidate, "retrieval")
    probe_texts = [qs.queries[0].text for qs in ctx.sets if qs.queries and qs.name != "structured"]
    peak, ram_reason = measure_peak_ram(ctx.binary, ctx.corpus.root, ctx.index, probe_flags, probe_texts)
    ram_fail = False
    if peak is None:
        print(f"    RAM: NOT MEASURED ({ram_reason})")
    else:
        ceiling_bytes = ctx.ram_ceiling_mb * mib
        ram_fail = peak > ceiling_bytes
        print(
            f"    RAM: peak {peak / mib:.1f} MiB of a query process  "
            f"{'PASS' if not ram_fail else 'FAIL'} (ceiling {ctx.ram_ceiling_mb} MiB)"
        )
    print("    energy: Wh/1000 chunks NOT MEASURED: there is no power meter on the measurement host")
    print()
    cost_fail = (ratio is not None and ratio > COST_RATIO_MAX) or ram_fail
    # The FRESHNESS clause, measured by the controlled deletion probe on
    # a corpus the probe builds itself -- the clause is about the
    # mechanism, and the mechanism is the same code whatever corpus it
    # runs on.
    print("  freshness (a CONTROLLED corpus the probe builds itself, not the corpus under evaluation):")
    probe = freshness_probe(ctx.binary)
    if not probe["ok"]:
        print(f"    NOT MEASURED: {probe['error']}")
        print(f"the freshness probe failed: {probe['error']}", file=sys.stderr)
        print()
        return 2
    # The design's phase-2 criterion, on the same controlled corpus: a
    # one-file change must extract ONE file. The counter is on the wire
    # (the sync's summary names it), so the criterion is checkable by
    # anyone and not only by the person who wrote the indexer.
    incremental = incrementality_probe(ctx.binary)
    if not incremental["ok"]:
        print(f"    incrementality NOT MEASURED: {incremental['error']}")
        print(
            f"the incrementality probe failed: {incremental['error']}", file=sys.stderr
        )
        print()
        return 2
    incremental_ok = incremental["extracted"] <= 1
    print(
        f"    one-file change: {incremental['extracted']} file(s) extracted "
        f"({'PASS' if incremental_ok else 'FAIL'}; the design's criterion: needs <= 1, "
        f"over {incremental['files']} files)"
    )
    print(
        f"    positive control: the marker document was returned before the deletion "
        f"({probe['stale_before']} of {probe['results_before']} results named it)"
    )
    rate = probe["stale_rate"]
    print(
        f"    stale_result_rate = {probe['stale_after']} / {probe['results_after']} = {rate:.3f}  "
        f"{'PASS' if rate == 0.0 else 'FAIL'} (needs == 0)"
    )
    cov_fail = False
    if probe["coverage_unchanged"] is None:
        print("    coverage reporting NOT MEASURED: the status did not answer on one side")
    else:
        delta = probe["coverage_delta"]
        delta_text = f"{delta:+d} permille" if delta is not None else "n/a"
        cov_fail = not probe["coverage_unchanged"]
        print(
            f"    coverage reporting {'unchanged' if probe['coverage_unchanged'] else 'CHANGED'} "
            f"(coverage_permille {delta_text} across the deletion; the fields the status reports "
            f"are {'the same' if probe['coverage_unchanged'] else 'different'})"
        )
    print()
    freshness_fail = rate != 0.0 or cov_fail or not incremental_ok

    killers: list[str] = []
    if kept_sets < 2 or regressed:
        killers.append("quality")
    if not (cold_ok and no_regression and warm_ok):
        killers.append("latency")
    if cost_fail:
        killers.append("cost")
    if freshness_fail:
        killers.append("freshness")
    kept = not killers
    verdict = "KEEP" if kept else "KILL"
    suffix = f"; killed by: {', '.join(killers)}" if killers else ""
    print(
        f"VERDICT: {verdict} the candidate ({kept_sets} of the sets passed; "
        f"the rule needs 2; {skipped_sets} were not comparable{suffix})"
    )
    if not kept:
        print("The component stays behind an explicit flag, or is deleted. The numbers above")
        print("are what killed it, and they are recorded here so the decision is not lost.")
    return 0 if kept else 1


# ---- the self-test ----
#
# The pure logic of this harness, checked against fixtures it builds in a
# temporary directory -- no corpus, no binary. A case that fails fails
# the run: a harness whose arithmetic is wrong must not be trusted to
# measure anything.


def self_test() -> int:
    cases: list[tuple[str, bool, str]] = []

    def check(name: str, ok: bool, detail: str = "") -> None:
        cases.append((name, ok, detail))

    with tempfile.TemporaryDirectory(prefix="rgy-eval-selftest-") as td:
        # models.txt parsing: well-formed records, a malformed line that
        # must be skipped rather than crash the guard, CRLF, and empty.
        models_txt = os.path.join(td, "models.txt")
        with open(models_txt, "w", encoding="utf-8", newline="") as fh:
            fh.write(
                "sentence-transformers/all-MiniLM-L6-v2\t384\tsha256:aaa\tmodels/all-MiniLM-L6-v2\n"
                "not-a-record\n"
                "local/other\t256\tsha256:bbb\tmodels/other\r\n"
            )
        with open(models_txt, encoding="utf-8") as fh:
            parsed = parse_models_txt(fh.read())
        check(
            "models.txt: two well-formed records parsed, malformed line skipped",
            [m["id"] for m in parsed] == ["sentence-transformers/all-MiniLM-L6-v2", "local/other"],
            f"got {parsed!r}",
        )
        empty_txt = os.path.join(td, "empty.txt")
        open(empty_txt, "w").close()
        with open(empty_txt, encoding="utf-8") as fh:
            empty_text = fh.read()
        check("models.txt: an empty file names no models", parse_models_txt(empty_text) == [])
        check("models.txt: empty text names no models", parse_models_txt("") == [])

        # The model guard's verdicts: agreement, contradiction, absence,
        # and a status that does not answer.
        ids = {m["id"] for m in parsed}
        check(
            "model guard: the status's model among the index's ids agrees",
            model_consistency(ids, "local/other") == "agree",
            model_consistency(ids, "local/other"),
        )
        check(
            "model guard: a status model the index does not hold is a contradiction",
            model_consistency(ids, "someone-elses-model") == "contradiction",
            model_consistency(ids, "someone-elses-model"),
        )
        check(
            "model guard: no models.txt is absence, not a contradiction",
            model_consistency(set(), "rgy-hash-v1") == "absent",
            model_consistency(set(), "rgy-hash-v1"),
        )
        check(
            "model guard: a status with no model is unconfirmed",
            model_consistency(ids, None) == "unconfirmed",
            model_consistency(ids, None),
        )

        # The index-size split and the ratio, on a fixture index.

        # The latency clause's NAMES: the number the harness measures is
        # the command line's start-up with a warm page cache, and the
        # design's flushed-cache cold start is not measured. A label that
        # loses the caveat calls a warm number "cold", which is the
        # mistake the design names.
        check(
            "latency: the label says the page cache is warm",
            "page cache warm" in COLD_LABEL,
            COLD_LABEL,
        )
        check(
            "latency: the report says the flushed-cache cold start was NOT MEASURED",
            "NOT MEASURED" in COLD_START_NOTE and "flush" in COLD_START_NOTE,
            COLD_START_NOTE,
        )

        # The warm measurement runs the CONFIGURATION's flags, not the mode
        # alone: a configuration with the rerank tier runs the tier, or the
        # warm number is about a different system than the cold one.
        check(
            "warm: the mode is the configuration's own",
            warm_mode(2) == "lexical" and warm_mode(3) == "semantic" and warm_mode(5) == "hybrid",
            f"{warm_mode(2)} {warm_mode(3)} {warm_mode(5)}",
        )
        check(
            "warm: the rerank tier's flags travel with the server",
            warm_flags(5) == ["--rerank", "--rerank-top", "50"]
            and warm_flags(2) == [],
            f"{warm_flags(5)} {warm_flags(2)}",
        )

        # The installed models' BYTES, against the digests the index pins.
        # A model whose bytes do not hash to the pinned digest makes every
        # number a number about garbage, and the ids still agree.
        with tempfile.TemporaryDirectory(prefix="rgy-eval-models-") as td:
            models_dir = Path(td) / "models" / "m"
            models_dir.mkdir(parents=True)
            weights = models_dir / "model.onnx"
            weights.write_bytes(b"the weights")
            digest = hashlib.sha256(b"the weights").hexdigest()
            good = [{"id": "local/m", "digest": digest, "path": str(models_dir)}]
            check(
                "model digest: weights that hash to the pinned digest pass",
                model_digest_problems(good) == [],
                f"{model_digest_problems(good)}",
            )
            bad = [{"id": "local/m", "digest": "0" * 64, "path": str(models_dir)}]
            check(
                "model digest: weights that do not hash to the pinned digest are refused",
                len(model_digest_problems(bad)) == 1,
                f"{model_digest_problems(bad)}",
            )
            missing = [{"id": "local/m", "digest": digest, "path": str(Path(td) / "gone")}]
            check(
                "model digest: weights that are missing are refused",
                len(model_digest_problems(missing)) == 1,
                f"{model_digest_problems(missing)}",
            )

        # The corpus-shape guard: the index has to hold the corpus once.
        corpus = Corpus(
            root=Path(td),
            name="fixture",
            synthetic=True,
            note="",
            documents=[
                Document(path=f"d{i}.md", sha256="", licence="") for i in range(3)
            ],
        )
        code, line = corpus_shape_guard({"files": 3, "chunks": 3}, corpus, Path(td))
        check(
            "shape guard: an index that holds the corpus once is measured",
            code == 0 and line is not None,
            f"code={code} line={line!r}",
        )
        code, _ = corpus_shape_guard({"files": 9, "chunks": 9}, corpus, Path(td))
        check(
            "shape guard: an index that holds the corpus three times refuses",
            code == 2,
            f"code={code}",
        )
        code, _ = corpus_shape_guard({"files": 2, "chunks": 3}, corpus, Path(td))
        check(
            "shape guard: an index that holds part of the corpus refuses",
            code == 2,
            f"code={code}",
        )
        code, _ = corpus_shape_guard({"chunks": 3}, corpus, Path(td))
        check(
            "shape guard: a binary that reports no file count does not refuse",
            code == 0,
            f"code={code}",
        )

        idx = os.path.join(td, "idx")
        os.makedirs(os.path.join(idx, "seg"))
        os.makedirs(os.path.join(idx, "models"))
        with open(os.path.join(idx, "seg", "00000000000000000001-Vector-0.rgyseg"), "wb") as fh:
            fh.write(b"v" * 100)
        with open(os.path.join(idx, "seg", "00000000000000000001-Lexical-0.rgyseg"), "wb") as fh:
            fh.write(b"l" * 50)
        with open(os.path.join(idx, "seg", "00000000000000000001-Document-0.rgyseg"), "wb") as fh:
            fh.write(b"d" * 10)
        with open(os.path.join(idx, "models", "weights.onnx"), "wb") as fh:
            fh.write(b"m" * 1000)
        with open(os.path.join(idx, "GENERATION"), "wb") as fh:
            fh.write(b"2\n")
        split = index_size_split(idx)
        check(
            "index size: total splits into models + vector segment + rest",
            split["total"] == 1162 and split["model"] == 1000 and split["vector"] == 100 and split["rest"] == 62,
            f"got {split!r}",
        )
        check(
            "index size: the ratio is total / (total - vector)",
            split["ratio"] is not None and abs(split["ratio"] - 1162 / 1062) < 1e-12,
            f"got {split['ratio']!r}",
        )
        # No vector segment: the dense arm cost nothing on disk, and the
        # ratio is 1.0 -- not a division by zero, and not a pass by default.
        os.unlink(os.path.join(idx, "seg", "00000000000000000001-Vector-0.rgyseg"))
        split = index_size_split(idx)
        check(
            "index size: no vector segment means ratio 1.0",
            split["vector"] == 0 and split["ratio"] == 1.0,
            f"got {split!r}",
        )
        empty_idx = os.path.join(td, "empty-idx")
        os.makedirs(empty_idx)
        split = index_size_split(empty_idx)
        check(
            "index size: an empty index has no ratio to report",
            split["total"] == 0 and split["ratio"] is None,
            f"got {split!r}",
        )
        check("ratio: exactly 2.0 passes", cost_ratio(200, 100) == 2.0 and not cost_ratio(200, 100) > COST_RATIO_MAX)
        check("ratio: above 2.0 fails", cost_ratio(150, 100) == 3.0 and cost_ratio(150, 100) > COST_RATIO_MAX)
        check("ratio: no vector bytes means 1.0", cost_ratio(50, 0) == 1.0)

        # The stale-rate arithmetic.
        check("stale rate: 0 of 5 is 0.0", stale_rate(0, 5) == 0.0)
        check("stale rate: 2 of 5 is 0.4", abs(stale_rate(2, 5) - 0.4) < 1e-12)
        check("stale rate: no results at all is 0.0, not a crash", stale_rate(0, 0) == 0.0)

        # The coverage-delta comparison: same fields, different values is
        # unchanged reporting; a field that appears or disappears is not.
        before = {"schema": "rgy.status.v1", "freshness": {"coverage_permille": 1000, "stale": 0}}
        after = {"schema": "rgy.status.v1", "freshness": {"coverage_permille": 667, "stale": 1}}
        unchanged, delta, _note = coverage_reporting(before, after)
        check(
            "coverage: the same fields with new values is unchanged reporting",
            unchanged is True and delta == -333,
            f"got {unchanged!r} {delta!r}",
        )
        changed = {"schema": "rgy.status.v1", "freshness": {"coverage_permille": 667}}
        unchanged, _delta, _note = coverage_reporting(before, changed)
        check("coverage: a field that disappeared is a change", unchanged is False, f"got {unchanged!r}")
        unchanged, delta, _note = coverage_reporting(None, after)
        check("coverage: a missing status is not measured", unchanged is None and delta is None, f"got {unchanged!r}")

    failed = [c for c in cases if not c[1]]
    for name, ok, detail in cases:
        print(f"  {'PASS' if ok else 'FAIL'} {name}")
        if not ok:
            print(f"       got: {detail}")
    print(f"EVAL-RETRIEVAL SELF-TEST: cases={len(cases)} failed={len(failed)}")
    return 1 if failed else 0


# ---- the command line ------------------------------------------------------


def ram_probe_main(args: argparse.Namespace) -> int:
    """The hidden helper `measure_peak_ram` spawns.

    It runs the queries itself and prints one machine-readable line, so
    the parent's getrusage sample sees only these children. A number is
    printed only when one was measured.
    """
    flags = [f for f in args.flags.split("\x1f") if f]
    texts = [t for t in args.queries.split("\x1f") if t]
    peak, reason = _peak_rss_of_queries(Path(args.bin), Path(args.root), Path(args.index), flags, texts)
    if peak is None:
        print(f"peak_rss_bytes=0 reason={reason or 'no measurement'}")
    else:
        print(f"peak_rss_bytes={peak}")
    return 0


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument(
        "--self-test",
        action="store_true",
        help="run the harness's own pure logic against fixtures and exit",
    )
    sub = parser.add_subparsers(dest="command", required=False)

    for name in ("measure", "decide"):
        child = sub.add_parser(name)
        child.add_argument("--corpus", type=Path, default=Path("eval/corpus.toml"))
        child.add_argument("--queries", type=Path, default=Path("eval/queries"))
        child.add_argument("--bin", type=Path, default=Path("target/debug/searchctl"))
        child.add_argument("--index", type=Path, default=Path(".dev/eval-index"))
        child.add_argument("--skip-sync", action="store_true", help="reuse the index as it is")
        child.add_argument(
            "--require-neural-model",
            action="store_true",
            help="refuse to measure when the index holds no models.txt (the dense arm "
            "would be the built-in hashing embedder, not a neural model)",
        )
        child.add_argument(
            "--ram-ceiling-mb",
            type=int,
            default=RAM_CEILING_MB_DEFAULT,
            help=f"the RAM ceiling for the cost clause (default {RAM_CEILING_MB_DEFAULT} MiB)",
        )
        if name == "decide":
            child.add_argument("--baseline", type=int, default=2, help="the configuration to compare against")
            child.add_argument("--candidate", type=int, default=4, help="the configuration to judge")

    # The hidden helper the RAM measurement spawns; not part of the
    # harness's interface, and documented only here.
    probe = sub.add_parser("ram-probe")
    probe.add_argument("--bin", required=True)
    probe.add_argument("--root", required=True)
    probe.add_argument("--index", required=True)
    probe.add_argument("--flags", default="")
    probe.add_argument("--queries", default="")

    args = parser.parse_args()

    if args.self_test:
        return self_test()
    if args.command == "ram-probe":
        return ram_probe_main(args)
    if args.command is None:
        parser.error("a command is required: measure, decide, or --self-test")

    corpus = load_corpus(args.corpus)
    sets = load_query_sets(args.queries)
    if not sets:
        print("no query sets", file=sys.stderr)
        return 2

    problems = check_corpus(corpus)
    if problems:
        print("the corpus does not match its manifest:", file=sys.stderr)
        for problem in problems:
            print(f"  {problem}", file=sys.stderr)
        print("the hashes are recorded so a corpus whose files moved cannot be measured", file=sys.stderr)
        return 2

    index = args.index.resolve()
    index.mkdir(parents=True, exist_ok=True)
    if not args.skip_sync:
        completed = subprocess.run(
            [str(args.bin), "sync", "--root", str(corpus.root), "--index", str(index)],
            capture_output=True,
            text=True,
            check=False,
        )
        if completed.returncode != 0:
            print(f"the sync failed: {completed.stderr}", file=sys.stderr)
            return 2

    # The model guard runs before anything is measured: a number about
    # the wrong model is worse than no number, so a contradiction
    # refuses the run outright.
    guard_code, dense_arm_line = model_guard(args.bin, index, args.require_neural_model)
    if guard_code != 0:
        return guard_code

    # The shape of the index: it has to hold the corpus ONCE. The check
    # runs before anything is measured, for the same reason the model
    # guard does -- a number about another system is worse than no number.
    shape_code, shape_line = corpus_shape_guard(status_json(args.bin, index), corpus, index)
    if shape_code != 0:
        return shape_code

    measurements = measure(args.bin, corpus, sets, index)

    print(f"corpus: {corpus.name} ({len(corpus.documents)} documents)")
    if corpus.synthetic:
        print("  SYNTHETIC CORPUS -- these numbers measure the harness, not retrieval.")
    print(f"host: {host_and_date()}")
    # The BUILD matters for the latency and not for the quality, and the
    # difference is not small: the neural arm loads a model and infers
    # its shapes, and a debug build does that several times slower. So
    # the report says which binary it measured, because a latency number
    # without its build is not a latency number.
    build = "release" if "release" in str(args.bin) else "debug"
    print(f"build: {build} ({args.bin})")
    # Every report names the model the dense arm used, so a number can
    # never be read without the system that produced it.
    if dense_arm_line:
        print(dense_arm_line)
    if shape_line:
        print(shape_line)
    print()
    print("vocabulary overlap with the target documents (a paraphrase set wants ~0):")
    for query_set in sets:
        overlaps = [
            vocabulary_overlap(query, corpus)
            for query in query_set.queries
        ]
        values = [o for o in overlaps if not math.isnan(o)]
        if values:
            print(f"  {query_set.name}: mean {sum(values) / len(values):.2f}")
    print()
    print(render_table(measurements))
    print()

    if args.command == "decide":
        ctx = DecideContext(
            binary=args.bin,
            index=index,
            corpus=corpus,
            sets=sets,
            ram_ceiling_mb=args.ram_ceiling_mb,
        )
        return decide(measurements, args.baseline, args.candidate, ctx)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
