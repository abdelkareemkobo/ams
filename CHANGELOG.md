# Changelog

## Unreleased

- Filter `ls` and `find` by recent activity and project, group mirrored sessions with `activity`, and read role-filtered excerpts or incremental `changes` without a model. Catalog schema 5 requires a one-time rescan.

- Upgrade `model2vec-rs` to `0.6.0` with native `int8` table support and default to `minishlab/blink-multilingual-64M-int8` (64 MB int8, 100+ languages including Arabic and English).
- Upgrade hybrid retrieval (schema 4): Porter stemming in `semantic_chunks_fts`, expanded English stopwords, bounded `semantic_weight` (`[0.25, 0.75]`), RRF + score-normalized fusion, title-cosine body enrichment, and multi-chunk + whole-session `sessions_fts` BM25 fusion.
- Cache picker search results in a private per-session temp file (`AMS_PICKER_CACHE`) so preview cursor moves avoid reloading the model or re-running search, and validate empty semantic queries without loading weights.
- Add read-only Antigravity (`~/.gemini/antigravity` and `~/.gemini/antigravity-cli` `conversation_summaries.db`) and Omnigent (`~/.omnigent/chat.db`) adapters with native `agy --conversation` and `omnigent resume` support.
- Highlight the winning passage in the picker and expose word/semantic evidence in JSON.
- Add Ctrl-R to resume from every picker; Enter returns the ID unless `--resume` is set. Disable selection while results reload.
- Rank passages with BM25 and adaptive Model2Vec blending, using Unicode words, split identifiers, titles, and project context. Result limits no longer alter the ranked prefix.
- Default to Potion-code-16M-v2; retain explicit Blink and other local Model2Vec models, with shared Hugging Face cache lookup.
- Exclude balanced harness containers from semantic input without changing literal search or native histories. Version the input policy and reject stale vectors.
- Add schema 3 shared passages and lexical indexes; preserve valid vectors during backfill and invalidate evidence when session content or project changes.
- Keep local experiments and private session data out of published source and package contents; retain synthetic fixtures and product regression coverage.
- Add a public-only retrieval benchmark for pinned Hugging Face LoCoMo and SciFact data, with isolated catalogs, actual CLI/Semble comparisons, query-length metrics, and aggregate-only publication.
- Extend public benchmarks with independent full-document BM25, exact-phrase, keyword-AND, and distinct-keyword-coverage controls, with explicit normalization and tie-breaking policies.

## 0.1.1

- Replace wrapping path/transcript dumps with a compact Unicode-width-aware table. Add explicit `--details` and human-readable `show`; JSON records retain full metadata.
- Replace the static title/project fuzzy picker with live full-catalog query reloads, matching snippets in a separate preview pane, and optional hybrid semantic mode.
- Add `find --pick`, `ask --pick`, and `pick --semantic` while preserving ranked meaning-search results instead of fuzzy-filtering them away.
- Disable selection during query reloads to prevent accepting stale results; preview matching context before long native IDs and paths.
- Index project paths and native IDs lexically; migrate existing catalogs without discarding conversation text or embeddings.
- Explain literal `find` versus meaning-based `ask` directly in CLI help and usage documentation.

## 0.1.0

- Search-first Rust CLI for finding forgotten sessions across Claude Code, Codex, OMP, Pi, and OpenCode stores.
- Incremental parallel indexing of readable conversation history in private SQLite FTS5; cross-agent search, native titles, centered previews, source locations, and safe ambiguous-ID handling.
- Stable integer FTS row identities and one durable transaction per scan eliminate repeated unindexed delete scans and per-file commits; catalog schema is versioned.
- Read-only OpenCode live legacy/v2 SQLite inventory, plus public exports; explicit unavailable/missing/error source states and persistent root management.
- Native resume commands, optional fzf selection, JSON output, shell completions, worker controls, isolated catalogs, and first-search discovery.
- Optional Model2Vec chunked semantic retrieval and lexical/vector rank fusion, with model/content identity checks and incremental embedding.
- Optional validated portable migration into OMP, Pi, and Codex; OpenCode 1.17.20 artifact export, explicit loss accounting, strict/dry-run modes, atomic no-clobber installation, and parallel batches.
- Correct native title precedence: current OMP title slot, trailing Pi names, Codex thread renames. Canonical Codex message history takes precedence over mirrored UI events.
