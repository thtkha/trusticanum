use anyhow::Result;
use rusty_knowledge::{
    journal::{Evidence, Journal, Origin},
    projects::{RecordInput, RecordKind, RecordStatus},
    recall::{self, Category, Request, Response},
    search::SearchMode,
    workspace::Workspace,
};
use std::{fs, path::Path};

fn capture(
    j: &mut Journal,
    folder: &Path,
    id: &str,
    at: i64,
    text: &str,
    exit: i32,
) -> Result<String> {
    let c = j.prepare(
        folder,
        Origin::Record {
            source_id: id.into(),
            source_sequence: Some(at),
            occurred_at_ms: Some(at),
        },
        "incident".into(),
        Some("CI".into()),
        &["verify".into()],
    )?;
    let receipt = j.finish(
        c,
        Evidence {
            stderr: text.into(),
            exit_code: Some(exit),
            ..Default::default()
        },
    )?;
    Ok(format!("event:{}", receipt.event_id))
}

fn find(project: Option<&str>, query: &str, mode: SearchMode) -> Request {
    Request::Find {
        project: project.map(str::to_owned),
        query: query.into(),
        limit: 5,
        mode,
        category: None,
    }
}

fn capture_command(
    journal: &mut Journal,
    folder: &Path,
    argv: &[&str],
    outcome: Evidence,
) -> Result<String> {
    let args: Vec<_> = argv.iter().map(|arg| (*arg).into()).collect();
    let command = journal.prepare(folder, Origin::Run, "dogfood".into(), None, &args)?;
    let result = journal.finish(command, outcome)?;
    Ok(format!("event:{}", result.event_id))
}

fn read(project: &str, key: &str, offset: usize) -> Request {
    Request::Read {
        project: Some(project.into()),
        key: key.into(),
        offset,
    }
}

