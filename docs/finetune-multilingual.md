# Fine-tuning e Uso de Modelo ONNX Próprio no `rgy`

O `rgy` permite treinar/adaptar seu próprio modelo multilíngue e registrá-lo **100% offline** sem baixar ou depender de checkpoints de terceiros em produção.

## 1. Qual modelo base escolher?

| Perfil | Base recomendado | Dimensão / Contexto | Licença | Quando usar |
| --- | --- | --- | --- | --- |
| **Rápido em CPU / Fine-tune ágil** (`e5-small`) | `intfloat/multilingual-e5-small` | 384-d / 512 tokens | MIT | Ideal para indexar discos grandes na CPU e treinar em minutos em 1 GPU (8–12 GB). Requer prefixos `query: ` / `passage: `. |
| **Contexto longo + Matryoshka** (`gte-multilingual-base`) | `Alibaba-NLP/gte-multilingual-base` | 768-d Matryoshka (`768/512/256/128`) / 8192 tokens | Apache-2.0 | Melhor para documentos extensos e suporte a truncation Matryoshka + Late Chunking, sem prefixos obrigatórios. |

## 2. Formato do dataset (`train.jsonl`)

Uma linha JSON por exemplo de treino:

```jsonl
{"query": "como configurar startup do launcher no windows", "positive": "A propriedade STARTLAUNCHER habilita o rgxy no boot do Windows.", "negative": "Configuração de tema no Linux X11."}
{"query": "prazo de entrega contrato cliente", "positive": "Cláusula 4 define o prazo máximo de 15 dias úteis após assinatura."}
```

- `query` e `positive` são obrigatórios; `negative` (hard negative) é opcional.

## 3. Fine-tuning e exportação para ONNX (`INT8`)

```bash
pip install -U sentence-transformers datasets accelerate torch optimum[onnxruntime] onnxruntime

python3 scripts/finetune_rgy_embedder.py \
  --base e5-small \
  --train train.jsonl \
  --out ./meu-modelo-pt \
  --model-id custom/pt-e5-v1 \
  --epochs 3 \
  --quantize int8
```

*(Se você já treinou o checkpoint HuggingFace em outro pipeline, use `--skip-train --checkpoint ./meu-hf-dir` para apenas exportar para ONNX + INT8 e gerar o comando.)*

## 4. Registrar seu modelo no `rgy` (sem rede)

O comando abaixo valida o SHA-256, carrega e testa os pesos no motor `tract-onnx`, salva `spec.json` junto do modelo e registra em `%LOCALAPPDATA%\rgy\models.txt`:

```bash
rgy model install custom/pt-e5-v1 \
  --file ./meu-modelo-pt/onnx/model_int8.onnx \
  --vocab ./meu-modelo-pt/onnx/tokenizer.json \
  --base intfloat/multilingual-e5-small \
  --digest <sha256-impresso-pelo-script> \
  --yes
```

Caso seu modelo tenha arquitetura própria (sem `--base` do catálogo), passe explicitamente `--dim <n> --tokenizer unigram|wordpiece --pooling mean|cls --max-tokens <n> --languages pt,en`.

## 5. Reindexar com seu modelo

```bash
rgy sync --root C:\ --exclude-profile dev
rgy status
```

O `rgy sync` detecta automaticamente a troca do `model.id` (ou dimensão) e reconstrói os vetores semânticos com o seu checkpoint local. O modelo mais recentemente instalado passa a ser selecionado por padrão (e você pode alternar via `--model custom/pt-e5-v1`).

## 6. Reranker Stage-2 Multilíngue LTR ONNX (< 1 ms, 57 idiomas)

Além do embedder denso, o `rgy` inclui um reranker Stage-2 Learning-to-Rank (LTR) ultraleve (`< 1 ms`) que combina sinais calibrados dos braços de busca (`exact`, `lexical`, `dense`, `rrf`), concordância entre braços, correspondência de idioma/família de escrita, preferência de idioma (`--lang-order`), confiança de detecção, ordinal do chunk e frescor.

- **Cobertura multilíngue**: todos os **57 idiomas naturais principais** em `rgy_core::lang::LangId::ALL_NATURAL` distribuídos nas **7 famílias de escrita** (`Latin`, `EastAsian`, `SoutheastAsian`, `Indic`, `Arabic`, `Cyrillic`, `Other`), além de `LangId::Code`, `LangId::Unknown` e trechos bilíngues/mistos com `LANG_FLAG_MIXED`.
- **Treinador e exportador determinístico**: `scripts/train_multilingual_ltr.py` (Python 3 puro, sem dependências externas) treina um modelo RankNet determinístico `[16 -> 16 (ReLU) -> 1]` e o exporta para ONNX opset-13 em `assets/models/multilingual_ltr_v1.onnx` (`1,463 bytes`, SHA-256 `c44c9fb7d6e658b7fd4aaa2dca30f07b0e1f5cce0d35c45b6ab05f4520e80e9f`):
  - `--write-rust`: regenera e sincroniza o bloco de pesos e o digest em `crates/core/src/ltr.rs`;
  - `--check`: verifica de forma determinística se os bytes do `.onnx` em disco e as constantes Rust coincidem bit a bit.
- **APIs de runtime e paridade**:
  - `rgy_core::ltr::MULTILINGUAL_V1` (`#![no_std]`): pesos estáticos em `f32` e quantização Q16.16 (`score` / `score_q16`) consumidos diretamente pelo motor sem alocação ou dependência de ONNX;
  - `rgy_embed::rerank::TractLtrReranker` (habilitado com a feature `onnx`): carrega e executa o grafo ONNX via `tract-onnx`, com paridade verificada `< 1e-5` contra `MULTILINGUAL_V1` nos 57 idiomas.
- **Métricas medidas na validação**: **`99.95%`** de acurácia pareada (`pairwise accuracy`) e **`NDCG@5 = 0.9991`** no conjunto completo (`100%` individuais em todas as 7 famílias de escrita e `99.81%` em trechos `Mixed`).
- **Latência medida (CachyOS Linux, `--release`, média de `1000` iterações)**:

| Candidatos (`N`) | `TractLtrReranker` (ONNX) | `rgy_core::ltr::MULTILINGUAL_V1` (`#![no_std]`) |
| --- | --- | --- |
| `N = 20` | `3.43 µs` | `1.00 µs` (`0.999 µs`) |
| `N = 50` | `4.97 µs` | `2.46 µs` (`2.464 µs`) |
| `N = 100` | `8.04 µs` | `4.95 µs` (`4.950 µs`) |
