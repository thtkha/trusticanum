use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
    process::{Child, ChildStdin, Command, Output, Stdio},
    sync::mpsc::{self, Receiver},
    time::Duration,
};

use anyhow::{Context, Result};
use rusty_knowledge::{
    journal::{Evidence, Journal, Origin},
    projects::{ProjectRecord, RecordCapture, RecordInput, RecordKind, RecordStatus},
    recall::{self, Request, Response},
    workspace::Workspace,
};
use serde_json::{Value, json};

struct Fixture {
    tmp: tempfile::TempDir,
    workspace: Workspace,
    projects: Vec<String>,
}

impl Fixture {
    fn new() -> Result<Self> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        let workspace = Workspace::init(&root.join("library"))?;
        let mut journal = Journal::init(&root.join("journal"), "resume-test", vec![])?;
        let mut projects = Vec::new();
        for name in ["gateway", "billing"] {
            let folder = root.join(name);
            fs::create_dir(&folder)?;
            let project = workspace.create_project_with_directory(name, "", Some(&folder), None)?;
            workspace.approve_project(&mut journal, &project.id, &folder)?;
            projects.push(project.id);
        }
        Ok(Self {
            tmp,
            workspace,
            projects,
        })
    }

    fn root(&self) -> &Path {
        self.tmp.path()
    }

    fn command(&self, cwd: &Path) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_trusticanum"));
        cmd.env_clear()
            .env("HOME", self.root())
            .env("XDG_STATE_HOME", self.root().join("state"))
            .env("XDG_DATA_HOME", self.root().join("data"))
            .env("XDG_CACHE_HOME", self.root().join("cache"))
            .env("TRUSTICANUM_JOURNAL", self.root().join("journal"))
            .env("TRUSTICANUM_LIBRARY", self.workspace.root())
            .current_dir(cwd);
        cmd
    }

    fn cli(&self, args: &[&str]) -> Result<Output> {
        Ok(self.command(self.root()).args(args).output()?)
    }

    fn brief(&self, project: usize, cursor: Option<&str>) -> Result<Value> {
        let journal = Journal::open_read_only(&self.root().join("journal"))?;
        let response = recall::execute_local(
            Some(&journal),
            Some(self.workspace.root()),
            &Request::Resume {
                project: self.projects[project].clone(),
                cursor: cursor.map(str::to_owned),
            },
            false,
        )?;
        Ok(serde_json::to_value(response)?)
    }

    fn save(&self, project: usize, kind: RecordKind, input: RecordInput) -> Result<ProjectRecord> {
        self.workspace
            .record_project(&self.projects[project], kind, input, "Fixture operator")
    }

    fn measure(&self, session: &str, argv: &[&str], code: i32) -> Result<String> {
        self.measure_on(&self.root().join("journal"), session, argv, code)
    }

    fn measure_on(&self, dir: &Path, session: &str, argv: &[&str], code: i32) -> Result<String> {
        let out = self
            .command(&self.root().join("gateway"))
            .env("TRUSTICANUM_JOURNAL", dir)
            .args(["journal", "run", "--session", session, "--"])
            .args(argv)
            .output()?;
        assert_eq!(
            out.status.code(),
            Some(code),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let journal = Journal::open_read_only(dir)?;
        let page = journal.list(Some(&self.projects[0]), None, None, 1)?;
        let event = &page.events[0];
        assert_eq!(event.header.session_id, session);
        assert_eq!(event.exit_code, Some(code));
        Ok(format!("event:{}", event.header.event_id))
    }
}

fn accepted(title: &str) -> RecordInput {
    RecordInput {
        title: title.into(),
        summary: "Use the reviewed approach for this project.".into(),
        rationale: "It preserves the original state.".into(),
        status: RecordStatus::Accepted,
        capture: Some(RecordCapture::AtTheTime),
        ..Default::default()
    }
}

fn key(record: &ProjectRecord) -> String {
    format!("record:{}", record.version_id)
}

