use crate::catalog::{Catalog, Entry};
use crate::model::Format;
use anyhow::{Result, bail};

#[cfg(feature = "semantic")]
#[path = "semantic_text.rs"]
mod input;

#[cfg(feature = "semantic")]
#[path = "semantic_lexical.rs"]
mod lexical;

#[cfg(feature = "semantic")]
mod enabled {
    use super::*;
    use anyhow::{Context, anyhow};
    use model2vec_rs::model::StaticModel;
    use rusqlite::{OptionalExtension, params};
    use std::collections::HashMap;
    use std::fs;
    use std::path::{Path, PathBuf};

    const CHUNK_CHARS: usize = 1800;
    const OVERLAP: usize = 200;
    const MAX_SEARCH_CHUNKS: usize = 2_000_000;
    const TEXT_POLICY: &str = "model2vec-0.6/chars1800/overlap200/harness-clean-v2";
    const MODEL_LAYOUTS: [(&str, &str); 3] = [
        ("config.json", ""),
        ("config_sentence_transformers.json", ""),
        ("config_sentence_transformers.json", "0_StaticEmbedding"),
    ];

    // This path is only reached by explicit embed/ask commands, never catalog opening or find.
    fn load_model(name: &str) -> Result<(StaticModel, String)> {
        let folder = if Path::new(name).is_dir() {
            PathBuf::from(name)
        } else {
            match cached_model(name) {
                Some(folder) => folder,
                None => download_model(name)?,
            }
        };
        let (tokenizer,weights,config) = model_files(&folder)
            .ok_or_else(|| anyhow!("embedding model directory lacks tokenizer.json, model.safetensors, or configuration"))?;
        let tokenizer = fs::read(tokenizer)?;
        let weights = fs::read(weights)?;
        let config = fs::read(config)?;
        let mut hash = blake3::Hasher::new();
        // Include implementation/chunk policy so changed preprocessing cannot reuse old vectors.
        hash.update(TEXT_POLICY.as_bytes());
        hash.update(b"\0");
        for bytes in [&tokenizer, &weights, &config] {
            hash.update(&(bytes.len() as u64).to_le_bytes());
            hash.update(bytes);
        }
        let identity = hash.finalize().to_hex().to_string();
        let model = StaticModel::from_bytes(tokenizer, weights, config, Some(true))
            .context("cannot load requested Model2Vec assets")?;
        Ok((model, identity))
    }

