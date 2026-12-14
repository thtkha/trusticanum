use std::{
    collections::BTreeSet,
    fs,
    io::{BufRead, BufReader, Write},
    path::PathBuf,
    process::{Child, ChildStdin, Command, Output, Stdio},
    sync::mpsc::{self, Receiver},
    time::Duration,
};

use anyhow::{Context, Result, bail};
use rusqlite::{Connection, params};
use rusty_knowledge::{
    journal::{Evidence, Journal, Kind, Origin, StreamState},
    projects::{ProjectRecord, RecordCapture, RecordInput, RecordKind, RecordStatus},
    recall::{
        self, Request, Response,
        review::{Report, Row},
    },
    workspace::Workspace,
};
use serde_json::{Value, json};

// Fixed synthetic source times, independent of the test clock or timezone.
const START: i64 = 1_772_416_000_000;
const END: i64 = START + 10_000;
const PRIVATE: &str = "BILLING-PRIVATE-FIXTURE";

struct Fixture {
    tmp: tempfile::TempDir,
    workspace: Workspace,
    projects: [String; 2],
}

impl Fixture {
    fn new() -> Result<Self> {
        let tmp = tempfile::tempdir()?;
        let workspace = Workspace::init(&tmp.path().join("library"))?;
        let mut journal = Journal::init(&tmp.path().join("journal"), "weekly-fixture", vec![])?;
        let mut projects = [String::new(), String::new()];
        for (index, id) in projects.iter_mut().enumerate() {
            let folder = tmp.path().join(format!("working-{index}"));
            fs::create_dir(&folder)?;
            *id = workspace
                .create_project_with_directory(
                    &format!("Project {index}"),
                    "",
                    Some(&folder),
                    None,
                )?
                .id;
            workspace.approve_project(&mut journal, id, &folder)?;
        }
        journal.set_codex_enabled(true)?;
        Ok(Self {
            tmp,
            workspace,
            projects,
        })
    }

    fn journal_dir(&self) -> PathBuf {
        self.tmp.path().join("journal")
    }

    fn journal_db(&self) -> Result<Connection> {
        Ok(Connection::open(self.journal_dir().join("journal.sqlite"))?)
    }

    fn cli(&self) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_trusticanum"));
        let root = self.tmp.path();
        command
            .env_clear()
            .env("HOME", root)
            .env("XDG_STATE_HOME", root.join("state"))
            .env("XDG_DATA_HOME", root.join("data"))
            .env("XDG_CACHE_HOME", root.join("cache"))
            .env("TRUSTICANUM_JOURNAL", self.journal_dir())
            .env("TRUSTICANUM_LIBRARY", self.workspace.root())
            .current_dir(root);
        command
    }

    fn review(
        &self,
        scope: Option<usize>,
        known: Option<i64>,
        cursor: Option<&str>,
    ) -> Result<Report> {
        let journal = Journal::open_read_only(&self.journal_dir())?;
        let reply = recall::execute_local(
            Some(&journal),
            Some(self.workspace.root()),
            &Request::Review {
                project: scope.map(|i| self.projects[i].clone()),
                since_ms: START,
                until_ms: END,
                known_before_ms: known,
                cursor: cursor.map(str::to_owned),
            },
            false,
        )?;
        let Response::Review { report } = reply else {
            bail!("Expected a dated review, not {reply:?}");
        };
        Ok(*report)
    }

    fn record(
        &self,
        project: usize,
        kind: RecordKind,
        input: RecordInput,
        written_at: i64,
    ) -> Result<ProjectRecord> {
        let saved = self.workspace.record_project(
            &self.projects[project],
            kind,
            input,
            "Fixture operator",
        )?;
        // Change only the clock in our own fixture database; real IDs,
        // relationships and record validation are built through public APIs.
        let db = Connection::open(self.workspace.root().join("library.sqlite"))?;
        let snapshot = db.query_row(
            "UPDATE project_record_versions SET snapshot=json_set(snapshot,'$.created_at',
               strftime('%Y-%m-%dT%H:%M:%fZ', (?2/1000.0), 'unixepoch'))
             WHERE id=?1 RETURNING snapshot",
            params![saved.version_id, written_at],
            |row| row.get::<_, String>(0),
        )?;
        Ok(serde_json::from_str(&snapshot)?)
    }

    fn activity(
        &self,
        project: usize,
        origin: Origin,
        session: &str,
        argv: &[&str],
        outcome: Evidence,
        times: (i64, i64),
    ) -> Result<String> {
        let folder = self.tmp.path().join(format!("working-{project}"));
        let mut journal = Journal::open(&self.journal_dir())?;
        let pending = journal.prepare(
            &folder,
            origin,
            session.into(),
            None,
            &argv.iter().map(|arg| (*arg).into()).collect::<Vec<_>>(),
        )?;
        let receipt = journal.finish(pending, outcome)?;
        assert!(receipt.inserted);
        drop(journal);
        let db = self.journal_db()?;
        assert_eq!(db.execute(
            "UPDATE events SET header=json_set(header,'$.occurred_at_ms',?2,'$.observed_at_ms',?2)
             WHERE event_id=?1", params![receipt.event_id,times.0],
        )?, 1);
        assert_eq!(
            db.execute(
                "UPDATE event_arrivals SET received_at_ms=?2
             WHERE seq=(SELECT seq FROM events WHERE event_id=?1)",
                params![receipt.event_id, times.1],
            )?,
            1
        );
        Ok(format!("event:{}", receipt.event_id))
    }

    fn run(
        &self,
        project: usize,
        session: &str,
        argv: &[&str],
        code: i32,
        times: (i64, i64),
    ) -> Result<String> {
        self.activity(project, Origin::Run, session, argv, exit(code), times)
    }
}

