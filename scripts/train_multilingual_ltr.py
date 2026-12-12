#!/usr/bin/env python3
"""Train and export rgy's lightweight <1ms multilingual Stage-2 LTR ONNX reranker.

Zero external Python dependencies (pure Python 3 standard library).

Covers all 57 natural languages in ``rgy_core::lang::LangId::ALL_NATURAL`` across
all six script families (Latin, EastAsian, SoutheastAsian, Indic, Arabic,
Cyrillic, Other) plus ``Code``, ``Unknown``, and ``LANG_FLAG_MIXED``
code-switching chunks.

Usage:
    python3 scripts/train_multilingual_ltr.py            # train + export + report
    python3 scripts/train_multilingual_ltr.py --write-rust
    python3 scripts/train_multilingual_ltr.py --check
"""

from __future__ import annotations

import argparse
import hashlib
import math
import pathlib
import random
import re
import struct
import sys

REPO_ROOT = pathlib.Path(__file__).resolve().parent.parent
ONNX_OUT = REPO_ROOT / "assets" / "models" / "multilingual_ltr_v1.onnx"
RUST_LTR_PATH = REPO_ROOT / "crates" / "core" / "src" / "ltr.rs"

LTR_FEATURES = 16
LTR_HIDDEN = 16

LANG_FLAG_CODE_HEAVY = 1 << 0
LANG_FLAG_MIXED = 1 << 1

UNKNOWN = 0
CODE = 1

# Exact mirror of `rgy_core::lang::LangId::ALL_NATURAL` grouped by `ScriptFamily`.
SCRIPT_FAMILIES: dict[str, list[str]] = {
    "Latin": [
        "en", "pt", "es", "fr", "de", "it", "id", "vi", "tr", "pl", "nl",
        "ro", "cs", "sv", "hu", "fi", "sw", "tl", "ha", "yo", "uz", "az",
    ],
    "EastAsian": ["zh", "ja", "ko"],
    "SoutheastAsian": ["th", "lo", "km", "my"],
    "Indic": ["hi", "mr", "ne", "bn", "pa", "ta", "te", "gu", "kn", "ml", "or", "si"],
    "Arabic": ["ar", "fa", "ur", "ps"],
    "Cyrillic": ["ru", "uk", "be", "bg", "sr", "kk", "mn"],
    "Other": ["el", "he", "am", "ka", "hy"],
}

ALL_NATURAL: list[str] = [code for codes in SCRIPT_FAMILIES.values() for code in codes]
LANG_TO_FAMILY: dict[str, str] = {
    code: fam for fam, codes in SCRIPT_FAMILIES.items() for code in codes
}
UNSPACED_LANGS = set(SCRIPT_FAMILIES["EastAsian"] + SCRIPT_FAMILIES["SoutheastAsian"])


def is_natural(lang: str) -> bool:
    return lang in LANG_TO_FAMILY


def script_family(lang: str) -> str:
    if lang == "und":
        return "Unknown"
    if lang == "code":
        return "Code"
    return LANG_TO_FAMILY.get(lang, "Unknown")


def extract_features(
    exact_cal: float,
    lexical_cal: float,
    dense_cal: float,
    rrf_cal: float,
    hit_arms: int,
    active_arms: int,
    doc_lang: str,
    query_lang: str,
    lang_order: list[str],
    doc_lang_conf_q8: int,
    doc_lang_flags: int,
    ordinal: int,
    stale: bool,
) -> list[float]:
    """Exact bit-for-bit counterpart to `rgy_core::ltr::extract_features`."""
    ex = min(max(exact_cal, 0.0), 1.0)
    lx = min(max(lexical_cal, 0.0), 1.0)
    dn = min(max(dense_cal, 0.0), 1.0)
    rf = min(max(rrf_cal, 0.0), 1.0)
    arm_agree = min(hit_arms, active_arms) / active_arms if active_arms > 0 else 0.0

    both_nat = is_natural(doc_lang) and is_natural(query_lang)
    cross_lingual_dense = dn * (1.0 - lx) if (both_nat and doc_lang != query_lang) else 0.0

    if doc_lang == "und":
        q_doc_match = 0.5
    elif both_nat and doc_lang == query_lang:
        q_doc_match = 1.0
    else:
        q_doc_match = 0.0

    same_fam = 1.0 if (both_nat and script_family(doc_lang) == script_family(query_lang)) else 0.0

    pref_score = 0.0
    if lang_order and is_natural(doc_lang):
        for rank, pref in enumerate(lang_order[:8]):
            if pref == doc_lang:
                pref_score = 1.0 / (1.0 + 0.45 * rank)
                break
    pref_active = 1.0 if lang_order else 0.0

    conf = min(max(doc_lang_conf_q8, 0), 255) / 255.0
    is_mixed = 1.0 if (doc_lang_flags & LANG_FLAG_MIXED) != 0 else 0.0
    is_code = 1.0 if (doc_lang == "code" or (doc_lang_flags & LANG_FLAG_CODE_HEAVY) != 0) else 0.0
    is_unspaced = 1.0 if (doc_lang in UNSPACED_LANGS or query_lang in UNSPACED_LANGS) else 0.0
    is_first = 1.0 / (1.0 + min(ordinal, 64))
    is_fresh = 0.0 if stale else 1.0

    return [
        ex,
        lx,
        dn,
        rf,
        arm_agree,
        cross_lingual_dense,
        q_doc_match,
        same_fam,
        pref_score,
        pref_active,
        conf,
        is_mixed,
        is_code,
        is_unspaced,
        is_first,
        is_fresh,
    ]


