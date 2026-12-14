//! In a published review a version only counts once that exact publication
//! appeared. A local library has author-save times, not a transfer history.
use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Result, ensure};
use rusqlite::params;

use super::{Draft, Frames, Issue, Library, Window, clip, digest};
use crate::projects::{ProjectRecord, RecordCapture, RecordKind, RecordStatus};
use crate::recall::sources::label;

#[derive(Default)]
struct Index {
    // All published snapshots preserve version IDs, but a package can be
    // replaced. Match complete, scoped bytes too, not the ID alone.
    versions: BTreeMap<String, String>,
    heads: BTreeMap<String, String>,
    previous: BTreeMap<String, String>,
    retired: BTreeMap<(String, String), Retirement>,
}

struct Retirement {
    recorded_by: String,
    version_id: String,
}

fn read(lib: Option<&Library>, project: Option<&str>, cutoff: Option<i64>) -> Result<Index> {
    let mut index = Index::default();
    let Some(lib) = lib else {
        return Ok(index);
    };
    if lib.schema_version()? < 6 {
        return Ok(index);
    }
    let mut statement = lib.db.prepare(
        "SELECT v.project_id,v.record_id,v.id,v.snapshot,v.id=r.current_version_id,
                CAST(round(unixepoch(json_extract(v.snapshot,'$.created_at'),'subsec')*1000) AS INTEGER),
                r.kind,v.status,v.supersedes
         FROM project_record_versions v JOIN project_records r ON v.record_id=r.id AND v.project_id=r.project_id
         WHERE (?1 IS NULL OR v.project_id=?1) ORDER BY v.seq"
    )?;
    let mut rows = statement.query([project])?;
    let mut last = BTreeMap::new();
    while let Some(row) = rows.next()? {
        let at: i64 = row.get(5)?;
        if cutoff.is_some_and(|end| at >= end) {
            continue;
        }
        ensure!(index.versions.len() < 100_000, Issue::Limit);
        let text = row.get_ref(3)?.as_str()?;
        let project = row.get_ref(0)?.as_str()?;
        let id = row.get_ref(1)?.as_str()?;
        let version = row.get_ref(2)?.as_str()?;
        let hash = digest(&serde_json::to_vec(&(project, id, text))?);
        index.versions.insert(version.to_owned(), hash);
        if row.get_ref(6)?.as_str()? == "decision" {
            let predecessor = match row.get_ref(7)?.as_str()? {
                "superseded" => Some(id.to_owned()),
                "accepted" => row.get::<_, Option<String>>(8)?,
                _ => None,
            };
            if let Some(predecessor) = predecessor {
                index
                    .retired
                    .entry((project.to_owned(), predecessor))
                    .or_insert_with(|| Retirement {
                        recorded_by: id.to_owned(),
                        version_id: version.to_owned(),
                    });
            }
        }
        if let Some(old) = last.insert(id.to_owned(), version.to_owned()) {
            index.previous.insert(version.to_owned(), old);
        }
        // In the local author view, choose the last save in sequence inside
        // the cutoff (incl. ties). A publication supplies its own exact heads.
        if cutoff.is_some() || row.get::<_, bool>(4)? {
            index.heads.insert(id.to_owned(), version.to_owned());
        }
    }
    Ok(index)
}

fn key(id: &str) -> String {
    format!("record:{id}")
}