fn exit(code: i32) -> Evidence {
    Evidence {
        exit_code: Some(code),
        ..Default::default()
    }
}

fn accepted(title: &str) -> RecordInput {
    RecordInput {
        title: title.into(),
        summary: "Apply the reviewed rule.".into(),
        rationale: "It keeps the original evidence intact.".into(),
        status: RecordStatus::Accepted,
        capture: Some(RecordCapture::AtTheTime),
        ..Default::default()
    }
}

fn key(record: &ProjectRecord) -> String {
    format!("record:{}", record.version_id)
}

fn row<'r>(report: &'r Report, key: &str) -> Result<&'r Row> {
    report
        .items
        .iter()
        .find(|r| r.key == key)
        .with_context(|| format!("Missing row {key}"))
}

#[test]
fn exclusive_source_window_and_late_receipt_do_not_rewrite_the_earlier_review() -> Result<()> {
    let f = Fixture::new()?;
    let command = ["cargo", "test", "--test", "release-gate"];
    let failed = f.run(0, "test", &command, 23, (START, START + 1))?;
    let earlier = f.run(0, "test", &command, 0, (START - 1, START + 2))?;
    let next_week = f.run(0, "test", &command, 0, (END, END))?;
    let friday = f.review(Some(0), Some(END), None)?;
    assert_eq!(friday.totals.events, 1);
    assert_eq!(row(&friday, &failed)?.kind, "failure");
    let delayed = f.run(0, "test", &command, 0, (END - 1, END))?;
    let monday = f.review(Some(0), None, None)?;

    let friday_rebuilt = f.review(Some(0), Some(END), None)?;
    assert_eq!(
        serde_json::to_value(friday_rebuilt)?,
        serde_json::to_value(&friday)?,
        "A delayed upload changed the exact earlier report"
    );
    assert_eq!(monday.totals.events, 2);
    assert_eq!(monday.totals.late, 1);
    assert_eq!(monday.totals.failures, 1);
    assert_eq!(monday.totals.passed, 1);
    assert_eq!(row(&monday, &failed)?.seen_ms, Some(START + 1));
    let found = row(&monday, &delayed)?;
    assert!(found.late);
    assert_eq!((found.at_ms, found.seen_ms), (END - 1, Some(END)));
    let links = &row(&monday, &failed)?.links;
    assert_eq!(links.len(), 1);
    assert_eq!(links[0].key, delayed);
    assert!(links[0].relation.contains("not proof"));
    assert!(row(&monday, &earlier).is_err());
    assert!(row(&monday, &next_week).is_err());
    assert_ne!(monday.report_id, friday.report_id);
    assert_eq!(
        f.review(Some(0), Some(END + 1), None)?.totals.events,
        2,
        "A receipt exactly at the original cutoff belongs to a later horizon",
    );
    Ok(())
}

