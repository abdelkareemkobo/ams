use crate::activity::{Filter, Transcript};
use crate::model::Format;
use anyhow::{Context, Result, anyhow, bail};
use rayon::prelude::*;
use rusqlite::{Connection, OpenFlags, OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeSet, HashMap};
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;
use walkdir::WalkDir;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Entry {
    pub id: String,
    pub format: Format,
    pub native_id: String,
    pub path: PathBuf,
    pub title: String,
    pub cwd: String,
    pub started_at: String,
    pub last_activity_at: String,
    pub parent_id: Option<String>,
    pub is_subagent: bool,
    pub bytes: u64,
    pub status: String,
    pub error: Option<String>,
    pub summary: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub semantic_match: Option<SemanticMatch>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SemanticMatch {
    /// Zero-based ordinal in the semantic chunk stream; a title chunk is optional.
    pub chunk: usize,
    pub title_match: bool,
    pub cosine: f64,
    /// Similarity of the highlighted excerpt within the winning chunk; not used for ranking.
    pub excerpt_cosine: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hybrid: Option<HybridMatch>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HybridMatch {
    /// Coverage-adaptive lexical/semantic score, not a confidence probability.
    pub score: f64,
    pub semantic_weight: f64,
    /// BM25 evidence for the winning chunk, including its topic/project context.
    pub lexical_score: f64,
    pub matched_terms: Vec<String>,
}

#[derive(Default, Debug, Serialize)]
pub struct ScanReport {
    pub scanned: usize,
    pub unchanged: usize,
    pub missing: usize,
    pub errors: usize,
    pub files_seen: usize,
    pub roots: usize,
    pub root_errors: Vec<String>,
}

pub struct Catalog {
    pub(crate) db: Connection,
}

const COLUMNS: &str = "e.id,e.format,e.native_id,e.path,e.title,e.cwd,e.started_at,e.bytes,e.status,e.error,e.summary,e.last_activity_at,e.parent_id,e.is_subagent";

impl Catalog {
    pub fn open(path: &Path) -> Result<Self> {
        if path != Path::new(":memory:") {
            if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
                let existed = parent.exists();
                fs::create_dir_all(parent)?;
                #[cfg(unix)]
                if !existed {
                    use std::os::unix::fs::PermissionsExt;
                    fs::set_permissions(parent, fs::Permissions::from_mode(0o700))?;
                }
            }
            // Create privately before SQLite can create any journal containing transcript text.
            let mut options = OpenOptions::new();
            options.write(true).create(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
                options.mode(0o600);
                if let Ok(meta) = fs::symlink_metadata(path) {
                    if meta.file_type().is_symlink() {
                        bail!("catalog database must not be a symlink");
                    }
                    if meta.permissions().mode() & 0o077 != 0 {
                        bail!(
                            "existing catalog database is not private; set its permissions to 0600"
                        );
                    }
                }
                options.open(path)?;
            }
            #[cfg(not(unix))]
            options.open(path)?;
        }
        let db = Connection::open(path)?;
        db.busy_timeout(std::time::Duration::from_secs(5))?;
        let version: i64 = db.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        if version > 5 {
            bail!("catalog schema {version} is newer than this ams binary supports");
        }
        if version == 0
            && db.query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='entries')",
                [],
                |r| r.get::<_, bool>(0),
            )?
        {
            bail!(
                "unversioned development catalog; select a new --db path and rebuild from native sources"
            );
        }
        db.execute_batch("PRAGMA foreign_keys=ON;
            CREATE TABLE IF NOT EXISTS roots(format TEXT NOT NULL,path TEXT NOT NULL,PRIMARY KEY(format,path));
            CREATE TABLE IF NOT EXISTS entries(
                row_id INTEGER PRIMARY KEY,id TEXT NOT NULL UNIQUE,format TEXT NOT NULL,native_id TEXT NOT NULL,path TEXT NOT NULL,
                title TEXT NOT NULL,cwd TEXT NOT NULL,started_at TEXT NOT NULL,bytes INTEGER NOT NULL,
                status TEXT NOT NULL,error TEXT,summary TEXT NOT NULL,search_text TEXT NOT NULL,
                fingerprint TEXT NOT NULL,content_hash TEXT NOT NULL);
            CREATE INDEX IF NOT EXISTS entries_native ON entries(native_id);
            CREATE TABLE IF NOT EXISTS root_entries(format TEXT NOT NULL,root TEXT NOT NULL,id TEXT NOT NULL,
                PRIMARY KEY(format,root,id),FOREIGN KEY(id) REFERENCES entries(id) ON DELETE CASCADE);
            CREATE VIRTUAL TABLE IF NOT EXISTS sessions_fts USING fts5(id UNINDEXED,title,search_text,project,native_id,tokenize='unicode61');
            CREATE TABLE IF NOT EXISTS embeddings(id TEXT NOT NULL,model TEXT NOT NULL,content_hash TEXT NOT NULL,
                chunk INTEGER NOT NULL,vector BLOB NOT NULL,PRIMARY KEY(id,model,chunk),
                FOREIGN KEY(id) REFERENCES entries(id) ON DELETE CASCADE);
            CREATE TABLE IF NOT EXISTS embedding_models(name TEXT PRIMARY KEY,identity TEXT NOT NULL);")?;
        if version == 1 {
            // Metadata joins the lexical index; readable text and vectors stay unchanged.
            db.execute_batch("BEGIN IMMEDIATE;
                DROP TABLE sessions_fts;
                CREATE VIRTUAL TABLE sessions_fts USING fts5(id UNINDEXED,title,search_text,project,native_id,tokenize='unicode61');
                INSERT INTO sessions_fts(rowid,id,title,search_text,project,native_id)
                    SELECT row_id,id,title,search_text,cwd,native_id FROM entries WHERE status IN ('ok','unavailable');
                PRAGMA user_version=2;
                COMMIT;")?;
        } else if version == 0 {
            db.execute_batch("PRAGMA user_version=2")?;
        }
        if version < 4 {
            // Schema 4 upgrades semantic_chunks_fts to Porter stemming while preserving
            // existing vectors (`embed` backfills lexical chunks without recomputing vectors).
            db.execute_batch("BEGIN IMMEDIATE;
                DROP TRIGGER IF EXISTS semantic_chunks_delete;
                DROP TABLE IF EXISTS semantic_chunks_vocab;
                DROP TABLE IF EXISTS semantic_chunks_fts;
                CREATE TABLE IF NOT EXISTS semantic_documents(
                    id TEXT PRIMARY KEY,content_hash TEXT NOT NULL,cwd TEXT NOT NULL,
                    text_policy TEXT NOT NULL,lexical_policy TEXT NOT NULL,
                    FOREIGN KEY(id) REFERENCES entries(id) ON DELETE CASCADE);
                CREATE TABLE IF NOT EXISTS semantic_chunks(
                    row_id INTEGER PRIMARY KEY,id TEXT NOT NULL,chunk INTEGER NOT NULL,
                    title_match INTEGER NOT NULL,text TEXT NOT NULL,UNIQUE(id,chunk),
                    FOREIGN KEY(id) REFERENCES semantic_documents(id) ON DELETE CASCADE);
                CREATE VIRTUAL TABLE semantic_chunks_fts USING fts5(
                    body,title,project,content='',contentless_delete=1,
                    tokenize=\"porter unicode61 tokenchars '_'\");
                CREATE VIRTUAL TABLE semantic_chunks_vocab USING fts5vocab(semantic_chunks_fts,'row');
                CREATE TRIGGER semantic_chunks_delete AFTER DELETE ON semantic_chunks BEGIN
                    DELETE FROM semantic_chunks_fts WHERE rowid=old.row_id;
                END;
                PRAGMA user_version=4;
                COMMIT;")?;
        }
        if version < 5 {
            db.execute_batch("BEGIN IMMEDIATE")?;
            if !table_columns(&db, "entries")?.contains("last_activity_at") {
                // Invalidate only the scan cache. Native timestamps and roles cannot be
                // reconstructed from the concatenated v4 preview. Keep the search indexes.
                db.execute_batch("ALTER TABLE entries ADD COLUMN last_activity_at TEXT;
                    ALTER TABLE entries ADD COLUMN parent_id TEXT;
                    ALTER TABLE entries ADD COLUMN is_subagent INTEGER NOT NULL DEFAULT 0;
                    UPDATE entries SET fingerprint='', started_at=CASE WHEN format='antigravity' THEN '' ELSE started_at END;")?;
            }
            db.execute_batch(
                "CREATE INDEX IF NOT EXISTS entries_active ON entries(last_activity_at DESC,id);
                CREATE TABLE IF NOT EXISTS messages(
                    seq INTEGER PRIMARY KEY AUTOINCREMENT,
                    entry INTEGER NOT NULL REFERENCES entries(row_id) ON DELETE CASCADE,
                    ordinal INTEGER NOT NULL, role TEXT NOT NULL,
                    start_byte INTEGER NOT NULL,end_byte INTEGER NOT NULL,
                    UNIQUE(entry,ordinal));
                PRAGMA user_version=5;
                COMMIT;",
            )?;
        }
        Ok(Self { db })
    }

    pub fn needs_activity_scan(&self) -> Result<bool> {
        Ok(self.db.query_row(
            "SELECT EXISTS(SELECT 1 FROM entries WHERE last_activity_at IS NULL AND status='ok')",
            [],
            |r| r.get(0),
        )?)
    }

    pub fn roots(&self) -> Result<Vec<(Format, PathBuf)>> {
        let mut statement = self
            .db
            .prepare("SELECT format,path FROM roots ORDER BY format,path")?;
        let rows =
            statement.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        rows.map(|row| {
            let (format, path) = row?;
            Ok((
                format
                    .parse()
                    .map_err(|_| anyhow!("invalid persisted format"))?,
                PathBuf::from(path),
            ))
        })
        .collect()
    }

    pub fn remove_root(&mut self, format: Format, path: &Path) -> Result<usize> {
        let root = absolute(path);
        let tx = self.db.transaction()?;
        let ids = {
            let mut statement =
                tx.prepare("SELECT id FROM root_entries WHERE format=?1 AND root=?2")?;
            let rows = statement
                .query_map(params![format.to_string(), root.to_string_lossy()], |r| {
                    r.get::<_, String>(0)
                })?;
            rows.collect::<std::result::Result<Vec<_>, _>>()?
        };
        tx.execute(
            "DELETE FROM root_entries WHERE format=?1 AND root=?2",
            params![format.to_string(), root.to_string_lossy()],
        )?;
        tx.execute(
            "DELETE FROM roots WHERE format=?1 AND path=?2",
            params![format.to_string(), root.to_string_lossy()],
        )?;
        let mut removed = 0;
        for id in ids {
            let remaining: i64 = tx.query_row(
                "SELECT count(*) FROM root_entries WHERE id=?1",
                [&id],
                |r| r.get(0),
            )?;
            if remaining == 0 {
                tx.execute(
                    "DELETE FROM sessions_fts WHERE rowid=(SELECT row_id FROM entries WHERE id=?1)",
                    [&id],
                )?;
                removed += tx.execute("DELETE FROM entries WHERE id=?1", [&id])?;
            }
        }
        tx.commit()?;
        Ok(removed)
    }

    pub fn scan(&mut self, roots: &[(Format, PathBuf)], jobs: usize) -> Result<ScanReport> {
        // One durable transaction per scan, not one fsync per journal and root link.
        self.db.execute_batch("BEGIN IMMEDIATE")?;
        let result = self.scan_inner(roots, jobs).and_then(|report| {
            self.db.execute_batch("COMMIT")?;
            Ok(report)
        });
        if result.is_err() {
            let _ = self.db.execute_batch("ROLLBACK");
        }
        result
    }

    fn scan_inner(&mut self, roots: &[(Format, PathBuf)], jobs: usize) -> Result<ScanReport> {
        let mut effective = self.roots()?;
        effective.extend_from_slice(roots);
        if effective.is_empty() {
            effective = default_roots();
        }
        let mut unique = BTreeSet::new();
        effective.retain(|(format, path)| unique.insert((format.to_string(), absolute(path))));
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(jobs.max(1))
            .build()?;
        let mut report = ScanReport::default();
        for (format, root) in effective {
            let root = absolute(&root);
            self.db.execute(
                "INSERT OR IGNORE INTO roots(format,path) VALUES(?1,?2)",
                params![format.to_string(), root.to_string_lossy()],
            )?;
            if !root.exists() {
                report
                    .root_errors
                    .push(format!("{} {}: root unavailable", format, root.display()));
                report.errors += 1;
                self.mark_unavailable(format, &root, None)?;
                continue;
            }
            report.roots += 1;
            let mut complete = true;
            let mut paths = Vec::new();
            if root.is_file() {
                paths.push(root.clone());
            } else {
                let walker = WalkDir::new(&root)
                    .follow_links(false)
                    .into_iter()
                    .filter_entry(|item| {
                        !matches!(format, Format::Opencode)
                            || item.depth() == 0
                            || !item.file_type().is_dir()
                            || !matches!(
                                item.file_name().to_str(),
                                Some(
                                    "storage"
                                        | "snapshot"
                                        | "node_modules"
                                        | "shell"
                                        | "repos"
                                        | "tool-output"
                                        | "log"
                                )
                            )
                    });
                for item in walker {
                    match item {
                        Ok(item) if item.file_type().is_file() => {
                            let path = item.path();
                            let ext = path.extension().and_then(|s| s.to_str()).unwrap_or("");
                            if ext == "jsonl"
                                || (matches!(format, Format::Opencode)
                                    && (ext == "json"
                                        || path.file_name().and_then(|s| s.to_str())
                                            == Some("opencode.db")))
                                || (matches!(format, Format::Antigravity)
                                    && path.file_name().and_then(|s| s.to_str())
                                        == Some("conversation_summaries.db"))
                                || (matches!(format, Format::Omnigent)
                                    && path.file_name().and_then(|s| s.to_str()) == Some("chat.db"))
                            {
                                // OpenCode auth/configuration and storage sidecars are not exported sessions.
                                if matches!(format, Format::Opencode)
                                    && ext == "json"
                                    && !is_export_candidate(path)
                                {
                                    continue;
                                }
                                paths.push(path.to_path_buf());
                            }
                        }
                        Ok(_) => {}
                        Err(_) => {
                            complete = false;
                            report.errors += 1;
                            report.root_errors.push(format!(
                                "{} {}: directory traversal failed",
                                format,
                                root.display()
                            ));
                        }
                    }
                }
            }
            if !complete {
                self.mark_unavailable(format, &root, None)?;
            }
            paths.sort();
            paths.dedup();
            report.files_seen += paths.len();
            let mut seen = BTreeSet::new();
            let mut changed = Vec::new();
            for path in paths {
                if matches!(
                    format,
                    Format::Opencode | Format::Antigravity | Format::Omnigent
                ) && matches!(
                    path.extension().and_then(|s| s.to_str()),
                    Some("db" | "sqlite" | "sqlite3")
                ) {
                    let result = match format {
                        Format::Opencode => self.scan_opencode(&path, &root, &mut report),
                        Format::Antigravity => self.scan_antigravity(&path, &root, &mut report),
                        Format::Omnigent => self.scan_omnigent(&path, &root, &mut report),
                        _ => unreachable!(),
                    };
                    match result {
                        Ok(ids) => seen.extend(ids),
                        Err(_) => {
                            // A failed inventory must never mark all of its sessions missing.
                            complete = false;
                            report.errors += 1;
                            report.root_errors.push(format!(
                                "{} {}: database inventory failed or schema unsupported",
                                format,
                                path.display()
                            ));
                            self.mark_unavailable(format, &root, Some(&path))?;
                        }
                    }
                    continue;
                }
                let id = entry_id(format, &path, "");
                seen.insert(id.clone());
                match fingerprint(&path) {
                    Ok((fingerprint, bytes)) => {
                        let previous: Option<(String, String)> = self
                            .db
                            .query_row(
                                "SELECT fingerprint,status FROM entries WHERE id=?1",
                                [&id],
                                |r| Ok((r.get(0)?, r.get(1)?)),
                            )
                            .optional()?;
                        if previous
                            .as_ref()
                            .is_some_and(|(old, status)| old == &fingerprint && status == "ok")
                        {
                            report.unchanged += 1;
                            self.link_root(format, &root, &id)?;
                        } else {
                            changed.push((path, id, fingerprint, bytes));
                        }
                    }
                    Err(_) => {
                        report.errors += 1;
                        self.store(
                            &failed_entry(
                                format,
                                &path,
                                id.clone(),
                                0,
                                "source metadata unavailable",
                            ),
                            &Transcript::default(),
                            "",
                            "",
                        )?;
                        self.link_root(format, &root, &id)?;
                    }
                }
            }
            // Bound retained transcript memory to a small multiple of worker count.
            for batch in changed.chunks(jobs.max(1).saturating_mul(2)) {
                let extracted: Vec<_> = pool.install(|| {
                    batch
                        .par_iter()
                        .map(|(path, id, fingerprint, bytes)| {
                            let parsed = extract_file(path, format, id.clone(), *bytes);
                            (path, id, fingerprint, bytes, parsed)
                        })
                        .collect()
                });
                for (path, id, fingerprint, bytes, parsed) in extracted {
                    report.scanned += 1;
                    match parsed {
                        Ok((entry, transcript)) => self.store(
                            &entry,
                            &transcript,
                            fingerprint,
                            &content_hash(&entry.title, &transcript.text),
                        )?,
                        Err(error) => {
                            report.errors += 1;
                            self.store(
                                &failed_entry(format, path, id.clone(), *bytes, &error.to_string()),
                                &Transcript::default(),
                                fingerprint,
                                "",
                            )?;
                        }
                    }
                    self.link_root(format, &root, id)?;
                }
            }
            if complete {
                let mut statement = self
                    .db
                    .prepare("SELECT id FROM root_entries WHERE format=?1 AND root=?2")?;
                let old = statement
                    .query_map(params![format.to_string(), root.to_string_lossy()], |r| {
                        r.get::<_, String>(0)
                    })?
                    .collect::<std::result::Result<Vec<_>, _>>()?;
                drop(statement);
                for id in old.into_iter().filter(|id| !seen.contains(id)) {
                    let changed = self.db.execute("UPDATE entries SET status='missing',error='source no longer present' WHERE id=?1 AND status!='missing'", [&id])?;
                    report.missing += changed;
                    self.db
                        .execute("DELETE FROM sessions_fts WHERE rowid=(SELECT row_id FROM entries WHERE id=?1)", [&id])?;
                    self.db
                        .execute("DELETE FROM embeddings WHERE id=?1", [&id])?;
                }
            }
        }
        Ok(report)
    }

    fn link_root(&self, format: Format, root: &Path, id: &str) -> Result<()> {
        self.db.execute(
            "INSERT OR IGNORE INTO root_entries(format,root,id) VALUES(?1,?2,?3)",
            params![format.to_string(), root.to_string_lossy(), id],
        )?;
        Ok(())
    }

    fn mark_unavailable(&self, format: Format, root: &Path, path: Option<&Path>) -> Result<()> {
        self.db.execute("UPDATE entries SET status='unavailable',error='source root or inventory unavailable; showing last indexed content' WHERE status IN ('ok','unavailable') AND id IN (SELECT id FROM root_entries WHERE format=?1 AND root=?2) AND (?3 IS NULL OR path=?3)",
            params![format.to_string(),root.to_string_lossy(),path.map(|p|p.to_string_lossy().into_owned())])?;
        Ok(())
    }

    fn store(
        &mut self,
        entry: &Entry,
        transcript: &Transcript,
        fingerprint: &str,
        hash: &str,
    ) -> Result<()> {
        let tx = &self.db;
        let keep = transcript.unchanged_prefix(tx, &entry.id)?;
        let last = transcript.activity_time(&entry.started_at);
        let row_id: i64 = tx.query_row("INSERT INTO entries(id,format,native_id,path,title,cwd,started_at,bytes,status,error,summary,search_text,fingerprint,content_hash,last_activity_at,parent_id,is_subagent)
            VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17)
            ON CONFLICT(id) DO UPDATE SET
            native_id=CASE WHEN excluded.native_id='' THEN entries.native_id ELSE excluded.native_id END,
            title=CASE WHEN excluded.status='error' THEN entries.title ELSE excluded.title END,
            cwd=CASE WHEN excluded.cwd='' THEN entries.cwd ELSE excluded.cwd END,
            started_at=CASE WHEN excluded.status='error' THEN entries.started_at ELSE excluded.started_at END,
            last_activity_at=excluded.last_activity_at,parent_id=excluded.parent_id,is_subagent=excluded.is_subagent,
            bytes=excluded.bytes,status=excluded.status,error=excluded.error,
            summary=excluded.summary,search_text=excluded.search_text,fingerprint=excluded.fingerprint,content_hash=excluded.content_hash
            RETURNING row_id",
            params![entry.id,entry.format.to_string(),entry.native_id,entry.path.to_string_lossy(),entry.title,entry.cwd,entry.started_at,entry.bytes as i64,entry.status,entry.error,entry.summary,transcript.text,fingerprint,hash,last,transcript.parent_id,transcript.is_subagent], |r| r.get(0))?;
        transcript.store_suffix(tx, row_id, keep)?;
        tx.execute(
            "DELETE FROM sessions_fts WHERE rowid=(SELECT row_id FROM entries WHERE id=?1)",
            [&entry.id],
        )?;
        if entry.status == "ok" {
            tx.execute(
                "INSERT INTO sessions_fts(rowid,id,title,search_text,project,native_id) SELECT row_id,id,title,search_text,cwd,native_id FROM entries WHERE id=?1",
                [&entry.id],
            )?;
        }
        tx.execute(
            "DELETE FROM embeddings WHERE id=?1 AND content_hash!=?2",
            params![entry.id, hash],
        )?;
        tx.execute(
            "DELETE FROM semantic_documents WHERE id=?1 AND (content_hash!=?2 OR cwd!=(SELECT cwd FROM entries WHERE id=?1))",
            params![entry.id, hash],
        )?;
        Ok(())
    }

    pub fn list(&self, format: Option<Format>, limit: usize) -> Result<Vec<Entry>> {
        self.list_filtered(format, limit, &Filter::default())
    }

    pub fn list_filtered(
        &self,
        format: Option<Format>,
        limit: usize,
        filter: &Filter,
    ) -> Result<Vec<Entry>> {
        let sql = format!(
            "SELECT {COLUMNS} FROM entries e WHERE {} ORDER BY e.last_activity_at DESC,e.id LIMIT ?5",
            Filter::SQL
        );
        let mut statement = self.db.prepare(&sql)?;
        let rows = statement.query_map(
            params![
                format.map(|f| f.to_string()),
                filter.since,
                filter.until,
                filter.project,
                bounded_limit(limit)
            ],
            row_entry,
        )?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    pub fn find(&self, query: &str, format: Option<Format>, limit: usize) -> Result<Vec<Entry>> {
        self.find_filtered(query, format, limit, false, &Filter::default())
    }

    pub fn find_titles(
        &self,
        query: &str,
        format: Option<Format>,
        limit: usize,
    ) -> Result<Vec<Entry>> {
        self.find_filtered(query, format, limit, true, &Filter::default())
    }

    pub fn find_filtered(
        &self,
        query: &str,
        format: Option<Format>,
        limit: usize,
        titles_only: bool,
        filter: &Filter,
    ) -> Result<Vec<Entry>> {
        let tokens: Vec<_> = query
            .split(|c: char| !c.is_alphanumeric())
            .filter(|s| !s.is_empty())
            .map(|s| format!("\"{}\"", s.replace('"', "\"\"")))
            .collect();
        if tokens.is_empty() {
            bail!("search query must contain a word or number");
        }
        let expression = if titles_only {
            format!("title : ({})", tokens.join(" AND "))
        } else {
            tokens.join(" AND ")
        };
        let sql = format!(
            "SELECT {COLUMNS},snippet(sessions_fts,2,'[',']',' … ',28) FROM sessions_fts JOIN entries e ON e.row_id=sessions_fts.rowid WHERE sessions_fts MATCH ?6 AND e.status IN ('ok','unavailable') AND {} ORDER BY bm25(sessions_fts,0.0,4.0,1.0),e.last_activity_at DESC,e.id LIMIT ?5",
            Filter::SQL
        );
        let mut statement = self.db.prepare(&sql)?;
        let rows = statement.query_map(
            params![
                format.map(|f| f.to_string()),
                filter.since,
                filter.until,
                filter.project,
                bounded_limit(limit),
                expression,
            ],
            |row| {
                let mut entry = row_entry(row)?;
                if !titles_only {
                    let snippet: String = row.get(14)?;
                    if !snippet.is_empty() {
                        entry.summary = snippet;
                    }
                }
                Ok(entry)
            },
        )?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    pub fn resolve(&self, id: &str) -> Result<Entry> {
        if id.is_empty() {
            bail!("session ID must not be empty");
        }
        let sql = format!(
            "SELECT {COLUMNS} FROM entries e WHERE e.id=?1 OR e.native_id=?1 ORDER BY e.id"
        );
        let mut statement = self.db.prepare(&sql)?;
        let exact = statement
            .query_map([id], row_entry)?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        if exact.len() == 1 {
            return Ok(exact.into_iter().next().unwrap());
        }
        if exact.len() > 1 {
            bail!(
                "ambiguous session ID: {} matches; use a catalog ID",
                exact.len()
            );
        }
        let sql = format!(
            "SELECT {COLUMNS} FROM entries e WHERE substr(e.id,1,length(?1))=?1 OR substr(e.native_id,1,length(?1))=?1 ORDER BY e.id LIMIT 2"
        );
        let mut statement = self.db.prepare(&sql)?;
        let entries = statement
            .query_map([id], row_entry)?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        match entries.len() {
            0 => bail!("session not found: {id}"),
            1 => Ok(entries.into_iter().next().unwrap()),
            _ => bail!("ambiguous session prefix: {id}; use a longer catalog ID"),
        }
    }

    #[cfg(feature = "semantic")]
    pub(crate) fn semantic_entries(&self, format: Option<Format>) -> Result<Vec<(Entry, String)>> {
        let sql = format!(
            "SELECT {COLUMNS},e.content_hash FROM entries e WHERE e.status='ok' AND (?1 IS NULL OR e.format=?1) ORDER BY e.id"
        );
        let mut statement = self.db.prepare(&sql)?;
        let rows = statement.query_map([format.map(|f| f.to_string())], |r| {
            Ok((row_entry(r)?, r.get("content_hash")?))
        })?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    fn scan_opencode(
        &mut self,
        path: &Path,
        root: &Path,
        report: &mut ScanReport,
    ) -> Result<Vec<String>> {
        fingerprint(path)?;
        let source = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        source.busy_timeout(std::time::Duration::from_secs(2))?;
        source.execute_batch("PRAGMA query_only=ON; BEGIN")?;
        let mut tables = Vec::new();
        for table in ["session_v2", "session"] {
            let columns = table_columns(&source, table)?;
            if columns.is_empty() {
                continue;
            }
            if !["id", "title", "directory", "time_created", "time_updated"]
                .iter()
                .all(|c| columns.contains(*c))
            {
                bail!("unsupported OpenCode session schema");
            }
            tables.push((table, Self::lineage_columns(&columns, "parent_session_id")));
        }
        if tables.is_empty() {
            bail!("unsupported OpenCode database schema");
        }
        let mut ids = Vec::new();
        for (table, lineage) in &tables {
            let legacy = *table == "session";
            let (messages, parts) = if legacy {
                ("message", "part")
            } else {
                ("session_message", "session_part")
            };
            let message_columns = table_columns(&source, messages)?;
            if !["id", "session_id", "data", "time_updated"]
                .iter()
                .all(|c| message_columns.contains(*c))
            {
                bail!("unsupported OpenCode message schema");
            }
            let part_columns = table_columns(&source, parts)?;
            if !part_columns.is_empty()
                && !["message_id", "session_id", "data", "time_updated"]
                    .iter()
                    .all(|c| part_columns.contains(*c))
            {
                bail!("unsupported OpenCode part schema");
            }
            let filter = if legacy && tables.len() == 2 {
                " WHERE NOT EXISTS(SELECT 1 FROM session_v2 v WHERE v.id=session.id)"
            } else {
                ""
            };
            let sql = format!(
                "SELECT id,COALESCE(title,''),directory,time_created,time_updated,{lineage}
                 FROM {table}{filter} ORDER BY id"
            );
            let mut statement = source.prepare(&sql)?;
            let sessions = statement
                .query_map([], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, i64>(3)?,
                        r.get::<_, i64>(4)?,
                        r.get::<_, Option<String>>(5)?,
                        r.get::<_, Option<bool>>(6)?,
                    ))
                })?
                .collect::<std::result::Result<Vec<_>, _>>()?;
            for (native_id, title, cwd, created, updated, parent_id, is_subagent) in sessions {
                let id = entry_id(Format::Opencode, path, &native_id);
                ids.push(id.clone());
                // Count/update aggregates catch body appends/edits even when session timestamps lag.
                let message_state: (i64,i64) = source.query_row(&format!("SELECT count(*),COALESCE(max(time_updated),0) FROM {messages} WHERE session_id=?1"), [&native_id], |r| Ok((r.get(0)?,r.get(1)?)))?;
                let part_state: (i64, i64) = if part_columns.is_empty() {
                    (0, 0)
                } else {
                    source.query_row(&format!("SELECT count(*),COALESCE(max(time_updated),0) FROM {parts} WHERE session_id=?1"), [&native_id], |r| Ok((r.get(0)?,r.get(1)?)))?
                };
                let state = format!(
                    "{table}|{title}|{cwd}|{created}|{updated}|{message_state:?}|{part_state:?}|{parent_id:?}|{is_subagent:?}"
                );
                let old: Option<(String, String)> = self
                    .db
                    .query_row(
                        "SELECT fingerprint,status FROM entries WHERE id=?1",
                        [&id],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .optional()?;
                if old.is_some_and(|(old, status)| old == state && status == "ok") {
                    report.unchanged += 1;
                    self.link_root(Format::Opencode, root, &id)?;
                    continue;
                }
                report.scanned += 1;
                let extraction = opencode_text(
                    &source,
                    messages,
                    parts,
                    &native_id,
                    legacy,
                    !part_columns.is_empty(),
                );
                match extraction {
                    Ok((mut transcript, bytes)) => {
                        let latest = updated.max(message_state.1).max(part_state.1);
                        transcript.observe(&iso_millis(latest));
                        transcript.is_subagent = is_subagent.unwrap_or(parent_id.is_some());
                        transcript.parent_id = parent_id;
                        let entry = Entry {
                            id: id.clone(),
                            format: Format::Opencode,
                            native_id,
                            path: path.to_path_buf(),
                            title,
                            cwd,
                            started_at: iso_millis(created),
                            last_activity_at: String::new(),
                            parent_id: None,
                            is_subagent: false,
                            bytes,
                            status: "ok".into(),
                            error: None,
                            summary: bounded(&transcript.text, 600),
                            semantic_match: None,
                        };
                        self.store(
                            &entry,
                            &transcript,
                            &state,
                            &content_hash(&entry.title, &transcript.text),
                        )?;
                    }
                    Err(_) => {
                        report.errors += 1;
                        let mut entry = failed_entry(
                            Format::Opencode,
                            path,
                            id.clone(),
                            0,
                            "invalid OpenCode conversation data",
                        );
                        entry.native_id = native_id;
                        entry.title = title;
                        entry.cwd = cwd;
                        entry.started_at = iso_millis(created);
                        self.store(&entry, &Transcript::default(), &state, "")?;
                    }
                }
                self.link_root(Format::Opencode, root, &id)?;
            }
        }
        Ok(ids)
    }

    // Older databases omit lineage, and Omnigent stores native IDs as blobs.
    fn lineage_columns(columns: &BTreeSet<String>, parent_column: &str) -> String {
        let parent = [parent_column, "parent_id"]
            .into_iter()
            .find(|name| columns.contains(*name))
            .unwrap_or("NULL");
        let flag = if columns.contains("is_subagent") {
            "is_subagent"
        } else {
            "NULL"
        };
        format!(
            "NULLIF(CASE typeof({parent}) WHEN 'blob' THEN lower(hex({parent})) ELSE {parent} END,''), {flag}"
        )
    }

    fn scan_antigravity(
        &mut self,
        path: &Path,
        root: &Path,
        report: &mut ScanReport,
    ) -> Result<Vec<String>> {
        fingerprint(path)?;
        let source = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        source.busy_timeout(std::time::Duration::from_secs(2))?;
        source.execute_batch("PRAGMA query_only=ON; BEGIN")?;
        let summary_cols = table_columns(&source, "conversation_summaries")?;
        if ![
            "conversation_id",
            "title",
            "preview",
            "step_count",
            "last_modified_time",
            "workspace_uris",
        ]
        .iter()
        .all(|c| summary_cols.contains(*c))
        {
            bail!("unsupported Antigravity conversation_summaries schema");
        }
        let fts_cols = table_columns(&source, "conversations_fts")?;
        let has_fts = ["conversation_id", "chunk_index", "user_body", "agent_body"]
            .iter()
            .all(|c| fts_cols.contains(*c));
        let mut fts_counts = HashMap::<String, i64>::new();
        if has_fts {
            let mut stmt = source.prepare(
                "SELECT conversation_id, count(*) FROM conversations_fts GROUP BY conversation_id",
            )?;
            for row in stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))? {
                let (cid, count) = row?;
                fts_counts.insert(cid, count);
            }
        }
        let start = [
            "start_time",
            "creation_time",
            "created_time",
            "created_at",
            "started_at",
        ]
        .into_iter()
        .find(|name| summary_cols.contains(*name))
        .unwrap_or("NULL");
        let lineage = Self::lineage_columns(&summary_cols, "parent_conversation_id");
        let mut stmt = source.prepare(&format!(
            "SELECT conversation_id, COALESCE(title,''), COALESCE(preview,''), step_count,
             COALESCE(CAST(last_modified_time AS TEXT),''), COALESCE(workspace_uris,''),
             COALESCE(CAST({start} AS TEXT),''), {lineage}
             FROM conversation_summaries ORDER BY conversation_id"
        ))?;
        let rows = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, i64>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, String>(5)?,
                    r.get::<_, String>(6)?,
                    r.get::<_, Option<String>>(7)?,
                    r.get::<_, Option<bool>>(8)?,
                ))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        let mut ids = Vec::with_capacity(rows.len());
        for (
            native_id,
            raw_title,
            preview,
            step_count,
            last_modified,
            workspace_uris,
            start,
            parent_id,
            is_subagent,
        ) in rows
        {
            if native_id.is_empty() {
                continue;
            }
            let id = entry_id(Format::Antigravity, path, &native_id);
            ids.push(id.clone());
            let fts_count = fts_counts.get(&native_id).copied().unwrap_or(0);
            let state = format!(
                "agy|{step_count}|{last_modified}|{raw_title}|{workspace_uris}|{fts_count}|{start}|{parent_id:?}|{is_subagent:?}|{}",
                blake3::hash(preview.as_bytes())
            );
            let old: Option<(String, String)> = self
                .db
                .query_row(
                    "SELECT fingerprint,status FROM entries WHERE id=?1",
                    [&id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            if old.is_some_and(|(old, status)| old == state && status == "ok") {
                report.unchanged += 1;
                self.link_root(Format::Antigravity, root, &id)?;
                continue;
            }
            report.scanned += 1;
            let mut transcript = Transcript::default();
            transcript.observe(&normalize_timestamp(&last_modified));
            transcript.parent_id = parent_id;
            transcript.is_subagent = is_subagent.unwrap_or(false);
            if has_fts && fts_count > 0 {
                let mut fts_stmt = source.prepare_cached(
                    "SELECT COALESCE(user_body,''), COALESCE(agent_body,'')
                     FROM conversations_fts WHERE conversation_id=?1 ORDER BY chunk_index",
                )?;
                let mut chunks = fts_stmt.query([&native_id])?;
                while let Some(chunk) = chunks.next()? {
                    for (index, role) in [(0, "user"), (1, "assistant")] {
                        let body = chunk.get_ref(index)?.as_str()?;
                        if !body.trim().is_empty() {
                            transcript.message(role, |text| append_text(text, body));
                        }
                    }
                }
            }
            if transcript.text.is_empty() && !preview.trim().is_empty() {
                transcript.message("unknown", |text| append_text(text, &preview));
            }
            let text = &transcript.text;
            let title = if !raw_title.trim().is_empty() {
                raw_title
            } else if !preview.trim().is_empty() {
                bounded(preview.trim(), 160)
            } else {
                bounded(
                    text.lines()
                        .find(|line| !line.trim().is_empty())
                        .unwrap_or(&native_id),
                    160,
                )
            };
            let cwd = antigravity_cwd(&workspace_uris);
            let started_at = normalize_timestamp(&start);
            let bytes = text.len() as u64;
            let entry = Entry {
                id: id.clone(),
                format: Format::Antigravity,
                native_id,
                path: path.to_path_buf(),
                title,
                cwd,
                started_at,
                last_activity_at: String::new(),
                parent_id: None,
                is_subagent: false,
                bytes,
                status: "ok".into(),
                error: None,
                summary: bounded(text, 600),
                semantic_match: None,
            };
            self.store(
                &entry,
                &transcript,
                &state,
                &content_hash(&entry.title, text),
            )?;
            self.link_root(Format::Antigravity, root, &id)?;
        }
        Ok(ids)
    }

    fn scan_omnigent(
        &mut self,
        path: &Path,
        root: &Path,
        report: &mut ScanReport,
    ) -> Result<Vec<String>> {
        fingerprint(path)?;
        let source = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        source.busy_timeout(std::time::Duration::from_secs(2))?;
        source.execute_batch("PRAGMA query_only=ON; BEGIN")?;
        let conv_cols = table_columns(&source, "conversations")?;
        if !["id", "created_at", "updated_at", "title"]
            .iter()
            .all(|c| conv_cols.contains(*c))
        {
            bail!("unsupported Omnigent conversations schema");
        }
        let item_cols = table_columns(&source, "conversation_items")?;
        if !["conversation_id", "position", "data", "search_text", "type"]
            .iter()
            .all(|c| item_cols.contains(*c))
        {
            bail!("unsupported Omnigent conversation_items schema");
        }
        // Count only visible messages, but include all item timestamps in activity.
        let has_created = item_cols.contains("created_at");
        let item_time = match (has_created, item_cols.contains("updated_at")) {
            (true, true) => "max(COALESCE(max(created_at),0), COALESCE(max(updated_at),0))",
            (true, false) => "COALESCE(max(created_at),0)",
            (false, true) => "COALESCE(max(updated_at),0)",
            (false, false) => "0",
        };
        let mut msg_states = HashMap::<Vec<u8>, (i64, i64, i64)>::new();
        {
            let mut stmt = source.prepare(&format!(
                "SELECT conversation_id, count(*) FILTER (WHERE type=1),
                 COALESCE(max(position) FILTER (WHERE type=1), 0), {item_time}
                 FROM conversation_items GROUP BY conversation_id"
            ))?;
            for row in stmt.query_map([], |r| {
                Ok((
                    r.get::<_, Vec<u8>>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, i64>(3)?,
                ))
            })? {
                let (cid, count, max_pos, last_item) = row?;
                msg_states.insert(cid, (count, max_pos, last_item));
            }
        }
        let mut workspaces = HashMap::<Vec<u8>, String>::new();
        let label_cols = table_columns(&source, "conversation_labels")?;
        if ["conversation_id", "key", "value"]
            .iter()
            .all(|c| label_cols.contains(*c))
        {
            let mut stmt = source.prepare(
                "SELECT conversation_id, value FROM conversation_labels
                 WHERE key='import.original_workspace'",
            )?;
            for row in stmt.query_map([], |r| {
                Ok((r.get::<_, Vec<u8>>(0)?, r.get::<_, String>(1)?))
            })? {
                let (cid, val) = row?;
                workspaces.insert(cid, val);
            }
        }
        let order = if has_created {
            "position, created_at"
        } else {
            "position"
        };
        let mut item_stmt = source.prepare(&format!(
            "SELECT data, COALESCE(search_text,'') FROM conversation_items
             WHERE conversation_id=?1 AND type=1 ORDER BY {order}"
        ))?;
        let lineage = Self::lineage_columns(&conv_cols, "parent_conversation_id");
        let mut stmt = source.prepare(&format!(
            "SELECT id, created_at, updated_at, COALESCE(title,''), {lineage}
             FROM conversations ORDER BY id"
        ))?;
        let rows = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, Vec<u8>>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, Option<String>>(4)?,
                    r.get::<_, Option<bool>>(5)?,
                ))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        let mut ids = Vec::with_capacity(rows.len());
        for (raw_id, created_at, updated_at, raw_title, parent_id, is_subagent) in rows {
            if raw_id.is_empty() {
                continue;
            }
            let native_id = hex_lower(&raw_id);
            let id = entry_id(Format::Omnigent, path, &native_id);
            ids.push(id.clone());
            let (msg_count, max_pos, last_item) = msg_states.remove(&raw_id).unwrap_or_default();
            let cwd = workspaces.remove(&raw_id).unwrap_or_default();
            let state = format!(
                "omnigent|{created_at}|{updated_at}|{raw_title}|{cwd}|{msg_count}|{max_pos}|{last_item}|{parent_id:?}|{is_subagent:?}"
            );
            let old: Option<(String, String)> = self
                .db
                .query_row(
                    "SELECT fingerprint,status FROM entries WHERE id=?1",
                    [&id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            if old.is_some_and(|(old, status)| old == state && status == "ok") {
                report.unchanged += 1;
                self.link_root(Format::Omnigent, root, &id)?;
                continue;
            }
            report.scanned += 1;
            let mut transcript = Transcript::default();
            transcript.observe(&iso_seconds(updated_at.max(last_item)));
            transcript.parent_id = parent_id;
            transcript.is_subagent = is_subagent.unwrap_or(false);
            if msg_count > 0 {
                let mut items = item_stmt.query([raw_id.as_slice()])?;
                while let Some(item) = items.next()? {
                    let data = item.get_ref(0)?.as_str()?;
                    let search_text = item.get_ref(1)?.as_str()?;
                    let value = serde_json::from_str::<Value>(data).ok();
                    let role = value
                        .as_ref()
                        .map(|v| string(v, "role"))
                        .unwrap_or("unknown");
                    transcript.message(role, |text| {
                        let before = text.len();
                        if let Some(value) = &value {
                            readable_content(text, &value["content"]);
                        }
                        if text.len() == before && !search_text.trim().is_empty() {
                            append_text(text, search_text);
                        }
                    });
                }
            }
            let text = &transcript.text;
            let title = if !raw_title.trim().is_empty() {
                raw_title
            } else {
                bounded(
                    text.lines()
                        .find(|line| !line.trim().is_empty())
                        .unwrap_or(&native_id),
                    160,
                )
            };
            let bytes = text.len() as u64;
            let entry = Entry {
                id: id.clone(),
                format: Format::Omnigent,
                native_id,
                path: path.to_path_buf(),
                title,
                cwd,
                started_at: iso_seconds(created_at),
                last_activity_at: String::new(),
                parent_id: None,
                is_subagent: false,
                bytes,
                status: "ok".into(),
                error: None,
                summary: bounded(text, 600),
                semantic_match: None,
            };
            self.store(
                &entry,
                &transcript,
                &state,
                &content_hash(&entry.title, text),
            )?;
            self.link_root(Format::Omnigent, root, &id)?;
        }
        Ok(ids)
    }
}

fn row_entry(row: &Row<'_>) -> rusqlite::Result<Entry> {
    let raw: String = row.get(1)?;
    let format = raw.parse().map_err(|_| rusqlite::Error::InvalidQuery)?;
    Ok(Entry {
        id: row.get(0)?,
        format,
        native_id: row.get(2)?,
        path: PathBuf::from(row.get::<_, String>(3)?),
        title: row.get(4)?,
        cwd: row.get(5)?,
        started_at: row.get(6)?,
        last_activity_at: row.get::<_, Option<String>>(11)?.unwrap_or_default(),
        parent_id: row.get(12)?,
        is_subagent: row.get(13)?,
        bytes: row.get::<_, i64>(7)?.max(0) as u64,
        status: row.get(8)?,
        error: row.get(9)?,
        summary: row.get(10)?,
        semantic_match: None,
    })
}

pub fn default_roots() -> Vec<(Format, PathBuf)> {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    let env_home = |name: &str, fallback: PathBuf| {
        std::env::var_os(name)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or(fallback)
    };
    let claude = env_home("CLAUDE_CONFIG_DIR", home.join(".claude"));
    let codex = env_home("CODEX_HOME", home.join(".codex"));
    let opencode = env_home("XDG_DATA_HOME", home.join(".local/share")).join("opencode");
    let antigravity = env_home("ANTIGRAVITY_HOME", home.join(".gemini/antigravity"));
    let omnigent = env_home("OMNIGENT_HOME", home.join(".omnigent"));
    let mut roots = vec![
        (Format::Claude, claude.join("projects")),
        (Format::Codex, codex.join("sessions")),
        (Format::Codex, codex.join("archived_sessions")),
        (Format::Pi, home.join(".pi/agent/sessions")),
        (Format::Omp, home.join(".omp/agent/sessions")),
        (Format::Omp, home.join(".omp/sessions")),
        (Format::Opencode, opencode),
        (
            Format::Antigravity,
            antigravity.join("conversation_summaries.db"),
        ),
        (
            Format::Antigravity,
            home.join(".gemini/antigravity-cli/conversation_summaries.db"),
        ),
        (Format::Omnigent, omnigent.join("chat.db")),
    ];
    if let Some(configured) = std::env::var_os("PI_CODING_AGENT_DIR").filter(|v| !v.is_empty()) {
        let sessions = PathBuf::from(configured).join("sessions");
        roots.push((family_root_format(&sessions), sessions));
    }
    if let Ok(profiles) = fs::read_dir(home.join(".omp/profiles")) {
        for profile in profiles.flatten() {
            if profile.file_type().is_ok_and(|kind| kind.is_dir()) {
                roots.push((Format::Omp, profile.path().join("agent/sessions")));
                roots.push((Format::Omp, profile.path().join("sessions")));
            }
        }
    }
    roots.retain(|(_, p)| p.exists());
    roots.sort_by(|a, b| {
        a.0.to_string()
            .cmp(&b.0.to_string())
            .then_with(|| a.1.cmp(&b.1))
    });
    roots.dedup();
    roots
}

fn family_root_format(path: &Path) -> Format {
    for candidate in WalkDir::new(path)
        .max_depth(3)
        .into_iter()
        .filter_map(std::result::Result::ok)
    {
        if candidate.file_type().is_file()
            && candidate.path().extension().and_then(|e| e.to_str()) == Some("jsonl")
            && let Ok(file) = File::open(candidate.path())
            && let Some(Ok(line)) = BufReader::new(file.take(16 * 1024)).lines().next()
            && let Ok(value) = serde_json::from_str::<Value>(&line)
        {
            if string(&value, "type") == "title" {
                return Format::Omp;
            }
            if string(&value, "type") == "session" {
                return Format::Pi;
            }
        }
    }
    if path.components().any(|part| part.as_os_str() == ".omp") {
        Format::Omp
    } else {
        Format::Pi
    }
}

fn absolute(path: &Path) -> PathBuf {
    let path = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(path)
    };
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                normalized.pop();
            }
            other => normalized.push(other.as_os_str()),
        }
    }
    normalized
}
fn bounded_limit(limit: usize) -> i64 {
    limit.min(i64::MAX as usize) as i64
}
fn bounded(text: &str, limit: usize) -> String {
    text.chars().take(limit).collect()
}
fn content_hash(title: &str, text: &str) -> String {
    let mut hash = blake3::Hasher::new();
    hash.update(title.as_bytes());
    hash.update(&[0]);
    hash.update(text.as_bytes());
    hash.finalize().to_hex().to_string()
}
fn entry_id(format: Format, path: &Path, native_id: &str) -> String {
    let mut hash = blake3::Hasher::new();
    hash.update(format.to_string().as_bytes());
    hash.update(&[0]);
    hash.update(path.as_os_str().as_encoded_bytes());
    hash.update(&[0]);
    hash.update(native_id.as_bytes());
    hash.finalize().to_hex().to_string()
}
fn fingerprint(path: &Path) -> Result<(String, u64)> {
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.is_file() || metadata.file_type().is_symlink() {
        bail!("source is not a regular file");
    }
    let modified = metadata.modified()?.duration_since(UNIX_EPOCH)?.as_nanos();
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Ok((
            format!(
                "{}:{modified}:{}:{}:{}:{}",
                metadata.len(),
                metadata.dev(),
                metadata.ino(),
                metadata.ctime(),
                metadata.ctime_nsec()
            ),
            metadata.len(),
        ))
    }
    #[cfg(not(unix))]
    Ok((format!("{}:{modified}", metadata.len()), metadata.len()))
}
fn failed_entry(format: Format, path: &Path, id: String, bytes: u64, error: &str) -> Entry {
    Entry {
        id,
        format,
        native_id: String::new(),
        path: path.to_path_buf(),
        title: path
            .file_stem()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned(),
        cwd: String::new(),
        started_at: String::new(),
        last_activity_at: String::new(),
        parent_id: None,
        is_subagent: false,
        bytes,
        status: "error".into(),
        error: Some(error.into()),
        summary: String::new(),
        semantic_match: None,
    }
}
fn string<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key).and_then(Value::as_str).unwrap_or("")
}
fn append_text(output: &mut String, text: &str) {
    if !text.is_empty() {
        if !output.is_empty() {
            output.push('\n');
        }
        output.push_str(text);
    }
}
// Deliberately shallow: never descend into tools, reasoning, provider state, or credentials.
fn readable_content(output: &mut String, value: &Value) {
    if let Some(text) = value.as_str() {
        append_text(output, text);
    } else if let Some(items) = value.as_array() {
        for item in items {
            if matches!(string(item, "type"), "text" | "input_text" | "output_text") {
                append_text(output, string(item, "text"));
            }
        }
    }
}