pub(super) fn add(
    draft: &mut Draft,
    w: Window<'_>,
    current: Option<&Library>,
    frames: Option<Frames<'_>>,
) -> Result<()> {
    let Some(current) = current else {
        return Ok(());
    };
    if current.schema_version()? < 6 {
        return Ok(());
    }
    let today = read(Some(current), w.project, None)?;
    let (before, end, known) = if let Some(f) = frames {
        (
            read(f.start, w.project, None)?,
            read(f.end, w.project, None)?,
            read(f.known, w.project, None)?,
        )
    } else {
        (
            read(Some(current), w.project, Some(w.since))?,
            read(Some(current), w.project, Some(w.until))?,
            read(Some(current), w.project, w.known)?,
        )
    };
    let allowed = |version: &str| {
        known
            .versions
            .get(version)
            .is_some_and(|hash| today.versions.get(version) == Some(hash))
    };
    // Filtering a withdrawn successor out *before* evaluating policy would
    // falsely reactivate the decision it replaced. Never present that answer.
    for frame in [&before, &end, &known] {
        ensure!(
            frame
                .heads
                .values()
                .chain(
                    frame
                        .retired
                        .values()
                        .map(|retirement| &retirement.version_id)
                )
                .all(|v| allowed(v) && frame.versions.get(v) == known.versions.get(v)),
            Issue::HistoryGap
        );
    }
    let visible = |index: &Index, id: &str| {
        index
            .heads
            .get(id)
            .filter(|v| allowed(v) && index.versions.get(*v) == known.versions.get(*v))
            .cloned()
    };
    // Never use today's status, title or replacement links to describe an
    // earlier decision. Follow the selected historical version's own links.
    let mut query = current.db.prepare(
        "SELECT snapshot, CAST(round(unixepoch(json_extract(snapshot,'$.created_at'),'subsec')*1000) AS INTEGER)
           FROM project_record_versions WHERE id=?1 AND record_id=?2 AND (?3 IS NULL OR project_id=?3)"
    )?;
    let mut heads = BTreeMap::new();
    let mut total_bytes = 0;
    for (id, v) in &known.heads {
        let (snapshot, at): (String, i64) =
            query.query_row(params![v, id, w.project], |r| Ok((r.get(0)?, r.get(1)?)))?;
        total_bytes += snapshot.len();
        ensure!(total_bytes <= 48 * 1024 * 1024, Issue::Limit);
        let r: ProjectRecord = serde_json::from_str(&snapshot)?;
        ensure!(
            r.id == *id && r.version_id == *v && w.project.is_none_or(|p| r.project_id == p),
            "Inconsistent record identity"
        );
        heads.insert(id.to_owned(), (r, at));
    }
    let linkable: BTreeSet<_> = draft
        .items
        .iter()
        .map(|r| (r.project_id.clone(), r.key.clone()))
        .collect();
    // A later correction can cite an observed event, or be several
    // replacements removed from the original policy. Walk forward only
    // along explicit same-project edges; a timestamp alone is not an edge.
    let mut include = BTreeSet::new();
    let mut pending = Vec::new();
    let mut next = BTreeMap::<_, Vec<_>>::new();
    for ((project, id), retirement) in &known.retired {
        ensure!(
            [id, &retirement.recorded_by].into_iter().all(|id| {
                heads.get(id).is_some_and(|(record, _)| {
                    &record.project_id == project && record.kind == RecordKind::Decision
                })
            }),
            Issue::HistoryGap
        );
        if id != &retirement.recorded_by {
            next.entry(id).or_default().push(&retirement.recorded_by);
        }
    }
    for (id, (r, at)) in &heads {
        if *at < w.until
            || visible(&end, id).is_some()
            || r.references
                .iter()
                .any(|k| linkable.contains(&(r.project_id.clone(), k.clone())))
        {
            pending.push(id);
        }
        if let Some(old) = &r.supersedes {
            ensure!(
                r.kind == RecordKind::Decision
                    && heads
                        .get(old)
                        .is_some_and(|(target, _)| target.project_id == r.project_id
                            && target.kind == RecordKind::Decision),
                Issue::HistoryGap
            );
            next.entry(old).or_default().push(id);
        }
    }
    while let Some(id) = pending.pop() {
        if include.insert(id)
            && let Some(later) = next.get(id)
        {
            pending.extend(later.iter().copied());
        }
    }
    for (id, (r, at)) in &heads {
        if !include.contains(id) {
            continue;
        }
        let old = visible(&before, id);
        let then = visible(&end, id);
        let scope = (r.project_id.clone(), id.clone());
        let retirement = known.retired.get(&scope);
        let active = r.kind == RecordKind::Decision
            && r.status == RecordStatus::Accepted
            && retirement.is_none();
        let retired_now = r.status == RecordStatus::Superseded || retirement.is_some();
        let changed = old.as_ref() != Some(&r.version_id)
            || before.retired.contains_key(&scope) != retirement.is_some();
        if !active && !changed && (retired_now || r.open_work.is_empty()) {
            continue;
        }
        // A later withdrawal changes the interpretation, not the arrival
        // time of the original evidence. Count the new version only once.
        let late = then.as_ref() != Some(&r.version_id);
        let prior = then
            .filter(|v| v != &r.version_id)
            .or_else(|| old.filter(|v| v != &r.version_id))
            .or_else(|| {
                known
                    .previous
                    .get(&r.version_id)
                    .filter(|v| allowed(v))
                    .cloned()
            });
        let replaces = r
            .supersedes
            .as_ref()
            .and_then(|id| heads.get(id))
            .filter(|(target, _)| target.project_id == r.project_id)
            .map(|(target, _)| key(&target.version_id));
        let mut text = clip(&r.summary, 360);
        if !r.rationale.is_empty() {
            text.push_str(match r.capture {
                RecordCapture::AtTheTime => " · Why (recorded at the time): ",
                RecordCapture::ReportedLater => " · Why (reported later): ",
                RecordCapture::Inferred => " · Inferred rationale: ",
                RecordCapture::RationaleUnknown => " · Rationale unknown; note: ",
                RecordCapture::Unspecified => " · Stated rationale (timing unspecified): ",
            });
            text.push_str(&clip(&r.rationale, 240));
        }
        if let Some(alt) = r.alternatives.first() {
            text.push_str(" · Alternative: ");
            text.push_str(&clip(alt, 160));
        }
        if let Some(day) = &r.occurred_on {
            text.push_str(" · Reported date: ");
            text.push_str(day);
        }
        if let Some(retirement) = retirement {
            text.push_str(if &retirement.recorded_by == id {
                " · Explicitly retired"
            } else {
                " · Replaced by an approved decision"
            });
            if !end.retired.contains_key(&scope) {
                text.push_str(" (change known only after the period)");
            }
        }
        let mut row = super::Row {
            project_id: r.project_id.clone(),
            key: key(&r.version_id),
            kind: label(r.kind)?,
            title: clip(&r.title, 200),
            text,
            at_ms: *at,
            seen_ms: None,
            source: "record_version".into(),
            actor: Some(clip(&r.actor, 160)),
            status: Some(label(r.status)?),
            active,
            late,
            late_by_order: false,
            previous_key: prior.as_deref().map(key),
            replaces_key: replaces,
            open_work: if retired_now {
                vec![]
            } else {
                r.open_work.iter().take(3).map(|s| clip(s, 220)).collect()
            },
            verification: r
                .verification
                .iter()
                .take(2)
                .map(|s| clip(s, 160))
                .collect(),
            links: vec![],
        };
        if let Some(retirement) = retirement {
            row.link(&key(&retirement.version_id), "Saved retirement evidence");
        }
        for reference in &r.references {
            if linkable.contains(&(r.project_id.clone(), reference.clone())) {
                row.link(reference, "explicitly cited in this record");
            }
        }
        draft.totals.decisions += usize::from(active);
        draft.totals.changes += usize::from(changed);
        if !retired_now {
            draft.totals.follow_ups += r.open_work.len();
        }
        draft.push(row, &known.versions[&r.version_id])?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        projects::RecordInput,
        recall::{Request, review},
        workspace::Workspace,
    };

    #[test]
    fn withdrawing_a_successor_never_reactivates_the_previous_decision() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let source = tmp.path().join("source");
        let rollback = tmp.path().join("older-copy");
        std::fs::create_dir(&rollback)?;
        let workspace = Workspace::init(&source)?;
        let project = workspace.create_project("Release policy", "")?;
        let accept = |title: &str, supersedes| {
            workspace.record_project(
                &project.id,
                RecordKind::Decision,
                RecordInput {
                    title: title.into(),
                    summary: "Review policy.".into(),
                    rationale: "Require independent verification.".into(),
                    status: RecordStatus::Accepted,
                    supersedes,
                    ..Default::default()
                },
                "Release owner",
            )
        };
        let original = accept("One reviewer", None)?;
        Library::open(&source)?.db.execute(
            "VACUUM INTO ?1",
            [rollback.join("library.sqlite").to_string_lossy().as_ref()],
        )?;
        accept("Two reviewers", Some(original.id))?;
        let full = Library::open_read_only(&source)?;
        let prior = Library::open_read_only(&rollback)?;
        let request = Request::Review {
            project: Some(project.id),
            since_ms: 0,
            until_ms: 100,
            known_before_ms: Some(100),
            cursor: None,
        };
        let build = |current: &Library| {
            review::build(
                &request,
                None,
                Some(current),
                Some(Frames {
                    start: None,
                    end: Some(&full),
                    end_at: Some(50),
                    known: Some(&full),
                }),
            )
        };
        build(&full)?;
        let error = build(&prior)
            .expect_err("cannot establish the approved policy from a withdrawn successor");
        assert!(
            matches!(error.downcast_ref::<Issue>(), Some(Issue::HistoryGap)),
            "{error:#}"
        );
        Ok(())
    }

    #[test]
    fn published_cutoff_requires_historical_approval_even_when_heads_match() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let source = tmp.path().join("source");
        let before_approval = tmp.path().join("first-publication");
        let missing_history = tmp.path().join("missing-history");
        std::fs::create_dir(&before_approval)?;
        std::fs::create_dir(&missing_history)?;
        let workspace = Workspace::init(&source)?;
        let project = workspace.create_project("Release policy", "")?;
        let save = |title: &str, status, supersedes, base: Option<&ProjectRecord>| {
            workspace.record_project(
                &project.id,
                RecordKind::Decision,
                RecordInput {
                    title: title.into(),
                    summary: "Review policy".into(),
                    rationale: "Require independent verification".into(),
                    status,
                    supersedes,
                    record_id: base.map(|r| r.id.clone()),
                    expected_version_id: base.map(|r| r.version_id.clone()),
                    ..Default::default()
                },
                "Release owner",
            )
        };
        let a = save("Ask one reviewer", RecordStatus::Accepted, None, None)?;
        let draft = save(
            "Discuss adding a reviewer",
            RecordStatus::Proposed,
            Some(a.id.clone()),
            None,
        )?;
        for dir in [&before_approval, &missing_history] {
            Library::open(&source)?.db.execute(
                "VACUUM INTO ?1",
                [dir.join("library.sqlite").to_string_lossy().as_ref()],
            )?;
        }
        let approval = save(
            "Ask two reviewers",
            RecordStatus::Accepted,
            None,
            Some(&draft),
        )?;
        let revision = save(
            "Reopen discussion",
            RecordStatus::Proposed,
            None,
            Some(&approval),
        )?;
        // Recreate a withdrawal where all head identities still match but
        // the latest publication omitted the accepted historical witness.
        {
            let incomplete = Library::open(&missing_history)?;
            incomplete.db.execute(
                "ATTACH DATABASE ?1 AS complete",
                [source.join("library.sqlite").to_string_lossy().as_ref()],
            )?;
            incomplete.db.execute(
                "INSERT INTO main.project_record_versions
                 SELECT * FROM complete.project_record_versions WHERE id=?1",
                [&revision.version_id],
            )?;
            incomplete.db.execute(
                "UPDATE main.project_records SET current_version_id=?1 WHERE id=?2",
                params![revision.version_id, revision.id],
            )?;
        }
        let full = Library::open_read_only(&source)?;
        let first = Library::open_read_only(&before_approval)?;
        let incomplete = Library::open_read_only(&missing_history)?;
        let request = Request::Review {
            project: Some(project.id),
            since_ms: 0,
            until_ms: i64::MAX,
            known_before_ms: None,
            cursor: None,
        };
        let build = |current: &Library, known: &Library| {
            review::build(
                &request,
                None,
                Some(current),
                Some(Frames {
                    start: None,
                    end: Some(&first),
                    end_at: Some(50),
                    known: Some(known),
                }),
            )
        };
        let super::super::Response::Review { report: strict } = build(&full, &first)? else {
            anyhow::bail!("Expected strict Review");
        };
        assert_eq!(strict.totals.decisions, 1);
        assert!(
            strict
                .items
                .iter()
                .any(|row| row.key == key(&a.version_id) && row.active)
        );
        let super::super::Response::Review { report: later } = build(&full, &full)? else {
            anyhow::bail!("Expected retrospective Review");
        };
        assert_eq!(later.totals.decisions, 0);
        assert!(later.items.iter().any(|row| {
            row.key == key(&a.version_id)
                && !row.late
                && row.text.contains("change known only after the period")
                && row
                    .links
                    .iter()
                    .any(|link| link.key == key(&approval.version_id))
        }));
        let error = build(&incomplete, &full).expect_err("the historical proof was withdrawn");
        assert!(matches!(
            error.downcast_ref::<Issue>(),
            Some(Issue::HistoryGap)
        ));
        Ok(())
    }
}