#[test]
fn receiver_clock_rollback_cannot_rewrite_an_earlier_review_or_retry_link() -> Result<()> {
    let f = Fixture::new()?;
    let command = ["verify", "ledger"];
    let failed = f.run(0, "test", &command, 23, (START + 1, START + 2))?;
    let first = f.review(Some(0), Some(END), None)?;
    // A receiver observed the cutoff. Neither this occurrence's project nor
    // its source date is part of the selected report.
    f.run(1, "other", &[PRIVATE], 0, (START - 1, END))?;
    let delayed = f.run(0, "another", &["probe"], 0, (START + 4, END - 50))?;
    let rebuilt = f.review(Some(0), Some(END), None)?;
    assert_eq!(
        rebuilt.totals.events, first.totals.events,
        "An upload inserted after the cutoff appeared in a fixed review"
    );
    assert_eq!(
        serde_json::to_value(rebuilt)?,
        serde_json::to_value(&first)?
    );

    let cut = END + 100;
    let revised = f.review(Some(0), Some(cut), None)?;
    assert_eq!(revised.totals.events, 2);
    assert_eq!(revised.totals.late, 1);
    let late = row(&revised, &delayed)?;
    assert!(late.late);
    assert_eq!(
        late.seen_ms,
        Some(END - 50),
        "Do not replace a clock reading"
    );
    assert_eq!(serde_json::to_value(late)?["late_by_order"], true);
    assert!(!serde_json::to_string(&revised)?.contains(PRIVATE));

    // A post-period attempt after a second clock step must not become a
    // link in a report that was already complete at the later cutoff.
    f.run(0, "other", &["later"], 0, (cut, cut))?;
    let retry = f.run(0, "test", &command, 0, (END + 1, END + 2))?;
    let again = f.review(Some(0), Some(cut), None)?;
    assert!(row(&again, &failed)?.links.is_empty());
    assert_eq!(serde_json::to_value(again)?, serde_json::to_value(revised)?);
    let today = f.review(Some(0), None, None)?;
    assert_eq!(today.totals.late, 1);
    assert_eq!(row(&today, &failed)?.links[0].key, retry);
    assert_eq!(row(&today, &delayed)?.seen_ms, Some(END - 50));
    assert!(row(&today, &delayed)?.late);
    let later = f.review(Some(0), Some(cut + 1), None)?;
    assert_eq!(row(&later, &failed)?.links[0].key, retry);
    Ok(())
}

#[test]
fn legacy_arrival_is_unknown_not_backfilled_from_the_source_time() -> Result<()> {
    let f = Fixture::new()?;
    let legacy = f.run(
        0,
        "from-old-device",
        &["old-check"],
        39,
        (START + 1, START + 2),
    )?;
    // Simulate a read-only pre-upgrade journal without first-seen data.
    // This SQLite file exists only in this test's TempDir.
    f.journal_db()?.execute_batch(
        "ALTER TABLE event_arrivals RENAME TO fixture_arrivals_not_visible_to_reader",
    )?;
    let strict = f.review(Some(0), Some(END), None)?;
    assert_eq!(strict.totals.events, 0);
    assert_eq!(strict.totals.unknown_arrivals, 1);
    let all = f.review(Some(0), None, None)?;
    assert_eq!(all.totals.unknown_arrivals, 1);
    assert_eq!(all.totals.late, 0, "Unknown does not mean late");
    let found = row(&all, &legacy)?;
    assert_eq!(found.seen_ms, None);
    assert_eq!(found.at_ms, START + 1);
    Ok(())
}

#[test]
fn trace_replacement_chain_and_cited_late_work_without_importing_next_week() -> Result<()> {
    let f = Fixture::new()?;
    let observed = f.run(0, "test", &["check-visibility"], 5, (START + 1, START + 2))?;
    let next_week = f.run(0, "test", &["check-visibility"], 0, (END + 1, END + 2))?;
    let proposed = f.record(
        0,
        RecordKind::Decision,
        RecordInput {
            title: "Require one reviewer".into(),
            summary: "Discuss before approval".into(),
            ..Default::default()
        },
        START + 3,
    )?;
    let first = f.record(
        0,
        RecordKind::Decision,
        RecordInput {
            record_id: Some(proposed.id.clone()),
            expected_version_id: Some(proposed.version_id.clone()),
            ..accepted("Require one reviewer")
        },
        START + 4,
    )?;
    let second = f.record(
        0,
        RecordKind::Decision,
        RecordInput {
            supersedes: Some(first.id.clone()),
            ..accepted("Require two reviewers")
        },
        END + 3,
    )?;
    let third = f.record(
        0,
        RecordKind::Decision,
        RecordInput {
            supersedes: Some(second.id.clone()),
            ..accepted("Require three reviewers")
        },
        END + 4,
    )?;
    let note = f.record(
        0,
        RecordKind::Iteration,
        RecordInput {
            references: vec![observed.clone()],
            ..accepted("Why the original check failed")
        },
        END + 5,
    )?;
    f.record(
        0,
        RecordKind::Iteration,
        accepted("Unrelated later billing work"),
        END + 6,
    )?;
    let strict = f.review(Some(0), Some(END), None)?;
    assert_eq!(
        row(&strict, &key(&first))?.previous_key,
        Some(key(&proposed))
    );
    assert!(!serde_json::to_string(&strict)?.contains(&next_week));
    let corrected = f.review(Some(0), None, None)?;
    assert_eq!(corrected.totals.decisions, 1);
    assert_eq!(corrected.totals.passed, 0);
    assert!(
        row(&corrected, &observed)?
            .links
            .iter()
            .any(|l| l.key == next_week && l.relation.contains("after the period"))
    );
    assert!(row(&corrected, &key(&third))?.active);
    assert_eq!(
        row(&corrected, &key(&third))?.replaces_key,
        Some(key(&second))
    );
    assert_eq!(
        row(&corrected, &key(&second))?.replaces_key,
        Some(key(&first))
    );
    assert!(row(&corrected, &key(&note))?.late);
    assert!(!serde_json::to_string(&corrected)?.contains("Unrelated later billing"));
    Ok(())
}