def oracle_score(feat: list[float]) -> float:
    """Domain oracle balancing semantic/exact/lexical quality and multilingual ordering."""
    (
        ex,
        lx,
        dn,
        rf,
        arm_agree,
        cross_dn,
        q_doc_match,
        same_fam,
        pref_score,
        _pref_active,
        conf,
        is_mixed,
        is_code,
        _is_unspaced,
        is_first,
        is_fresh,
    ) = feat

    rel = (
        0.38 * ex
        + 0.42 * dn
        + 0.28 * lx
        + 0.16 * rf
        + 0.22 * arm_agree
        + 0.10 * is_fresh
        + 0.04 * is_first
    )
    # Cross-lingual semantic rescue: high dense score + zero lexical overlap.
    cross_rescue = 0.36 * cross_dn
    # Tab language preference scaled smoothly by detector confidence (and damped on uncertain ids).
    pref_term = pref_score * (0.04 + 0.30 * conf)
    # Mixed-language / code-switching documents matching query evidence.
    mixed_term = 0.16 * is_mixed * min(1.0, dn + 0.5 * lx + 0.5 * ex)
    # Same language / script affinity + slight penalty on unrequested stale/code noise.
    lang_affinity = 0.07 * q_doc_match + 0.03 * same_fam - 0.02 * is_code * (1.0 - max(ex, dn))
    return rel + cross_rescue + pref_term + mixed_term + lang_affinity


def sample_candidate(rng: random.Random, scenario_lang: str | None = None) -> dict:
    q_lang = scenario_lang or rng.choice(ALL_NATURAL)
    order_pool = [q_lang] + rng.sample([l for l in ALL_NATURAL if l != q_lang], k=2)
    lang_order = order_pool[: rng.randint(1, 3)]
    doc_lang = rng.choice(ALL_NATURAL + ["code", "und"])
    ex = rng.choice([0.0, 0.0, rng.uniform(0.3, 1.0)])
    lx = rng.uniform(0.0, 1.0)
    dn = rng.uniform(0.0, 1.0)
    rf = min(1.0, 0.3 * ex + 0.35 * lx + 0.35 * dn)
    active_arms = rng.choice([2, 3])
    hit_arms = int(ex > 0.05) + int(lx > 0.05) + int(dn > 0.05)
    hit_arms = min(max(hit_arms, 1), active_arms)
    conf_q8 = rng.randint(40, 255)
    flags = LANG_FLAG_MIXED if rng.random() < 0.2 else 0
    if doc_lang == "code":
        flags |= LANG_FLAG_CODE_HEAVY
    ordinal = rng.choice([0, 0, 1, 3, 12])
    stale = rng.random() < 0.08
    feat = extract_features(
        ex, lx, dn, rf, hit_arms, active_arms, doc_lang, q_lang,
        lang_order, conf_q8, flags, ordinal, stale,
    )
    return {
        "feat": feat,
        "score": oracle_score(feat),
        "family": script_family(doc_lang if is_natural(doc_lang) else q_lang),
        "mixed": (flags & LANG_FLAG_MIXED) != 0,
    }


