use std::path::Path;

use anyhow::{Context, Result};
use meme::SearchResult;
use rusqlite::{Connection, OpenFlags};

pub(super) struct Hit {
    pub(super) filepath: String,
    pub(super) body: String,
    pub(super) chunk_pos: Option<usize>,
}

impl From<SearchResult> for Hit {
    fn from(result: SearchResult) -> Self {
        Self {
            filepath: result.filepath,
            body: result.body,
            chunk_pos: result.chunk_pos,
        }
    }
}

// Use the pinned Meme index's BM25 field weights. Full-query matches within
// the candidate set come first. The caller still validates each hit against
// the current canonical section and its original source location.
const SEARCH_SQL: &str = "WITH candidates AS (
    SELECT rowid, bm25(documents_fts, 1.5, 4.0, 1.0) AS score
    FROM documents_fts
    WHERE documents_fts MATCH ?1 AND (?4 IS NULL OR rowid IN (
        SELECT id FROM documents WHERE active = 1 AND collection = 'library'
        AND path IN (SELECT value FROM json_each(?4))
    ))
    ORDER BY score, rowid
    LIMIT ?3
)
SELECT 'meme://' || d.collection || '/' || d.path, content.doc
FROM candidates c
JOIN documents d ON d.id = c.rowid
JOIN content ON content.hash = d.hash
WHERE d.active = 1
ORDER BY c.rowid IN (SELECT rowid FROM documents_fts WHERE documents_fts MATCH ?2) DESC,
    c.score, c.rowid";

/// A None result keeps the regular Meme search for explicit lookup syntax.
pub(super) fn search(db: &Path, query: &str, limit: usize) -> Result<Option<Vec<Hit>>> {
    let Some(required) = meme::build_fts5_query(query) else {
        return Ok(None);
    };
    let Some(alternatives) = alternatives(query, &required) else {
        return Ok(None);
    };
    Ok(Some(run(db, &required, &alternatives, limit, None)?))
}

pub(super) fn search_scoped(
    db: &Path,
    query: &str,
    limit: usize,
    paths: &[String],
) -> Result<Vec<Hit>> {
    let Some(required) = meme::build_fts5_query(query) else {
        return Ok(Vec::new());
    };
    let alternatives = alternatives(query, &required);
    let paths = serde_json::to_string(paths)?;
    run(
        db,
        &required,
        alternatives.as_deref().unwrap_or(&required),
        limit,
        Some(&paths),
    )
}

fn alternatives(query: &str, required: &str) -> Option<String> {
    let short_query = query.split_whitespace().take(4).count() <= 3;
    if query.contains('"')
        || query
            .split_whitespace()
            .any(|term| explicit_term(term, short_query))
        || !required.contains(" AND ")
    {
        return None;
    }

    let terms: Vec<_> = required
        .split(" AND ")
        .filter(|term| !common_word(term))
        .collect();
    (!terms.is_empty()).then(|| terms.join(" OR "))
}

fn run(
    db: &Path,
    required: &str,
    alternatives: &str,
    limit: usize,
    scope: Option<&str>,
) -> Result<Vec<Hit>> {
    let db = Connection::open_with_flags(db, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .context("Open the keyword index")?;
    let mut statement = db.prepare(SEARCH_SQL)?;
    let rows = statement.query_map(
        (alternatives, required, i64::try_from(limit)?, scope),
        |row| {
            Ok(Hit {
                filepath: row.get(0)?,
                body: row.get(1)?,
                chunk_pos: None,
            })
        },
    )?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

fn explicit_term(term: &str, short_query: bool) -> bool {
    let term = term.trim_matches([',', ';', '!', '?', '(', ')', '[', ']', '.']);
    if (term.starts_with('-') && term.len() > 1)
        || term.contains('\\')
        || term.contains("::")
        || term.starts_with('/') && term.len() > 1
        || term.rsplit_once('.').is_some_and(|(stem, suffix)| {
            !stem.is_empty()
                && (2..=8).contains(&suffix.len())
                && suffix.bytes().all(|byte| byte.is_ascii_alphabetic())
        })
        || short_query && term.contains('/') && term.len() > 1
    {
        return true;
    }
    let numeric = |part: &str| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit());
    if term.strip_prefix('#').is_some_and(numeric) {
        return true;
    }
    if term.split_once('-').is_some_and(|(prefix, suffix)| {
        numeric(suffix)
            && (matches!(prefix, "ADR" | "DEC" | "GH" | "ISSUE" | "PR")
                || short_query
                    && prefix.len() >= 2
                    && prefix.bytes().all(|byte| byte.is_ascii_uppercase()))
    }) {
        return true;
    }
    term.len() >= 7
        && term.bytes().any(|byte| byte.is_ascii_digit())
        && term.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn common_word(part: &str) -> bool {
    let word = part
        .strip_prefix('"')
        .and_then(|part| part.strip_suffix("\"*"));
    matches!(
        word,
        Some(
            "a" | "an"
                | "and"
                | "are"
                | "can"
                | "could"
                | "do"
                | "does"
                | "for"
                | "how"
                | "in"
                | "is"
                | "it"
                | "of"
                | "on"
                | "or"
                | "the"
                | "to"
                | "was"
                | "were"
                | "what"
                | "where"
                | "why"
                | "with"
                | "would"
        )
    )
}

#[cfg(test)]
mod tests {
    use std::fs;

    use anyhow::Result;
    use tempfile::tempdir;

    use crate::{
        library::Library,
        search::{self, SearchMode},
    };

    #[test]
    fn ordinary_questions_allow_partial_matches_and_prefer_full_matches() -> Result<()> {
        let directory = tempdir()?;
        let mut library = Library::init(&directory.path().join("library"))?;
        for (name, body) in [
            ("full.md", "# Controls\n\nThe pointer target is wider."),
            ("partial.md", "# Pointer\n\nThis pointer is red."),
            ("absent.md", "# Garden\n\nTomato seedling."),
        ] {
            let path = directory.path().join(name);
            fs::write(&path, body)?;
            library.import_file(&path, false)?;
        }
        search::index(&library, None)?;

        let query = |query| search::search(&library, SearchMode::Keyword, query, None, 10);
        let hits = query("pointer target")?.results;
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].source, "full.md");
        assert_eq!(hits[0].heading.as_deref(), Some("Controls"));
        assert_eq!(hits[1].source, "partial.md");
        assert_eq!(
            query("what is the pointer target")?.results[0].source,
            "full.md"
        );
        assert_eq!(query("\"pointer target\"")?.results.len(), 1);
        let hits = query("pointer -wider")?.results;
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].source, "partial.md");
        assert!(query("ptr/target pointer")?.results.is_empty());
        assert!(query("app.toml pointer")?.results.is_empty());
        assert!(query("DEC-0054 pointer")?.results.is_empty());
        assert!(query("#123 pointer")?.results.is_empty());
        assert!(query("123abcde pointer")?.results.is_empty());
        assert!(query("where is the orchard")?.results.is_empty());
        Ok(())
    }
}