#[test]
fn late_review_keeps_decision_versions_followups_and_proposals_distinct() -> Result<()> {
    let f = Fixture::new()?;
    let observed = f.run(0, "test", &["fixture-check"], 9, (START + 1, START + 2))?;
    let outside = f.run(1, "private", &[PRIVATE], 1, (START + 1, START + 2))?;
    let initial = f.record(
        0,
        RecordKind::Decision,
        accepted("Hold the rollout"),
        START - 1,
    )?;
    let corrected = f.record(
        0,
        RecordKind::Decision,
        RecordInput {
            record_id: Some(initial.id.clone()),
            expected_version_id: Some(initial.version_id.clone()),
            open_work: vec!["Investigate the original failure".into()],
            references: vec![observed.clone(), outside.clone()],
            verification: vec!["A reviewer reports a passing check.".into()],
            ..accepted("Hold the rollout with follow-up")
        },
        START + 3,
    )?;
    let proposed = f.record(
        0,
        RecordKind::Decision,
        RecordInput {
            title: "Propose lifting the hold".into(),
            summary: "Requires separate approval.".into(),
            supersedes: Some(corrected.id.clone()),
            ..Default::default()
        },
        START + 4,
    )?;
    let approval = f.record(
        0,
        RecordKind::Decision,
        RecordInput {
            record_id: Some(proposed.id.clone()),
            expected_version_id: Some(proposed.version_id.clone()),
            supersedes: Some(corrected.id.clone()),
            occurred_on: Some("2026-03-01".into()),
            capture: Some(RecordCapture::ReportedLater),
            ..accepted("Approve the replacement")
        },
        END + 1,
    )?;
    f.record(1, RecordKind::Decision, accepted(PRIVATE), START + 3)?;
    let strict = f.review(Some(0), Some(END), None)?;
    assert_eq!(strict.totals.decisions, 1);
    assert_eq!(strict.totals.follow_ups, 1);
    assert_eq!(
        strict.totals.passed, 0,
        "Narrative verification is not a measured pass"
    );
    let hold = row(&strict, &key(&corrected))?;
    assert!(hold.active && !hold.late);
    assert_eq!(hold.previous_key.as_deref(), Some(key(&initial).as_str()));
    assert_eq!(hold.open_work, corrected.open_work);
    assert_eq!(hold.verification, corrected.verification);
    assert_eq!(hold.links.len(), 1);
    assert_eq!(hold.links[0].key, observed);
    let p = row(&strict, &key(&proposed))?;
    assert!(!p.active);
    assert_eq!(p.status.as_deref(), Some("proposed"));
    assert!(row(&strict, &key(&approval)).is_err());
    assert!(!serde_json::to_string(&strict)?.contains(PRIVATE));
    let subsequent = f.review(Some(0), None, None)?;
    assert_eq!(subsequent.totals.decisions, 1);
    assert_eq!(subsequent.totals.follow_ups, 0);
    let lifted = row(&subsequent, &key(&approval))?;
    assert!(lifted.active && lifted.late);
    assert_eq!(
        lifted.previous_key.as_deref(),
        Some(key(&proposed).as_str())
    );
    assert_eq!(
        lifted.replaces_key.as_deref(),
        Some(key(&corrected).as_str())
    );
    let previous = row(&subsequent, &key(&corrected))?;
    assert!(!previous.active);
    assert!(
        !previous.late,
        "The original approval was available on time"
    );
    assert!(previous.text.contains("change known only after the period"));
    assert!(previous.links.iter().any(|link| link.key == key(&approval)));
    assert_eq!(subsequent.totals.late, 1, "Only the new approval was late");
    Ok(())
}