def make_invariant_pair(rng: random.Random, kind: int, lang: str) -> tuple[list[float], list[float], str]:
    other_langs = [l for l in ALL_NATURAL if l != lang]
    l1, l2, l3 = rng.sample(other_langs, 3)

    if kind == 0:
        # Invariant A: equal relevance -> strictly honor lang_order across all scripts.
        order = [lang, l1, l2]
        r_a = rng.randint(0, 2)
        r_b = rng.randint(r_a + 1, 3)
        dl_a = order[r_a]
        dl_b = order[r_b] if r_b < 3 else l3
        lx = rng.uniform(0.55, 0.90)
        dn = rng.uniform(0.55, 0.90)
        rf = (lx + dn) * 0.5
        fa = extract_features(0.0, lx, dn, rf, 2, 2, dl_a, lang, order, 230, 0, 0, False)
        fb = extract_features(0.0, lx, dn, rf, 2, 2, dl_b, lang, order, 230, 0, 0, False)
        return fa, fb, script_family(lang)

    if kind == 1:
        # Invariant B: cross-lingual semantic rescue beats weak preferred-language noise.
        order = [lang, l1]
        dn_hi = rng.uniform(0.82, 1.00)
        fa = extract_features(0.0, 0.0, dn_hi, 0.45 * dn_hi, 1, 2, l2, lang, order, 225, 0, 0, False)
        lx_lo = rng.uniform(0.05, 0.22)
        dn_lo = rng.uniform(0.00, 0.18)
        fb = extract_features(0.0, lx_lo, dn_lo, 0.12, 1, 2, lang, lang, order, 225, 0, 0, False)
        return fa, fb, script_family(l2)

    if kind == 2:
        # Invariant C: mixed/code-switching strong hit beats weak monolingual hit.
        order = [lang]
        fa = extract_features(0.0, 0.72, 0.84, 0.78, 2, 2, lang, lang, order, 180, LANG_FLAG_MIXED, 0, False)
        fb = extract_features(0.0, 0.28, 0.22, 0.25, 1, 2, lang, lang, order, 230, 0, 0, False)
        return fa, fb, "Mixed"

    if kind == 3:
        # Invariant D: exact + multi-arm agreement beats single-arm noise across all scripts.
        order = [lang, l1]
        fa = extract_features(1.0, 0.78, 0.80, 0.85, 3, 3, lang, lang, order, 220, 0, 0, False)
        fb = extract_features(0.0, 0.42, 0.0, 0.28, 1, 3, lang, lang, order, 240, 0, 0, False)
        return fa, fb, script_family(lang)

    if kind == 4:
        # Invariant E: low confidence attenuates preference swing when candidate is slightly stronger.
        order = [lang, l1]
        fa = extract_features(0.0, 0.68, 0.72, 0.70, 2, 2, l1, lang, order, 220, 0, 0, False)
        fb = extract_features(0.0, 0.56, 0.58, 0.57, 2, 2, lang, lang, order, 25, 0, 0, False)
        return fa, fb, script_family(lang)

    # Invariant F: fresh + opening chunk tiebreak.
    order = [lang]
    fa = extract_features(0.0, 0.75, 0.75, 0.75, 2, 2, lang, lang, order, 220, 0, 0, False)
    fb = extract_features(0.0, 0.75, 0.75, 0.75, 2, 2, lang, lang, order, 220, 0, 8, True)
    return fa, fb, script_family(lang)