fn extract_file(
    path: &Path,
    format: Format,
    id: String,
    bytes: u64,
) -> Result<(Entry, Transcript)> {
    if matches!(format, Format::Opencode) {
        return extract_export(path, id, bytes);
    }
    let mut entry = failed_entry(format, path, id, bytes, "");
    entry.status = "ok".into();
    entry.error = None;
    entry.title.clear();
    let mut transcript = Transcript::default();
    let mut recognized = false;
    let mut title_slot = false;
    let mut canonical_messages = false;
    let mut claude_agent = None;
    let reader = BufReader::new(File::open(path).context("source cannot be opened")?);
    for (number, line) in reader.lines().enumerate() {
        let line = line.map_err(|_| anyhow!("source cannot be read at line {}", number + 1))?;
        if line.trim().is_empty() {
            continue;
        }
        let v: Value = serde_json::from_str(&line)
            .map_err(|_| anyhow!("invalid JSON record at line {}", number + 1))?;
        if !v.is_object() {
            bail!("non-object JSON record at line {}", number + 1);
        }
        let kind = string(&v, "type");
        observe_timestamp(&mut transcript, &v["timestamp"]);
        match format {
            Format::Omp | Format::Pi => match kind {
                "title" | "session_info" | "title_change" => {
                    if kind == "title" || !title_slot {
                        let title = string(&v, "title");
                        let title = if title.is_empty() {
                            string(&v, "name")
                        } else {
                            title
                        };
                        if !title.trim().is_empty() {
                            entry.title = title.trim().into();
                            title_slot |= kind == "title";
                        }
                    }
                }
                "session" => {
                    recognized = true;
                    entry.native_id = string(&v, "id").into();
                    entry.cwd = string(&v, "cwd").into();
                    entry.started_at = string(&v, "timestamp").into();
                    // On message records parentId links entries within the same session.
                    transcript.parent_id = [
                        "parentSessionId",
                        "parentSessionID",
                        "parent_session_id",
                        "parentId",
                        "parentSession",
                    ]
                    .iter()
                    .map(|key| string(&v, key))
                    .find(|value| !value.is_empty())
                    .map(|value| parent_session_id(value).into());
                    transcript.is_subagent =
                        transcript.parent_id.is_some() || v["isSubagent"] == true;
                    if entry.title.is_empty() {
                        entry.title = string(&v, "title").into();
                    }
                }
                "message" => {
                    let message = &v["message"];
                    observe_timestamp(&mut transcript, &message["timestamp"]);
                    let role = string(message, "role");
                    if matches!(role, "user" | "assistant") {
                        transcript
                            .message(role, |text| readable_content(text, &message["content"]));
                    }
                }
                _ => {}
            },
            Format::Codex => {
                let payload = &v["payload"];
                observe_timestamp(&mut transcript, &payload["timestamp"]);
                if kind == "session_meta" {
                    recognized = true;
                    entry.native_id = string(payload, "id").into();
                    entry.cwd = string(payload, "cwd").into();
                    entry.started_at = string(payload, "timestamp").into();
                    if entry.started_at.is_empty() {
                        entry.started_at = string(&v, "timestamp").into();
                    }
                    let source = &payload["source"];
                    let agent = &source["subagent"];
                    transcript.is_subagent =
                        source == "subagent" || agent.is_object() || agent.is_string();
                    let parent = string(&agent["thread_spawn"], "parent_thread_id");
                    if !parent.is_empty() {
                        transcript.parent_id = Some(parent.into());
                    }
                }
                if kind == "event_msg" && string(payload, "type") == "thread_name_updated" {
                    let name = string(payload, "name");
                    let name = if name.is_empty() {
                        string(payload, "thread_name")
                    } else {
                        name
                    };
                    if !name.trim().is_empty() {
                        entry.title = name.trim().into();
                    }
                }
                // Legacy rollouts have direct message records rather than response_item wrappers.
                let message = match kind {
                    "response_item" if string(payload, "type") == "message" => payload,
                    "message" => &v,
                    "event_msg" if !canonical_messages => {
                        let role = match string(payload, "type") {
                            "user_message" => "user",
                            "agent_message" => "assistant",
                            _ => continue,
                        };
                        transcript
                            .message(role, |text| append_text(text, string(payload, "message")));
                        continue;
                    }
                    _ => continue,
                };
                let role = string(message, "role");
                if matches!(role, "user" | "assistant") {
                    recognized |= kind == "message";
                    if !canonical_messages {
                        // Discard both the mirrored text and its role boundaries.
                        transcript.clear_messages();
                        canonical_messages = true;
                    }
                    transcript.message(role, |text| readable_content(text, &message["content"]));
                }
            }
            Format::Claude => {
                let session_id = string(&v, "sessionId");
                if !session_id.is_empty() {
                    recognized = true;
                    if entry.native_id != session_id {
                        session_id.clone_into(&mut entry.native_id);
                    }
                }
                let agent = string(&v, "agentId");
                if claude_agent.is_none() && !agent.is_empty() {
                    claude_agent = Some(agent.to_owned());
                }
                let parent = string(&v, "parentSessionId");
                if transcript.parent_id.is_none() && !parent.is_empty() {
                    transcript.parent_id = Some(parent.into());
                }
                transcript.is_subagent |= v["isSidechain"] == true;
                if !string(&v, "cwd").is_empty() {
                    entry.cwd = string(&v, "cwd").into();
                }
                if entry.started_at.is_empty() {
                    entry.started_at = string(&v, "timestamp").into();
                }
                if kind == "custom-title" && !string(&v, "customTitle").is_empty() {
                    entry.title = string(&v, "customTitle").into();
                }
                if matches!(kind, "user" | "assistant") {
                    let message = &v["message"];
                    observe_timestamp(&mut transcript, &message["timestamp"]);
                    let role = string(message, "role");
                    if matches!(role, "user" | "assistant") {
                        transcript
                            .message(role, |text| readable_content(text, &message["content"]));
                    }
                }
            }
            Format::Opencode | Format::Antigravity | Format::Omnigent => unreachable!(),
        }
    }
    if !recognized {
        bail!("no supported native session header or identity");
    }
    if entry.native_id.is_empty() {
        bail!("native session ID is missing");
    }
    if format == Format::Claude {
        transcript.is_subagent |= claude_agent.is_some()
            || transcript.parent_id.is_some()
            || path.parent().is_some_and(|dir| dir.ends_with("subagents"));
        // Claude agent files normally carry the parent sessionId on every record.
        if transcript.is_subagent
            && transcript
                .parent_id
                .as_ref()
                .is_none_or(|p| p == &entry.native_id)
        {
            let stem = path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or(&entry.id);
            let agent = claude_agent
                .as_deref()
                .unwrap_or_else(|| stem.strip_prefix("agent-").unwrap_or(stem));
            let child = format!("{}/agent-{agent}", entry.native_id);
            transcript.parent_id = Some(std::mem::replace(&mut entry.native_id, child));
        }
    }
    if entry.title.is_empty() {
        entry.title = bounded(
            transcript
                .text
                .lines()
                .find(|line| !line.trim().is_empty())
                .unwrap_or("Untitled session"),
            200,
        );
    }
    entry.summary = bounded(&transcript.text, 600);
    Ok((entry, transcript))
}

