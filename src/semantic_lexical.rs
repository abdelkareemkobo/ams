//! Chunk-level lexical evidence for local Model2Vec search.
//!
//! Inspired by Semble's identifier expansion and contextual BM25. Keep Unicode
//! words and numeric tokens: chat histories are not exclusively source code.
use anyhow::Result;
use rusqlite::{Connection, OptionalExtension};
use unicode_normalization::{UnicodeNormalization, char::is_combining_mark};

pub(super) const POLICY: &str = "unicode-identifiers-porter-v2";

fn parts(raw: &str, mut emit: impl FnMut(&str)) {
    for segment in raw.split('_').filter(|part| !part.is_empty()) {
        let bytes = segment.as_bytes();
        let mut start = 0;
        for index in 1..bytes.len() {
            let previous = bytes[index - 1];
            let current = bytes[index];
            let next_lower = bytes.get(index + 1).is_some_and(u8::is_ascii_lowercase);
            if previous.is_ascii_digit() != current.is_ascii_digit()
                || previous.is_ascii_lowercase() && current.is_ascii_uppercase()
                || previous.is_ascii_uppercase() && current.is_ascii_uppercase() && next_lower
            {
                emit(&segment[start..index]);
                start = index;
            }
        }
        emit(&segment[start..]);
    }
}

fn visit(text: &str, mut emit: impl FnMut(&str)) {
    for raw in text.split(|character: char| {
        !character.is_alphanumeric() && character != '_' && !is_combining_mark(character)
    }) {
        if !raw.chars().any(char::is_alphanumeric) {
            continue;
        }
        emit(raw);
        if raw.is_ascii() {
            let mut count = 0;
            parts(raw, |_| count += 1);
            if count > 1 {
                parts(raw, &mut emit);
            }
        }
    }
}

fn fold(output: &mut String, token: &str) {
    if token.is_ascii() {
        output.extend(
            token
                .chars()
                .map(|character| character.to_ascii_lowercase()),
        );
        return;
    }
    // Match unicode61's Latin accent folding without stripping Arabic vowels or
    // throwing away non-ASCII words. Canonical decomposition also handles NFD input.
    let mut latin = false;
    for character in token.nfd() {
        if is_combining_mark(character) {
            if latin {
                continue;
            }
        } else {
            latin = character.is_ascii_alphabetic();
        }
        output.extend(character.to_lowercase());
    }
}

pub(super) fn sparse(text: &str) -> String {
    let mut output = String::with_capacity(text.len());
    visit(text, |token| {
        if !output.is_empty() {
            output.push(' ');
        }
        fold(&mut output, token);
    });
    output
}

pub(super) fn project(cwd: &str) -> String {
    let mut parts = std::path::Path::new(cwd).components().rev().take(2);
    let last = parts.next();
    let previous = parts.next();
    let mut output = String::new();
    for part in [previous, last].into_iter().flatten() {
        if let std::path::Component::Normal(value) = part {
            if !output.is_empty() {
                output.push(' ');
            }
            output.push_str(&value.to_string_lossy());
        }
    }
    output
}

fn stopword(token: &str) -> bool {
    matches!(
        token,
        "a" | "an"
            | "and"
            | "are"
            | "as"
            | "at"
            | "be"
            | "been"
            | "being"
            | "by"
            | "can"
            | "could"
            | "did"
            | "do"
            | "does"
            | "for"
            | "from"
            | "had"
            | "has"
            | "have"
            | "how"
            | "i"
            | "if"
            | "in"
            | "into"
            | "is"
            | "it"
            | "its"
            | "me"
            | "my"
            | "of"
            | "on"
            | "or"
            | "our"
            | "s"
            | "should"
            | "t"
            | "than"
            | "that"
            | "the"
            | "their"
            | "them"
            | "then"
            | "there"
            | "these"
            | "they"
            | "this"
            | "those"
            | "to"
            | "was"
            | "we"
            | "were"
            | "what"
            | "when"
            | "where"
            | "which"
            | "who"
            | "why"
            | "will"
            | "with"
            | "would"
            | "you"
            | "your"
    )
}

pub(super) struct Query {
    pub expression: String,
    terms: Vec<(String, f64)>,
    total_weight: f64,
}