fn rows<'a>(page: &'a Value, lane: &str) -> &'a [Value] {
    page[lane].as_array().expect("expected a resume lane")
}

#[test]
fn current_decisions_ignore_proposals_and_keep_exact_lineage() -> Result<()> {
    let lab = Fixture::new()?;
    let old = lab.save(0, RecordKind::Decision, accepted("Original approach"))?;
    let replacement = lab.save(
        0,
        RecordKind::Decision,
        RecordInput {
            supersedes: Some(old.id.clone()),
            ..accepted("Replacement approach")
        },
    )?;
    let current = lab.save(
        0,
        RecordKind::Decision,
        RecordInput {
            record_id: Some(replacement.id.clone()),
            expected_version_id: Some(replacement.version_id.clone()),
            verification: vec!["Observed that the original state was preserved.".into()],
            open_work: vec!["Rerun the off-host recovery drill.".into()],
            ..accepted("Replacement with recorded evidence")
        },
    )?;
    let draft = lab.save(
        0,
        RecordKind::Decision,
        RecordInput {
            title: "Speculative change".into(),
            summary: "Inferred from another thread; not approved.".into(),
            supersedes: Some(current.id.clone()),
            capture: Some(RecordCapture::Inferred),
            ..Default::default()
        },
    )?;
    let pending = lab.save(
        0,
        RecordKind::Iteration,
        RecordInput {
            title: "Recovery follow-up".into(),
            summary: "The receiver needs an independent check.".into(),
            open_work: vec!["Ask an operator to rehearse restore.".into()],
            ..Default::default()
        },
    )?;
    lab.save(
        0,
        RecordKind::Iteration,
        RecordInput {
            title: "Unrelated packaging check".into(),
            summary: "A different task passed.".into(),
            ..Default::default()
        },
    )?;
    let brief = lab.brief(0, None)?;
    assert_eq!(brief["action"], "resume");
    assert_eq!(brief["project_id"], lab.projects[0]);
    assert_eq!(brief["project_title"], "gateway");
    assert_eq!(
        rows(&brief, "decisions").len(),
        1,
        "A revision or proposal cannot change which accepted policy is current"
    );
    let decision = &brief["decisions"][0];
    assert_eq!(decision["key"], key(&current));
    assert_eq!(decision["status"], "accepted");
    assert_eq!(decision["earlier_key"], key(&replacement));
    assert_eq!(decision["replaces_key"], key(&old));
    assert_eq!(decision["open_work"], json!(current.open_work));
    assert_eq!(decision["verification"], json!(current.verification));
    let updates = rows(&brief, "updates");
    assert_eq!(updates[0]["key"], key(&pending), "Pending work was buried");
    let inferred = updates
        .iter()
        .find(|row| row["key"] == key(&draft))
        .context("Missing proposed decision")?;
    assert_eq!(inferred["status"], "proposed");
    assert_eq!(inferred["capture"], "inferred");
    assert_eq!(brief["coverage"]["accepted_decisions"], 1);
    assert_eq!(brief["coverage"]["other_current"], 3);
    assert_eq!(brief["coverage"]["superseded"], 1);
    assert_eq!(brief["coverage"]["versions_checked"], 6);
    Ok(())
}

#[test]
fn recent_record_revisions_cannot_bury_a_measured_failure() -> Result<()> {
    let lab = Fixture::new()?;
    let failure = lab.measure("smoke", &["/bin/sh", "-c", "exit 27"], 27)?;
    let mut revision = lab.save(0, RecordKind::Decision, accepted("Keep original evidence"))?;
    for i in 1..=150 {
        revision = lab.save(
            0,
            RecordKind::Decision,
            RecordInput {
                record_id: Some(revision.id),
                expected_version_id: Some(revision.version_id),
                ..accepted(&format!("Keep original evidence, revision {i}"))
            },
        )?;
    }
    let brief = lab.brief(0, None)?;
    assert_eq!(brief["coverage"]["versions_checked"], 151);
    assert_eq!(brief["coverage"]["events_checked"], 1);
    assert_eq!(brief["coverage"]["activity_limited"], false);
    assert_eq!(brief["attempts"][0]["key"], failure);
    assert_eq!(brief["decisions"][0]["key"], key(&revision));
    Ok(())
}