fn observe_timestamp(transcript: &mut Transcript, timestamp: &Value) {
    if let Some(stamp) = timestamp.as_str() {
        transcript.observe(stamp);
    } else if let Some(millis) = timestamp.as_i64() {
        transcript.observe(&iso_millis(millis));
    }
}

fn parent_session_id(value: &str) -> &str {
    // Pi's parentSession can be a path to <timestamp>_<id>.jsonl.
    let Some(name) = Path::new(value).file_name().and_then(|s| s.to_str()) else {
        return value;
    };
    let Some(stem) = name.strip_suffix(".jsonl") else {
        return name;
    };
    match stem.split_once('_') {
        Some((stamp, id)) if stamp.ends_with('Z') && !id.is_empty() => id,
        _ => stem,
    }
}

fn is_export_candidate(path: &Path) -> bool {
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
    if matches!(
        name,
        "auth.json"
            | "account.json"
            | "opencode.json"
            | "opencode.jsonc"
            | "package.json"
            | "config.json"
    ) {
        return false;
    }
    // Native storage JSON records are not public exported bundles.
    !path.components().any(|p| {
        matches!(
            p.as_os_str().to_str(),
            Some("storage" | "snapshot" | "node_modules" | "shell" | "repos" | "tool-output")
        )
    })
}

