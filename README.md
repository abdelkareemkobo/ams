<p align="center">
  <img src="assets/wordmark.svg" width="680" alt="ams — أمس: find and resume coding-agent sessions">
</p>

<p align="center">
  <a href="https://github.com/abdelkareemkobo/ams/blob/main/LICENSE"><img src="https://img.shields.io/badge/license-MIT-14b8a6?style=flat-square" alt="MIT license"></a>
  <img src="https://img.shields.io/badge/Rust-1.88%2B-f97316?style=flat-square" alt="Rust 1.88 or later">
  <img src="https://img.shields.io/badge/inference-local-8b5cf6?style=flat-square" alt="Local inference">
</p>

<p align="center">
  <a href="#quick-start">Quick start</a> · <a href="#search-and-resume">Commands</a> · <a href="#supported-agents">Agents</a> · <a href="#public-retrieval-benchmarks">Benchmarks</a> · <a href="#privacy">Privacy</a>
</p>

**ams** (أمس, “yesterday” in Arabic) is a Rust CLI for searching Claude Code, Codex, OMP, Pi, OpenCode, Antigravity, and Omnigent sessions. Use exact words or describe what you remember; inspect the supporting passage, then reopen the session in its original agent and project.

## See what matched

[![Actual ams semantic picker, showing five ranked sessions and the highlighted passage supporting the first result](assets/picker.png)](assets/picker.png)

*Real `ams` + `fzf`, not a mockup. Eight synthetic sessions across Codex, OMP, and Pi; no personal histories. Captured from a real PTY through xterm.js, not a web interface shipped with ams.*

The right pane shows the winning passage, highlighted supporting excerpt, cosine similarity, matched words, and the BM25/Model2Vec blend. These are retrieval evidence—not confidence percentages or token-level explanations.

## Quick start

