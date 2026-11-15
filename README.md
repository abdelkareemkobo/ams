```text
   __ _ _ __ ___  ___
  / _` | '_ ` _ \/ __|
 | (_| | | | | | \__ \
  \__,_|_| |_| |_|___/
```

# ams (أمس)

A Rust CLI for finding old coding-agent sessions and opening them in the original agent. It searches Claude Code, Codex, OMP, Pi and OpenCode stores.

أمس means "yesterday" in Arabic.

## Install

Requires Rust 1.88+. Tested on Linux. The interactive picker also needs [fzf](https://github.com/junegunn/fzf#installation).

```sh
cargo install --git https://github.com/abdelkareemkobo/ams --locked
```

For a build without embedding support, add `--no-default-features`.

## Usage

```sh
ams find "connection pool"       # search words in session text and metadata
ams pick                        # search interactively, with previews
ams pick "connection pool" --resume
ams resume SESSION_ID           # open in the original agent and project
ams show SESSION_ID             # full path, metadata and a preview
ams scan                        # update the index
```

The first search builds a local index. After that, run `ams scan` to pick up new sessions, or use `ams --refresh find "query"`.

`find` matches whole words, in any order. Every query word must appear in the title, readable conversation text, project path or native ID. It does not do substring or typo matching.

The picker searches the full index as you type, not just the titles on screen. Enter returns the selected ID; Ctrl-R resumes it in the original agent and project directory; Esc cancels. `pick --resume` makes Enter resume too. These keys also work in `find --pick` and `ask --pick`. It shows up to 100 matches for each query.

Use `--format codex` to restrict an agent, `--details` for paths and excerpts, or `--json` for scripts. Session IDs accept unique prefixes.

## Search by meaning

`find` matches words. `ask` combines word search with Model2Vec similarity, so it can find a discussion without the exact wording. It returns sessions, not generated answers.

Use a few distinctive words with `find`, or a question/detailed description with `ask`. Check the supporting excerpt before resuming, especially when the query includes conditions such as "without" or "instead of".

```sh
ams embed                                    # fetch static model assets and build local indexes
ams ask "where we debugged expiring logins"
ams ask "expiring logins" --pick              # browse those results interactively
ams pick --semantic                          # meaning search as you type
```

Hybrid search ranks cleaned passages using BM25 and Model2Vec, then groups them into sessions. Titles, project names, Unicode words, and split code identifiers provide word-search context. `ask --semantic-only` uses embedding similarity alone.

The picker highlights a verbatim supporting excerpt from the winning ranked passage, not the opening messages or an unrelated semantic-only winner. It shows cosine similarity, the lexical/Model2Vec blend, BM25 evidence, and matched words from the passage/topic/project. Excerpt selection uses the same word/meaning balance without changing session ranking. Scores are not confidence percentages, and highlighting is not token-level attribution.

`semantic_match.title_match` identifies a title hit; `chunk` is a zero-based position in the cleaned chunk stream. A session need not have a title chunk.
Hybrid JSON evidence is in `semantic_match.hybrid`: `score`, `semantic_weight`, `lexical_score`, and `matched_terms`. Pure semantic results omit this object.


Ordinary search never loads a model. Meaning search defaults to [potion-code-16M-v2](https://huggingface.co/minishlab/potion-code-16M-v2), through [model2vec-rs](https://github.com/MinishLab/model2vec-rs): 256-dimensional vectors and about 32.5 MB of FP16 weights. Inference is fully local, without a transformer, hosted reranker, or generated query expansion.

For another model, including a multilingual one, use the same `--model` value when indexing and searching:

```sh
ams embed --model /path/to/model
ams ask "an old conversation" --model /path/to/model
```

[`blink-8M`](https://huggingface.co/minishlab/blink-8M) is also supported:

```sh
ams embed --model minishlab/blink-8M
ams ask "expiring logins" --model minishlab/blink-8M --pick
# Ctrl-R resumes the selected session; Enter returns its ID.
ams pick --semantic --model minishlab/blink-8M --resume
```

Model indexes are separate. Switching models requires an `embed` for that model; Potion/Blink vectors are not reused as code-model vectors. Existing models remain available through an explicit `--model`.

The default model is trained for code retrieval; multilingual semantic quality is not guaranteed. History is embedded in overlapping chunks, not just session titles. After scanning changed sessions, run `ams embed` again. Unchanged vectors and lexical chunks are skipped; stale indexes are rejected.

Semantic input excludes balanced harness containers such as `<environment_context>`, `<skill>`, and `<INSTRUCTIONS>` outside fenced code. Unclosed containers, code examples, and unknown XML are preserved. XML-looking or generic harness titles are not embedded as separate topics. Raw conversation text, literal `find`, native titles, and migration are unchanged.

After upgrading, run `ams embed` to index the new default, or `ams embed --model YOUR_EXISTING_MODEL` to retain your model. Catalog schema 3 adds a shared chunk/lexical index and preserves existing vectors. Backfilling it with an unchanged model/text policy reports `indexed: 0` and a positive `lexical_indexed`; it does not recompute embeddings. Older raw-text-policy vectors still require rebuilding. Chunk size remains 1,800 characters with 200-character overlap.

Hub downloads honor `HF_HUB_CACHE`, then `HF_HOME/hub`, otherwise `$XDG_CACHE_HOME/huggingface/hub` or `~/.cache/huggingface/hub`. Cached models and local model directories work offline.

## Supported stores

| Agent | Default location |
|---|---|
| Claude Code | `~/.claude/projects` |
| Codex | `~/.codex/sessions` and `archived_sessions` |
| OMP | `~/.omp/agent/sessions` and named profiles |
| Pi | `~/.pi/agent/sessions` |
| OpenCode | `~/.local/share/opencode`, including live legacy/v2 databases |

Native environment overrides are respected. `ams doctor` lists the detected roots. OpenCode databases are read-only; exported JSON bundles are also searchable, but must be imported before they can be resumed.

Search includes older history still stored in journals. Migration uses the active history instead.

## Other roots and scripts

```sh
ams scan --root omp=/backup/omp/agent/sessions
ams roots
ams roots remove omp=/backup/omp/agent/sessions
ams find "oauth" --json | jq -r '.[] | [.id, .format, .path] | @tsv'
ams --jobs 8 scan
ams completions zsh
```

Added roots persist. Removing a root only removes its index entries, not its files. For an isolated catalog:

```sh
ams --db /tmp/ams.sqlite3 scan --no-defaults --root pi=/archive/pi/sessions
```

`--no-defaults` skips adding default stores; previously registered roots remain active. The default catalog is `$XDG_STATE_HOME/ams/catalog.sqlite3`, or `~/.local/state/ams/catalog.sqlite3`. Override it with `--db` or `AMS_DB`.

## Privacy

The catalog contains conversation text, including anything sensitive you pasted into a session. Keep it out of Git and do not share it. New catalog files have mode `0600` on Unix.

Tool arguments, tool results, private thinking and agent configuration are not indexed. This is not secret redaction: ordinary messages can still contain credentials. `show` and JSON output may include excerpts.

Keep private histories, query sets, and local evaluation tools under the ignored `benchmark-local/` directory, never in published source or examples. Native transcript formats and local agent stores are ignored; only the named synthetic adapter fixtures are exempt. Cargo packages include only production source, manifests, and public documentation. Ignore rules do not remove files already committed and can be bypassed with `git add -f`.

Native session files are not modified. Unavailable stores keep their last indexed locations, marked `unavailable`; confirmed deleted files are removed from search.

## Migration

Migration is optional. Sources are never deleted, including when using the `mv` alias.

```sh
ams transfer SESSION_ID --to pi --dry-run
ams transfer SESSION_ID --to codex --home /tmp/codex-home --cwd "$PWD"
ams transfer SESSION_ID --to omp --strict --dry-run
```

Native targets are OMP, Pi and Codex. `--home` means the target agent's native home, not the user's home directory. Existing files are never overwritten. Losses are listed in the JSON manifest; `--strict` rejects any loss before installation, including discarded timing or model metadata.

Claude is readable but not a target. Live OpenCode migration requires a native export first. OpenCode output is a **1.17.20 import bundle**, not a validated v2 artifact:

```sh
ams transfer SESSION_ID --to opencode --output /tmp/import.json
```

Private reasoning and runtime state do not migrate. OMP external blob images are omitted and reported. Unsupported histories or tool sequences fail rather than being silently reordered. This does not cover all 18 formats supported by [session-migrate](https://github.com/xhluca/session-migrate).

## Public benchmarks

[Public HF benchmarks](benchmarks/README.md) cover LoCoMo conversation-memory retrieval and BEIR SciFact, with pinned dataset/model revisions, real CLI runs, Semble baselines, and query-length breakdowns. Only the runner, methodology, and aggregate results are public; raw data and personal sessions remain ignored.

## Development

```sh
cargo test --locked
cargo test --locked --no-default-features
cargo clippy --locked --all-targets --all-features -- -D warnings
```

## License

[MIT](LICENSE). Format research and sanitized fixtures derive from [session-migrate](https://github.com/xhluca/session-migrate); attribution is retained in `LICENSE` and [the fixture license](tests/fixtures/adapters/LICENSE).
