use std::{fs, path::PathBuf};

use anyhow::Result;
use rusty_knowledge::{
    journal::{Evidence, Journal, Origin},
    projects::{RecordInput, RecordKind},
    recall::{self, Request, Response, TimeBasis, TimelineEntry, TimelineSource},
    workspace::Workspace,
};

struct Fixture {
    _temp: tempfile::TempDir,
    folder: PathBuf,
    library: Workspace,
    journal: Journal,
    project: String,
}

impl Fixture {
    fn new() -> Result<Self> {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        let folder = root.join("gateway");
        fs::create_dir(&folder)?;
        let library = Workspace::init(&root.join("library"))?;
        let mut journal = Journal::open_or_setup(&root.join("journal"))?;
        let project = library.create_project_with_directory("Gateway", "", Some(&folder), None)?;
        library.approve_project(&mut journal, &project.id, &folder)?;
        Ok(Self {
            _temp: temp,
            folder,
            library,
            journal,
            project: project.id,
        })
    }

    fn capture(&mut self, at: i64, stderr: &str) -> Result<String> {
        let pending = self.journal.prepare(
            &self.folder,
            Origin::Record {
                source_id: format!("check-{at}"),
                source_sequence: None,
                occurred_at_ms: Some(at),
            },
            "checks".into(),
            None,
            &["verify".into()],
        )?;
        let receipt = self.journal.finish(
            pending,
            Evidence {
                stderr: stderr.into(),
                exit_code: Some(23),
                ..Default::default()
            },
        )?;
        Ok(format!("event:{}", receipt.event_id))
    }

    fn record(&self, title: &str) -> Result<()> {
        self.library.record_project(
            &self.project,
            RecordKind::Iteration,
            RecordInput {
                title: title.into(),
                summary: "Verify the gateway".into(),
                ..Default::default()
            },
            "operator",
        )?;
        Ok(())
    }

    fn timeline(&self, limit: usize) -> Request {
        Request::Timeline {
            project: Some(self.project.clone()),
            since_ms: None,
            until_ms: None,
            source: None,
            device_id: None,
            session_id: None,
            query: None,
            cursor: None,
            limit,
            oldest_first: false,
        }
    }

    fn page(&self, request: &Request) -> Result<Response> {
        let response = recall::execute_local(
            Some(&self.journal),
            Some(self.library.root()),
            request,
            false,
        )?;
        request.validate_response(&response)?;
        Ok(response)
    }
}

fn timeline(response: Response) -> (Vec<TimelineEntry>, Option<String>) {
    let Response::Timeline { items, next_cursor } = response else {
        panic!("expected a timeline response");
    };
    (items, next_cursor)
}

#[test]
fn timeline_reply_rejects_another_project_even_with_well_formed_evidence() -> Result<()> {
    let mut repo = Fixture::new()?;
    repo.capture(10, "original evidence")?;
    let request = repo.timeline(2);
    let (mut items, next_cursor) = timeline(repo.page(&request)?);
    let other = repo.library.create_project("Other service", "")?;
    items[0].hit.project_id = Some(other.id);
    assert!(
        request
            .validate_response(&Response::Timeline { items, next_cursor })
            .is_err()
    );
    Ok(())
}

#[test]
fn timeline_reply_rejects_reordering_and_inconsistent_clock_provenance() -> Result<()> {
    let mut repo = Fixture::new()?;
    repo.capture(10, "original check")?;
    repo.capture(20, "later check")?;
    let request = repo.timeline(2);
    let (mut items, next_cursor) = timeline(repo.page(&request)?);
    assert!(next_cursor.is_none());
    items.reverse();
    assert!(
        request
            .validate_response(&Response::Timeline {
                items: items.clone(),
                next_cursor: None,
            })
            .is_err(),
        "a newest-first reply cannot be reversed"
    );
    items.reverse();
    assert_eq!(items[0].time_basis, TimeBasis::Occurred);
    assert_ne!(items[0].observed_at_ms, items[0].hit.timestamp_ms);
    items[0].time_basis = TimeBasis::Observed;
    assert!(
        request
            .validate_response(&Response::Timeline { items, next_cursor })
            .is_err(),
        "an observation-time row must display the observation timestamp"
    );
    Ok(())
}

#[test]
fn timeline_cursor_rejects_changed_filters_and_a_damaged_checksum() -> Result<()> {
    let mut repo = Fixture::new()?;
    repo.capture(10, "original check")?;
    repo.capture(20, "later check")?;
    let mut request = repo.timeline(1);
    let (_, bookmark) = timeline(repo.page(&request)?);
    let bookmark = bookmark.expect("two occurrences require a continuation");
    let Request::Timeline { cursor, .. } = &mut request else {
        unreachable!();
    };
    *cursor = Some(bookmark.clone());
    repo.page(&request)?;

    let mut changed_scope = request.clone();
    if let Request::Timeline { project, .. } = &mut changed_scope {
        *project = None;
    }
    assert!(changed_scope.validate().is_err());

    let mut changed_source = request.clone();
    if let Request::Timeline { source, .. } = &mut changed_source {
        *source = Some(TimelineSource::Commands);
    }
    assert!(changed_source.validate().is_err());

    let mut damaged = bookmark;
    let last = damaged.pop().expect("nonempty cursor");
    damaged.push(if last == 'a' { 'b' } else { 'a' });
    if let Request::Timeline { cursor, .. } = &mut request {
        *cursor = Some(damaged);
    }
    assert!(request.validate().is_err());
    Ok(())
}