def build_datasets(seed: int = 20261211):
    rng = random.Random(seed)
    train_pairs: list[tuple[list[float], list[float], str]] = []
    val_pairs: list[tuple[list[float], list[float], str]] = []

    # 1) Guaranteed coverage of all 57 languages x 6 invariants in both train and val.
    for lang in ALL_NATURAL:
        for kind in range(6):
            for _ in range(18):
                train_pairs.append(make_invariant_pair(rng, kind, lang))
            for _ in range(4):
                val_pairs.append(make_invariant_pair(rng, kind, lang))

    # 2) Diverse random oracle pairs stratified across families.
    def add_random_pairs(dst: list[tuple[list[float], list[float], str]], count: int):
        i = 0
        while len(dst) < count:
            lang = ALL_NATURAL[i % len(ALL_NATURAL)]
            i += 1
            a = sample_candidate(rng, lang)
            b = sample_candidate(rng, lang)
            if abs(a["score"] - b["score"]) < 0.04:
                continue
            fam = "Mixed" if (a["mixed"] or b["mixed"]) else script_family(lang)
            if a["score"] > b["score"]:
                dst.append((a["feat"], b["feat"], fam))
            else:
                dst.append((b["feat"], a["feat"], fam))

    add_random_pairs(train_pairs, 8400)
    add_random_pairs(val_pairs, 2200)

    # 3) 300 ranked lists of 10 items each for NDCG@5 evaluation across all families.
    val_lists: list[tuple[str, list[tuple[list[float], float]]]] = []
    for idx in range(300):
        lang = ALL_NATURAL[idx % len(ALL_NATURAL)]
        items = []
        for _ in range(10):
            c = sample_candidate(rng, lang)
            items.append((c["feat"], c["score"]))
        val_lists.append((script_family(lang), items))

    rng.shuffle(train_pairs)
    return train_pairs, val_pairs, val_lists


class MlpLtr:
    """Two-layer [16 -> 16 (ReLU) -> 1] LTR scorer with pure-Python Adam trainer."""

    def __init__(self, seed: int = 20261211):
        rng = random.Random(seed)
        s1 = math.sqrt(2.0 / LTR_FEATURES)
        s2 = math.sqrt(2.0 / LTR_HIDDEN)
        self.w1 = [[rng.gauss(0.0, s1) for _ in range(LTR_HIDDEN)] for _ in range(LTR_FEATURES)]
        self.b1 = [0.0 for _ in range(LTR_HIDDEN)]
        self.w2 = [rng.gauss(0.0, s2) for _ in range(LTR_HIDDEN)]
        self.b2 = 0.0

    def forward(self, x: list[float]) -> tuple[float, list[float], list[float]]:
        pre = [self.b1[j] + sum(x[i] * self.w1[i][j] for i in range(LTR_FEATURES)) for j in range(LTR_HIDDEN)]
        hid = [v if v > 0.0 else 0.0 for v in pre]
        out = self.b2 + sum(hid[j] * self.w2[j] for j in range(LTR_HIDDEN))
        return out, pre, hid

    def predict(self, x: list[float]) -> float:
        return self.forward(x)[0]

    def snap_f32(self) -> None:
        """Round weights strictly to IEEE-754 float32 so Python ONNX == Rust f32."""
        f32 = lambda v: struct.unpack("<f", struct.pack("<f", v))[0]
        self.w1 = [[f32(v) for v in row] for row in self.w1]
        self.b1 = [f32(v) for v in self.b1]
        self.w2 = [f32(v) for v in self.w2]
        self.b2 = f32(self.b2)


