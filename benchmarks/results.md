# Public retrieval benchmark

Generated from pinned public Hugging Face data only. No private sessions or query sets.

Run: 2026-11-15T14:00:59.988005+00:00. ams binary SHA-256: `6c8e56cce6f29335425e3515eb50b79c644bbbe7ee70426609a00a5316e573b1`.

Model: `minishlab/potion-code-16M-v2` at `e9d2a44ca6a05ac6685f3b23709ea57eb7352d5b`. All inference is local Model2Vec; no generated answers or LLM judge.

Ranking quality only: fresh ams CLI calls and warm Semble API calls are not a fair latency comparison.

## Environment

semble 0.7.1, model2vec 0.10.0, numpy 2.5.4, pyarrow 26.0.1, huggingface-hub 2.4.0, SQLite 3.50.4

## Dataset provenance

- [bhoy/locomo](https://huggingface.co/datasets/bhoy/locomo) at `05c7cbec744ae923d22d4d1a5a17dc4a7a7bd0f5`; `data/test-00000-of-00001.parquet` SHA-256 `36cf3fb1e54bbfdd7109dc616552d5c3875b51913a2b4116d88643c4407b7375`.
- [BeIR/scifact](https://huggingface.co/datasets/BeIR/scifact) at `b3b5335604bf5ee3c4447671af975ea25143d4f5`; `corpus/corpus-00000-of-00001.parquet` SHA-256 `243324b35f03d82bd6d98a5f575966876e86cad7ce16e5333a35b1b793dc4f45`.
- [BeIR/scifact](https://huggingface.co/datasets/BeIR/scifact) at `b3b5335604bf5ee3c4447671af975ea25143d4f5`; `queries/queries-00000-of-00001.parquet` SHA-256 `1c37956c5dc8b810b60302323c24d1a9e79e26411ba8f5ad9d0888642e2a9034`.
- [BeIR/scifact-qrels](https://huggingface.co/datasets/BeIR/scifact-qrels) at `2938d17dc3b09882fdb8c12bbbe2e2dc0e75a029`; `test.tsv` SHA-256 `0864bb985e0ca2367ba217977e72004d549054b2b06666ed9d4825ac7c21284c`.

## locomo

312 queries; 55 documents across 2 corpus/corpora. Candidate documents per query: 25–30.

Evidence-dialog IDs mapped to sessions, scoped to each conversation; text and supplied captions only.

Excluded source rows: adversarial=86, no_evidence=2.
Normalized combined/zero-padded evidence entries: 4.

| Method | MRR@10 | nDCG@10 | Recall@10 | Hit@1 | Hit@10 |
|---|---:|---:|---:|---:|---:|
| exact-phrase | 0.0000 | 0.0000 | 0.0000 | 0.0% | 0.0% |
| keyword-and | 0.1255 | 0.1203 | 0.1233 | 12.2% | 13.5% |
| keyword-coverage | 0.6777 | 0.7077 | 0.8840 | 55.1% | 94.6% |
| bm25-document | 0.7099 | 0.7379 | 0.8947 | 59.6% | 95.2% |
| ams-find | 0.0785 | 0.0703 | 0.0688 | 7.7% | 8.0% |
| ams-semantic | 0.5125 | 0.5687 | 0.8024 | 36.2% | 86.5% |
| ams-hybrid | 0.7280 | 0.7515 | 0.9016 | 60.9% | 95.8% |
| semble-bm25 | 0.6830 | 0.7121 | 0.8944 | 54.2% | 95.5% |
| semble-hybrid | 0.6584 | 0.6937 | 0.8883 | 53.2% | 93.9% |

### Query-length breakdown (ams hybrid)

| Whitespace words | Queries | MRR@10 | Recall@10 |
|---|---:|---:|---:|
| short_1_4 | 2 | 0.5556 | 0.7500 |
| medium_5_12 | 246 | 0.7240 | 0.8932 |
| long_13_plus | 64 | 0.7486 | 0.9387 |

## scifact

300 queries; 5183 documents across 1 corpus/corpora. Candidate documents per query: 5183–5183.

Full scientific-paper corpus; only queries with official test qrels.


| Method | MRR@10 | nDCG@10 | Recall@10 | Hit@1 | Hit@10 |
|---|---:|---:|---:|---:|---:|
| exact-phrase | 0.0000 | 0.0000 | 0.0000 | 0.0% | 0.0% |
| keyword-and | 0.0267 | 0.0246 | 0.0242 | 2.7% | 2.7% |
| keyword-coverage | 0.4820 | 0.5130 | 0.6440 | 40.0% | 66.7% |
| bm25-document | 0.6555 | 0.6888 | 0.8128 | 56.7% | 83.3% |
| ams-find | 0.0200 | 0.0180 | 0.0175 | 2.0% | 2.0% |
| ams-semantic | 0.4590 | 0.4836 | 0.5921 | 38.0% | 61.0% |
| ams-hybrid | 0.6326 | 0.6596 | 0.7651 | 56.0% | 78.3% |
| semble-bm25 | 0.6145 | 0.6473 | 0.7686 | 53.0% | 79.0% |
| semble-hybrid | 0.5624 | 0.6014 | 0.7527 | 46.3% | 77.0% |

### Query-length breakdown (ams hybrid)

| Whitespace words | Queries | MRR@10 | Recall@10 |
|---|---:|---:|---:|
| short_1_4 | 3 | 0.5000 | 0.6667 |
| medium_5_12 | 168 | 0.6276 | 0.7229 |
| long_13_plus | 129 | 0.6421 | 0.8222 |

## Limits

Exact-phrase is a case-folded literal substring after whitespace normalization, ranked by occurrence count. Keyword AND requires all non-stopword tokens; coverage ranks distinct matched query tokens, not repeated hits. Ties use public document IDs. Standalone document BM25 uses SQLite FTS5 porter/unicode61, OR query terms, title/body weights 2:1, and BM25-score/document-ID order. See the methodology for limitations.

LoCoMo is evidence-session retrieval on the community HF test split, not official QA accuracy. Supplied image captions are text inputs; answers, evidence annotations, generated summaries and observations are never indexed. SciFact measures claims-to-paper retrieval, not coding-session refinding.

Semble uses docs mode with code reranking disabled, its default 512-token encoding policy, and all chunks before session deduplication. Both products retain their own preprocessing/chunking. These are not Semble code-span leaderboard scores.

Length buckets are observational, not paired rewrites or a causal test of word count. Very small buckets are not reliable quality estimates; inspect the query counts before comparing them.

Raw downloads, generated sessions, indexes and detailed aggregates stay under ignored `benchmark-local/public/`. Only this aggregate report and the public-only runner belong in Git.