#[test]
fn a_recorded_successful_lookup_is_not_its_own_answer() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let folder = tmp.path().join("checkout");
    fs::create_dir(&folder)?;
    let mut journal = Journal::init(&tmp.path().join("journal"), "lab", vec![])?;
    journal.link(&folder, Some("p"))?;
    let question = "When do we publish?";
    let argv = &[
        "/opt/bin/trusticanum",
        "--library=/tmp/lib",
        "find",
        question,
    ];
    let lookup = capture_command(
        &mut journal,
        &folder,
        argv,
        Evidence {
            stdout: r#"{"results":[]}"#.into(),
            exit_code: Some(0),
            ..Default::default()
        },
    )?;
    let run = |q| recall::execute_local(Some(&journal), None, &q, false);
    for mode in [
        SearchMode::Keyword,
        SearchMode::Hybrid,
        SearchMode::Semantic,
    ] {
        let Response::Matches {
            results,
            examined,
            excluded_lookups,
            ..
        } = run(find(Some("p"), question, mode))?
        else {
            panic!()
        };
        assert!(
            results.is_empty(),
            "Search matched its own prior invocation"
        );
        assert_eq!(examined, 0);
        assert_eq!(excluded_lookups, 1);
    }

    let mut activity = find(Some("p"), question, SearchMode::Keyword);
    if let Request::Find { category, .. } = &mut activity {
        *category = Some(Category::Activity);
    }
    for request in [
        activity,
        find(Some("p"), &lookup, SearchMode::Keyword),
        find(
            Some("p"),
            lookup.strip_prefix("event:").unwrap(),
            SearchMode::Keyword,
        ),
    ] {
        let Response::Matches {
            results,
            excluded_lookups,
            ..
        } = run(request)?
        else {
            panic!()
        };
        assert_eq!(results[0].key, lookup);
        assert_eq!(excluded_lookups, 0);
    }
    let Response::Evidence { text, .. } = run(read("p", &lookup, 0))? else {
        panic!()
    };
    assert!(text.contains(question) && text.contains(r#"{"results":[]}"#));
    let Response::Browse { items, .. } = run(Request::Browse {
        project: "p".into(),
        category: None,
        offset: 0,
    })?
    else {
        panic!()
    };
    assert_eq!(items[0].key, lookup);
    let Response::Timeline { items, .. } = run(Request::Timeline {
        project: Some("p".into()),
        since_ms: None,
        until_ms: None,
        source: None,
        device_id: None,
        session_id: None,
        query: None,
        cursor: None,
        limit: 5,
        oldest_first: false,
    })?
    else {
        panic!()
    };
    assert_eq!(items[0].hit.key, lookup);

    let mut keys = std::collections::BTreeSet::new();
    for (argv, exit_code, message) in [
        (
            &["trusticanum", "find", "--all", question][..],
            23,
            "failed lookup",
        ),
        (&["find", "home", "-name", question], 0, "ordinary command"),
        (&["trusticanum", "library", "snapshots"], 0, question),
    ] {
        keys.insert(capture_command(
            &mut journal,
            &folder,
            argv,
            Evidence {
                exit_code: Some(exit_code),
                stderr: message.into(),
                ..Default::default()
            },
        )?);
    }
    let Response::Matches {
        excluded_lookups,
        examined,
        results,
        ..
    } = recall::execute_local(
        Some(&journal),
        None,
        &find(Some("p"), question, SearchMode::Keyword),
        false,
    )?
    else {
        panic!()
    };
    assert_eq!((excluded_lookups, examined), (1, 3));
    assert_eq!(
        results
            .into_iter()
            .map(|r| r.key)
            .collect::<std::collections::BTreeSet<_>>(),
        keys
    );
    Ok(())
}

#[test]
fn old_decision_and_original_failure_are_linked_and_scoped_before_ranking() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    let workspace = Workspace::init(&root.join("library"))?;
    let mut device = Journal::open_or_setup(&root.join("activity"))?;
    let mut ids = Vec::new();
    for folder in ["gateway", "billing"] {
        let path = root.join(folder);
        fs::create_dir(&path)?;
        let p = workspace.create_project_with_directory(folder, "", Some(&path), None)?;
        workspace.approve_project(&mut device, &p.id, &path)?;
        ids.push(p.id);
    }
    let failure = capture(
        &mut device,
        &root.join("gateway"),
        "trial",
        11,
        "redis failover: customer sign-in expired",
        23,
    )?;
    let fixed = capture(
        &mut device,
        &root.join("gateway"),
        "fix",
        17,
        "retry passed",
        0,
    )?;
    let other = capture(
        &mut device,
        &root.join("billing"),
        "other",
        19,
        "redis failover: PRIVATE-ELSEWHERE",
        23,
    )?;
    let doc_path = root.join("gateway").join("policy.md");
    fs::write(&doc_path, "# Login policy\n\nRedis failover runbook")?;
    let doc = workspace.register_file(&doc_path, None)?;
    let old = workspace.record_project(
        &ids[0],
        RecordKind::Decision,
        RecordInput {
            title: "Use a durable session store".into(),
            summary: "Move authentication to the primary database".into(),
            rationale: "Redis failover invalidated live sessions.".into(),
            references: vec![failure.clone(), fixed.clone()],
            status: RecordStatus::Accepted,
            ..Default::default()
        },
        "owner",
    )?;
    for i in 0..65 {
        workspace.record_project(
            &ids[0],
            RecordKind::Iteration,
            RecordInput {
                title: format!("Friday packaging {i}"),
                summary: "Verified another build".into(),
                ..Default::default()
            },
            "owner",
        )?;
    }
    let run = |request: Request| recall::execute(&device, Some(workspace.root()), &request);
    let Response::Matches {
        results, examined, ..
    } = run(find(Some(&ids[0]), "redis failover", SearchMode::Keyword))?
    else {
        panic!()
    };
    assert!(examined >= 69);
    let decision = format!("record:{}", old.version_id);
    assert!(results.iter().any(|r| r.key == decision));
    assert!(results.iter().any(|r| r.key == failure));
    let section = results
        .iter()
        .find(|r| r.document_id.as_ref() == Some(&doc.id))
        .unwrap();
    assert!(
        results
            .iter()
            .all(|r| r.project_id.as_ref() == Some(&ids[0]) && !r.excerpt.contains("PRIVATE"))
    );
    for key in [&decision, &failure, &section.key] {
        assert!(run(read(&ids[1], key, 0)).is_err());
    }
    assert!(run(read(&ids[0], &other, 0)).is_err());
    let Response::Evidence { related, text, .. } = run(read(&ids[0], &failure, 0))? else {
        panic!()
    };
    assert!(text.contains("exit 23") && text.contains("customer sign-in expired"));
    assert!(
        related
            .iter()
            .any(|r| r.key == decision && r.relation == "referenced by")
    );
    assert!(
        related
            .iter()
            .any(|r| r.key == fixed && r.relation == "same session")
    );
    assert!(!related.iter().any(|r| r.key == other));
    let Response::Evidence { related, .. } = run(read(&ids[0], &decision, 0))? else {
        panic!()
    };
    assert!(related.iter().any(|r| r.key == failure));
    let Response::Projects { projects, .. } = run(Request::Projects {
        project: Some(ids[0].clone()),
        offset: 0,
    })?
    else {
        panic!()
    };
    assert_eq!(projects.len(), 1);
    assert_eq!(
        (
            projects[0].events,
            projects[0].records,
            projects[0].documents
        ),
        (2, 66, 1)
    );
    assert_eq!(
        (projects[0].earliest_event_ms, projects[0].latest_event_ms),
        (Some(11), Some(17))
    );
    let followup = workspace.record_project(
        &ids[0],
        RecordKind::Iteration,
        RecordInput {
            title: "Complete migration".into(),
            summary: "Verify post-cutover behavior".into(),
            references: vec![old.id.clone(), other.clone()],
            ..Default::default()
        },
        "owner",
    )?;
    let followup = format!("record:{}", followup.version_id);
    let Response::Evidence { related, .. } = run(read(&ids[0], &followup, 0))? else {
        panic!()
    };
    assert!(related.iter().any(|r| r.key == decision));
    assert!(!related.iter().any(|r| r.key == other));
    let Response::Evidence { related, .. } = run(read(&ids[0], &decision, 0))? else {
        panic!()
    };
    assert!(related.iter().any(|r| r.key == followup));
    let mut keys = std::collections::BTreeSet::new();
    let mut at = 0;
    loop {
        let Response::Browse { items, next_offset } = run(Request::Browse {
            project: ids[0].clone(),
            category: None,
            offset: at,
        })?
        else {
            panic!()
        };
        for item in items {
            assert!(keys.insert(item.key));
        }
        let Some(next) = next_offset else { break };
        assert_eq!(next, at + 20);
        at = next;
    }
    assert_eq!(keys.len(), 70);
    assert!(
        run(Request::Browse {
            project: ids[0].clone(),
            category: None,
            offset: usize::MAX
        })
        .is_err()
    );
    Ok(())
}