def train_model(train_pairs: list[tuple[list[float], list[float], str]], epochs: int = 22) -> MlpLtr:
    model = MlpLtr()
    lr = 0.015
    beta1, beta2, eps = 0.9, 0.999, 1e-8
    l2 = 1e-4
    batch_size = 128

    m_w1 = [[0.0] * LTR_HIDDEN for _ in range(LTR_FEATURES)]
    v_w1 = [[0.0] * LTR_HIDDEN for _ in range(LTR_FEATURES)]
    m_b1 = [0.0] * LTR_HIDDEN
    v_b1 = [0.0] * LTR_HIDDEN
    m_w2 = [0.0] * LTR_HIDDEN
    v_w2 = [0.0] * LTR_HIDDEN
    m_b2 = 0.0
    v_b2 = 0.0

    step = 0
    scale = 6.0  # crisp logistic margin separation
    for epoch in range(epochs):
        cur_lr = lr * (0.92 ** epoch)
        for start in range(0, len(train_pairs), batch_size):
            batch = train_pairs[start : start + batch_size]
            inv_n = 1.0 / len(batch)
            gw1 = [[0.0] * LTR_HIDDEN for _ in range(LTR_FEATURES)]
            gb1 = [0.0] * LTR_HIDDEN
            gw2 = [0.0] * LTR_HIDDEN
            gb2 = 0.0

            for x_pos, x_neg, _ in batch:
                s_pos, pre_p, hid_p = model.forward(x_pos)
                s_neg, pre_n, hid_n = model.forward(x_neg)
                diff = scale * (s_pos - s_neg)
                # d/d(diff) log(1 + exp(-diff)) = -sigmoid(-diff)
                if diff >= 0.0:
                    sig_neg = math.exp(-diff) / (1.0 + math.exp(-diff))
                else:
                    sig_neg = 1.0 / (1.0 + math.exp(diff))
                g_pos = -scale * sig_neg * inv_n
                g_neg = -g_pos

                for x, pre, hid, g in ((x_pos, pre_p, hid_p, g_pos), (x_neg, pre_n, hid_n, g_neg)):
                    gb2 += g
                    for j in range(LTR_HIDDEN):
                        gw2[j] += g * hid[j]
                        if pre[j] > 0.0:
                            gh = g * model.w2[j]
                            gb1[j] += gh
                            for i in range(LTR_FEATURES):
                                gw1[i][j] += gh * x[i]

            step += 1
            b1_corr = 1.0 - beta1 ** step
            b2_corr = 1.0 - beta2 ** step
            for i in range(LTR_FEATURES):
                for j in range(LTR_HIDDEN):
                    grad = gw1[i][j] + l2 * model.w1[i][j]
                    m_w1[i][j] = beta1 * m_w1[i][j] + (1.0 - beta1) * grad
                    v_w1[i][j] = beta2 * v_w1[i][j] + (1.0 - beta2) * (grad * grad)
                    model.w1[i][j] -= cur_lr * (m_w1[i][j] / b1_corr) / (math.sqrt(v_w1[i][j] / b2_corr) + eps)
            for j in range(LTR_HIDDEN):
                grad_b1 = gb1[j]
                m_b1[j] = beta1 * m_b1[j] + (1.0 - beta1) * grad_b1
                v_b1[j] = beta2 * v_b1[j] + (1.0 - beta2) * (grad_b1 * grad_b1)
                model.b1[j] -= cur_lr * (m_b1[j] / b1_corr) / (math.sqrt(v_b1[j] / b2_corr) + eps)

                grad_w2 = gw2[j] + l2 * model.w2[j]
                m_w2[j] = beta1 * m_w2[j] + (1.0 - beta1) * grad_w2
                v_w2[j] = beta2 * v_w2[j] + (1.0 - beta2) * (grad_w2 * grad_w2)
                model.w2[j] -= cur_lr * (m_w2[j] / b1_corr) / (math.sqrt(v_w2[j] / b2_corr) + eps)
            m_b2 = beta1 * m_b2 + (1.0 - beta1) * gb2
            v_b2 = beta2 * v_b2 + (1.0 - beta2) * (gb2 * gb2)
            model.b2 -= cur_lr * (m_b2 / b1_corr) / (math.sqrt(v_b2 / b2_corr) + eps)

    model.snap_f32()
    return model


def ndcg_at_k(items: list[tuple[list[float], float]], model: MlpLtr, k: int = 5) -> float:
    rels = [s for _, s in items]
    lo, hi = min(rels), max(rels)
    span = max(hi - lo, 1e-6)
    norm_rels = [(s - lo) / span for s in rels]

    pred_order = sorted(range(len(items)), key=lambda i: model.predict(items[i][0]), reverse=True)
    ideal_order = sorted(range(len(items)), key=lambda i: norm_rels[i], reverse=True)

    def dcg(order: list[int]) -> float:
        return sum(((2.0 ** norm_rels[idx]) - 1.0) / math.log2(rank + 2) for rank, idx in enumerate(order[:k]))

    idcg = dcg(ideal_order)
    return 1.0 if idcg <= 0.0 else dcg(pred_order) / idcg


def evaluate(
    model: MlpLtr,
    val_pairs: list[tuple[list[float], list[float], str]],
    val_lists: list[tuple[str, list[tuple[list[float], float]]]],
) -> dict[str, tuple[float, float, int]]:
    pair_hits: dict[str, list[int]] = {}
    for xp, xn, bucket in val_pairs:
        pair_hits.setdefault(bucket, []).append(1 if model.predict(xp) > model.predict(xn) else 0)
        pair_hits.setdefault("Overall", []).append(1 if model.predict(xp) > model.predict(xn) else 0)

    list_ndcg: dict[str, list[float]] = {}
    for fam, items in val_lists:
        val = ndcg_at_k(items, model, k=5)
        list_ndcg.setdefault(fam, []).append(val)
        list_ndcg.setdefault("Overall", []).append(val)

    summary: dict[str, tuple[float, float, int]] = {}
    for key in list(SCRIPT_FAMILIES.keys()) + ["Mixed", "Overall"]:
        ps = pair_hits.get(key, [])
        ns = list_ndcg.get(key, [])
        acc = (sum(ps) / len(ps)) if ps else 1.0
        ndcg = (sum(ns) / len(ns)) if ns else float("nan")
        summary[key] = (acc, ndcg, len(ps))
    return summary