    fn hub_cache_dir() -> Option<PathBuf> {
        if let Some(path) = std::env::var_os("HF_HUB_CACHE") {
            return Some(path.into());
        }
        let home = std::env::var_os("HOME").map(PathBuf::from)?;
        let hf_home = std::env::var_os("HF_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                std::env::var_os("XDG_CACHE_HOME")
                    .map(PathBuf::from)
                    .unwrap_or_else(|| home.join(".cache"))
                    .join("huggingface")
            });
        Some(hf_home.join("hub"))
    }

    fn cached_model(name: &str) -> Option<PathBuf> {
        let hub = hub_cache_dir()?;
        let repo = hub.join(format!("models--{}", name.replace('/', "--")));
        let revision = fs::read_to_string(repo.join("refs/main")).ok()?;
        let revision = revision.trim();
        if revision.is_empty() || !revision.chars().all(|c| c.is_ascii_hexdigit()) {
            return None;
        }
        let folder = repo.join("snapshots").join(revision);
        model_files(&folder).map(|_| folder)
    }

    fn download_model(name: &str) -> Result<PathBuf> {
        use hf_hub::api::sync::{ApiBuilder, ApiError};
        let cache =
            hub_cache_dir().context("HOME or HF_HUB_CACHE is required for model downloads")?;
        // Use the same cache for downloading and resolving snapshots. Model2Vec's
        // default downloader ignores HF_HOME/HF_HUB_CACHE and XDG_CACHE_HOME.
        let repo = ApiBuilder::from_env()
            .with_cache_dir(cache)
            .build()?
            .model(name.to_owned());
        'layouts: for (config, prefix) in MODEL_LAYOUTS {
            for file in [
                config.to_owned(),
                Path::new(prefix)
                    .join("tokenizer.json")
                    .to_string_lossy()
                    .into_owned(),
                Path::new(prefix)
                    .join("model.safetensors")
                    .to_string_lossy()
                    .into_owned(),
            ] {
                match repo.get(&file) {
                    Ok(_) => {}
                    Err(ApiError::RequestError(error))
                        if matches!(error.as_ref(), ureq::Error::Status(404, _)) =>
                    {
                        continue 'layouts;
                    }
                    Err(error) => {
                        return Err(error)
                            .with_context(|| format!("cannot download {file} for {name}"));
                    }
                }
            }
            return cached_model(name).context("downloaded model has no complete cache snapshot");
        }
        bail!("no supported Model2Vec layout found for {name}")
    }

    fn model_files(folder: &Path) -> Option<(PathBuf, PathBuf, PathBuf)> {
        for (config, prefix) in MODEL_LAYOUTS {
            let model_base = folder.join(prefix);
            let tokenizer = model_base.join("tokenizer.json");
            let weights = model_base.join("model.safetensors");
            let config = folder.join(config);
            if tokenizer.is_file() && weights.is_file() && config.is_file() {
                return Some((tokenizer, weights, config));
            }
        }
        let tokenizer = folder.join("tokenizer.json");
        let weights = folder.join("model.safetensors");
        let config = folder.parent()?.join("config_sentence_transformers.json");
        (tokenizer.is_file() && weights.is_file() && config.is_file())
            .then_some((tokenizer, weights, config))
    }

    fn chunks<'a>(title: &'a str, text: &'a str) -> impl Iterator<Item = &'a str> {
        let mut start = 0;
        let passages = std::iter::from_fn(move || {
            if start >= text.len() {
                return None;
            }
            let remaining = &text[start..];
            let end = remaining
                .char_indices()
                .nth(CHUNK_CHARS)
                .map(|(i, _)| i)
                .unwrap_or(remaining.len());
            let passage = &remaining[..end];
            if end == remaining.len() {
                start = text.len();
            } else {
                start += passage
                    .char_indices()
                    .rev()
                    .nth(OVERLAP - 1)
                    .map(|(i, _)| i)
                    .unwrap_or(end);
            }
            Some(passage)
        });
        let has_title = input::useful_title(title);
        std::iter::once(title)
            .filter(move |_| has_title)
            .chain(passages)
            .chain(std::iter::once("").filter(move |_| !has_title && text.is_empty()))
    }

    fn normalize(vector: &mut [f32]) -> Result<()> {
        let norm = vector
            .iter()
            .map(|v| (*v as f64) * (*v as f64))
            .sum::<f64>()
            .sqrt();
        if !norm.is_finite() {
            bail!("embedding model returned non-finite values");
        }
        if norm > 0.0 {
            for value in vector {
                *value = (*value as f64 / norm) as f32;
            }
        }
        Ok(())
    }

    // Show a short, verbatim supporting excerpt rather than forcing users to
    // scroll past unrelated text at the start of a 1,800-character chunk.
    // This secondary sentence comparison never changes session ranking.
    fn excerpt(
        model: &StaticModel,
        needle: &[f32],
        passage: &str,
        lexical: Option<&lexical::Query>,
        semantic_weight: f64,
    ) -> Result<(String, f64)> {
        let sentences: Vec<String> = passage
            .split_inclusive(['.', '!', '?', '\n'])
            .map(str::trim)
            .filter(|sentence| !sentence.is_empty())
            .map(str::to_owned)
            .collect();
        if sentences.is_empty() {
            return Ok((String::new(), 0.0));
        }
        let vectors = model.encode_with_args(&sentences, None, 64, Some(true));
        let mut best = (0, f64::NEG_INFINITY, f64::NEG_INFINITY);
        for (index, mut vector) in vectors.into_iter().enumerate() {
            normalize(&mut vector)?;
            let score = vector
                .iter()
                .zip(needle)
                .map(|(value, query)| *value as f64 * *query as f64)
                .sum::<f64>();
            let coverage = lexical.map_or(0.0, |query| query.coverage([sentences[index].as_str()]));
            let evidence = semantic_weight * score + (1.0 - semantic_weight) * coverage;
            if evidence > best.2 || evidence == best.2 && score > best.1 {
                best = (index, score, evidence);
            }
        }
        Ok((
            sentences
                .into_iter()
                .nth(best.0)
                .expect("nonempty sentences"),
            best.1,
        ))
    }

    pub fn index(catalog: &mut Catalog, name: &str) -> Result<serde_json::Value> {
        let (model, identity) = load_model(name)?;
        let old_identity: Option<String> = catalog
            .db
            .query_row(
                "SELECT identity FROM embedding_models WHERE name=?1",
                [name],
                |row| row.get(0),
            )
            .optional()?;
        let entries = catalog.semantic_entries(None)?;
        let (mut indexed, mut unchanged, mut chunk_count, mut lexical_indexed) =
            (0usize, 0usize, 0usize, 0usize);
        let tx = catalog.db.transaction()?;
        if old_identity.as_deref() != Some(identity.as_str()) {
            tx.execute("DELETE FROM embeddings WHERE model=?1", [name])?;
        }
        let mut bytes = Vec::with_capacity(model.dim() * 4);
        for (entry, hash) in entries {
            let existing: i64 = tx.query_row(
                "SELECT count(*) FROM embeddings WHERE id=?1 AND model=?2 AND content_hash=?3",
                params![entry.id, name, hash],
                |row| row.get(0),
            )?;
            let valid_source: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM semantic_documents WHERE id=?1 AND content_hash=?2 AND cwd=?3 AND text_policy=?4 AND lexical_policy=?5)",
                params![entry.id,hash,entry.cwd,TEXT_POLICY,lexical::POLICY], |row| row.get(0),
            )?;
            let (stored, searchable): (i64, i64) = tx.query_row(
                "SELECT count(*),count(f.rowid) FROM semantic_chunks c LEFT JOIN semantic_chunks_fts f ON f.rowid=c.row_id WHERE c.id=?1",
                [&entry.id], |row| Ok((row.get(0)?,row.get(1)?)),
            )?;
            let cached = valid_source && stored > 0 && stored == searchable;
            if cached && existing == stored {
                unchanged += 1;
                continue;
            }
            let chunks: Vec<String> = if cached {
                let mut statement = tx.prepare_cached(
                    "SELECT text FROM semantic_chunks WHERE id=?1 ORDER BY chunk",
                )?;
                statement
                    .query_map([&entry.id], |row| row.get(0))?
                    .collect::<std::result::Result<_, _>>()?
            } else {
                let text: String = tx.query_row(
                    "SELECT search_text FROM entries WHERE id=?1",
                    [&entry.id],
                    |row| row.get(0),
                )?;
                let text = input::clean(&text);
                let chunks: Vec<String> = chunks(&entry.title, &text).map(str::to_owned).collect();
                tx.execute("DELETE FROM semantic_documents WHERE id=?1", [&entry.id])?;
                tx.execute("INSERT INTO semantic_documents(id,content_hash,cwd,text_policy,lexical_policy) VALUES(?1,?2,?3,?4,?5)",
                    params![entry.id,hash,entry.cwd,TEXT_POLICY,lexical::POLICY])?;
                let title = if input::useful_title(&entry.title) {
                    lexical::sparse(&entry.title)
                } else {
                    String::new()
                };
                let project = lexical::sparse(&lexical::project(&entry.cwd));
                let mut insert_chunk = tx.prepare_cached(
                    "INSERT INTO semantic_chunks(id,chunk,title_match,text) VALUES(?1,?2,?3,?4)",
                )?;
                let mut insert_words = tx.prepare_cached(
                    "INSERT INTO semantic_chunks_fts(rowid,body,title,project) VALUES(?1,?2,?3,?4)",
                )?;
                for (ordinal, passage) in chunks.iter().enumerate() {
                    let title_match = ordinal == 0 && input::useful_title(&entry.title);
                    insert_chunk.execute(params![
                        entry.id,
                        ordinal as i64,
                        title_match,
                        passage
                    ])?;
                    let rowid = tx.last_insert_rowid();
                    insert_words.execute(params![
                        rowid,
                        lexical::sparse(passage),
                        if title_match { "" } else { &title },
                        project
                    ])?;
                }
                lexical_indexed += 1;
                chunks
            };
            // The new lexical index does not change embedding input. Backfill it
            // while retaining vectors from the existing text/model policy.
            if existing == chunks.len() as i64 {
                unchanged += 1;
                continue;
            }
            tx.execute(
                "DELETE FROM embeddings WHERE id=?1 AND model=?2",
                params![entry.id, name],
            )?;
            let mut insert = tx.prepare_cached(
                "INSERT INTO embeddings(id,model,content_hash,chunk,vector) VALUES(?1,?2,?3,?4,?5)",
            )?;
            for (batch_index, batch) in chunks.chunks(64).enumerate() {
                let vectors = model.encode_with_args(batch, None, 64, Some(true));
                if vectors.len() != batch.len() {
                    bail!("embedding model returned an invalid batch size");
                }
                for (offset, mut vector) in vectors.into_iter().enumerate() {
                    normalize(&mut vector)?;
                    bytes.clear();
                    bytes.extend(vector.iter().flat_map(|value| value.to_le_bytes()));
                    insert.execute(params![
                        entry.id,
                        name,
                        hash,
                        (batch_index * 64 + offset) as i64,
                        bytes
                    ])?;
                    chunk_count += 1;
                }
            }
            indexed += 1;
        }
        tx.execute("INSERT INTO embedding_models(name,identity) VALUES(?1,?2) ON CONFLICT(name) DO UPDATE SET identity=excluded.identity",params![name,identity])?;
        tx.commit()?;
        Ok(
            serde_json::json!({"model":name,"identity":identity,"text_policy":TEXT_POLICY,"lexical_policy":lexical::POLICY,
            "indexed":indexed,"unchanged":unchanged,"chunks":chunk_count,"lexical_indexed":lexical_indexed,
            "chunk_characters":CHUNK_CHARS,"overlap_characters":OVERLAP}),
        )
    }

    pub fn validate(catalog: &Catalog, name: &str, format: Option<Format>) -> Result<()> {
        let _ = validate_index(catalog, name, format)?;
        Ok(())
    }

    fn validate_index(
        catalog: &Catalog,
        name: &str,
        format: Option<Format>,
    ) -> Result<(String, Option<String>, i64)> {
        let stored_identity: Option<String> = catalog
            .db
            .query_row(
                "SELECT identity FROM embedding_models WHERE name=?1",
                [name],
                |row| row.get(0),
            )
            .optional()?;
        let stored_identity = stored_identity.ok_or_else(|| {
            anyhow!("no embeddings for {name}; run ams embed --model {name} first")
        })?;
        let format = format.map(|format| format.to_string());
        let missing: i64 = catalog.db.query_row(
            "SELECT count(*) FROM entries e WHERE e.status='ok' AND (?2 IS NULL OR e.format=?2) AND (
                NOT EXISTS(SELECT 1 FROM semantic_documents d WHERE d.id=e.id AND d.content_hash=e.content_hash AND d.cwd=e.cwd AND d.text_policy=?3 AND d.lexical_policy=?4)
                OR NOT EXISTS(SELECT 1 FROM embeddings v WHERE v.id=e.id AND v.model=?1 AND v.content_hash=e.content_hash)
                OR (SELECT count(*) FROM embeddings v WHERE v.id=e.id AND v.model=?1 AND v.content_hash=e.content_hash)!=(SELECT count(*) FROM semantic_chunks c WHERE c.id=e.id))",
            params![name,format,TEXT_POLICY,lexical::POLICY],|row|row.get(0),
        )?;
        if missing > 0 {
            bail!(
                "{missing} sessions have missing or stale embeddings or chunk indexes; run ams embed --model {name} after scanning"
            );
        }
        let count: i64 = catalog.db.query_row(
            "SELECT count(*) FROM embeddings v JOIN entries e ON e.id=v.id WHERE v.model=?1 AND e.status='ok' AND v.content_hash=e.content_hash AND (?2 IS NULL OR e.format=?2)",
            params![name,format],|row|row.get(0),
        )?;
        if count > MAX_SEARCH_CHUNKS as i64 {
            bail!(
                "semantic brute-force search exceeds {MAX_SEARCH_CHUNKS} chunks; restrict --format"
            );
        }
        Ok((stored_identity, format, count))
    }

    pub fn search(
        catalog: &Catalog,
        query: &str,
        name: &str,
        format: Option<Format>,
        limit: usize,
        hybrid: bool,
    ) -> Result<Vec<Entry>> {
        if query.trim().is_empty() {
            bail!("search query must not be empty");
        }
        let (stored_identity, format, count) = validate_index(catalog, name, format)?;
        let (model, identity) = load_model(name)?;
        if identity != stored_identity {
            bail!(
                "embedding model or text policy changed; run ams embed --model {name} to rebuild vectors"
            );
        }
        let mut needle = model.encode_single(query);
        normalize(&mut needle)?;
        let lexical = hybrid
            .then(|| lexical::Query::new(&catalog.db, query))
            .transpose()?;
        let mut words = HashMap::<i64, f64>::new();
        if let Some(lexical) = &lexical
            && !lexical.expression.is_empty()
        {
            let mut statement = catalog.db.prepare(
                "SELECT c.row_id,-bm25(semantic_chunks_fts,1.0,2.0,0.5)
                FROM semantic_chunks_fts JOIN semantic_chunks c ON c.row_id=semantic_chunks_fts.rowid
                JOIN entries e ON e.id=c.id WHERE semantic_chunks_fts MATCH ?1
                AND e.status='ok' AND (?2 IS NULL OR e.format=?2)",
            )?;
            for row in statement.query_map(params![lexical.expression, format], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })? {
                let (rowid, score) = row?;
                words.insert(rowid, score);
            }
        }
        let mut statement = catalog.db.prepare(
            "SELECT v.id,v.vector,v.chunk,c.row_id,c.title_match FROM embeddings v JOIN entries e ON e.id=v.id
            JOIN semantic_chunks c ON c.id=v.id AND c.chunk=v.chunk
            WHERE v.model=?1 AND e.status='ok' AND v.content_hash=e.content_hash
            AND (?2 IS NULL OR e.format=?2) ORDER BY v.id,v.chunk",
        )?;
        let mut rows = statement.query(params![name, format])?;
        let mut sessions = Vec::<String>::new();
        let mut title_cosines = Vec::<Option<f64>>::new();
        let mut scores = Vec::with_capacity(count as usize);
        while let Some(row) = rows.next()? {
            let id = row.get_ref(0)?.as_str()?;
            let raw = row.get_ref(1)?.as_blob()?;
            if raw.len() != needle.len() * 4 {
                bail!("embedding dimensions do not match the current model; run ams embed again");
            }
            let (mut cosine, mut nonzero) = (0.0, false);
            for (raw, query) in raw.as_chunks::<4>().0.iter().zip(&needle) {
                let value = f32::from_le_bytes(*raw);
                if !value.is_finite() {
                    bail!("invalid stored embedding; rebuild catalog embeddings");
                }
                nonzero |= value != 0.0;
                cosine += f64::from(value) * f64::from(*query);
            }
            if !nonzero {
                continue;
            }
            if sessions.last().is_none_or(|existing| existing != id) {
                sessions.push(id.to_owned());
                title_cosines.push(None);
            }
            let session_idx = sessions.len() - 1;
            let title_match: bool = row.get(4)?;
            if title_match {
                title_cosines[session_idx] = Some(cosine);
            }
            let rowid = row.get(3)?;
            scores.push(ChunkScore {
                session: session_idx,
                ordinal: usize::try_from(row.get::<_, i64>(2)?)
                    .context("invalid stored semantic chunk")?,
                rowid,
                title_match,
                cosine,
                lexical: words.get(&rowid).copied().unwrap_or(0.0),
                score: cosine,
            });
        }
        // Enrich body chunk cosines with their session title cosine (if a title chunk
        // exists) so body passages inherit topic/date/speaker context from the title.
        for score in &mut scores {
            if !score.title_match
                && let Some(title_cos) = title_cosines[score.session]
            {
                let blended = 0.80 * score.cosine + 0.20 * title_cos;
                if blended > score.cosine {
                    score.cosine = blended;
                    score.score = blended;
                }
            }
        }
        let mut semantic_weight = 1.0;
        if let Some(lexical) = &lexical {
            let best = scores.iter().max_by(|a, b| {
                a.lexical
                    .total_cmp(&b.lexical)
                    .then_with(|| b.session.cmp(&a.session))
                    .then_with(|| b.ordinal.cmp(&a.ordinal))
            });
            if let Some(best) = best.filter(|best| best.lexical > 0.0) {
                let (passage,title,title_match,cwd): (String,String,bool,String) = catalog.db.query_row(
                    "SELECT c.text,e.title,c.title_match,e.cwd FROM semantic_chunks c JOIN entries e ON e.id=c.id WHERE c.row_id=?1",
                    [best.rowid],|row|Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?)),
                )?;
                let topic = if !title_match && input::useful_title(&title) {
                    title.as_str()
                } else {
                    ""
                };
                // Keep both signals active: never collapse semantic weight to 0 when
                // all query words appear in a chunk, nor starve lexical hits completely.
                let raw_weight =
                    1.0 - lexical.coverage([passage.as_str(), topic, &lexical::project(&cwd)]);
                semantic_weight = raw_weight.clamp(0.25, 0.75);
            }
            blend(&mut scores, semantic_weight);
        }
        let mut best = vec![None::<usize>; sessions.len()];
        let mut second = vec![0.0_f64; sessions.len()];
        for (index, candidate) in scores.iter().enumerate() {
            if hybrid && candidate.score <= 0.0 {
                continue;
            }
            let winner = &mut best[candidate.session];
            if winner.is_none_or(|old| {
                candidate.score > scores[old].score
                    || candidate.score == scores[old].score
                        && candidate.ordinal < scores[old].ordinal
            }) {
                if let Some(old) = *winner {
                    second[candidate.session] = second[candidate.session].max(scores[old].score);
                }
                *winner = Some(index);
            } else {
                second[candidate.session] = second[candidate.session].max(candidate.score);
            }
        }
        let mut doc_words = HashMap::<String, f64>::new();
        if let Some(lexical) = &lexical
            && !lexical.expression.is_empty()
        {
            let mut statement = catalog.db.prepare(
                "SELECT e.id,-bm25(sessions_fts,0.0,2.0,1.0,0.5,0.5)
                FROM sessions_fts JOIN entries e ON e.row_id=sessions_fts.rowid
                WHERE sessions_fts MATCH ?1 AND e.status='ok' AND (?2 IS NULL OR e.format=?2)",
            )?;
            for row in statement.query_map(params![lexical.expression, format], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, f64>(1)?))
            })? {
                let (id, score) = row?;
                doc_words.insert(id, score);
            }
        }
        let doc_lex_max = doc_words.values().copied().fold(0.0_f64, f64::max);
        let mut ranked: Vec<_> = best.into_iter().flatten().collect();
        ranked.sort_unstable_by(|&a, &b| {
            let doc_a = if doc_lex_max > 0.0 {
                doc_words
                    .get(&sessions[scores[a].session])
                    .copied()
                    .unwrap_or(0.0)
                    / doc_lex_max
            } else {
                0.0
            };
            let doc_b = if doc_lex_max > 0.0 {
                doc_words
                    .get(&sessions[scores[b].session])
                    .copied()
                    .unwrap_or(0.0)
                    / doc_lex_max
            } else {
                0.0
            };
            let sa = scores[a].score + 0.15 * second[scores[a].session] + 0.15 * doc_a;
            let sb = scores[b].score + 0.15 * second[scores[b].session] + 0.15 * doc_b;
            sb.total_cmp(&sa)
                .then_with(|| scores[a].session.cmp(&scores[b].session))
        });
        ranked
            .into_iter()
            .take(limit)
            .map(|index| {
                let score = &scores[index];
                let mut entry = catalog.resolve(&sessions[score.session])?;
                let (passage, title_match): (String, bool) = catalog.db.query_row(
                    "SELECT text,title_match FROM semantic_chunks WHERE row_id=?1",
                    [score.rowid],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )?;
                let (summary, excerpt_cosine) =
                    excerpt(&model, &needle, &passage, lexical.as_ref(), semantic_weight)?;
                entry.summary = summary;
                let hybrid = lexical.as_ref().map(|lexical| {
                    let topic = if !title_match && input::useful_title(&entry.title) {
                        entry.title.as_str()
                    } else {
                        ""
                    };
                    crate::catalog::HybridMatch {
                        score: score.score,
                        semantic_weight,
                        lexical_score: score.lexical,
                        matched_terms: lexical.matched([
                            passage.as_str(),
                            topic,
                            &lexical::project(&entry.cwd),
                        ]),
                    }
                });
                entry.semantic_match = Some(crate::catalog::SemanticMatch {
                    chunk: score.ordinal,
                    title_match,
                    cosine: score.cosine,
                    excerpt_cosine,
                    hybrid,
                });
                Ok(entry)
            })
            .collect()
    }

    struct ChunkScore {
        session: usize,
        ordinal: usize,
        rowid: i64,
        title_match: bool,
        cosine: f64,
        lexical: f64,
        score: f64,
    }

    fn blend(scores: &mut [ChunkScore], semantic_weight: f64) {
        if scores.is_empty() {
            return;
        }
        let lexical_maximum = scores.iter().map(|score| score.lexical).fold(0.0, f64::max);
        if semantic_weight == 0.0 {
            for score in scores {
                score.score = if lexical_maximum > 0.0 {
                    score.lexical / lexical_maximum
                } else {
                    0.0
                };
            }
            return;
        }
        let maximum = scores
            .iter()
            .map(|score| score.cosine)
            .max_by(f64::total_cmp)
            .unwrap();
        let middle = scores.len() / 2;
        let even = scores.len().is_multiple_of(2);
        let (lower, center, _) =
            scores.select_nth_unstable_by(middle, |a, b| a.cosine.total_cmp(&b.cosine));
        let median = if even {
            (lower
                .iter()
                .map(|score| score.cosine)
                .max_by(f64::total_cmp)
                .unwrap()
                + center.cosine)
                / 2.0
        } else {
            center.cosine
        };
        let scale = if maximum > median {
            maximum - median
        } else {
            1.0
        };
        // Compute rank-based RRF terms alongside score normalization so a single
        // outlier BM25 or cosine spike cannot crush strong runner-up passages.
        let n = scores.len();
        let mut order: Vec<usize> = (0..n).collect();
        order.sort_unstable_by(|&a, &b| scores[b].cosine.total_cmp(&scores[a].cosine));
        let mut dense_rrf = vec![0.0_f64; n];
        const RRF_K: f64 = 60.0;
        let rrf_top = 1.0 / (RRF_K + 1.0);
        for (rank, &idx) in order.iter().enumerate() {
            dense_rrf[idx] = (1.0 / (RRF_K + (rank + 1) as f64)) / rrf_top;
        }
        let mut sparse_rrf = vec![0.0_f64; n];
        if lexical_maximum > 0.0 {
            order.retain(|&idx| scores[idx].lexical > 0.0);
            order.sort_unstable_by(|&a, &b| scores[b].lexical.total_cmp(&scores[a].lexical));
            for (rank, &idx) in order.iter().enumerate() {
                sparse_rrf[idx] = (1.0 / (RRF_K + (rank + 1) as f64)) / rrf_top;
            }
        }
        for (idx, score) in scores.iter_mut().enumerate() {
            let dense_norm = ((score.cosine - median) / scale).clamp(0.0, 1.0);
            let dense = 0.7 * dense_norm + 0.3 * dense_rrf[idx];
            let sparse = if lexical_maximum > 0.0 {
                let sparse_norm = score.lexical / lexical_maximum;
                0.7 * sparse_norm + 0.3 * sparse_rrf[idx]
            } else {
                0.0
            };
            score.score = semantic_weight * dense + (1.0 - semantic_weight) * sparse;
        }
    }

    #[cfg(test)]
    mod tests {
        use super::chunks;

        #[test]
        fn overlapping_passages_cover_unicode_history_without_gaps_or_lost_tail() {
            let text: String = (0..5000)
                .map(|index| char::from_u32(0x4e00 + index).unwrap())
                .collect();
            let mut covered = 0;
            for passage in chunks("", &text) {
                let start = text.find(passage).unwrap();
                assert!(start <= covered, "conversation characters were skipped");
                covered = covered.max(start + passage.len());
            }
            assert_eq!(covered, text.len());
        }

        #[test]
        fn harness_titles_do_not_become_independent_semantic_matches() {
            assert_eq!(
                chunks("<environment_context>", "Find the failed deployment").collect::<Vec<_>>(),
                ["Find the failed deployment"]
            );
            assert_eq!(
                chunks("Deployment investigation", "Found a stale route").collect::<Vec<_>>(),
                ["Deployment investigation", "Found a stale route"]
            );
        }
    }
}

#[cfg(feature = "semantic")]
pub use enabled::{index, search, validate};