#[test]
fn large_scope_ranks_the_last_source_and_browse_does_not_repeat_pages() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let workspace = Workspace::init(&tmp.path().join("library"))?;
    let folder = tmp.path().join("docs");
    fs::create_dir(&folder)?;
    let project = workspace.create_project_with_directory("Drills", "", Some(&folder), None)?;
    let path = folder.join("History.md");
    let mut body: String = (0..4350)
        .map(|i| format!("## Weekly verification {i}\nNormal heartbeat.\n\n"))
        .collect();
    body.push_str("## Last verification\nNormal heartbeat missing: ALBATROSS-829.\n");
    fs::write(&path, body)?;
    workspace.register_file(&path, None)?;
    let mut journal = Journal::init(&tmp.path().join("journal"), "lab", vec![])?;
    journal.link(&folder, Some(&project.id))?;
    let question = "normal heartbeat ALBATROSS 829";
    let lookup = capture_command(
        &mut journal,
        &folder,
        &["trusticanum", "find", question],
        Evidence {
            exit_code: Some(0),
            stdout: r#"{"results":[]}"#.into(),
            ..Default::default()
        },
    )?;
    let run = |q| recall::execute_local(Some(&journal), Some(workspace.root()), &q, false);
    let Response::Matches {
        results,
        examined,
        excluded_lookups,
        ..
    } = run(find(Some(&project.id), question, SearchMode::Keyword))?
    else {
        panic!()
    };
    assert!(examined > 4096);
    assert_eq!(excluded_lookups, 1);
    assert!(results.iter().all(|hit| hit.key != lookup));
    assert!(results[0].excerpt.contains("ALBATROSS-829"));
    let Response::Browse { items, next_offset } = run(Request::Browse {
        project: project.id,
        category: Some(Category::Documents),
        offset: examined - 7,
    })?
    else {
        panic!()
    };
    assert_eq!(next_offset, None);
    assert_eq!(items.len(), 7);
    assert_eq!(items.last().unwrap().key, results[0].key);
    Ok(())
}