#[test]
fn only_matching_measured_attempts_and_explicit_turns_are_linked() -> Result<()> {
    let f = Fixture::new()?;
    let argv = ["test-tool", "check"];
    let failed = f.run(0, "work", &argv, 23, (START + 1, START + 1))?;
    let reported = f.activity(
        0,
        Origin::Record {
            source_id: "reported".into(),
            source_sequence: None,
            occurred_at_ms: None,
        },
        "work",
        &argv,
        exit(0),
        (START + 2, START + 2),
    )?;
    let mismatched = f.run(0, "other", &argv, 0, (START + 3, START + 3))?;
    let repeat = f.run(0, "work", &argv, 27, (START + 4, START + 4))?;
    let passed = f.run(0, "work", &argv, 0, (START + 5, START + 5))?;
    let lookup = f.run(
        0,
        "work",
        &["trusticanum", "review", "--all"],
        0,
        (START + 8, START + 8),
    )?;
    let failed_lookup = f.run(
        0,
        "query",
        &["trusticanum", "find", "earlier check"],
        2,
        (START + 9, START + 9),
    )?;
    let dialogue = |turn: &str, id: &str, kind, body: &str| {
        f.activity(
            0,
            Origin::Codex {
                source_id: id.into(),
                turn_id: turn.into(),
                kind,
            },
            "dialogue",
            &[],
            Evidence {
                text: Some(body.into()),
                text_state: Some(StreamState::Complete),
                ..Default::default()
            },
            (START + 6, START + 7),
        )
    };
    let prompt = dialogue("one", "prompt-one", Kind::Prompt, "What happened?")?;
    let reply = dialogue("one", "answer-one", Kind::Reply, "Someone says it passed.")?;
    dialogue("two", "prompt-two", Kind::Prompt, "What next?")?;
    let unrelated = dialogue(
        "two",
        "answer-two",
        Kind::Reply,
        "Use a different approach.",
    )?;
    dialogue("reused", "prompt-first", Kind::Prompt, "One prompt")?;
    dialogue("reused", "prompt-second", Kind::Prompt, "Another prompt")?;
    let ambiguous = dialogue(
        "reused",
        "answer-ambiguous",
        Kind::Reply,
        "No unique prompt",
    )?;

    let report = f.review(Some(0), Some(END), None)?;
    assert_eq!(report.totals.failures, 3);
    assert_eq!(report.totals.passed, 2);
    assert_eq!(report.totals.skipped_lookups, 1);
    assert!(row(&report, &lookup).is_err());
    assert_eq!(row(&report, &failed_lookup)?.kind, "failure");
    assert_eq!(row(&report, &reported)?.kind, "reported");
    assert_eq!(row(&report, &failed)?.links[0].key, repeat);
    assert_eq!(row(&report, &repeat)?.links[0].key, passed);
    assert_ne!(row(&report, &failed)?.links[0].key, mismatched);
    assert_eq!(row(&report, &reply)?.kind, "reply");
    assert_eq!(row(&report, &reply)?.links[0].key, prompt);
    let prompted = &row(&report, &prompt)?.links;
    assert_eq!(prompted.len(), 1);
    assert_eq!(prompted[0].key, reply);
    assert!(!prompted.iter().any(|link| link.key == unrelated));
    assert!(
        row(&report, &ambiguous)?.links.is_empty(),
        "Two prompts sharing a turn ID are not proof of which prompted the reply"
    );
    Ok(())
}