#[test]
fn clipped_prose_preserves_the_budget_all_citations_and_valid_unicode() -> Result<()> {
    let lab = Fixture::new()?;
    let mut expected = BTreeSet::new();
    let worst = format!("🦀{}🦀", "\u{2}".repeat(450));
    for n in 0..8 {
        let kind = if n < 4 {
            RecordKind::Decision
        } else {
            RecordKind::Iteration
        };
        let record = lab.save(
            0,
            kind,
            RecordInput {
                summary: worst.clone(),
                rationale: worst.clone(),
                open_work: vec![worst.clone(), worst.clone(), "Read the full record".into()],
                verification: vec![worst.clone()],
                ..accepted(&format!("Case {n} {}", "\u{2}".repeat(185)))
            },
        )?;
        expected.insert(key(&record));
    }
    let brief = lab.brief(0, None)?;
    assert!(serde_json::to_vec(&brief)?.len() <= 16 * 1024);
    for card in rows(&brief, "decisions")
        .iter()
        .chain(rows(&brief, "updates"))
    {
        assert!(expected.remove(card["key"].as_str().unwrap()));
        assert_eq!(card["clipped"], true);
        assert!(card["summary"].as_str().unwrap().starts_with('🦀'));
        assert_eq!(card["status"], "accepted");
    }
    assert!(expected.is_empty());
    Ok(())
}

#[test]
fn noisy_successes_do_not_impersonate_a_measured_retry() -> Result<()> {
    let lab = Fixture::new()?;
    let pad = "prefix".repeat(36);
    let predicate = "test -e retry.ready || { echo 'retry fixture: marker missing' >&2; exit 23; }";
    let baseline = ["/bin/sh", "-c", predicate, &pad, "primary"];
    let variant = ["/bin/sh", "-c", predicate, &pad, "different"];
    let failure = lab.measure("checkout", &baseline, 23)?;
    let unrelated = lab.measure("checkout", &["/bin/sh", "-c", "exit 0"], 0)?;
    fs::write(lab.root().join("gateway/retry.ready"), b"fixture ready")?;
    let different_args = lab.measure("checkout", &variant, 0)?;
    let different_session = lab.measure("other-session", &baseline, 0)?;
    let peer = lab.root().join("peer");
    let mut second_device = Journal::init(&peer, "resume-test", vec![])?;
    lab.workspace.approve_project(
        &mut second_device,
        &lab.projects[0],
        &lab.root().join("gateway"),
    )?;
    let different_device = lab.measure_on(&peer, "checkout", &baseline, 0)?;
    let mut archive = Vec::new();
    second_device.export(Some(&lab.projects[0]), &mut archive)?;
    let mut device = Journal::open(&lab.root().join("journal"))?;
    device.import(archive.as_slice())?;
    let imported = device.prepare(
        &lab.root().join("gateway"),
        Origin::Record {
            source_id: "reported-not-observed".into(),
            source_sequence: None,
            occurred_at_ms: None,
        },
        "checkout".into(),
        None,
        &baseline.iter().map(|arg| (*arg).into()).collect::<Vec<_>>(),
    )?;
    let report = device.finish(
        imported,
        Evidence {
            exit_code: Some(0),
            ..Default::default()
        },
    )?;
    drop(device);
    let reported = format!("event:{}", report.event_id);

    let failed = |brief: &Value| -> Result<Value> {
        let attempts = rows(brief, "attempts");
        assert_eq!(
            attempts[0]["key"], failure,
            "Failure was buried by successes"
        );
        let row = &attempts[0];
        assert_eq!(row["failed"], true);
        assert_eq!(row["source"], "run");
        assert!(
            row["outcome"]
                .as_str()
                .context("missing outcome")?
                .contains("exit 23")
        );
        Ok(row.clone())
    };
    assert!(
        failed(&lab.brief(0, None)?)?["later"].is_null(),
        "Success without matching observed command provenance is not a retry"
    );

    let retry = lab.measure("checkout", &baseline, 0)?;
    let after = lab.brief(0, None)?;
    let observed = failed(&after)?["later"].clone();
    assert_eq!(observed["key"], retry);
    assert!(
        observed["outcome"]
            .as_str()
            .context("missing retry outcome")?
            .contains("exit 0")
    );
    for misleading in [
        &unrelated,
        &different_args,
        &different_session,
        &different_device,
        &reported,
    ] {
        assert_ne!(observed["key"], *misleading);
    }
    assert_eq!(after["coverage"]["events_available"], 7);
    assert_eq!(after["coverage"]["activity_limited"], false);
    let journal = Journal::open_read_only(&lab.root().join("journal"))?;
    let Response::Evidence { text, .. } = recall::execute_local(
        Some(&journal),
        Some(lab.workspace.root()),
        &Request::Read {
            project: Some(lab.projects[0].clone()),
            key: failure.clone(),
            offset: 0,
        },
        false,
    )?
    else {
        anyhow::bail!("Failed attempt did not open its original journal event")
    };
    assert!(text.contains("\nstderr (complete)\nretry fixture: marker missing\n"));
    Ok(())
}