#[test]
fn unicode_streams_literal_lookup_and_invalid_requests_do_not_need_a_library() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let folder = temp.path().join("work");
    fs::create_dir(&folder)?;
    let mut j = Journal::init(&temp.path().join("private"), "lab", vec![])?;
    j.link(&folder, Some("p"))?;
    let raw = format!("{}\nÉchec E-420: 🧪 final output", "🦀".repeat(9000));
    let key = capture(&mut j, &folder, "one", 123, &raw, 1)?;
    let run = |q| recall::execute(&j, None, &q);
    let mut text = String::new();
    let mut at = 0;
    loop {
        let Response::Evidence {
            text: part,
            next_offset,
            ..
        } = run(read("p", &key, at))?
        else {
            panic!()
        };
        text.push_str(&part);
        let Some(next) = next_offset else {
            break;
        };
        assert_eq!(next, text.chars().count());
        at = next;
    }
    assert!(text.contains(&raw));
    let Response::Matches { results, .. } =
        run(find(Some("p"), "échec E-420", SearchMode::Keyword))?
    else {
        panic!()
    };
    assert_eq!(results[0].key, key);
    assert!(results[0].excerpt.contains("Échec E-420"));
    for q in [
        read("p", &key, usize::MAX),
        read("p", "../../secret", 0),
        find(Some(""), "q", SearchMode::Keyword),
        find(None, " ", SearchMode::Keyword),
        find(None, "bad\0query", SearchMode::Keyword),
    ] {
        assert!(run(q).is_err());
    }
    let Response::Matches { results, .. } = run(find(
        None,
        "Do we provision coral aquariums?",
        SearchMode::Keyword,
    ))?
    else {
        panic!()
    };
    assert!(results.is_empty());
    assert!(!temp.path().join("private/recall-v1.sqlite").exists());
    Ok(())
}

#[test]
fn a_history_search_preserves_versions_and_restricts_categories() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let workspace = Workspace::init(&tmp.path().join("library"))?;
    let p = workspace.create_project("Plans", "")?;
    let original = workspace.record_project(
        &p.id,
        RecordKind::Decision,
        RecordInput {
            title: "Maximum delay".into(),
            summary: "We tried backoff".into(),
            rationale: "Retry budgét failed".into(),
            ..Default::default()
        },
        "developer",
    )?;
    let replacement = workspace.record_project(
        &p.id,
        RecordKind::Decision,
        RecordInput {
            record_id: Some(original.id),
            expected_version_id: Some(original.version_id.clone()),
            title: "Faster timeout".into(),
            summary: "Lower latency".into(),
            rationale: "Tested against real clients".into(),
            ..Default::default()
        },
        "developer",
    )?;
    let run = |r| recall::execute_local(None, Some(workspace.root()), &r, false);
    let mut req = find(Some(&p.id), "retry budgét", SearchMode::Keyword);
    let Response::Matches { results, .. } = run(req.clone())? else {
        panic!()
    };
    assert_eq!(results.len(), 1);
    assert!(results[0].location.contains("earlier version"));
    let Response::Evidence { related, text, .. } = run(read(&p.id, &results[0].key, 0))? else {
        panic!()
    };
    assert!(text.contains("Retry budgét failed"));
    assert_eq!(related[0].key, format!("record:{}", replacement.version_id));
    if let Request::Find { category, .. } = &mut req {
        *category = Some(Category::Documents);
    }
    let Response::Matches { results, .. } = run(req)? else {
        panic!()
    };
    assert!(results.is_empty());
    Ok(())
}

