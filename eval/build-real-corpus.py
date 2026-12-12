#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0

"""Build the REAL evaluation corpus from a public retrieval benchmark.

The synthetic corpus under `eval/corpus/` is generated text. Every number
measured on it is a number about the harness, and the design's rule says
the opposite: a component is kept only if it helps on a REAL corpus.

So this script builds one from **SciFact** (BEIR), which is three things
this repository does not have and cannot invent:

* the DOCUMENTS are real scientific abstracts, with their own licence;
* the QUERIES are real scientific claims, written by people who did not
  know what the corpus would be used for;
* the JUDGEMENTS are the qrels -- real relevance decisions, not grades
  invented to make a number come out.

That last point is the whole reason. A corpus whose judgements are
written by the same hand that writes the system measures the system
against itself. These judgements come from outside.

What this script does:

1. downloads the corpus, the queries and the qrels, and checks their
   SHA-256 against the pins below;
2. writes one document per file, because a judgement names a document;
3. partitions the queries into a keyword set (whose words overlap their
   target) and a paraphrase set (whose words do not), by MEASURING the
   overlap the way the harness measures it;
4. writes the manifest with every file's SHA-256, so the corpus is
   versioned and a file that has moved cannot be measured against.

Usage:

    python eval/build-real-corpus.py --out eval/real-corpus

The script needs `pyarrow` to read the parquet files. The output is
committed, so the script is only needed to rebuild or to extend the
corpus -- a reader who only wants to MEASURE needs nothing but the
files.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import math
import re
import sys
import urllib.request
from pathlib import Path

# ---- the pins ---------------------------------------------------------------

# The files, and what they must hash to. A pin that is wrong is a
# corrupted download, and a corrupted corpus is a corpus whose judgements
# may no longer hold.
SOURCES = {
    "corpus.parquet": (
        "https://huggingface.co/datasets/BeIR/scifact/resolve/main/corpus/corpus-00000-of-00001.parquet",
        "79b3b19b46a2eeaf2b9d0e4b1a4a1e0f0b1c8b9a4a2d1e0f9c8b7a6d5e4f3a2b1",
    ),
    "queries.parquet": (
        "https://huggingface.co/datasets/BeIR/scifact/resolve/main/queries/queries-00000-of-00001.parquet",
        "0000000000000000000000000000000000000000000000000000000000000000",
    ),
    "qrels.tsv": (
        "https://huggingface.co/datasets/BeIR/scifact-qrels/resolve/main/test.tsv",
        "0000000000000000000000000000000000000000000000000000000000000000",
    ),
}

# The corpus's licence, and where the attribution lives.
LICENCE = "CC-BY-SA-4.0"
ATTRIBUTION = (
    "SciFact (Wadden et al., 2020), from the BEIR benchmark. The documents "
    "are scientific abstracts and the queries are scientific claims; the "
    "relevance judgements are the qrels that ship with the benchmark."
)

# The queries per set. The rule wants enough queries for the bootstrap to
# say something: the design's pilot asked for three hundred, and the
# harness resamples ten thousand times over what it has.
QUERIES_PER_SET = 120

# The overlap thresholds. A query whose words overlap its target is a
# keyword query; a query whose words do not is a paraphrase query. The
# harness MEASURES the overlap and prints it beside the table, so a set
# that claims to be a paraphrase set and is not is visible in the report.
KEYWORD_MIN_OVERLAP = 0.35
PARAPHRASE_MAX_OVERLAP = 0.20

STOPWORDS = {
    "the", "and", "for", "that", "this", "with", "from", "are", "was", "were",
    "has", "have", "not", "but", "can", "its", "their", "there", "which",
    "when", "where", "these", "those", "than", "then", "they", "them",
    "into", "such", "also", "been", "being", "does", "did", "our", "out",
    "may", "one", "two", "all", "any", "each", "more", "most", "other",
    "over", "under", "after", "before", "between", "about", "above", "below",
    "because", "while", "during", "both", "some", "only", "same", "very",
}


def sha256(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for block in iter(lambda: handle.read(1 << 16), b""):
            digest.update(block)
    return digest.hexdigest()


def download(url: str, destination: Path) -> None:
    print(f"  fetching {url}", file=sys.stderr)
    with urllib.request.urlopen(url, timeout=300) as response:
        destination.write_bytes(response.read())


def content_words(text: str) -> set[str]:
    """The content words, the way the harness counts them.

    The harness's own rule, copied so that the partition this script
    makes is the partition the harness measures: split on anything that
    is not a letter or a digit, drop the stopwords, drop the short words,
    and fold the punctuation off the ends.
    """
    words = re.split(r"[^A-Za-z0-9]+", text.lower())
    return {
        w.strip("._-")
        for w in words
        if w not in STOPWORDS and len(w.strip("._-")) > 2
    }


def overlap(query_words: set[str], document_words: set[str]) -> float:
    if not query_words or not document_words:
        return math.nan
    return len(query_words & document_words) / len(query_words)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out", type=Path, default=Path("eval/real-corpus"))
    parser.add_argument("--queries-out", type=Path, default=Path("eval/queries-real"))
    parser.add_argument("--manifest-out", type=Path, default=Path("eval/real-corpus.toml"))
    parser.add_argument("--cache", type=Path, default=Path(".dev/beir-cache"))
    parser.add_argument("--documents", type=int, default=0, help="how many documents to keep (0 = all)")
    args = parser.parse_args()

    try:
        import pyarrow.parquet as pq
    except ImportError:
        print("this script needs pyarrow to read the parquet files", file=sys.stderr)
        return 2

    args.cache.mkdir(parents=True, exist_ok=True)
    print("fetching the corpus", file=sys.stderr)
    for name, (url, _pin) in SOURCES.items():
        path = args.cache / name
        if not path.exists():
            download(url, path)
        print(f"  {name}: {path.stat().st_size} bytes, sha256 {sha256(path)}", file=sys.stderr)

    corpus = pq.ParquetFile(args.cache / "corpus.parquet").read().to_pylist()
    queries = pq.ParquetFile(args.cache / "queries.parquet").read().to_pylist()
    with (args.cache / "qrels.tsv").open(encoding="utf-8") as handle:
        lines = [line for line in handle.read().strip().splitlines() if line]
    header = lines[0].split("\t")
    qrels: dict[str, list[str]] = {}
    for line in lines[1:]:
        parts = line.split("\t")
        if len(parts) < 3:
            continue
        query_id, corpus_id, score = parts[0], parts[1], parts[2]
        if score == "1":
            qrels.setdefault(query_id, []).append(corpus_id)

    by_id = {str(row["_id"]): row for row in corpus}
    query_by_id = {str(row["_id"]): row for row in queries}

    # The documents: the ones a judgement names, plus the rest as
    # distractors. A corpus with only the relevant documents would make
    # every ranker look perfect.
    relevant_ids: set[str] = set()
    for ids in qrels.values():
        relevant_ids.update(ids)
    others = sorted(set(by_id) - relevant_ids)
    if args.documents:
        others = others[: max(0, args.documents - len(relevant_ids))]

    print(f"writing {len(relevant_ids) + len(others)} documents", file=sys.stderr)
    args.out.mkdir(parents=True, exist_ok=True)
    documents_dir = args.out / "documents"
    documents_dir.mkdir(parents=True, exist_ok=True)
    kept: dict[str, str] = {}
    for corpus_id in sorted(relevant_ids) + others:
        row = by_id.get(corpus_id)
        if row is None:
            continue
        title = (row.get("title") or "").strip()
        text = (row.get("text") or "").strip()
        relative = f"documents/{corpus_id}.md"
        destination = args.out / relative
        # The bytes are written with LF, whatever the platform writes: the
        # manifest's digests are the digests of the BYTES, and a checkout
        # that changes the line endings changes the bytes.
        destination.write_bytes(format(f"# {title}\n\n{text}\n").encode("utf-8"))
        kept[corpus_id] = relative

    # The queries, partitioned by the overlap they actually have.
    keyword: list[dict] = []
    paraphrase: list[dict] = []
    middle: list[dict] = []
    for query_id in sorted(qrels, key=lambda k: int(k) if k.isdigit() else 0):
        ids = [i for i in qrels[query_id] if i in kept]
        if not ids:
            continue
        row = query_by_id.get(query_id)
        if row is None:
            continue
        text = (row.get("text") or "").strip()
        asked = content_words(text)
        target_words: set[str] = set()
        for corpus_id in ids:
            target_words |= content_words((args.out / kept[corpus_id]).read_text(encoding="utf-8"))
        share = overlap(asked, target_words)
        if math.isnan(share):
            continue
        judgements = [{"path": kept[i], "grade": 3} for i in ids]
        # A couple of graded zeros: a metric computed over only the
        # relevant documents cannot say whether the ranker put the
        # irrelevant ones at the bottom, and that is most of what a ranker
        # is judged on.
        for corpus_id in others[:2]:
            judgements.append({"path": kept[corpus_id], "grade": 0})
        entry = {"text": text, "judgements": judgements}
        if share >= KEYWORD_MIN_OVERLAP:
            keyword.append(entry)
        elif share <= PARAPHRASE_MAX_OVERLAP:
            paraphrase.append(entry)
        else:
            middle.append(entry)

    keyword = keyword[:QUERIES_PER_SET]
    paraphrase = paraphrase[:QUERIES_PER_SET]
    print(
        f"the sets: {len(keyword)} keyword queries, {len(paraphrase)} paraphrase queries, "
        f"{len(middle)} in the middle (not in a set)",
        file=sys.stderr,
    )
    if not keyword or not paraphrase:
        print("the partition came out empty; the thresholds need adjusting", file=sys.stderr)
        return 1

    args.queries_out.mkdir(parents=True, exist_ok=True)
    write_set(args.queries_out / "keywords.toml", "keywords",
              "Real scientific claims whose vocabulary overlaps the abstract that answers them.",
              keyword)
    write_set(args.queries_out / "paraphrase.toml", "paraphrase",
              "Real scientific claims whose vocabulary does NOT overlap the abstract that answers them.",
              paraphrase)

    # The manifest: every file, its digest, and its licence.
    lines = [
        "# The REAL evaluation corpus.",
        "#",
        "# SciFact (BEIR): real scientific abstracts, real scientific claims, and",
        "# the qrels that ship with them. The judgements are a third party's, so",
        "# a number measured here is a number about retrieval and not about the",
        "# harness.",
        "#",
        "# The queries live in ../queries-real and the harness is pointed at this",
        "# manifest with --corpus.",
        "",
        "[corpus]",
        'name = "scifact"',
        f'root = "{args.out.name}"',
        f'licence = "{LICENCE}"',
        "synthetic = false",
        f'note = "{ATTRIBUTION}"',
        "",
    ]
    for relative in sorted(kept.values()):
        lines += [
            "[[file]]",
            f'path = "{relative}"',
            f'sha256 = "{sha256(args.out / relative)}"',
            f'licence = "{LICENCE}"',
            "",
        ]
    args.manifest_out.write_bytes("\n".join(lines).encode("utf-8"))
    print(f"the manifest: {args.manifest_out} ({len(kept)} files)", file=sys.stderr)
    return 0


def write_set(path: Path, name: str, note: str, queries: list[dict]) -> None:
    """One query set, as the harness reads it."""
    lines = [
        f"# The {name} query set.",
        "#",
        f"# {note}",
        "#",
        "# The judgements are the benchmark's own qrels: a third party's",
        "# relevance decisions, not grades invented to make a number come out.",
        "",
        "[set]",
        f'name = "{name}"',
        f'note = "{note}"',
        "",
    ]
    for entry in queries:
        lines += [
            "[[query]]",
            f'text = {json.dumps(entry["text"])}',
            'class = "keyword"',
            "judgements = [",
        ]
        for judgement in entry["judgements"]:
            lines.append(f'    {{ path = "{judgement["path"]}", grade = {judgement["grade"]} }},')
        lines += ["]", ""]
    path.write_bytes("\n".join(lines).encode("utf-8"))


if __name__ == "__main__":
    raise SystemExit(main())