fn extract_export(path: &Path, id: String, bytes: u64) -> Result<(Entry, Transcript)> {
    let v: Value = serde_json::from_reader(BufReader::new(File::open(path)?))
        .map_err(|_| anyhow!("invalid OpenCode exported JSON"))?;
    let info = v
        .get("info")
        .or_else(|| v.get("session"))
        .ok_or_else(|| anyhow!("not an OpenCode exported session bundle"))?;
    let native_id = string(info, "id");
    if !native_id.starts_with("ses_") {
        bail!("invalid OpenCode exported session identity");
    }
    let messages = v
        .get("messages")
        .and_then(Value::as_array)
        .ok_or_else(|| anyhow!("OpenCode export has no messages array"))?;
    let mut transcript = Transcript::default();
    let parent = string(info, "parentID");
    if !parent.is_empty() {
        transcript.parent_id = Some(parent.into());
        transcript.is_subagent = true;
    }
    observe_timestamp(&mut transcript, &info["time"]["created"]);
    observe_timestamp(&mut transcript, &info["time"]["updated"]);
    for message in messages {
        let info = message.get("info").unwrap_or(message);
        for key in ["created", "completed", "updated"] {
            observe_timestamp(&mut transcript, &info["time"][key]);
        }
        let role = info
            .get("role")
            .or_else(|| info.get("type"))
            .and_then(Value::as_str)
            .unwrap_or("");
        if !matches!(role, "user" | "assistant") {
            continue;
        }
        transcript.message(role, |text| {
            if let Some(parts) = message.get("parts") {
                readable_content(text, parts);
            } else {
                readable_content(text, &info["content"]);
                append_text(text, string(info, "text"));
            }
        });
    }
    let created = info
        .pointer("/time/created")
        .and_then(Value::as_i64)
        .map(iso_millis)
        .unwrap_or_default();
    let title = if string(info, "title").is_empty() {
        bounded(&transcript.text, 200)
    } else {
        string(info, "title").into()
    };
    let entry = Entry {
        id,
        format: Format::Opencode,
        native_id: native_id.into(),
        path: path.to_path_buf(),
        title,
        cwd: string(info, "directory").into(),
        started_at: created,
        last_activity_at: String::new(),
        parent_id: None,
        is_subagent: false,
        bytes,
        status: "ok".into(),
        error: None,
        summary: bounded(&transcript.text, 600),
        semantic_match: None,
    };
    Ok((entry, transcript))
}

