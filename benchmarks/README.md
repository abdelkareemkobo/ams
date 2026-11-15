# Public retrieval benchmarks

[Measured results](results.md) compare the real ams CLI with Semble docs-mode retrieval using the same static Model2Vec model. This is ranking evaluation, not answer generation or a latency leaderboard.

The report includes standalone lexical controls, not just the two hybrid systems. Current point estimates favor ams hybrid on LoCoMo, but standalone full-document BM25 leads every reported metric on SciFact. There is no universal winner across these retrieval tasks.

The earlier local experiments used private sessions. No Hugging Face dataset had been evaluated in those experiments: LoCoMo, LongMemEval, SciFact and NFCorpus were recommendations. This public benchmark evaluates **LoCoMo and SciFact**; it does not publish or reuse the private corpus, its queries, or its labels.

## Reproduce

Requires Rust, [uv](https://docs.astral.sh/uv/), and network access for public packages/data/model downloads. Python dependencies are pinned in the script; they are not application dependencies.

```sh
cargo build --locked --release
env PYTHONHASHSEED=0 OPENBLAS_NUM_THREADS=1 \
  uv run --script benchmarks/public.py \
  --ams target/release/ams --report benchmarks/results.md
```

Use `--dataset locomo` or `--dataset scifact` for a single dataset. Without `--report`, aggregate Markdown is written to `benchmark-local/public/results.md` instead of the public result file.

The runner has no private catalog, root, cases, or arbitrary dataset input option. It downloads only the repositories/revisions declared in `public.py`, creates fresh catalogs from generated **public-data-only** Pi sessions, calls `scan --no-defaults`, and isolates the CLI's home/state/config directories. It never scans the user's agent stores. Temporary sessions and indexes are removed after each corpus. Downloads and JSON aggregates remain ignored under `benchmark-local/public/`.

## Datasets actually evaluated

| Dataset | HF input | Retrieval task |
|---|---|---|
| [LoCoMo community mirror](https://huggingface.co/datasets/bhoy/locomo) | Mirror's `test` split only; 400 QA rows spanning two conversations and 55 chronological sessions | Map annotated evidence dialog IDs to their containing sessions. Search only the question's own conversation history. Exclude category-5 adversarial questions and questions without evidence; never index questions, answers, evidence flags, summaries, or observations. |
| [BEIR SciFact](https://huggingface.co/datasets/BeIR/scifact), [test qrels](https://huggingface.co/datasets/BeIR/scifact-qrels) | All 5,183 paper titles/abstracts; queries selected by the official test relevance judgments | Retrieve supporting scientific papers for claims. Preserve the full corpus rather than evaluating only annotated positive papers. |

The runner pins each HF Git revision and records downloaded-file SHA-256 values in its report. It does not tune retrieval parameters or select a model on these test questions.

LoCoMo's session dates, speaker names, text, and supplied BLIP image captions are input text. Images are neither downloaded nor interpreted. Some upstream evidence strings contain several whitespace-separated IDs or zero-padded turn numbers; these are normalized uniformly. Unsupported or missing references fail the run rather than silently reducing the positive labels. The excluded-row counts are reported.

LoCoMo is **not** an official LoCoMo QA score, and this mirror's test split is not the complete ten-conversation canonical dataset. It is a conversation-memory retrieval adaptation. SciFact is a useful independent retrieval control, not a coding-session benchmark.

## Methods and metrics

- **exact-phrase:** case-fold the entire query and source title/body, collapse whitespace, and require the resulting literal substring, including punctuation. Rank by occurrence count, then public document ID. This is fixed-string matching, not stemming or a bag of words.
- **keyword-and:** require every distinct non-stopword query token anywhere in the title/body. Tokens are Unicode `\w+`, case-folded, without stemming. All matches tie and use public document-ID order.
- **keyword-coverage:** rank by the number of distinct non-stopword query tokens matched, not repeated occurrences. Discard zero-overlap documents; ties use public document-ID order.
- **bm25-document:** independent SQLite FTS5 BM25 over whole documents, using `porter unicode61` English stemming and title/body weights 2:1. Non-stopword query terms are OR-ed; rank by BM25 score, then public document ID. The report records the SQLite version. No embedding score is used.
- **ams-find:** literal all-query-words matching; included as a lexical baseline, not an appropriate interface for full questions.
- **ams-semantic:** actual `ask --semantic-only`.
- **ams-hybrid:** actual `ask`, with the shipped passage ranking and session grouping.
- **semble-bm25 / semble-hybrid:** actual Semble 0.7.1 library, `ContentType.DOCS`, `rerank=False`, with BM25-only or automatic hybrid weighting. Fetch all passage candidates, then deduplicate by the best-ranked passage per document. This is not default top-ten-chunk CLI behavior.

The fixed English stopword list is in `public.py`; negation, numbers, and technical terms are retained. These standalone controls use only the same public titles/bodies as the other methods. Exact matching is deliberately strict, and Boolean/coverage metrics depend on the declared tie rules; do not mistake them for semantic rankers.

`bm25-document` and `semble-bm25` are different baselines: full-document, stemmed SQLite BM25 versus Semble's own passage/tokenization pipeline. BM25 results depend on corpus granularity, tokenization, stemming, and field weights, not just the scoring formula.

All embedding inference uses pinned `minishlab/potion-code-16M-v2` assets locally. Semble's Python Model2Vec encoder retains its default 512-token limit; ams retains its own preprocessing and input policy. Metadata/body come from public source documents. No transformer, cross-encoder, hosted inference, query expansion, or LLM judge is used.

MRR@10 scores the first relevant result. nDCG@10 uses qrel gains `2^relevance - 1`. Recall@10 measures the fraction of labeled relevant documents retrieved; Hit@10 measures whether at least one is retrieved. These differ when a question has multiple supporting sessions/papers. Aggregation is query-weighted.

Whitespace-word length buckets are 1–4, 5–12, and 13+ words. These contain different original dataset questions: they are **not paired rewrites**, and their scores cannot establish that changing word count alone improves retrieval. The report includes bucket sizes.

Both products retain their own chunking/tokenization. Warm Semble Python API timings and repeated ams CLI process startups are not directly comparable, so this benchmark does not report speed rankings. Scores are also not comparable with Semble's published code-span NDCG leaderboard or the earlier private-session pilot.

## Attribution and publication safety

- LoCoMo: [Maharana et al., ACL 2024](https://github.com/snap-research/locomo), [canonical schema](https://github.com/snap-research/locomo/blob/main/README.MD), [CC BY-NC 4.0 license](https://github.com/snap-research/locomo/blob/main/LICENSE.txt). The HF repository is a community mirror; follow the upstream dataset's noncommercial terms.
- SciFact/BEIR: [dataset card](https://huggingface.co/datasets/BeIR/scifact), [relevance judgments](https://huggingface.co/datasets/BeIR/scifact-qrels), CC BY-SA 4.0. See their cards for original SciFact and BEIR citations.

No raw dataset is vendored or relicensed under the project's MIT license. Only this README, `public.py`, and aggregate `results.md` are allowed in the public benchmark directory. Private sessions, downloaded data/model weights, generated JSONL, catalogs, and local experiment archives remain ignored and excluded from Cargo packages.