Requires **Rust 1.88+**. Tested on Linux. The interactive picker also needs [fzf](https://github.com/junegunn/fzf#installation).

```sh
cargo install --git https://github.com/abdelkareemkobo/ams --locked

ams find "connection pool"     # word search; first search builds the local catalog
ams embed                      # download the static model and index session passages
ams pick --semantic --resume    # search by meaning; Enter resumes the selected session
```

After new sessions arrive, run `ams scan` for word search and `ams embed` for meaning search. Ordinary word search never loads a model. For a build without embedding support, install with `--no-default-features`.

## Search and resume

| You want to… | Command | Behavior |
|:---|:---|:---|
| Find distinctive words | `ams find "connection pool"` | Every whole word must match; word order does not matter |
| Describe a remembered discussion | `ams ask "requests waiting for database connections"` | BM25 + local Model2Vec retrieval; returns sessions, not generated answers |
| Browse supporting passages | `ams pick --semantic` | Live ranking, highlighted evidence, and a preview |
| Search without word scoring | `ams ask "expiring logins" --semantic-only` | Model2Vec similarity alone |
| Open a session directly | `ams resume SESSION_ID` | Launch the original agent in its project directory |
| Inspect before opening | `ams show SESSION_ID` | Path, metadata, and conversation preview |
| Refresh the catalog | `ams scan` | Discover new and changed sessions |
| Check detected stores | `ams doctor` | Show detected roots and their availability |

In the picker: **Enter** returns the ID · **Ctrl-R** resumes · **Esc** cancels. Add `--resume` to make Enter resume too. The same keys work with `find --pick` and `ask --pick`.

The picker searches the full index as you type, not just visible titles, and shows up to 100 matches. Use `--format codex` to restrict an agent, `--details` for paths and excerpts, or `--json` for scripts. Session IDs accept unique prefixes. Use `ams --refresh find "query"` to refresh before searching.

`find` matches whole words in readable conversation text, titles, project paths, or native IDs; it does not do substring or typo matching. Use distinctive words with `find`, or a question/detailed description with `ask`. Check the excerpt before resuming, especially for conditions such as “without” or “instead of”.

## Recent activity without a model

```sh
ams ls --since 24h
ams ls --since 7d --project gpuvec
ams find "benchmark" --since 30d
ams ls --since yesterday --until today --json
ams --refresh activity --since 24h --compact
ams show SESSION_ID --last 5
ams show SESSION_ID --role user --last 3 --json
```

`ls`, `find` (including `--pick`) and `activity` filter by **last activity**, not just session creation. `--since` is inclusive, `--until` exclusive. Use elapsed `m`, `h`, `d` or `w`, `today`, `yesterday`, local `YYYY-MM-DD` midnight, or RFC3339 with an offset. Unknown times are excluded from bounded searches. `--project gpuvec` matches a directory component or a whole phrase in the title, so sessions launched from a shared workspace are included. Use an absolute path to match just that directory and its descendants.

`activity` groups healthy sessions by working directory, folds matching agent/native IDs, and lists the other catalog IDs in `mirrors` in JSON. Copies may differ; `ls` and `show` keep all sources accessible. A session is marked `resumed` when it started before the window. Missing start or parent metadata stays unknown. Subagents with known identities remain separate. `--compact` shortens titles and hides extra detail in the terminal.

```sh
cursor=$(ams --refresh activity --since 24h --json | jq -r .cursor)
# After more work, page through the new indexed messages:
ams --refresh changes --after "$cursor" --json
```

Save `next_cursor` after processing each page; repeat while `has_more` is true. Cursors are catalog-wide ingestion positions, not dates or per-project bookmarks. `--after 0` starts from the beginning. Pages default to 20 messages (`-n` to change). Each row identifies the source catalog ID and zero-based message ordinal. Copies are distinct in this feed. Appending preserves previous positions; editing history replaces the suffix from the first changed message. This is not a deletion log. Reset the cursor if you rebuild the catalog.

`show --role user|assistant|unknown` filters before `--last` (default 20) and prints in conversation order. Antigravity supplies indexed text chunks rather than exact message boundaries; previews without a role use `unknown`. Extracts can include private text. Use `ams scan` or `--refresh` for new activity. Upgrading an older catalog rebuilds message boundaries from registered sources on first use; older binaries cannot open the upgraded catalog.

## Local by design

<p align="center"><img src="assets/local-first.svg" width="900" alt="Five agent stores on your machine, indexed locally with SQLite, BM25, and Model2Vec; sessions resume in their original agents"></p>

Hybrid search ranks cleaned conversation passages using **BM25 + Model2Vec**, then groups them into sessions. Titles, project names, Unicode words, and split code identifiers provide word-search context. The preview uses the winning ranked passage—not the opening messages or a different semantic-only result.

The default is [minishlab/blink-multilingual-64M-int8](https://huggingface.co/minishlab/blink-multilingual-64M-int8), through [model2vec-rs](https://github.com/MinishLab/model2vec-rs) 0.6: **256-dimensional vectors**, **64 MB of int8 weights**, 100+ languages (including Arabic and English), and local inference. For faster English-only retrieval, [minishlab/blink-8M-int8](https://huggingface.co/minishlab/blink-8M-int8) (7.7 MB) is also supported via `--model`. No transformer, hosted reranker, or generated query expansion. The initial model download uses Hugging Face; cached models and local model directories work offline.

<details>
<summary><strong>Choose Blink-8M, another model, or inspect ranking evidence</strong></summary>

Use the same `--model` value when indexing and searching. [Blink-8M-int8](https://huggingface.co/minishlab/blink-8M-int8) (7.7 MB, fast English retrieval) and [Blink-code-16M-int8](https://huggingface.co/minishlab/blink-code-16M-int8) (16 MB, code retrieval) are supported directly:

```sh
ams embed --model minishlab/blink-8M-int8
ams ask "expiring logins" --model minishlab/blink-8M-int8 --pick
ams pick --semantic --model minishlab/blink-8M-int8 --resume

# A local model directory works too.
ams embed --model /path/to/model
ams ask "an old conversation" --model /path/to/model
```

Model indexes are separate. Switching models requires `embed` for that model; vectors from one model are not reused for another. The default supports 100+ languages including Arabic and English.

The highlighted excerpt is verbatim text from the winning passage. Excerpt selection uses the same word/meaning balance without changing session ranking. In JSON, `semantic_match.title_match` identifies a title hit, and `chunk` is a zero-based position in the cleaned chunk stream; a session need not have a title chunk. Hybrid evidence is in `semantic_match.hybrid`: `score`, `semantic_weight`, `lexical_score`, and `matched_terms`. Pure semantic results omit that object.

Hub downloads honor `HF_HUB_CACHE`, then `HF_HOME/hub`, otherwise `$XDG_CACHE_HOME/huggingface/hub` or `~/.cache/huggingface/hub`.

</details>

<details>
<summary><strong>Chunking, harness cleanup, and existing indexes</strong></summary>

History is embedded in overlapping passages of 1,800 characters with 200-character overlap—not just titles. After scanning changed sessions, run `ams embed` again. Unchanged vectors and lexical chunks are skipped; stale indexes are rejected.

Semantic input excludes balanced harness containers such as `<environment_context>`, `<skill>`, and `<INSTRUCTIONS>` outside fenced code. Unclosed containers, code examples, and unknown XML are preserved. XML-looking or generic harness titles are not embedded as separate topics. Raw conversation text, literal `find`, native titles, and migration are unchanged.

After upgrading, run `ams embed` to index the new default, or `ams embed --model YOUR_EXISTING_MODEL` to retain your model. Catalog schema 3 adds a shared chunk/lexical index and preserves valid existing vectors. Backfilling with an unchanged model/text policy reports `indexed: 0` and a positive `lexical_indexed`; it does not recompute embeddings. Older raw-text-policy vectors require rebuilding.

</details>

## Supported agents

| Agent | Default history location | Search + native resume | Migration target |
|:---|:---|:---:|:---|
| **Claude Code** | `~/.claude/projects` | Yes | No |
| **Codex** | `~/.codex/sessions` + `archived_sessions` | Yes | Native |
| **OMP** | `~/.omp/agent/sessions` + named profiles | Yes | Native |
| **Pi** | `~/.pi/agent/sessions` | Yes | Native |
| **OpenCode** | `~/.local/share/opencode` | Yes, for live stores | 1.17.20 import bundle |
| **Antigravity** | `~/.gemini/antigravity` + `antigravity-cli` (`conversation_summaries.db`) | Yes (`agy --conversation`) | No |
| **Omnigent** | `~/.omnigent/chat.db` | Yes (`omnigent resume`) | No |

Native environment overrides are respected. OpenCode legacy/v2 databases are read-only; exported JSON bundles are searchable but must be imported before resuming. Search includes older history still stored in journals; migration uses active history instead.

## Public retrieval benchmarks

**Ranking quality, not just speed.** The public benchmark uses pinned Hugging Face datasets, real CLI runs, and short/long query breakdowns. No personal sessions or private query sets are published.

| Retrieval method | LoCoMo MRR@10 ↑ | SciFact MRR@10 ↑ |
|:---|---:|---:|
| **ams hybrid · `blink-8M-int8` (7.7 MB)** | **0.7572** | **0.6904** |
| **ams hybrid · `blink-multilingual-64M-int8` (default)** | **0.7248** | **0.6694** |
| Full-document BM25 (stemmed) | 0.7099 | 0.6555 |
| Semble BM25 | 0.6830 | 0.6145 |
| Semble hybrid | 0.6584 | 0.5624 |

LoCoMo: 312 questions over two conversations. SciFact: 300 queries over all 5,183 documents. Both Blink int8 models now lead standalone stemmed full-document BM25 on both datasets.

[**Full results →**](benchmarks/results.md) · [**Datasets, methodology, and reproduction →**](benchmarks/README.md)

The full report also includes literal phrase search, all-keyword matching, keyword coverage, `ams find`, and Model2Vec-only retrieval. Only the runner, methodology, and aggregate results are public; raw data stays in ignored local storage.

## Privacy

**Your catalog contains conversation text, including any credentials pasted into ordinary messages. Keep it out of Git and do not share it.** New catalog files have mode `0600` on Unix. `show` and JSON output may include excerpts.

Tool arguments, tool results, private thinking, and agent configuration are not indexed. This is **not secret redaction**. Native session files are not modified. Unavailable stores retain their last indexed locations, marked `unavailable`; confirmed deleted files are removed from search.

Keep private histories, query sets, and local evaluation tools under the ignored `benchmark-local/` directory. Native transcript formats and local agent stores are ignored; only named synthetic adapter fixtures are exempt. The screenshot above uses synthetic sessions only. Cargo packages include production source, manifests, and public documentation—not local evaluation data. Ignore rules do not remove already committed files and can be bypassed with `git add -f`.

<details>
<summary><strong>Additional roots, isolated catalogs, and scripting</strong></summary>

```sh
ams scan --root omp=/backup/omp/agent/sessions
ams roots
ams roots remove omp=/backup/omp/agent/sessions
ams find "oauth" --json | jq -r '.[] | [.id, .format, .path] | @tsv'
ams --jobs 8 scan
ams completions zsh

# Use a separate catalog without adding the default stores.
ams --db /tmp/ams.sqlite3 scan --no-defaults --root pi=/archive/pi/sessions
```

Added roots persist. Removing a root removes its index entries, not its files. `--no-defaults` skips adding default stores; previously registered roots remain active.

The default catalog is `$XDG_STATE_HOME/ams/catalog.sqlite3`, or `~/.local/state/ams/catalog.sqlite3`. Override it with `--db` or `AMS_DB`.

</details>

<details>
<summary><strong>Optional migration between agents</strong></summary>

Migration is optional. Sources are never deleted, including with the `mv` alias. Existing files are never overwritten.

```sh
ams transfer SESSION_ID --to pi --dry-run
ams transfer SESSION_ID --to codex --home /tmp/codex-home --cwd "$PWD"
ams transfer SESSION_ID --to omp --strict --dry-run
ams transfer SESSION_ID --to opencode --output /tmp/import.json
```

Native targets are OMP, Pi, and Codex. `--home` is the target agent's native home, not the user's home directory. Losses are listed in the JSON manifest; `--strict` rejects any loss before installation, including discarded timing or model metadata.

Claude is readable but not a target. Live OpenCode migration requires a native export first. OpenCode output is a **1.17.20 import bundle**, not a validated v2 artifact.

Private reasoning and runtime state do not migrate. OMP external blob images are omitted and reported. Unsupported histories or tool sequences fail rather than being silently reordered. This does not cover all 18 formats supported by [session-migrate](https://github.com/xhluca/session-migrate).

</details>

## Development

```sh
cargo test --locked
cargo test --locked --no-default-features
cargo clippy --locked --all-targets --all-features -- -D warnings
```

## License

[MIT](LICENSE). Format research and sanitized fixtures derive from [session-migrate](https://github.com/xhluca/session-migrate); attribution is retained in `LICENSE` and [the fixture license](tests/fixtures/adapters/LICENSE).
