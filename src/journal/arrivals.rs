//! Device-local evidence availability. Sender-provided timestamps describe
//! observations, not when this journal first held an event.
use anyhow::{Result, ensure};
use rusqlite::{Connection, params};

use super::{Event, Journal, decode, ensure_workspace, has_table, validate_id};

// Keep the event and wire formats readable by already installed hooks. Old
// arrivals without this metadata are unknown; never backfill from a header.
pub(super) const SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS event_arrivals(
        seq INTEGER PRIMARY KEY NOT NULL REFERENCES events(seq) ON DELETE CASCADE CHECK(seq>0),
        received_at_ms INTEGER NOT NULL CHECK(received_at_ms>=0)
    );
";

pub(super) fn save(db: &Connection, seq: i64, received_at_ms: i64) -> Result<()> {
    db.prepare_cached("INSERT INTO event_arrivals(seq,received_at_ms) VALUES(?1,?2)")?
        .execute(params![seq, received_at_ms])?;
    Ok(())
}

impl Journal {
    /// Visit retained events with source time in [since_ms, until_ms), in
    /// insertion order. Arrival is this journal's wall clock sampled in the
    /// initial insertion transaction. A cache or import's arrival is local
    /// to that receiving journal, not its source.
    #[cfg(test)]
    pub(crate) fn visit_review_events(
        &self,
        project: Option<&str>,
        since_ms: i64,
        until_ms: i64,
        mut visit: impl FnMut(Event, Option<i64>) -> Result<()>,
    ) -> Result<()> {
        self.visit_review_window(
            project,
            since_ms,
            until_ms,
            until_ms,
            None,
            |event, seen, _| visit(event, seen),
        )
    }