fn table_columns(source: &Connection, table: &str) -> Result<BTreeSet<String>> {
    let mut statement = source.prepare(&format!("PRAGMA table_info({table})"))?;
    let rows = statement.query_map([], |r| r.get::<_, String>(1))?;
    Ok(rows.collect::<std::result::Result<_, _>>()?)
}
fn iso_millis(value: i64) -> String {
    chrono::DateTime::from_timestamp_millis(value)
        .map(|t| t.to_rfc3339())
        .unwrap_or_default()
}
fn iso_seconds(value: i64) -> String {
    chrono::DateTime::from_timestamp(value, 0)
        .map(|t| t.to_rfc3339())
        .unwrap_or_default()
}
fn hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0x0f) as usize] as char);
    }
    out
}
fn normalize_timestamp(value: &str) -> String {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if let Some((date, time)) = trimmed.split_once(' ')
        && date.len() == 10
        && date.as_bytes().get(4) == Some(&b'-')
    {
        return format!("{date}T{time}");
    }
    trimmed.to_owned()
}
fn antigravity_cwd(workspace_uris: &str) -> String {
    let Ok(Value::Array(items)) = serde_json::from_str::<Value>(workspace_uris) else {
        return String::new();
    };
    let Some(first) = items.iter().find_map(Value::as_str) else {
        return String::new();
    };
    let path = first.strip_prefix("file://").unwrap_or(first);
    path.replace("%20", " ")
}

