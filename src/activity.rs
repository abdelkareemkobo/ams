//! Session activity and model-free, role-aware access to indexed text.
use crate::{catalog::Catalog, model::Format};
use anyhow::{Context, Result, bail};
use chrono::{DateTime, Local, NaiveDate, SecondsFormat, TimeDelta, TimeZone, Utc};
use rusqlite::{Connection, MAIN_DB, OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Default)]
pub(crate) struct Transcript {
    pub text: String,
    latest: Option<DateTime<Utc>>,
    pub parent_id: Option<String>,
    pub is_subagent: bool,
    spans: Vec<Span>,
}

struct Span {
    role: &'static str,
    start: usize,
    end: usize,
}

fn utc_string(time: DateTime<Utc>) -> String {
    // Fixed precision and UTC make the SQLite text index chronological.
    time.to_rfc3339_opts(SecondsFormat::Nanos, true)
}

fn timestamp(s: &str) -> Option<String> {
    DateTime::parse_from_rfc3339(s)
        .ok()
        .map(|t| utc_string(t.to_utc()))
}

impl Transcript {
    pub fn observe(&mut self, time: &str) {
        if let Ok(time) = DateTime::parse_from_rfc3339(time) {
            self.latest = self.latest.max(Some(time.to_utc()));
        }
    }

    pub fn activity_time(&self, start: &str) -> String {
        let start = DateTime::parse_from_rfc3339(start).ok().map(|t| t.to_utc());
        self.latest.max(start).map(utc_string).unwrap_or_default()
    }

    pub fn clear_messages(&mut self) {
        self.text.clear();
        self.spans.clear();
    }

    pub fn message<T>(&mut self, role: &str, append: impl FnOnce(&mut String) -> T) -> T {
        let before = self.text.len();
        let value = append(&mut self.text);
        if self.text.len() > before {
            // append_text inserts one separator between nonempty segments.
            self.spans.push(Span {
                role: match role {
                    "user" => "user",
                    "assistant" => "assistant",
                    _ => "unknown",
                },
                start: before + usize::from(before != 0),
                end: self.text.len(),
            });
        }
        value
    }

    // Preserve sequence numbers on append. Compare before replacing search_text;
    // equal offsets alone would miss a same-length edit or a role correction.
    pub fn unchanged_prefix(&self, db: &Connection, id: &str) -> Result<usize> {
        if self.spans.is_empty() {
            return Ok(0);
        }
        let mut old = db.prepare_cached("SELECT row_id,search_text FROM entries WHERE id=?1")?;
        let mut rows = old.query([id])?;
        let Some(row) = rows.next()? else {
            return Ok(0);
        };
        let text = row.get_ref(1)?.as_str()?;
        let mut stmt = db.prepare_cached(
            "SELECT role,start_byte,end_byte FROM messages WHERE entry=?1 ORDER BY ordinal",
        )?;
        let mut spans = stmt.query([row.get::<_, i64>(0)?])?;
        for (i, span) in self.spans.iter().enumerate() {
            let Some(old) = spans.next()? else {
                return Ok(i);
            };
            if old.get_ref(0)?.as_str()? != span.role
                || old.get::<_, i64>(1)? != span.start as i64
                || old.get::<_, i64>(2)? != span.end as i64
                || text.get(span.start..span.end) != Some(&self.text[span.start..span.end])
            {
                return Ok(i);
            }
        }
        Ok(self.spans.len())
    }

    pub fn store_suffix(&self, db: &Connection, entry: i64, keep: usize) -> Result<()> {
        db.execute(
            "DELETE FROM messages WHERE entry=?1 AND ordinal>=?2",
            params![entry, keep as i64],
        )?;
        let mut insert = db.prepare_cached(
            "INSERT INTO messages(entry,ordinal,role,start_byte,end_byte) VALUES(?1,?2,?3,?4,?5)",
        )?;
        for (i, span) in self.spans.iter().enumerate().skip(keep) {
            insert.execute(params![
                entry,
                i as i64,
                span.role,
                span.start as i64,
                span.end as i64
            ])?;
        }
        Ok(())
    }
}

#[derive(Default, Debug, Serialize, Deserialize)]
pub struct Filter {
    pub(crate) since: Option<String>,
    pub(crate) until: Option<String>,
    pub(crate) project: Option<String>,
}