#[test]
fn pages_keep_every_citation_and_reject_moving_or_mismatched_review_cursors() -> Result<()> {
    let f = Fixture::new()?;
    // At 340 UTF-8 bytes the excerpt cuts through the second crab. Escaping
    // the control characters also makes the byte budget stricter than the
    // row quota. Neither should truncate or skip any exact citation.
    let stderr = format!("🦀{}🦀", "\u{2}".repeat(335));
    let expected = (0..54)
        .map(|i| {
            f.activity(
                0,
                Origin::Run,
                "checks",
                &["fixture-check", &i.to_string()],
                Evidence {
                    stderr: stderr.clone(),
                    ..exit(i % 2)
                },
                (START + i as i64 + 1, START + i as i64 + 1),
            )
        })
        .collect::<Result<BTreeSet<String>>>()?;
    let mut report = f.review(Some(0), Some(END), None)?;
    let first_cursor = report
        .next_cursor
        .clone()
        .context("missing initial next page")?;
    let identity = report.report_id.clone();
    let mut actual = BTreeSet::new();
    loop {
        assert_eq!(report.report_id, identity);
        assert_eq!(report.total_items, expected.len());
        assert_eq!(report.offset, actual.len());
        assert!(
            serde_json::to_vec(&report)?.len() < 64 * 1024,
            "An oversized response would fail on the MCP transport"
        );
        for item in report.items {
            assert!(item.text.contains("🦀"), "Invalid Unicode clipping");
            assert!(actual.insert(item.key), "Repeated review item");
        }
        let Some(cursor) = report.next_cursor else {
            break;
        };
        report = f.review(Some(0), Some(END), Some(&cursor))?;
    }
    assert_eq!(actual, expected);
    assert!(f.review(Some(1), Some(END), Some(&first_cursor)).is_err());
    assert!(f.review(None, Some(END), Some(&first_cursor)).is_err());
    assert!(f.review(Some(0), None, Some(&first_cursor)).is_err());
    assert!(f.review(Some(0), Some(END), Some("w1.0.00000")).is_err());
    f.run(0, "new", &["another-event"], 2, (START + 52, START + 53))?;
    assert!(f.review(Some(0), Some(END), Some(&first_cursor)).is_err());
    Ok(())
}

fn checked(output: Output) -> Result<Value> {
    anyhow::ensure!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(serde_json::from_slice(&output.stdout)?)
}

#[test]
fn cli_exports_the_complete_private_report_and_does_not_replace_existing_files() -> Result<()> {
    let f = Fixture::new()?;
    let expected = (0..27)
        .map(|i| {
            f.run(
                0,
                "checks",
                &["ci", &i.to_string()],
                0,
                (START + i + 1, START + i + 1),
            )
        })
        .collect::<Result<BTreeSet<String>>>()?;
    f.run(1, "private", &[PRIVATE], 1, (START + 1, START + 2))?;
    let start = START.to_string();
    let end = END.to_string();
    let base = [
        "review",
        "--project",
        &f.projects[0],
        "--since-ms",
        &start,
        "--until-ms",
        &end,
        "--json",
    ];
    let first = checked(f.cli().args(base).output()?)?;
    assert_eq!(first["known_before_ms"], END);
    assert!(first["next_cursor"].is_string());
    let path = f.tmp.path().join("review.json");
    let saved = checked(f.cli().args(base).arg("--save").arg(&path).output()?)?;
    let bytes = fs::read(&path)?;
    let file: Value = serde_json::from_slice(&bytes)?;
    assert_eq!(file["report_id"], first["report_id"]);
    assert_eq!(file["items"], saved["items"]);
    assert_eq!(file["total_items"], expected.len());
    assert!(file["next_cursor"].is_null());
    let keys = file["items"]
        .as_array()
        .context("missing saved review items")?
        .iter()
        .map(|value| value["key"].as_str().unwrap().to_owned())
        .collect::<BTreeSet<_>>();
    assert_eq!(keys, expected);
    assert!(!file.to_string().contains(PRIVATE));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(&path)?.permissions().mode() & 0o077,
            0,
            "The saved review was accessible to other users"
        );
    }

    f.run(0, "checks", &["new", "check"], 2, (START + 50, START + 50))?;
    let second = f.cli().args(base).arg("--save").arg(&path).output()?;
    assert!(!second.status.success());
    assert_eq!(
        fs::read(path)?,
        bytes,
        "Refused export changed the previous copy"
    );
    Ok(())
}

struct Mcp {
    child: Child,
    input: ChildStdin,
    responses: Receiver<Result<Value>>,
    id: u64,
}