impl Query {
    pub fn new(db: &Connection, query: &str) -> Result<Self> {
        let mut terms = Vec::<(String, f64)>::new();
        visit(query, |raw| {
            let mut token = String::with_capacity(raw.len());
            fold(&mut token, raw);
            if !stopword(&token) && !terms.iter().any(|(existing, _)| existing == &token) {
                terms.push((token, 0.0));
            }
        });
        let count: f64 =
            db.query_row("SELECT count(*) FROM semantic_chunks", [], |row| row.get(0))?;
        let mut lookup = db.prepare_cached(
            "SELECT count(*) FROM semantic_chunks_fts WHERE semantic_chunks_fts MATCH ?1",
        )?;
        let mut expression = String::new();
        let mut total_weight = 0.0;
        for (token, weight) in &mut terms {
            let quoted = format!("\"{token}\"");
            let frequency: f64 = lookup
                .query_row([quoted.as_str()], |row| row.get::<_, i64>(0))
                .optional()?
                .unwrap_or(0) as f64;
            *weight = (1.0 + (count - frequency + 0.5) / (frequency + 0.5)).ln();
            total_weight += *weight;
            if !expression.is_empty() {
                expression.push_str(" OR ");
            }
            expression.push('"');
            expression.push_str(token);
            expression.push('"');
        }
        Ok(Self {
            expression,
            terms,
            total_weight,
        })
    }

    fn found<'a>(&self, texts: impl IntoIterator<Item = &'a str>) -> Vec<bool> {
        let mut found = vec![false; self.terms.len()];
        let mut token = String::new();
        for text in texts {
            visit(text, |raw| {
                token.clear();
                fold(&mut token, raw);
                for (index, (term, _)) in self.terms.iter().enumerate() {
                    if term == &token {
                        found[index] = true;
                    }
                }
            });
        }
        found
    }

    pub fn coverage<'a>(&self, texts: impl IntoIterator<Item = &'a str>) -> f64 {
        if self.total_weight == 0.0 {
            return 0.0;
        }
        self.found(texts)
            .into_iter()
            .zip(&self.terms)
            .filter_map(|(found, (_, weight))| found.then_some(weight))
            .sum::<f64>()
            / self.total_weight
    }

    pub fn matched<'a>(&self, texts: impl IntoIterator<Item = &'a str>) -> Vec<String> {
        self.found(texts)
            .into_iter()
            .zip(&self.terms)
            .filter(|(found, _)| *found)
            .map(|(_, (term, _))| term.clone())
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn index(body: &str) -> Connection {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch("CREATE TABLE semantic_chunks(id INTEGER);
            INSERT INTO semantic_chunks VALUES(1);
            CREATE VIRTUAL TABLE semantic_chunks_fts USING fts5(body,tokenize=\"unicode61 tokenchars '_'\");
            CREATE VIRTUAL TABLE semantic_chunks_vocab USING fts5vocab(semantic_chunks_fts,'row');").unwrap();
        db.execute(
            "INSERT INTO semantic_chunks_fts(body) VALUES(?1)",
            [sparse(body)],
        )
        .unwrap();
        db
    }

    #[test]
    fn identifiers_expand_without_losing_arabic_numbers_or_negation() {
        let body = "YodasAudioSource getHTTPResponse snake_case 1920 العربية without rendering";
        let db = index(body);
        for query in [
            "audio source",
            "http response",
            "snake case",
            "1920 العربية",
            "without rendering",
        ] {
            let query = Query::new(&db, query).unwrap();
            let matches: i64 = db
                .query_row(
                    "SELECT count(*) FROM semantic_chunks_fts WHERE semantic_chunks_fts MATCH ?1",
                    [&query.expression],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(matches, 1);
            assert_eq!(query.coverage([body]), 1.0);
        }
        let unrelated = Query::new(&db, "audio missingidentifier").unwrap();
        assert!(unrelated.coverage([body]) > 0.0 && unrelated.coverage([body]) < 1.0);
    }

    #[test]
    fn composed_and_decomposed_accents_match_the_same_passage() {
        let body = "ré\u{301}sumé";
        let db = index(body);
        let query = Query::new(&db, "resume").unwrap();
        assert_eq!(query.coverage([body]), 1.0);
        assert_eq!(query.matched([body]), vec!["resume"]);
        let matches: i64 = db
            .query_row(
                "SELECT count(*) FROM semantic_chunks_fts WHERE semantic_chunks_fts MATCH ?1",
                [&query.expression],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(matches, 1);
    }
}