fn bound(value: &str, now: DateTime<Local>) -> Result<String> {
    if let Some(time) = timestamp(value) {
        return Ok(time);
    }
    let date = match value {
        "today" => now.date_naive(),
        "yesterday" => now.date_naive().pred_opt().context("date out of range")?,
        _ if value.contains('-') => NaiveDate::parse_from_str(value, "%Y-%m-%d")
            .context("expected YYYY-MM-DD or RFC3339 timestamp")?,
        _ => {
            let (n, scale) = [('m',60),('h',3600),('d',86400),('w',604800)].into_iter()
                .find_map(|(unit,scale)| value.strip_suffix(unit)?.parse::<u64>().ok().map(|n|(n,scale)))
                .context("expected a duration (24h, 7d), today, yesterday, YYYY-MM-DD or RFC3339 timestamp")?;
            let time = n
                .checked_mul(scale)
                .and_then(|s| i64::try_from(s).ok())
                .and_then(TimeDelta::try_seconds)
                .and_then(|d| now.checked_sub_signed(d))
                .context("duration out of range")?;
            return Ok(utc_string(time.to_utc()));
        }
    };
    let midnight = Local
        .from_local_datetime(&date.and_hms_opt(0, 0, 0).unwrap())
        .earliest()
        .context("local midnight does not exist; use an explicit timestamp")?;
    Ok(utc_string(midnight.to_utc()))
}

impl Filter {
    // Many agents run from a shared workspace. For a bare name also match the
    // title as an FTS phrase, never arbitrary mentions deep in the transcript.
    pub(crate) const SQL: &str = r#"(?1 IS NULL OR e.format=?1)
        AND (?2 IS NULL OR e.last_activity_at>=?2)
        AND (?3 IS NULL OR (e.last_activity_at<>'' AND e.last_activity_at<?3))
        AND (?4 IS NULL
            OR (substr(?4,1,1)='/' AND substr(e.cwd||'/',1,length(?4)+1)=?4||'/')
            OR (substr(?4,1,1)<>'/' AND instr('/'||e.cwd||'/', '/'||?4||'/')>0)
            OR (instr(?4,'/')=0 AND e.row_id IN (
                SELECT rowid FROM sessions_fts WHERE title MATCH ('"'||replace(?4,'"','""')||'"')
            )))"#;
    pub fn new(since: Option<&str>, until: Option<&str>, project: Option<&str>) -> Result<Self> {
        let now = Local::now();
        let since = since.map(|s| bound(s, now)).transpose()?;
        let until = until.map(|s| bound(s, now)).transpose()?;
        if let (Some(lo), Some(hi)) = (&since, &until)
            && lo >= hi
        {
            bail!("--since must be earlier than --until");
        }
        let project = project.map(|s| s.trim_end_matches('/').to_owned());
        if project.as_deref() == Some("") {
            bail!("project cannot be empty");
        }
        Ok(Self {
            since,
            until,
            project,
        })
    }
}

#[derive(Serialize)]
pub struct Activity {
    pub cursor: i64,
    pub projects: BTreeMap<String, Vec<SessionActivity>>,
}

#[derive(Serialize)]
pub struct SessionActivity {
    pub id: String,
    pub format: String,
    pub native_id: String,
    pub title: String,
    pub last_activity_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<String>,
    pub is_subagent: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resumed: Option<bool>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub mirrors: Vec<String>,
}

#[derive(Serialize)]
pub struct Message {
    pub seq: i64,
    pub id: String,
    pub ordinal: usize,
    pub role: String,
    pub text: String,
}

#[derive(Serialize)]
pub struct Changes {
    pub next_cursor: i64,
    pub has_more: bool,
    pub messages: Vec<Message>,
}

const MESSAGE_COLUMNS: &str = "m.seq,e.id,m.ordinal,m.role,m.entry,m.start_byte,m.end_byte";

