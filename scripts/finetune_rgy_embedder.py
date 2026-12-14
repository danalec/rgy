#!/usr/bin/env python3
"""Fine-tune and export a multilingual ONNX sentence embedder for `rgy`.

Supports two recommended open-license multilingual backbones already calibrated
in `crates/embed/src/registry.rs`:
  - `e5-small`: `intfloat/multilingual-e5-small` (384-d, 512 tokens, MIT, fast CPU)
  - `gte-multilingual-base`: `Alibaba-NLP/gte-multilingual-base` (768-d Matryoshka,
    8192 tokens, Apache-2.0)

Example:
  python3 scripts/finetune_rgy_embedder.py \\
    --base e5-small \\
    --train my_pairs.jsonl \\
    --out ./out/pt-e5-v1 \\
    --model-id custom/pt-e5-v1
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import shutil
import subprocess
import sys
from pathlib import Path
from typing import Any


BASE_MODELS: dict[str, dict[str, Any]] = {
    "e5-small": {
        "hf_id": "intfloat/multilingual-e5-small",
        "rgy_base_id": "intfloat/multilingual-e5-small",
        "query_prefix": "query: ",
        "passage_prefix": "passage: ",
        "trust_remote_code": False,
        "matryoshka_dims": None,
        "dim": 384,
    },
    "gte-multilingual-base": {
        "hf_id": "Alibaba-NLP/gte-multilingual-base",
        "rgy_base_id": "onnx-community/gte-multilingual-base-int8",
        "query_prefix": "",
        "passage_prefix": "",
        "trust_remote_code": True,
        "matryoshka_dims": [768, 512, 256, 128],
        "dim": 768,
    },
}


def sha256_file(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as f:
        while True:
            chunk = f.read(1 << 20)
            if not chunk:
                break
            h.update(chunk)
    return h.hexdigest()


def load_training_examples(path: Path, query_prefix: str, passage_prefix: str) -> list[dict[str, str]]:
    rows: list[dict[str, str]] = []
    with path.open("r", encoding="utf-8") as f:
        for line_no, raw in enumerate(f, start=1):
            line = raw.strip()
            if not line:
                continue
            item = json.loads(line)
            query = str(item.get("query", "")).strip()
            positive = str(item.get("positive", "")).strip()
            negative = item.get("negative")
            if not query or not positive:
                raise ValueError(f"{path}:{line_no}: expected non-empty 'query' and 'positive'")
            row = {
                "anchor": f"{query_prefix}{query}",
                "positive": f"{passage_prefix}{positive}",
            }
            if negative is not None and str(negative).strip():
                row["negative"] = f"{passage_prefix}{str(negative).strip()}"
            rows.append(row)
    if not rows:
        raise ValueError(f"{path}: dataset is empty")
    return rows


def run_finetune(args: argparse.Namespace, cfg: dict[str, Any], hf_out: Path) -> None:
    try:
        from datasets import Dataset
        from sentence_transformers import (
            SentenceTransformer,
            SentenceTransformerTrainer,
            SentenceTransformerTrainingArguments,
        )
        from sentence_transformers.losses import MatryoshkaLoss, MultipleNegativesRankingLoss
    except ImportError as exc:
        raise SystemExit(
            f"Missing training dependency ({exc}). Install with:\n"
            "  pip install -U sentence-transformers datasets accelerate torch optimum[onnxruntime]"
        ) from exc

    train_path = Path(args.train)
    examples = load_training_examples(train_path, cfg["query_prefix"], cfg["passage_prefix"])
    dataset = Dataset.from_list(examples)

    model = SentenceTransformer(
        args.checkpoint or cfg["hf_id"],
        trust_remote_code=cfg["trust_remote_code"],
    )
    loss: Any = MultipleNegativesRankingLoss(model)
    if cfg["matryoshka_dims"]:
        loss = MatryoshkaLoss(model, loss=loss, matryoshka_dims=cfg["matryoshka_dims"])

    training_args = SentenceTransformerTrainingArguments(
        output_dir=str(hf_out / "checkpoints"),
        num_train_epochs=args.epochs,
        per_device_train_batch_size=args.batch_size,
        learning_rate=args.lr,
        warmup_ratio=0.1,
        save_strategy="no",
        logging_steps=10,
        report_to="none",
    )
    trainer = SentenceTransformerTrainer(
        model=model,
        args=training_args,
        train_dataset=dataset,
        loss=loss,
    )
    trainer.train()
    hf_out.mkdir(parents=True, exist_ok=True)
    model.save_pretrained(str(hf_out))


def export_onnx(hf_dir: Path, onnx_dir: Path, trust_remote_code: bool, quantize: str) -> tuple[Path, Path]:
    onnx_dir.mkdir(parents=True, exist_ok=True)
    cmd = [
        sys.executable,
        "-m",
        "optimum.exporters.onnx",
        "--model",
        str(hf_dir),
        "--task",
        "feature-extraction",
    ]
    if trust_remote_code:
        cmd.append("--trust-remote-code")
    cmd.append(str(onnx_dir))
    subprocess.run(cmd, check=True)

    weights = onnx_dir / "model.onnx"
    vocab = onnx_dir / "tokenizer.json"
    if not weights.is_file():
        raise FileNotFoundError(f"expected ONNX export at {weights}")
    if not vocab.is_file():
        src_tok = hf_dir / "tokenizer.json"
        if src_tok.is_file():
            shutil.copy2(src_tok, vocab)
        else:
            raise FileNotFoundError(f"expected tokenizer.json at {vocab}")

    if quantize == "int8":
        try:
            from onnxruntime.quantization import QuantType, quantize_dynamic
        except ImportError as exc:
            raise SystemExit(
                f"Missing onnxruntime quantization ({exc}). Install with:\n"
                "  pip install -U onnxruntime"
            ) from exc
        q_path = onnx_dir / "model_int8.onnx"
        quantize_dynamic(
            model_input=str(weights),
            model_output=str(q_path),
            weight_type=QuantType.QInt8,
        )
        return q_path, vocab
    return weights, vocab


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Fine-tune and export a multilingual ONNX model for rgy")
    parser.add_argument(
        "--base",
        choices=sorted(BASE_MODELS.keys()),
        default="e5-small",
        help="Backbone architecture to fine-tune (default: e5-small)",
    )
    parser.add_argument("--train", help="Path to JSONL training file (query, positive, [negative])")
    parser.add_argument("--checkpoint", help="Optional local HF checkpoint directory (used with --skip-train or warm-start)")
    parser.add_argument("--out", required=True, help="Output directory for fine-tuned HF & ONNX artifacts")
    parser.add_argument("--model-id", default="custom/multilingual-v1", help="Model id to register in `rgy model install`")
    parser.add_argument("--epochs", type=int, default=2, help="Training epochs (default: 2)")
    parser.add_argument("--batch-size", type=int, default=16, help="Per-device batch size (default: 16)")
    parser.add_argument("--lr", type=float, default=2e-5, help="Learning rate (default: 2e-5)")
    parser.add_argument("--quantize", choices=["int8", "none"], default="int8", help="Post-export ONNX quantization (default: int8)")
    parser.add_argument("--skip-train", action="store_true", help="Skip training and export --checkpoint (or base model) directly to ONNX")
    args = parser.parse_args(argv)

    cfg = BASE_MODELS[args.base]
    out_root = Path(args.out).resolve()
    hf_dir = out_root / "hf"
    onnx_dir = out_root / "onnx"

    if args.skip_train:
        if not args.checkpoint:
            parser.error("--skip-train requires --checkpoint <local-hf-dir>")
        hf_src = Path(args.checkpoint).resolve()
    else:
        if not args.train:
            parser.error("--train <dataset.jsonl> is required unless --skip-train is set")
        run_finetune(args, cfg, hf_dir)
        hf_src = hf_dir

    weights_path, vocab_path = export_onnx(hf_src, onnx_dir, cfg["trust_remote_code"], args.quantize)
    digest = sha256_file(weights_path)
    vocab_digest = sha256_file(vocab_path)

    print("\nExport complete:")
    print(f"  weights : {weights_path} (sha256={digest})")
    print(f"  vocab   : {vocab_path} (sha256={vocab_digest})")
    print("\nInstall locally into rgy (offline, no network needed) and rebuild semantic index:")
    print(
        f'  rgy model install "{args.model_id}" '
        f'--file "{weights_path}" '
        f'--vocab "{vocab_path}" '
        f'--base "{cfg["rgy_base_id"]}" '
        f'--digest {digest} --yes'
    )
    print(f"  rgy sync --root C:\\ --exclude-profile dev")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