#[test]
fn cursor_never_mixes_projects_or_new_record_heads() -> Result<()> {
    let lab = Fixture::new()?;
    let mut saved = Vec::new();
    for i in 0..6 {
        saved.push(lab.save(0, RecordKind::Decision, accepted(&format!("Decision {i}")))?);
    }
    let first = lab.brief(0, None)?;
    let cursor = first["next_cursor"].as_str().context("missing cursor")?;
    let next = lab.brief(0, Some(cursor))?;
    assert_eq!(first["offset"], 0);
    assert!(next["offset"].as_u64().context("missing offset")? > 0);
    assert!(next["next_cursor"].is_null());
    assert!(rows(&next, "attempts").is_empty());
    let combined = rows(&first, "decisions")
        .iter()
        .chain(rows(&next, "decisions"))
        .map(|entry| entry["key"].as_str().unwrap().to_owned())
        .collect::<Vec<_>>();
    assert_eq!(combined.len(), saved.len());
    assert_eq!(
        combined.into_iter().collect::<BTreeSet<_>>(),
        saved.iter().map(key).collect::<BTreeSet<_>>()
    );
    assert!(
        lab.brief(1, Some(cursor)).is_err(),
        "Cursor escaped its project"
    );

    let target = &saved[0];
    lab.save(
        0,
        RecordKind::Decision,
        RecordInput {
            record_id: Some(target.id.clone()),
            expected_version_id: Some(target.version_id.clone()),
            ..accepted("Corrected after the first page")
        },
    )?;
    assert!(
        lab.brief(0, Some(cursor)).is_err(),
        "A stale cursor mixed incompatible versions rather than restarting"
    );
    let cli = lab.cli(&[
        "resume",
        "--project",
        &lab.projects[0],
        "--cursor",
        cursor,
        "--json",
    ])?;
    assert!(!cli.status.success(), "CLI ignored the stale cursor");
    Ok(())
}

struct Mcp {
    child: Child,
    input: ChildStdin,
    output: Receiver<Value>,
    id: u64,
}