# --- Minimal ONNX opset-13 protobuf serializer -------------------------------

def _varint(v: int) -> bytes:
    out = bytearray()
    while True:
        b = v & 0x7F
        v >>= 7
        if v:
            out.append(b | 0x80)
        else:
            out.append(b)
            break
    return bytes(out)


def _tag(field: int, wire: int) -> bytes:
    return _varint((field << 3) | wire)


def _f_varint(field: int, val: int) -> bytes:
    return _tag(field, 0) + _varint(val)


def _f_bytes(field: int, data: bytes) -> bytes:
    return _tag(field, 2) + _varint(len(data)) + data


def _f_str(field: int, s: str) -> bytes:
    return _f_bytes(field, s.encode("utf-8"))


def _tensor_proto(name: str, dims: list[int], floats: list[float]) -> bytes:
    buf = bytearray()
    for d in dims:
        buf += _f_varint(1, d)  # dims (int64)
    buf += _f_varint(2, 1)  # data_type = FLOAT
    buf += _f_str(8, name)  # name
    raw = struct.pack(f"<{len(floats)}f", *floats)
    buf += _f_bytes(9, raw)  # raw_data
    return bytes(buf)


def _value_info_proto(name: str, batch_dim_param: str, feat_dim: int) -> bytes:
    dim_batch = _f_str(2, batch_dim_param)  # Dimension.dim_param
    dim_feat = _f_varint(1, feat_dim)  # Dimension.dim_value
    shape = _f_bytes(1, dim_batch) + _f_bytes(1, dim_feat)  # TensorShapeProto.dim
    tensor_type = _f_varint(1, 1) + _f_bytes(2, shape)  # elem_type=FLOAT, shape
    type_proto = _f_bytes(1, tensor_type)  # TypeProto.tensor_type
    return _f_str(1, name) + _f_bytes(2, type_proto)


def _node_proto(op_type: str, inputs: list[str], outputs: list[str], name: str) -> bytes:
    buf = bytearray()
    for inp in inputs:
        buf += _f_str(1, inp)
    for out in outputs:
        buf += _f_str(2, out)
    buf += _f_str(3, name)
    buf += _f_str(4, op_type)
    return bytes(buf)


def serialize_onnx(model: MlpLtr) -> bytes:
    w1_flat = [model.w1[i][j] for i in range(LTR_FEATURES) for j in range(LTR_HIDDEN)]
    graph = bytearray()
    nodes = [
        _node_proto("MatMul", ["features", "W1"], ["h0"], "mm1"),
        _node_proto("Add", ["h0", "B1"], ["h1"], "add1"),
        _node_proto("Relu", ["h1"], ["h2"], "relu1"),
        _node_proto("MatMul", ["h2", "W2"], ["h3"], "mm2"),
        _node_proto("Add", ["h3", "B2"], ["score"], "add2"),
    ]
    for n in nodes:
        graph += _f_bytes(1, n)
    graph += _f_str(2, "multilingual_ltr_v1")
    for init in [
        _tensor_proto("W1", [LTR_FEATURES, LTR_HIDDEN], w1_flat),
        _tensor_proto("B1", [LTR_HIDDEN], model.b1),
        _tensor_proto("W2", [LTR_HIDDEN, 1], model.w2),
        _tensor_proto("B2", [1], [model.b2]),
    ]:
        graph += _f_bytes(5, init)
    graph += _f_bytes(11, _value_info_proto("features", "batch", LTR_FEATURES))
    graph += _f_bytes(12, _value_info_proto("score", "batch", 1))

    opset = _f_str(1, "") + _f_varint(2, 13)  # default ONNX domain, opset 13
    root = bytearray()
    root += _f_varint(1, 7)  # ir_version = 7
    root += _f_str(2, "rgy-ltr-trainer")
    root += _f_str(3, "1.0")
    root += _f_bytes(7, bytes(graph))
    root += _f_bytes(8, opset)
    return bytes(root)