impl Mcp {
    fn start(command: &mut Command) -> Result<Self> {
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        let input = child.stdin.take().context("MCP stdin")?;
        let stdout = child.stdout.take().context("MCP stdout")?;
        let (send, responses) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let message = line
                    .map_err(anyhow::Error::from)
                    .and_then(|line| Ok(serde_json::from_str(&line)?));
                if send.send(message).is_err() {
                    break;
                }
            }
        });
        let mut session = Self {
            child,
            input,
            responses,
            id: 0,
        };
        let opened = session.request(
            "initialize",
            json!({
                "protocolVersion":"2025-11-25","capabilities":{},
                "clientInfo":{"name":"dated-review-fixture","version":"1"}
            }),
        )?;
        assert_eq!(opened["result"]["protocolVersion"], "2025-11-25");
        writeln!(
            session.input,
            "{}",
            json!({"jsonrpc":"2.0","method":"notifications/initialized"})
        )?;
        Ok(session)
    }

    fn request(&mut self, method: &str, params: Value) -> Result<Value> {
        self.id += 1;
        writeln!(
            self.input,
            "{}",
            json!({
                "jsonrpc":"2.0","id":self.id,"method":method,"params":params
            })
        )?;
        let response = self.responses.recv_timeout(Duration::from_secs(10))??;
        assert_eq!(response["id"], self.id);
        Ok(response)
    }

    fn call(&mut self, name: &str, args: Value) -> Result<Value> {
        self.request("tools/call", json!({"name":name,"arguments":args}))
    }
}