    pub(crate) fn visit_review_window(
        &self,
        project: Option<&str>,
        since_ms: i64,
        until_ms: i64,
        retry_before_ms: i64,
        known_before_ms: Option<i64>,
        mut visit: impl FnMut(Event, Option<i64>, bool) -> Result<()>,
    ) -> Result<()> {
        ensure!(
            0 <= since_ms && since_ms < until_ms,
            "Use nonnegative Unix milliseconds and an exclusive end after the start"
        );
        ensure_workspace(&self.db, &self.workspace_id)?;
        if let Some(id) = project {
            validate_id(id)?;
        }
        let arrivals = if has_table(&self.db, "event_arrivals")? {
            "event_arrivals"
        } else {
            "(SELECT NULL AS seq, NULL AS received_at_ms WHERE 0)"
        };
        let scope = if project.is_some() {
            "e.project_id=?1"
        } else {
            "?1 IS NULL"
        };
        let occurrence = "coalesce(json_extract(e.header,'$.occurred_at_ms'),
                                   json_extract(e.header,'$.observed_at_ms'))";
        // A clock step cannot put a later insert before an already crossed
        // cutoff. Compute both fences on the receiver's sequence, before
        // filtering by project/source time. Only the selected rows are read
        // as evidence; no other project's timestamps leave this query.
        let mut stmt = self.db.prepare(&format!(
            "WITH fences AS (
                 SELECT min(seq) FILTER (WHERE received_at_ms >= ?3) AS period_end,
                        min(seq) FILTER (WHERE received_at_ms >= ?5) AS excluded
                 FROM {arrivals}
             )
             SELECT e.seq,e.event_id,e.project_id,e.header,e.evidence_hash,b.body,a.received_at_ms,
                    coalesce(e.seq>=f.period_end AND a.received_at_ms<?3,0)
             FROM events e LEFT JOIN evidence b ON e.project_id=b.project_id AND e.evidence_hash=b.hash
             LEFT JOIN {arrivals} a ON a.seq=e.seq CROSS JOIN fences f
             WHERE {scope} AND (f.excluded IS NULL OR e.seq<f.excluded) AND {occurrence}>=?2 AND
                ({occurrence}<?3 OR ({occurrence}<?4 AND json_extract(e.header,'$.source')='run'))
             ORDER BY e.seq"
        ))?;
        let mut rows = stmt.query(params![
            project,
            since_ms,
            until_ms,
            retry_before_ms,
            known_before_ms
        ])?;
        let mut bytes = 0;
        let start = std::time::Instant::now();
        while let Some(row) = rows.next()? {
            bytes += row.get_ref(5)?.as_bytes()?.len();
            ensure!(
                bytes <= 128 * 1024 * 1024 && start.elapsed().as_secs() < 30,
                crate::recall::review::Issue::Limit
            );
            let event = decode(row)?;
            let arrival: Option<i64> = row.get(6)?;
            ensure!(
                event.header.workspace_id == self.workspace_id && arrival.is_none_or(|ms| ms >= 0),
                "Unexpected event workspace or invalid local arrival time"
            );
            visit(event, arrival, row.get(7)?)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::journal::{Evidence, Origin, SCHEMA, connect, insert, insert_event};
    use rusqlite::TransactionBehavior;

    fn event(journal: &mut Journal, folder: &std::path::Path) -> Result<Event> {
        let pending = journal.prepare(
            folder,
            Origin::Run,
            "fixture".into(),
            None,
            &["test".into()],
        )?;
        let receipt = journal.finish(
            pending,
            Evidence {
                exit_code: Some(23),
                ..Evidence::default()
            },
        )?;
        let mut event = journal.get(None, &receipt.event_id)?;
        event.header.observed_at_ms = 76;
        event.header.occurred_at_ms = Some(42);
        Ok(event)
    }

    #[test]
    fn read_only_legacy_rows_are_unknown_and_only_first_insert_stamps_new_rows() -> Result<()> {
        let lab = tempfile::tempdir()?;
        let project_a = lab.path().join("project-a");
        let project_b = lab.path().join("project-b");
        std::fs::create_dir(&project_a)?;
        std::fs::create_dir(&project_b)?;
        let mut author = Journal::init(&lab.path().join("author"), "example", vec![])?;
        author.link(&project_a, Some("a"))?;
        author.link(&project_b, Some("b"))?;
        let mut legacy_event = event(&mut author, &project_a)?;
        let mut new_event = event(&mut author, &project_a)?;
        let mut private = event(&mut author, &project_b)?;
        let path = lab.path().join("legacy");
        let (mut db, _) = connect(&path, true, true)?;
        db.execute_batch(SCHEMA)?;
        db.execute(
            "INSERT INTO device(singleton,workspace_id,redact_env) VALUES(1,'example','[]')",
            [],
        )?;
        {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            insert_event(&tx, &mut legacy_event, false)?;
            tx.commit()?;
        }
        drop(db);

        let old_reader = Journal::open_read_only(&path)?;
        assert_eq!(
            review(&old_reader, Some("a"))?,
            [(legacy_event.clone(), None)]
        );
        assert!(!has_table(&old_reader.db, "event_arrivals")?);
        drop(old_reader);

        let mut upgraded = Journal::open(&path)?;
        let before = crate::journal::capture::now_ms()?;
        {
            let tx = upgraded
                .db
                .transaction_with_behavior(TransactionBehavior::Immediate)?;
            assert!(!insert(&tx, &mut legacy_event, false)?.inserted);
            assert!(insert(&tx, &mut new_event, false)?.inserted);
            assert!(insert(&tx, &mut private, false)?.inserted);
            tx.commit()?;
        }
        let after = crate::journal::capture::now_ms()?;
        let rows = review(&upgraded, Some("a"))?;
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0], (legacy_event, None));
        assert_eq!(rows[1].0, new_event);
        let arrival = rows[1].1.expect("receiver-side arrival was recorded");
        assert!((before..=after).contains(&arrival));
        assert_eq!(review(&upgraded, Some("b"))?[0].0, private);
        {
            let tx = upgraded
                .db
                .transaction_with_behavior(TransactionBehavior::Immediate)?;
            assert!(!insert(&tx, &mut new_event, false)?.inserted);
            tx.commit()?;
        }
        assert_eq!(review(&Journal::open_read_only(&path)?, Some("a"))?, rows);
        let mut included = Vec::new();
        upgraded.visit_review_events(Some("a"), 42, 43, |event, _| {
            included.push(event.header.event_id);
            Ok(())
        })?;
        assert_eq!(
            included,
            rows.iter()
                .map(|(event, _)| event.header.event_id.clone())
                .collect::<Vec<_>>(),
            "interval uses source occurrence, not sender observation or receiver arrival"
        );
        for (start, end) in [(0, 42), (43, 76), (76, 77)] {
            upgraded.visit_review_events(Some("a"), start, end, |_, _| {
                anyhow::bail!("an out-of-period row was incorrectly visited")
            })?;
        }
        Ok(())
    }

    #[test]
    fn ordinary_archive_preserves_source_clock_but_not_other_receivers_arrival() -> Result<()> {
        let lab = tempfile::tempdir()?;
        let work = lab.path().join("work");
        std::fs::create_dir(&work)?;
        let mut author = Journal::init(&lab.path().join("author"), "example", vec![])?;
        author.link(&work, Some("a"))?;
        let mut saved = event(&mut author, &work)?;
        let mut source = Journal::init(&lab.path().join("author-receiver"), "example", vec![])?;
        {
            let tx = source
                .db
                .transaction_with_behavior(TransactionBehavior::Immediate)?;
            insert_event(&tx, &mut saved, false)?;
            save(&tx, tx.last_insert_rowid(), 12345)?;
            tx.commit()?;
        }
        let mut export = Vec::new();
        source.export(None, &mut export)?;
        let mut next = Journal::init(&lab.path().join("another-receiver"), "example", vec![])?;
        let before = crate::journal::capture::now_ms()?;
        assert_eq!(next.import(&export[..])?.inserted, 1);
        let after = crate::journal::capture::now_ms()?;
        let rows = review(&next, Some("a"))?;
        assert_eq!(rows[0].0, saved);
        assert!((before..=after).contains(&rows[0].1.unwrap()));
        assert_ne!(rows[0].1, Some(12345));
        assert_eq!(next.import(&export[..])?.inserted, 0);
        assert_eq!(review(&next, Some("a"))?, rows);
        Ok(())
    }

    fn review(journal: &Journal, project: Option<&str>) -> Result<Vec<(Event, Option<i64>)>> {
        let mut rows = Vec::new();
        journal.visit_review_events(project, 0, i64::MAX, |row, arrival| {
            rows.push((row, arrival));
            Ok(())
        })?;
        Ok(rows)
    }
}