impl Mcp {
    fn spawn(command: &mut Command) -> Result<Self> {
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        let input = child.stdin.take().context("MCP stdin")?;
        let stdout = child.stdout.take().context("MCP stdout")?;
        let (send, output) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let value = serde_json::from_str(&line.unwrap()).unwrap();
                if send.send(value).is_err() {
                    break;
                }
            }
        });
        let mut client = Self {
            child,
            input,
            output,
            id: 0,
        };
        let hello = client.request(
            "initialize",
            json!({
                "protocolVersion":"2025-11-25",
                "capabilities":{},
                "clientInfo":{"name":"resume-test","version":"1"}
            }),
        )?;
        assert_eq!(hello["result"]["protocolVersion"], "2025-11-25");
        writeln!(
            client.input,
            "{}",
            json!({"jsonrpc":"2.0","method":"notifications/initialized"})
        )?;
        Ok(client)
    }

    fn request(&mut self, method: &str, params: Value) -> Result<Value> {
        self.id += 1;
        writeln!(
            self.input,
            "{}",
            json!({"jsonrpc":"2.0","id":self.id,"method":method,"params":params})
        )?;
        let response = self.output.recv_timeout(Duration::from_secs(10))?;
        assert_eq!(response["id"], self.id);
        Ok(response)
    }

    fn call(&mut self, name: &str, arguments: Value) -> Result<Value> {
        self.request("tools/call", json!({"name":name,"arguments":arguments}))
    }
}