def format_rust_constants(model: MlpLtr, sha256_hex: str) -> str:
    def fmt_f32(v: float) -> str:
        s = repr(struct.unpack("<f", struct.pack("<f", v))[0])
        if "." not in s and "e" not in s and "E" not in s:
            s += ".0"
        return s

    lines = [
        f'pub const MULTILINGUAL_V1_ONNX_SHA256: &str = "{sha256_hex}";',
        "",
        "/// Trained Stage-2 multilingual LTR model (`[16 -> 16 (ReLU) -> 1]`, rank-preserving",
        "/// RankNet weights synchronized bit-for-bit with `assets/models/multilingual_ltr_v1.onnx`).",
        "pub const MULTILINGUAL_V1: LtrModel = LtrModel {",
        "    w1: [",
    ]
    for row in model.w1:
        lines.append("        [" + ", ".join(fmt_f32(v) for v in row) + "],")
    lines.append("    ],")
    lines.append("    b1: [" + ", ".join(fmt_f32(v) for v in model.b1) + "],")
    lines.append("    w2: [" + ", ".join(fmt_f32(v) for v in model.w2) + "],")
    lines.append(f"    b2: {fmt_f32(model.b2)},")
    lines.append("};")
    return "\n".join(lines)


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--write-rust", action="store_true", help="update constants block in crates/core/src/ltr.rs")
    ap.add_argument("--check", action="store_true", help="verify ONNX bytes and Rust constants match")
    args = ap.parse_args()

    train_pairs, val_pairs, val_lists = build_datasets()
    model = train_model(train_pairs)
    metrics = evaluate(model, val_pairs, val_lists)
    onnx_bytes = serialize_onnx(model)
    sha = hashlib.sha256(onnx_bytes).hexdigest()

    if args.check:
        if not ONNX_OUT.is_file():
            sys.exit(f"train_multilingual_ltr --check: missing {ONNX_OUT}")
        disk_bytes = ONNX_OUT.read_bytes()
        if disk_bytes != onnx_bytes:
            sys.exit(f"train_multilingual_ltr --check: {ONNX_OUT} differs from deterministic build")
        if RUST_LTR_PATH.is_file():
            rust_text = RUST_LTR_PATH.read_text(encoding="utf-8")
            if sha not in rust_text:
                sys.exit(f"train_multilingual_ltr --check: {RUST_LTR_PATH} SHA-256 mismatch")
        print(f"train_multilingual_ltr --check ok (57 langs, sha256={sha}, bytes={len(onnx_bytes)})")
        return 0

    ONNX_OUT.parent.mkdir(parents=True, exist_ok=True)
    ONNX_OUT.write_bytes(onnx_bytes)

    if args.write_rust:
        if not RUST_LTR_PATH.is_file():
            sys.exit(f"train_multilingual_ltr --write-rust: missing {RUST_LTR_PATH}")
        text = RUST_LTR_PATH.read_text(encoding="utf-8")
        block = format_rust_constants(model, sha)
        updated, count = re.subn(
            r"pub const MULTILINGUAL_V1_ONNX_SHA256: &str = .*?^};\n?",
            block + "\n",
            text,
            flags=re.MULTILINE | re.DOTALL,
        )
        if count != 1:
            sys.exit(f"train_multilingual_ltr --write-rust: expected 1 constants block in {RUST_LTR_PATH}, found {count}")
        RUST_LTR_PATH.write_text(updated, encoding="utf-8", newline="")
        print(f"updated {RUST_LTR_PATH}")

    print(f"Exported {ONNX_OUT.relative_to(REPO_ROOT)} ({len(onnx_bytes)} bytes, sha256={sha})")
    print(f"Coverage: {len(ALL_NATURAL)} natural languages across {len(SCRIPT_FAMILIES)} script families")
    for bucket, (acc, ndcg, n_pairs) in metrics.items():
        ndcg_s = f"{ndcg:.4f}" if not math.isnan(ndcg) else "n/a   "
        print(f"  {bucket:<15} pairs={n_pairs:4d}  acc={acc*100:5.2f}%  NDCG@5={ndcg_s}")

    if not args.write_rust:
        print("\n--- Rust constants ---")
        print(format_rust_constants(model, sha))
    return 0


if __name__ == "__main__":
    sys.exit(main())
