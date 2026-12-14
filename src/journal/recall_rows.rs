//! Scoped views over canonical rows. A search never needs to trust a cached
//! project mapping or copy unredacted input from a checkout.
use super::{Event, Header, Journal, decode, has_table};
use crate::recall::ProjectSummary;
use anyhow::{Result, ensure};
use rusqlite::{OptionalExtension, params};

impl Journal {
    pub(crate) fn recall_catalog(&self, project: Option<&str>) -> Result<Vec<ProjectSummary>> {
        let mut stmt = self.db.prepare(
            "WITH activity AS (
                SELECT project_id,
                    coalesce(json_extract(header,'$.occurred_at_ms'),json_extract(header,'$.observed_at_ms')) AS time,
                    json_extract(header,'$.source') AS source
                FROM events WHERE (?1 IS NULL OR project_id=?1)
            )
            SELECT project_id,count(*),min(time),max(time),sum(source IN ('claude_transcript','codex_transcript'))
            FROM activity GROUP BY project_id")?;
        let rows = stmt.query_map([project], |row| {
            Ok(ProjectSummary {
                id: row.get(0)?,
                title: row.get(0)?,
                events: row.get::<_, u32>(1)? as usize,
                earliest_event_ms: row.get(2)?,
                latest_event_ms: row.get(3)?,
                imported_events: row.get::<_, u32>(4)? as usize,
                ..Default::default()
            })
        })?;
        let mut catalog = rows.collect::<rusqlite::Result<Vec<_>>>()?;
        if has_table(&self.db, "cached_project_labels")? {
            let mut label = self
                .db
                .prepare("SELECT title FROM cached_project_labels WHERE project=?1")?;
            for p in &mut catalog {
                if let Some(title) = label.query_row([&p.id], |r| r.get(0)).optional()? {
                    p.title = title;
                }
            }
        }
        Ok(catalog)
    }

    pub(crate) fn visit_recall(
        &self,
        project: Option<&str>,
        mut visit: impl FnMut(Event, &str) -> Result<()>,
    ) -> Result<()> {
        let mut stmt = self.db.prepare(
            "SELECT e.seq,e.event_id,e.project_id,e.header,e.evidence_hash,b.body
             FROM events e LEFT JOIN evidence b ON e.project_id=b.project_id AND e.evidence_hash=b.hash
             WHERE (?1 IS NULL OR e.project_id=?1) ORDER BY e.seq")?;
        let mut rows = stmt.query([project])?;
        while let Some(row) = rows.next()? {
            let event = decode(row)?;
            ensure!(
                event.header.workspace_id == self.workspace_id,
                "Journal workspace mismatch"
            );
            visit(event, row.get_ref(4)?.as_str()?)?;
        }
        Ok(())
    }

    /// Neighbours are observations, not causal relationships. Never bridge two
    /// unrelated sessions just because they happen to have the same timestamp.
    pub(crate) fn neighbours(&self, header: &Header) -> Result<Vec<Header>> {
        let time = header.occurred_at_ms.unwrap_or(header.observed_at_ms);
        let mut stmt = self.db.prepare(
            "WITH same AS (
                SELECT header,event_id,
                  coalesce(json_extract(header,'$.occurred_at_ms'),json_extract(header,'$.observed_at_ms')) AS t
                FROM events WHERE project_id=?1 AND event_id<>?2
                  AND json_extract(header,'$.device_id')=?3 AND json_extract(header,'$.session_id')=?4
                  AND json_extract(header,'$.source')=?5
             )
             SELECT header FROM same ORDER BY
               (json_extract(header,'$.turn_id') IS ?6) DESC, abs(t-?7),event_id LIMIT 8")?;
        let source = serde_json::to_value(header.source)?;
        let mut rows = stmt.query(params![
            header.project_id,
            header.event_id,
            header.device_id,
            header.session_id,
            source.as_str(),
            header.turn_id,
            time
        ])?;
        let mut result = Vec::new();
        while let Some(row) = rows.next()? {
            let other: Header = serde_json::from_str(row.get_ref(0)?.as_str()?)?;
            other.validate()?;
            ensure!(
                other.workspace_id == self.workspace_id && other.project_id == header.project_id,
                "Unexpected event scope"
            );
            result.push(other);
        }
        result.sort_by_key(|h| {
            (
                h.occurred_at_ms.unwrap_or(h.observed_at_ms),
                h.source_sequence,
            )
        });
        Ok(result)
    }

    /// Keep a continuation on the same prefix of the scoped history. The cursor
    /// carries an occurrence ID rather than exposing the workspace-wide counter.
    pub(crate) fn timeline_headers(
        &self,
        project: Option<&str>,
        anchor: Option<&str>,
        oldest: bool,
        mut visit: impl FnMut(Header) -> Result<()>,
    ) -> Result<Option<String>> {
        // A nullable OR predicate disables the project_timeline index. Pick
        // only fixed SQL fragments here; all caller values stay bound.
        let scope = if project.is_some() {
            "project_id=?1"
        } else {
            "?1 IS NULL"
        };
        let bound = if anchor.is_some() {
            "event_id=?2"
        } else {
            "?2 IS NULL"
        };
        let last = self
            .db
            .query_row(
                &format!(
                    "SELECT seq,event_id FROM events WHERE {scope} AND {bound}
                          ORDER BY seq DESC LIMIT 1"
                ),
                params![project, anchor],
                |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)),
            )
            .optional()?;
        let Some((seq, id)) = last else {
            ensure!(anchor.is_none(), crate::recall::TimelineChanged);
            return Ok(None);
        };
        // Do not join the (potentially multi-MiB) evidence on a date scan.
        // Common case: observation and insertion order agree. Fill the
        // bounded candidate set early, even when a literal query needs bodies.
        let direction = if oldest { "ASC" } else { "DESC" };
        let mut stmt = self.db.prepare(&format!(
            "SELECT event_id,project_id,header FROM events
             WHERE {scope} AND seq<=?2 ORDER BY seq {direction}"
        ))?;
        let mut rows = stmt.query(params![project, seq])?;
        while let Some(row) = rows.next()? {
            let header: Header = serde_json::from_str(row.get_ref(2)?.as_str()?)?;
            ensure!(
                header.event_id == row.get_ref(0)?.as_str()?
                    && header.project_id == row.get_ref(1)?.as_str()?
                    && header.workspace_id == self.workspace_id,
                "Unexpected event scope"
            );
            visit(header)?;
        }
        Ok(Some(id))
    }

    pub(crate) fn cached_project_title(&self, project: &str) -> Result<Option<String>> {
        if !has_table(&self.db, "cached_project_labels")? {
            return Ok(None);
        }
        Ok(self
            .db
            .query_row(
                "SELECT title FROM cached_project_labels WHERE project=?1",
                [project],
                |r| r.get(0),
            )
            .optional()?)
    }
}