#[test]
fn continuation_keeps_a_source_that_was_empty_at_first_page_empty() -> Result<()> {
    let mut repo = Fixture::new()?;
    repo.record("First iteration")?;
    repo.record("Second iteration")?;
    let mut request = repo.timeline(1);
    let (first, next) = timeline(repo.page(&request)?);
    assert_eq!(first[0].time_basis, TimeBasis::Recorded);
    let next = next.expect("the first record has a continuation");
    // This old occurrence would appear after both records if a continuation
    // reopened the initially empty event stream against the current journal.
    let late = repo.capture(10, "arrived after the first page")?;
    let fresh = repo.timeline(3);
    let (items, _) = timeline(repo.page(&fresh)?);
    assert_eq!(
        items[2].hit.key, late,
        "a fresh timeline sees the late event"
    );
    if let Request::Timeline { cursor, .. } = &mut request {
        *cursor = Some(next);
    }
    let (second, next) = timeline(repo.page(&request)?);
    assert_ne!(first[0].hit.key, second[0].hit.key);
    assert_eq!(second[0].time_basis, TimeBasis::Recorded);
    assert!(
        next.is_none(),
        "late activity cannot extend the frozen page set"
    );
    Ok(())
}

#[test]
fn timeline_literal_filter_centers_the_excerpt_after_unicode_case_expansion() -> Result<()> {
    let mut repo = Fixture::new()?;
    let stderr = format!(
        "{} Exact A.B [Λ] marker {}",
        "İ".repeat(200),
        "Z".repeat(600)
    );
    let matched = repo.capture(10, &stderr)?;
    repo.capture(20, "similar AXB Λ marker")?;
    let mut request = repo.timeline(2);
    if let Request::Timeline { query, .. } = &mut request {
        *query = Some("a.b [λ]".into());
    }
    let (items, next_cursor) = timeline(repo.page(&request)?);
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].hit.key, matched);
    assert!(items[0].hit.excerpt.contains("Exact A.B [Λ] marker"));
    assert!(next_cursor.is_none());
    Ok(())
}

#[test]
fn timeline_byte_budget_preserves_the_next_occurrence_for_escape_heavy_pages() -> Result<()> {
    let mut repo = Fixture::new()?;
    let mut expected = Vec::new();
    for at in 1..=50 {
        expected.push(repo.capture(at, &format!("{} end", "\u{1}".repeat(480)))?);
    }
    expected.reverse();

    let mut request = repo.timeline(50);
    let mut seen = Vec::new();
    let mut pages = 0;
    loop {
        let page = repo.page(&request)?;
        assert!(
            serde_json::to_vec(&page)?.len() <= 64 * 1024,
            "a timeline page must fit the MCP result-size limit after JSON escaping"
        );
        let (items, next_cursor) = timeline(page);
        assert!(!items.is_empty(), "a page must make progress");
        seen.extend(items.into_iter().map(|e| e.hit.key));
        pages += 1;
        assert!(pages <= expected.len(), "the cursor must advance");
        let Some(next) = next_cursor else { break };
        if let Request::Timeline { cursor, .. } = &mut request {
            *cursor = Some(next);
        }
    }
    assert!(
        pages > 1,
        "the fixture must exercise the byte budget, not the row limit"
    );
    assert_eq!(seen, expected);
    Ok(())
}

#[test]
fn literal_filter_reads_the_entire_record_title() -> Result<()> {
    let repo = Fixture::new()?;
    repo.record(&format!("{} unique-tail-178", "a".repeat(165)))?;
    let mut request = repo.timeline(2);
    if let Request::Timeline { query, .. } = &mut request {
        *query = Some("unique-tail-178".into());
    }
    let (items, _) = timeline(repo.page(&request)?);
    assert_eq!(items.len(), 1);
    assert!(items[0].hit.title.ends_with("unique-tail-178"));
    Ok(())
}

#[test]
fn command_source_cannot_claim_an_assistant_reply_or_an_invalid_actor() -> Result<()> {
    let mut repo = Fixture::new()?;
    repo.capture(42, "a check")?;
    let request = repo.timeline(1);
    let (items, _) = timeline(repo.page(&request)?);
    for (kind, actor) in [("reply", "user"), ("command", "invalid actor id")] {
        let mut items = items.clone();
        items[0].hit.kind = kind.into();
        items[0].actor = Some(actor.into());
        assert!(
            request
                .validate_response(&Response::Timeline {
                    items,
                    next_cursor: None
                })
                .is_err()
        );
    }
    Ok(())
}

#[test]
fn same_millisecond_record_versions_follow_saved_order_across_pages() -> Result<()> {
    let repo = Fixture::new()?;
    // A fast batch write can really share a millisecond. Make the tie independent
    // of the host clock; the random version IDs are not a creation sequence.
    let titles = (1..=10).map(|i| format!("Build {i}")).collect::<Vec<_>>();
    for label in &titles {
        repo.record(label)?;
    }
    rusqlite::Connection::open(repo.library.root().join("library.sqlite"))?.execute(
        "UPDATE project_record_versions SET snapshot=json_set(snapshot,'$.created_at','2026-03-16T08:42:11.123Z')", []
    )?;
    for ascending in [false, true] {
        let mut request = repo.timeline(3);
        if let Request::Timeline { oldest_first, .. } = &mut request {
            *oldest_first = ascending;
        }
        let mut ordered = Vec::new();
        loop {
            let (items, next) = timeline(repo.page(&request)?);
            ordered.extend(items.into_iter().map(|e| e.hit.title));
            if next.is_none() {
                break;
            }
            if let Request::Timeline { cursor, .. } = &mut request {
                *cursor = next;
            }
        }
        if !ascending {
            ordered.reverse();
        }
        assert_eq!(ordered, titles);
    }
    Ok(())
}