impl Drop for Mcp {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn files(root: &Path) -> Result<BTreeMap<PathBuf, Vec<u8>>> {
    let mut found = BTreeMap::new();
    for entry in fs::read_dir(root)? {
        let item = entry?;
        let path = item.path();
        if item.file_type()?.is_dir() {
            found.extend(files(&path)?);
        } else if item.file_type()?.is_file() {
            found.insert(path.clone(), fs::read(&path)?);
        }
    }
    Ok(found)
}

#[test]
fn citation_check_reads_only_the_requested_versions_direct_exact_references() -> Result<()> {
    let lab = Fixture::new()?;
    let nested = lab.save(0, RecordKind::Decision, accepted("NESTED-ONLY-MARKER"))?;
    let evidence = lab.save(
        0,
        RecordKind::Decision,
        RecordInput {
            references: vec![key(&nested)],
            ..accepted("Historical evidence")
        },
    )?;
    let corrected = lab.save(
        0,
        RecordKind::Decision,
        RecordInput {
            record_id: Some(evidence.id.clone()),
            expected_version_id: Some(evidence.version_id.clone()),
            ..accepted("LATEST-VERSION-MARKER")
        },
    )?;
    let private = lab.save(1, RecordKind::Decision, accepted("PRIVATE-BILLING-MARKER"))?;
    let attempt = lab.measure(
        "run",
        &["/bin/sh", "-c", "printf '%6000s' x >&2; exit 29"],
        29,
    )?;
    let original = format!(
        "original:{}:{}:{}",
        "a".repeat(64),
        "b".repeat(64),
        "c".repeat(64)
    );
    let missing_git = format!("git:{}", "d".repeat(32));
    let file = lab.root().join("not-a-citation.txt");
    fs::write(&file, "LOCAL-NOT-A-CITATION-MARKER")?;
    let checked = lab.save(
        0,
        RecordKind::Iteration,
        RecordInput {
            references: vec![
                key(&evidence),
                attempt.clone(),
                key(&private),
                original.clone(),
                evidence.id.clone(),
                missing_git.clone(),
                key(&evidence),
                "event:not-a-full-key".into(),
                "https://example.invalid/inaccessible".into(),
                file.display().to_string(),
            ],
            ..accepted("A checkable record")
        },
    )?;
    lab.save(
        0,
        RecordKind::Iteration,
        RecordInput {
            record_id: Some(checked.id.clone()),
            expected_version_id: Some(checked.version_id.clone()),
            references: vec![key(&corrected)],
            ..accepted("Subsequent revision, different citations")
        },
    )?;

    let output = lab.cli(&[
        "recall",
        "check",
        &key(&checked),
        "--project",
        &lab.projects[0],
    ])?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report: Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(report["action"], "citations");
    assert_eq!(report["project_id"], lab.projects[0]);
    assert_eq!(report["record_key"], key(&checked));
    assert_eq!(report["remote"], false);
    assert_eq!(report["opened"], 3);
    assert_eq!(report["unavailable"], 2);
    assert_eq!(report["unchecked"], 5);
    let items = rows(&report, "items");
    let expected = [
        ("opened", Some(key(&evidence))),
        ("opened", Some(attempt)),
        ("unavailable_here", Some(key(&private))),
        ("needs_workspace", Some(original)),
        ("not_pinned", None),
        ("unavailable_here", Some(missing_git)),
        ("opened", Some(key(&evidence))),
        ("not_a_citation", None),
        ("not_a_citation", None),
        ("not_a_citation", None),
    ];
    assert_eq!(
        items.len(),
        expected.len(),
        "No backlink or nested traversal"
    );
    for (index, (item, (status, key))) in items.iter().zip(expected).enumerate() {
        assert_eq!(item["position"], index + 1);
        assert_eq!(item["status"], status, "{item}");
        assert_eq!(item["key"], json!(key));
        if status != "opened" {
            assert!(item["kind"].is_null() && item["title"].is_null(), "{item}");
        }
    }
    assert_eq!(items[0]["kind"], "decision");
    assert_eq!(items[0]["title"], "Historical evidence");
    assert_eq!(items[1]["kind"], "command");
    assert_eq!(
        items[1]["more_text"], true,
        "Only the first page was checked"
    );
    let json = report.to_string();
    for marker in [
        "PRIVATE-BILLING-MARKER",
        "NESTED-ONLY-MARKER",
        "LATEST-VERSION-MARKER",
        "LOCAL-NOT-A-CITATION-MARKER",
    ] {
        assert!(!json.contains(marker), "Unexpected disclosure of {marker}");
    }
    Ok(())
}

#[test]
fn scoped_mcp_citation_check_matches_cli_without_enabling_broader_reads() -> Result<()> {
    let lab = Fixture::new()?;
    let event = lab.measure("check", &["/bin/sh", "-c", "exit 0"], 0)?;
    let item = lab.save(
        0,
        RecordKind::Decision,
        RecordInput {
            references: vec![event.clone()],
            ..accepted("With one citation")
        },
    )?;
    let empty = lab.save(0, RecordKind::Decision, accepted("No citations recorded"))?;
    let private = lab.save(1, RecordKind::Decision, accepted("PRIVATE-BILLING-MARKER"))?;
    let before = files(lab.root())?;
    let project = &lab.projects[0];
    let item_key = key(&item);
    let private_key = key(&private);
    let output = lab.cli(&["recall", "check", &item_key, "--project", project])?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report: Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(report["opened"], 1);
    assert_eq!(report["items"][0]["key"], event);
    assert_eq!(report["items"][0]["status"], "opened");
    for args in [
        ["recall", "check", &private_key, "--project", project].as_slice(),
        &["recall", "check", &event, "--project", project],
        &["recall", "check", &item_key, "--all"],
    ] {
        let denied = lab.cli(args)?;
        assert!(!denied.status.success(), "Unexpected success for {args:?}");
        assert!(denied.stdout.is_empty(), "A denied read emitted a report");
        assert!(!String::from_utf8_lossy(&denied.stderr).contains("PRIVATE-BILLING-MARKER"));
    }

    {
        let mut mcp =
            Mcp::spawn(
                lab.command(lab.root())
                    .args(["recall", "mcp", "--project", project]),
            )?;
        let listing = mcp.request("tools/list", json!({}))?;
        let tool = listing["result"]["tools"]
            .as_array()
            .and_then(|tools| {
                tools
                    .iter()
                    .find(|entry| entry["name"] == "check_citations")
            })
            .context("MCP check_citations is not registered")?;
        assert_eq!(tool["annotations"]["readOnlyHint"], true);
        let reply = mcp.call("check_citations", json!({"key": item_key}))?;
        assert_eq!(reply["result"]["isError"], false, "{reply}");
        assert_eq!(reply["result"]["structuredContent"], report);
        let empty = mcp.call("check_citations", json!({"key": key(&empty)}))?;
        assert_eq!(empty["result"]["isError"], false, "{empty}");
        assert_eq!(empty["result"]["structuredContent"]["items"], json!([]));
        for args in [
            json!({"key": private_key}),
            json!({"key": private_key, "project": lab.projects[1]}),
            json!({"key": item_key, "all_projects": true}),
            json!({"key": event}),
        ] {
            let denied = mcp.call("check_citations", args)?;
            assert!(
                denied["result"]["isError"] == true || !denied["error"].is_null(),
                "Citation check escaped the launcher scope: {denied}"
            );
            assert!(!denied.to_string().contains("PRIVATE-BILLING-MARKER"));
        }
    }
    assert_eq!(
        files(lab.root())?,
        before,
        "A citation check wrote local state"
    );
    Ok(())
}

#[test]
fn scoped_mcp_matches_cli_reads_exact_evidence_and_creates_no_artifacts() -> Result<()> {
    let lab = Fixture::new()?;
    let item = lab.save(0, RecordKind::Decision, accepted("Hold the rollout"))?;
    let private = lab.save(1, RecordKind::Decision, accepted("PRIVATE-BILLING-MARKER"))?;
    let before = files(lab.root())?;
    let output = lab.cli(&["resume", "--project", &lab.projects[0], "--json"])?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let cli: Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(
        serde_json::from_slice::<Value>(
            &lab.command(&lab.root().join("gateway"))
                .args(["resume", "--json"])
                .output()?
                .stdout
        )?,
        cli,
        "Located workspace did not resolve exactly one project"
    );
    for args in [
        ["resume", "--all", "--json"].as_slice(),
        &["resume", "--json"],
    ] {
        assert!(
            !lab.cli(args)?.status.success(),
            "An implicit workspace-wide resume was allowed"
        );
    }

    {
        let mut mcp = Mcp::spawn(lab.command(lab.root()).args([
            "recall",
            "mcp",
            "--project",
            &lab.projects[0],
        ]))?;
        let listing = mcp.request("tools/list", json!({}))?;
        let tool = listing["result"]["tools"]
            .as_array()
            .and_then(|tools| tools.iter().find(|entry| entry["name"] == "resume_project"))
            .context("MCP resume_project is not registered")?;
        assert_eq!(tool["annotations"]["readOnlyHint"], true);
        let reply = mcp.call("resume_project", json!({}))?;
        assert_eq!(reply["result"]["isError"], false, "{reply}");
        let brief = &reply["result"]["structuredContent"];
        assert_eq!(brief, &cli);
        assert_eq!(brief["decisions"][0]["key"], key(&item));
        let original = mcp.call("read_evidence", json!({"key": key(&item)}))?;
        assert_eq!(original["result"]["isError"], false, "{original}");
        let text = original["result"]["structuredContent"]["text"]
            .as_str()
            .context("missing citation text")?;
        assert!(text.contains(&item.title) && text.contains(&item.rationale));
        for (name, args) in [
            ("resume_project", json!({"project":lab.projects[1]})),
            ("resume_project", json!({"all_projects":true})),
            ("read_evidence", json!({"key": key(&private)})),
        ] {
            let denial = mcp.call(name, args)?;
            assert!(
                denial["result"]["isError"] == true || !denial["error"].is_null(),
                "{name} escaped its scope: {denial}"
            );
            assert!(!denial.to_string().contains("PRIVATE-BILLING-MARKER"));
        }
    }
    let after = files(lab.root())?;
    assert_eq!(
        before.keys().collect::<Vec<_>>(),
        after.keys().collect::<Vec<_>>(),
        "Resume created a file in a profile, workspace, or project"
    );
    for (path, contents) in before {
        assert!(
            contents == after[&path],
            "Resume rewrote {}",
            path.display()
        );
    }
    Ok(())
}
