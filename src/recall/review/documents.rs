//! Compare the normalized sections retained at two published boundaries.
//! This is not a Git diff: it says nothing about unpublished files or edits.
use std::collections::BTreeMap;

use anyhow::{Result, ensure};
use rusqlite::{OptionalExtension, params};

use super::{Draft, Frames, Issue, Library, Row, Window, clip, digest};

struct File {
    title: String,
    version: String,
}

type Files = BTreeMap<(String, String), File>;

fn files(library: &Library, w: Window<'_>) -> Result<Files> {
    let mut statement = library.db.prepare(
        "SELECT p.project_id,d.id,d.title,d.current_version
           FROM project_documents p JOIN documents d ON d.id=p.document_id
          WHERE (?1 IS NULL OR p.project_id=?1) AND d.current_version IS NOT NULL",
    )?;
    let mut query = statement.query([w.project])?;
    let mut result = Files::new();
    while let Some(row) = query.next()? {
        ensure!(result.len() < 100_000, Issue::Limit);
        let id = (row.get(0)?, row.get(1)?);
        result.insert(
            id,
            File {
                title: clip(row.get_ref(2)?.as_str()?, 200),
                version: row.get(3)?,
            },
        );
    }
    Ok(result)
}

struct Section {
    key: String,
    text: String,
    hash: String,
}

fn sections(lib: &Library, version: &str, budget: &mut usize) -> Result<Vec<Section>> {
    let mut stmt = lib
        .db
        .prepare("SELECT id,text FROM sections WHERE version_id=?1 ORDER BY position,id")?;
    let mut rows = stmt.query([version])?;
    let mut list = Vec::new();
    while let Some(row) = rows.next()? {
        let text = row.get_ref(1)?.as_str()?;
        *budget = budget.checked_sub(text.len() + 128).ok_or(Issue::Limit)?;
        list.push(Section {
            key: format!("section:{}", row.get_ref(0)?.as_str()?),
            text: text.to_owned(),
            hash: digest(text.as_bytes()),
        });
    }
    Ok(list)
}

fn available(lib: &Library, doc: &str, version: &str, section: &Section) -> Result<bool> {
    let mut stmt = lib.db.prepare_cached(
        "SELECT s.text FROM sections s JOIN versions v ON v.id=s.version_id
         WHERE s.id=?1 AND v.id=?2 AND v.document_id=?3",
    )?;
    let found = stmt
        .query_row(
            params![section.key.trim_start_matches("section:"), version, doc],
            |r| Ok(digest(r.get_ref(0)?.as_bytes()?) == section.hash),
        )
        .optional()?;
    Ok(found == Some(true))
}

fn excerpt(old: &str, new: &str) -> String {
    let mut a = old.lines();
    let mut b = new.lines();
    loop {
        match (a.next(), b.next()) {
            (None, None) => {
                return "The selected text is unchanged. The retained file version differs.".into();
            }
            (prev, now) if prev != now => {
                return format!(
                    "Before: {} · After: {}",
                    clip(prev.unwrap_or("(none)"), 220),
                    clip(now.unwrap_or("(none)"), 220)
                );
            }
            _ => (),
        }
    }
}

pub(super) fn add(
    draft: &mut Draft,
    w: Window<'_>,
    current: &Library,
    f: &Frames<'_>,
) -> Result<()> {
    let (Some(a), Some(b), Some(at)) = (f.start, f.end, f.end_at) else {
        return Ok(());
    };
    let before = files(a, w)?;
    let end = files(b, w)?;
    let authorized = files(current, w)?;
    draft.totals.compared_publications = true;
    let mut bytes = 64 * 1024 * 1024;
    for (id, new) in &end {
        let Some(old) = before.get(id) else {
            continue;
        };
        if !authorized.contains_key(id) {
            continue;
        }
        draft.totals.documents_compared += 1;
        if old.version == new.version {
            continue;
        }
        let earlier = sections(a, &old.version, &mut bytes)?;
        let later = sections(b, &new.version, &mut bytes)?;
        let first = earlier
            .iter()
            .zip(&later)
            .position(|(one, two)| one.hash != two.hash)
            .unwrap_or_else(|| earlier.len().min(later.len()));
        // When an entire section was added or removed, keep a neighbouring
        // anchor on the shorter side and label this as a version comparison.
        let (Some(left), Some(right)) = (
            earlier.get(first).or_else(|| earlier.last()),
            later.get(first).or_else(|| later.last()),
        ) else {
            draft.totals.document_gaps += 1;
            continue;
        };
        if !available(current, &id.1, &old.version, left)?
            || !available(current, &id.1, &new.version, right)?
        {
            draft.totals.document_gaps += 1;
            continue;
        }
        let text = if earlier.get(first).is_some() && later.get(first).is_some() {
            excerpt(&left.text, &right.text)
        } else {
            format!(
                "File version changed. Retained sections: {} → {}. Open both sources to compare.",
                earlier.len(),
                later.len()
            )
        };
        let row = Row {
            project_id: id.0.clone(),
            key: right.key.clone(),
            kind: "document".into(),
            title: new.title.clone(),
            text,
            at_ms: at,
            source: "library_publication".into(),
            previous_key: Some(left.key.clone()),
            ..Default::default()
        };
        draft.totals.documents_changed += 1;
        draft.push(
            row,
            &digest(&serde_json::to_vec(&(
                &old.version,
                &new.version,
                &left.hash,
                &right.hash,
            ))?),
        )?;
    }
    Ok(())
}