fn opencode_text(
    source: &Connection,
    messages: &str,
    parts: &str,
    id: &str,
    legacy: bool,
    has_parts: bool,
) -> Result<(Transcript, u64)> {
    let role_expr = if legacy {
        "json_extract(data,'$.role')"
    } else {
        "type"
    };
    let order = if legacy { "time_created,id" } else { "seq,id" };
    let mut statement = source.prepare(&format!(
        "SELECT id,{role_expr},data FROM {messages} WHERE session_id=?1 ORDER BY {order}"
    ))?;
    let mut part_statement = if has_parts {
        let part_order = if legacy { "time_created,id" } else { "ordinal" };
        let part_type = if legacy {
            "json_extract(data,'$.type')"
        } else {
            "type"
        };
        Some(source.prepare(&format!(
            "SELECT data,{part_type} FROM {parts} WHERE session_id=?1 AND message_id=?2 ORDER BY {part_order}"
        ))?)
    } else {
        None
    };
    let mut rows = statement.query([id])?;
    let mut transcript = Transcript::default();
    let mut bytes = 0u64;
    while let Some(row) = rows.next()? {
        let Some(role @ ("user" | "assistant")) = row.get_ref(1)?.as_str_or_null()? else {
            continue;
        };
        let raw = row.get_ref(2)?.as_str()?;
        bytes += raw.len() as u64;
        let value: Value = serde_json::from_str(raw)?;
        transcript.message(role, |text| -> Result<()> {
            append_text(text, string(&value, "text"));
            readable_content(text, &value["content"]);
            if let Some(statement) = &mut part_statement {
                let message_id = row.get_ref(0)?.as_str()?;
                let mut parts = statement.query(params![id, message_id])?;
                while let Some(part) = parts.next()? {
                    let raw = part.get_ref(0)?.as_str()?;
                    bytes += raw.len() as u64;
                    if part.get_ref(1)?.as_str_or_null()? == Some("text") {
                        let value: Value = serde_json::from_str(raw)?;
                        append_text(text, string(&value, "text"));
                    }
                }
            }
            Ok(())
        })?;
    }
    Ok((transcript, bytes))
}