impl Catalog {
    /// One snapshot: changes committed after the activity view cannot slip behind its cursor.
    pub fn activity(&self, filter: &Filter, format: Option<Format>) -> Result<Activity> {
        let tx = self.db.unchecked_transaction()?;
        let mut activity = Activity {
            cursor: self.cursor()?,
            projects: BTreeMap::new(),
        };
        {
            // A preview-only store can be newer than a store containing the transcript.
            // Use the fullest copy for show, and the newest timestamp for the group.
            let mut stmt = tx.prepare(&format!(
                "WITH candidates AS (
                    SELECT e.id,e.cwd,e.format,e.native_id,e.title,e.parent_id,e.is_subagent,e.started_at,
                        max(e.last_activity_at) OVER mirrors AS active,
                        group_concat(e.id) OVER mirrors AS copies,
                        row_number() OVER (mirrors ORDER BY e.bytes DESC,e.last_activity_at DESC,e.id) AS choice
                    FROM entries e WHERE e.status='ok' AND {}
                    WINDOW mirrors AS (PARTITION BY e.format,e.native_id)
                ) SELECT id,cwd,format,native_id,title,parent_id,is_subagent,started_at,active,copies
                FROM candidates WHERE choice=1 ORDER BY active DESC,id", Filter::SQL))?;
            let mut rows = stmt.query(params![
                format.map(|f| f.to_string()),
                filter.since,
                filter.until,
                filter.project
            ])?;
            while let Some(row) = rows.next()? {
                let id: String = row.get(0)?;
                let mirrors = row
                    .get_ref(9)?
                    .as_str()?
                    .split(',')
                    .filter(|other| *other != id)
                    .map(str::to_owned)
                    .collect();
                let start = timestamp(row.get_ref(7)?.as_str()?);
                let resumed = start.zip(filter.since.as_ref()).map(|(s, lo)| s < *lo);
                activity
                    .projects
                    .entry(row.get(1)?)
                    .or_default()
                    .push(SessionActivity {
                        id,
                        format: row.get(2)?,
                        native_id: row.get(3)?,
                        title: row.get(4)?,
                        parent_id: row.get(5)?,
                        is_subagent: row.get(6)?,
                        last_activity_at: row.get(8)?,
                        resumed,
                        mirrors,
                    });
            }
        }
        tx.commit()?;
        Ok(activity)
    }

    // Read only the requested UTF-8 bytes, not a copy of the session per message.
    fn read_message(&self, row: &Row<'_>) -> Result<Message> {
        let blob = self
            .db
            .blob_open(MAIN_DB, c"entries", c"search_text", row.get(4)?, true)?;
        let start = row.get::<_, u32>(5)? as usize;
        let end = row.get::<_, u32>(6)? as usize;
        if start > end || end > blob.len() {
            bail!("invalid message bounds in catalog");
        }
        let mut bytes = vec![0; end - start];
        blob.read_at_exact(&mut bytes, start)?;
        Ok(Message {
            seq: row.get(0)?,
            id: row.get(1)?,
            ordinal: row.get::<_, u32>(2)? as usize,
            role: row.get(3)?,
            text: String::from_utf8(bytes)?,
        })
    }

    pub fn messages(&self, id: &str, role: Option<&str>, last: usize) -> Result<Vec<Message>> {
        let mut stmt = self.db.prepare(&format!(
            "SELECT {MESSAGE_COLUMNS} FROM messages m JOIN entries e ON e.row_id=m.entry
            WHERE e.id=?1 AND (?2 IS NULL OR m.role=?2) ORDER BY m.ordinal DESC LIMIT ?3"
        ))?;
        let mut rows = stmt.query(params![id, role, i64::try_from(last)?])?;
        let mut result = Vec::new();
        while let Some(row) = rows.next()? {
            result.push(self.read_message(row)?);
        }
        result.reverse();
        Ok(result)
    }

    pub fn cursor(&self) -> Result<i64> {
        Ok(self
            .db
            .query_row(
                "SELECT seq FROM sqlite_sequence WHERE name='messages'",
                [],
                |r| r.get(0),
            )
            .optional()?
            .unwrap_or(0))
    }

    pub fn changes(&self, after: i64, limit: usize) -> Result<Changes> {
        if after < 0 || after > self.cursor()? {
            bail!("cursor outside this catalog's range");
        }
        if limit == 0 {
            bail!("--limit must be positive");
        }
        let mut stmt = self.db.prepare(&format!(
            "SELECT {MESSAGE_COLUMNS} FROM messages m JOIN entries e ON e.row_id=m.entry
            WHERE m.seq>?1 AND e.status IN ('ok','unavailable') ORDER BY m.seq LIMIT ?2"
        ))?;
        let mut rows = stmt.query(params![after, i64::try_from(limit)?.saturating_add(1)])?;
        let mut page = Changes {
            next_cursor: after,
            has_more: false,
            messages: Vec::new(),
        };
        while let Some(row) = rows.next()? {
            if page.messages.len() == limit {
                page.has_more = true;
                break;
            }
            let message = self.read_message(row)?;
            page.next_cursor = message.seq;
            page.messages.push(message);
        }
        Ok(page)
    }
}