#[test]
fn hybrid_cites_evidence_without_creating_a_permanent_model_or_writing_as_mcp() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().join("private");
    let folder = tmp.path().join("checkout");
    fs::create_dir(&folder)?;
    let mut journal = Journal::init(&root, "lab", vec![])?;
    journal.link(&folder, Some("p"))?;
    let target = capture(
        &mut journal,
        &folder,
        "one",
        10,
        "Customers were unexpectedly signed out when their authentication sessions expired",
        23,
    )?;
    capture(
        &mut journal,
        &folder,
        "two",
        11,
        "Package version increased. Builds successful.",
        0,
    )?;
    let lookup = capture_command(
        &mut journal,
        &folder,
        &[
            "trusticanum",
            "find",
            "Why did users suddenly get logged out of their authentication sessions?",
        ],
        Evidence {
            exit_code: Some(0),
            ..Default::default()
        },
    )?;
    let req = find(Some("p"), "authentication sessions", SearchMode::Hybrid);
    let Response::Matches {
        results,
        semantic_coverage,
        excluded_lookups,
        effective_mode,
        fallback_reason,
        ..
    } = recall::execute_local(Some(&journal), None, &req, false)?
    else {
        panic!()
    };
    assert_eq!(results[0].key, target);
    assert_eq!(excluded_lookups, 1);
    assert!(results.iter().all(|r| r.key != lookup));
    assert!(!root.join("recall-v1.sqlite").exists());
    assert!(!root.join("models").exists());
    if cfg!(feature = "inference") {
        assert_eq!(effective_mode, SearchMode::Hybrid, "{fallback_reason:?}");
        assert_eq!(semantic_coverage, 2);
        let q = find(
            Some("p"),
            "Why did users suddenly get logged out?",
            SearchMode::Semantic,
        );
        let Response::Matches { results, .. } = recall::execute(&journal, None, &q)? else {
            panic!()
        };
        assert_eq!(results.first().map(|r| &r.key), Some(&target));
        assert!(results.iter().all(|r| r.key != lookup));
        let db = rusqlite::Connection::open(root.join("recall-v1.sqlite"))?;
        let entries = || {
            db.query_row("SELECT count(*) FROM embeddings", [], |row| {
                row.get::<_, i64>(0)
            })
        };
        assert_eq!(entries()?, 2);
        // A bad disposable cache entry cannot change a reference or strand
        // a search. The full canonical event is still the source of truth.
        db.execute("UPDATE embeddings SET vector=X'0000'", [])?;
        let Response::Matches {
            results,
            semantic_coverage,
            ..
        } = recall::execute(&journal, None, &q)?
        else {
            panic!()
        };
        assert_eq!(semantic_coverage, 2);
        assert_eq!(results[0].key, target);
        journal.pause(true)?;
        let review = journal.delete_local(None)?;
        assert_eq!(entries()?, 2);
        assert_eq!(
            journal
                .delete_local(Some(&review.confirmation.unwrap()))?
                .deleted,
            3
        );
        assert_eq!(entries()?, 0);
    } else {
        assert_eq!(semantic_coverage, 0);
        assert!(fallback_reason.is_some());
        assert_eq!(effective_mode, SearchMode::Keyword);
        assert!(
            recall::execute(&journal, None, &find(None, "version", SearchMode::Semantic)).is_err()
        );
    }
    Ok(())
}

#[test]
fn identical_passages_do_not_hide_different_outcomes_or_trailing_errors() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let folder = tmp.path().join("checkout");
    fs::create_dir(&folder)?;
    let mut journal = Journal::init(&tmp.path().join("journal"), "lab", vec![])?;
    journal.link(&folder, Some("p"))?;
    let log = format!("COMPILING {}", "x ".repeat(500));
    let old = capture(&mut journal, &folder, "old", 10, &log, 23)?;
    capture(&mut journal, &folder, "retry", 11, &log, 23)?;
    let success = capture(&mut journal, &folder, "ok", 12, &log, 0)?;
    let new = capture(
        &mut journal,
        &folder,
        "otherwise",
        13,
        &format!("{log} fatal"),
        23,
    )?;
    let Response::Matches {
        results, examined, ..
    } = recall::execute(
        &journal,
        None,
        &find(None, "compiling", SearchMode::Keyword),
    )?
    else {
        panic!()
    };
    assert_eq!(examined, 4);
    assert_eq!(results.len(), 3);
    assert!(results.iter().any(|r| r.key == old && r.occurrences == 2));
    assert!(results.iter().any(|r| r.key == success));
    assert!(results.iter().any(|r| r.key == new));
    let text = format!(
        "{} unicode-tail-target {}",
        "İ".repeat(1200),
        " ".repeat(600)
    );
    capture(&mut journal, &folder, "unicode", 14, &text, 0)?;
    let Response::Matches { results, .. } = recall::execute(
        &journal,
        None,
        &find(None, "unicode-tail-target", SearchMode::Keyword),
    )?
    else {
        panic!()
    };
    assert!(results[0].excerpt.contains("unicode-tail-target"));
    Ok(())
}