impl Drop for Mcp {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn mcp_review_matches_cli_without_scope_expansion_or_state_writes() -> Result<()> {
    let f = Fixture::new()?;
    let saved = f.record(
        0,
        RecordKind::Decision,
        accepted("Keep a backup"),
        START + 1,
    )?;
    let private = f.record(1, RecordKind::Decision, accepted(PRIVATE), START + 1)?;
    let delayed = f.run(0, "work", &["check", "timeout"], 1, (START + 2, END + 1))?;
    let files = [
        f.journal_dir().join("journal.sqlite"),
        f.workspace.root().join("library.sqlite"),
    ];
    let before = files
        .iter()
        .map(fs::read)
        .collect::<std::io::Result<Vec<_>>>()?;
    let start = START.to_string();
    let end = END.to_string();
    let base = ["review", "--since-ms", &start, "--until-ms", &end, "--json"];
    let scoped = checked(
        f.cli()
            .args(base)
            .args(["--project", &f.projects[0]])
            .output()?,
    )?;
    let all = checked(f.cli().args(base).arg("--all").output()?)?;
    assert!(all.to_string().contains(PRIVATE));
    assert!(
        !f.cli().args(base).output()?.status.success(),
        "A CLI invocation outside linked folders cannot infer all-project scope"
    );
    let mut mcp = Mcp::start(f.cli().args(["recall", "mcp", "--project", &f.projects[0]]))?;
    let tools = mcp.request("tools/list", json!({}))?;
    let tool = tools["result"]["tools"]
        .as_array()
        .and_then(|all| all.iter().find(|t| t["name"] == "review_work"))
        .context("MCP review_work is not registered")?;
    assert_eq!(tool["annotations"]["readOnlyHint"], true);
    let report = mcp.call("review_work", json!({"since_ms":START,"until_ms":END}))?;
    assert_eq!(report["result"]["isError"], false, "{report}");
    assert_eq!(report["result"]["structuredContent"], scoped);
    assert_eq!(scoped["items"][0]["key"], key(&saved));
    let late = mcp.call(
        "review_work",
        json!({"since_ms":START,"until_ms":END,"include_late":true}),
    )?;
    assert_eq!(late["result"]["isError"], false, "{late}");
    let late_cli = checked(
        f.cli()
            .args(base)
            .args(["--project", &f.projects[0], "--include-late"])
            .output()?,
    )?;
    assert_eq!(late["result"]["structuredContent"], late_cli);
    assert!(late_cli.to_string().contains(&delayed));
    let sig = json!({"since_ms":START,"until_ms":END});
    for (field, invalid) in [
        ("project", json!(f.projects[1])),
        ("all_projects", json!(true)),
        ("known_before_ms", json!(END - 1)),
        ("cursor", json!("invalid")),
    ] {
        let mut request = sig.clone();
        request[field] = invalid;
        let denied = mcp.call("review_work", request)?;
        assert!(
            denied["result"]["isError"] == true || !denied["error"].is_null(),
            "{denied}"
        );
        assert!(!denied.to_string().contains(PRIVATE));
    }
    let denied = mcp.call("read_evidence", json!({"key":key(&private)}))?;
    assert!(
        denied["result"]["isError"] == true || !denied["error"].is_null(),
        "{denied}"
    );
    assert!(!denied.to_string().contains(PRIVATE));
    drop(mcp);
    assert_eq!(
        files
            .iter()
            .map(fs::read)
            .collect::<std::io::Result<Vec<_>>>()?,
        before,
        "Read-only reviews rewrote local state"
    );
    Ok(())
}

#[test]
fn earlier_approval_never_reactivates_after_its_approved_replacement_becomes_draft() -> Result<()> {
    let f = Fixture::new()?;
    let first = f.record(
        0,
        RecordKind::Decision,
        accepted("Require one reviewer"),
        START + 1,
    )?;
    let candidate = f.record(
        0,
        RecordKind::Decision,
        RecordInput {
            supersedes: Some(first.id.clone()),
            status: RecordStatus::Proposed,
            ..accepted("Require two reviewers")
        },
        START + 2,
    )?;
    let second = f.record(
        0,
        RecordKind::Decision,
        RecordInput {
            record_id: Some(candidate.id.clone()),
            expected_version_id: Some(candidate.version_id.clone()),
            ..accepted("Require two reviewers")
        },
        END + 1,
    )?;
    let draft = f.record(
        0,
        RecordKind::Decision,
        RecordInput {
            record_id: Some(second.id.clone()),
            expected_version_id: Some(second.version_id.clone()),
            status: RecordStatus::Proposed,
            ..accepted("Reconsider two reviewers")
        },
        END + 2,
    )?;
    let strict = f.review(Some(0), Some(END), None)?;
    assert!(row(&strict, &key(&first))?.active);
    assert!(!row(&strict, &key(&candidate))?.active);
    assert_eq!(strict.totals.decisions, 1);

    let project = &f.projects[0];
    let after_downgrade = f.review(Some(0), None, None)?;
    assert_eq!(
        after_downgrade.totals.decisions, 0,
        "An approval made later remains authoritative evidence of retirement"
    );
    let former = row(&after_downgrade, &key(&first))?;
    assert!(!former.active);
    assert!(former.links.iter().any(|link| link.key == key(&second)));
    assert_eq!(
        row(&after_downgrade, &key(&draft))?.replaces_key,
        Some(key(&first))
    );

    assert_eq!(
        f.workspace
            .get_project_record(project, &first.id, None)?
            .status,
        RecordStatus::Superseded,
    );
    assert_eq!(
        f.workspace
            .get_project_record(project, &first.id, Some(&first.version_id))?,
        first,
    );
    let refused = f
        .workspace
        .record_project(
            project,
            RecordKind::Decision,
            RecordInput {
                record_id: Some(first.id.clone()),
                expected_version_id: Some(first.version_id.clone()),
                ..accepted("Restore retired one-reviewer policy")
            },
            "Fixture operator",
        )
        .expect_err("re-approval uses a new decision identity");
    assert!(refused.to_string().contains("cannot be reactivated"));
    let resume = || -> Result<Value> {
        let journal = Journal::open_read_only(&f.journal_dir())?;
        let answer = recall::execute_local(
            Some(&journal),
            Some(f.workspace.root()),
            &Request::Resume {
                project: project.clone(),
                cursor: None,
            },
            false,
        )?;
        Ok(serde_json::to_value(answer)?)
    };
    assert_eq!(resume()?["decisions"], json!([]));
    let third = f.record(
        0,
        RecordKind::Decision,
        RecordInput {
            supersedes: Some(draft.id.clone()),
            ..accepted("Require three reviewers")
        },
        END + 3,
    )?;
    let corrected = f.review(Some(0), None, None)?;
    assert!(!row(&corrected, &key(&first))?.active);
    assert!(!row(&corrected, &key(&draft))?.active);
    assert!(row(&corrected, &key(&third))?.active);
    assert_eq!(corrected.totals.decisions, 1);
    let next = resume()?;
    assert_eq!(next["decisions"].as_array().unwrap().len(), 1);
    assert_eq!(next["decisions"][0]["key"], key(&third));
    assert_eq!(next["decisions"][0]["replaces_key"], key(&draft));
    Ok(())
}

#[test]
fn abandoning_a_proposal_never_retires_its_predecessor() -> Result<()> {
    let f = Fixture::new()?;
    let first = f.record(
        0,
        RecordKind::Decision,
        accepted("Require one reviewer"),
        START + 1,
    )?;
    f.record(
        0,
        RecordKind::Decision,
        RecordInput {
            supersedes: Some(first.id.clone()),
            status: RecordStatus::Superseded,
            ..accepted("Abandoned two-reviewer proposal")
        },
        START + 2,
    )?;
    let page = f.review(Some(0), Some(END), None)?;
    assert_eq!(page.totals.decisions, 1);
    assert!(row(&page, &key(&first))?.active);
    assert_eq!(
        f.workspace
            .get_project_record(&f.projects[0], &first.id, None)?
            .status,
        RecordStatus::Accepted,
    );
    Ok(())
}
