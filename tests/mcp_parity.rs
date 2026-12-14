use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::time::Duration;

use lopdf::dictionary;
use rusty_knowledge::journal::{Evidence, Journal, Origin};
use rusty_knowledge::projects::{RecordInput, RecordKind, RecordStatus};
use rusty_knowledge::workspace::Workspace;
use serde_json::{Value, json};

struct Mcp {
    child: Child,
    input: ChildStdin,
    messages: Receiver<Value>,
    request_id: u64,
}

impl Mcp {
    fn start(library: &Path, args: &[&str], import_root: Option<&Path>) -> Self {
        let mut command = Command::new(env!("CARGO_BIN_EXE_trusticanum"));
        command
            .arg("--library")
            .arg(library)
            .arg("mcp")
            .args(args)
            .env_remove("RUSTY_KNOWLEDGE_MODEL")
            .env_remove("TRUSTICANUM_MODEL");
        if let Some(root) = import_root {
            command.arg("--import-root").arg(root);
        }
        Self::spawn(&mut command)
    }

    fn spawn(command: &mut Command) -> Self {
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let input = child.stdin.take().unwrap();
        let output = child.stdout.take().unwrap();
        let (sender, messages) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(output).lines() {
                let message = serde_json::from_str(&line.unwrap()).unwrap();
                if sender.send(message).is_err() {
                    break;
                }
            }
        });
        let mut client = Self {
            child,
            input,
            messages,
            request_id: 0,
        };
        let initialized = client.request(
            "initialize",
            json!({
                "protocolVersion": "2025-11-25",
                "capabilities": {},
                "clientInfo": { "name": "workspace-parity", "version": "0.5.0" },
            }),
        );
        assert_eq!(initialized["result"]["protocolVersion"], "2025-11-25");
        client.send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
        client
    }

    fn send(&mut self, message: Value) {
        writeln!(self.input, "{message}").unwrap();
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        self.request_id += 1;
        let id = self.request_id;
        self.send(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
        let response = self.messages.recv_timeout(Duration::from_secs(10)).unwrap();
        assert_eq!(response["id"], id);
        response
    }

    fn call(&mut self, name: &str, arguments: Value) -> Value {
        self.request(
            "tools/call",
            json!({ "name": name, "arguments": arguments }),
        )
    }

    fn succeeds(&mut self, name: &str, arguments: Value) -> Value {
        let response = self.call(name, arguments);
        assert_eq!(response["result"]["isError"], false, "{name}: {response}");
        response["result"]["structuredContent"].clone()
    }

    fn tools(&mut self) -> Vec<Value> {
        self.request("tools/list", json!({}))["result"]["tools"]
            .as_array()
            .unwrap()
            .clone()
    }
}

impl Drop for Mcp {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn recall_mcp_cannot_expand_or_read_another_project_without_launcher_authority()
-> anyhow::Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let dir = root.join("history");
    let workspace = Workspace::init(&root.join("library"))?;
    let mut device = Journal::open_or_setup(&dir)?;
    let mut samples = Vec::new();
    for name in ["north", "south"] {
        let folder = root.join(name);
        std::fs::create_dir(&folder)?;
        let project = workspace.create_project_with_directory(name, "", Some(&folder), None)?;
        workspace.approve_project(&mut device, &project.id, &folder)?;
        let c = device.prepare(
            &folder,
            Origin::Run,
            "shell".into(),
            None,
            &["verify".into()],
        )?;
        let event = device.finish(
            c,
            Evidence {
                stderr: format!("gateway timeout {name}"),
                exit_code: Some(1),
                ..Default::default()
            },
        )?;
        samples.push((project.id, format!("event:{}", event.event_id)));
    }
    let launch = |extra: &[&str]| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_trusticanum"));
        cmd.env_clear()
            .env("HOME", root)
            .env("TRUSTICANUM_JOURNAL", &dir)
            .current_dir(root)
            .arg("-L")
            .arg(workspace.root())
            .args(["recall", "mcp", "--project", &samples[0].0])
            .args(extra);
        Mcp::spawn(&mut cmd)
    };
    let mut bounded = launch(&[]);
    let tools = bounded.tools();
    assert_eq!(tools.len(), 8);
    assert!(tools.iter().any(|t| t["name"] == "review_work"));
    assert!(tools.iter().any(|t| t["name"] == "check_citations"));
    assert!(tools.iter().any(|t| t["name"] == "resume_project"));
    assert!(tools.iter().any(|t| t["name"] == "evidence_timeline"));
    assert!(
        tools
            .iter()
            .all(|t| t["annotations"]["readOnlyHint"] == true)
    );
    let query = json!({"query":"gateway timeout","mode":"keyword"});
    let hits = bounded.succeeds("find_evidence", query.clone());
    assert_eq!(hits["results"][0]["key"], samples[0].1);
    assert_eq!(hits["results"].as_array().unwrap().len(), 1);
    let timeline = bounded.succeeds(
        "evidence_timeline",
        json!({"query":"gateway timeout", "source":"commands", "oldest_first":true}),
    );
    assert_eq!(timeline["items"][0]["key"], samples[0].1);
    assert_eq!(timeline["items"].as_array().unwrap().len(), 1);
    assert_eq!(timeline["items"][0]["project_title"], "north");
    for (name, args) in [
        ("evidence_projects", json!({"all_projects":true})),
        ("resume_project", json!({"project":samples[1].0})),
        ("resume_project", json!({"all_projects":true})),
        (
            "review_work",
            json!({"since_ms":0,"until_ms":1,"project":samples[1].0}),
        ),
        (
            "review_work",
            json!({"since_ms":0,"until_ms":1,"all_projects":true}),
        ),
        (
            "find_evidence",
            json!({"query":"timeout","project":samples[1].0}),
        ),
        (
            "find_evidence",
            json!({"query":"timeout","all_projects":true}),
        ),
        ("evidence_timeline", json!({"all_projects":true})),
        ("evidence_timeline", json!({"project":samples[1].0})),
        ("read_evidence", json!({"key":samples[1].1})),
        (
            "read_evidence",
            json!({"key":samples[1].1,"project":samples[1].0}),
        ),
    ] {
        let answer = bounded.call(name, args);
        assert_eq!(answer["result"]["isError"], true, "{answer}");
        assert!(!answer.to_string().contains("south"));
    }
    let mut expanded = launch(&["--allow-workspace"]);
    assert_eq!(expanded.succeeds("find_evidence", query), hits);
    let all = expanded.succeeds(
        "find_evidence",
        json!({"query":"gateway timeout","mode":"keyword","all_projects":true}),
    );
    assert_eq!(all["results"].as_array().unwrap().len(), 2);
    let mcp_timeline = expanded.succeeds(
        "evidence_timeline",
        json!({"all_projects":true,"query":"gateway timeout","source":"commands","oldest_first":true,"limit":1}),
    );
    let cli = Command::new(env!("CARGO_BIN_EXE_trusticanum"))
        .env_clear()
        .env("HOME", root)
        .env("TRUSTICANUM_JOURNAL", &dir)
        .current_dir(root)
        .arg("-L")
        .arg(workspace.root())
        .args([
            "timeline",
            "--all",
            "--query",
            "gateway timeout",
            "--source",
            "commands",
            "--oldest-first",
            "--limit",
            "1",
        ])
        .output()?;
    assert!(
        cli.status.success(),
        "{}",
        String::from_utf8_lossy(&cli.stderr)
    );
    assert_eq!(mcp_timeline, serde_json::from_slice::<Value>(&cli.stdout)?);
    let cursor = mcp_timeline["next_cursor"].as_str().expect("next page");
    let second = expanded.succeeds(
        "evidence_timeline",
        json!({"all_projects":true,"query":"gateway timeout","source":"commands","oldest_first":true,"limit":1,"cursor":cursor}),
    );
    let first_key = &mcp_timeline["items"][0]["key"];
    let second_key = &second["items"][0]["key"];
    assert_ne!(first_key, second_key);
    assert!(
        samples
            .iter()
            .all(|(_, k)| first_key == k || second_key == k)
    );
    assert!(second["next_cursor"].is_null());
    let exact = expanded.succeeds(
        "read_evidence",
        json!({"key":samples[1].1,"project":samples[1].0}),
    );
    assert!(
        exact["text"]
            .as_str()
            .unwrap()
            .contains("gateway timeout south")
    );
    assert!(!dir.join("recall-v1.sqlite").exists());
    Ok(())
}

#[test]
fn scoped_mcp_multiple_folders_require_distinct_link_and_review() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path().join("allowed");
    let home = temp.path().join("home");
    let dir = temp.path().join("journal");
    let backend = root.join("backend");
    let frontend = root.join("frontend");
    let unlinked = root.join("unlinked");
    let private = temp.path().join("outside");
    for (folder, contents) in [
        (&backend, "backend fixture"),
        (&frontend, "frontend fixture"),
        (&unlinked, "unlinked fixture"),
        (&private, "private fixture"),
    ] {
        std::fs::create_dir_all(folder)?;
        std::fs::write(folder.join("readme.md"), contents)?;
    }
    #[cfg(unix)]
    std::os::unix::fs::symlink(&private, root.join("escaping"))?;
    let workspace = Workspace::init(&home.join("library"))?;
    let project =
        workspace.create_project_with_directory("Linked docs", "", Some(&backend), None)?;
    let id = project.id.as_str();
    let mut device = Journal::open_or_setup(&dir)?;
    let start = |writable: bool, file_import: bool| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_trusticanum"));
        command
            .env_clear()
            .env("HOME", &home)
            .env("TRUSTICANUM_JOURNAL", &dir)
            .arg("--library")
            .arg(workspace.root())
            .arg("mcp");
        if writable {
            command.args(["--allow-writes", "--actor", "Tester"]);
        }
        if file_import {
            command.arg("--import-root").arg(&root);
        }
        Mcp::spawn(&mut command)
    };
    for (writable, scoped) in [(false, true), (true, false)] {
        assert!(start(writable, scoped).tools().iter().all(|tool| {
            tool["name"] != "add_project_folder" && tool["name"] != "remove_project_folder"
        }));
    }
    let mut writer = start(true, true);
    for path in [&private, &root.join("escaping")] {
        assert_eq!(
            writer.call("add_project_folder", json!({"project_id":id,"folder":path}))["result"]["isError"],
            true
        );
    }
    assert_eq!(
        writer.call(
            "read_project_file",
            json!({"project_id":id,"folder":unlinked,"path":"readme.md"})
        )["result"]["isError"],
        true,
    );
    let linked = writer.succeeds(
        "add_project_folder",
        json!({"project_id":id,"folder":"frontend"}),
    );
    assert_eq!(linked["working_folders"], json!([backend, frontend]));
    assert!(device.status()?.routes.is_empty());
    let mut reader = start(false, true);
    assert_eq!(
        reader.succeeds(
            "read_project_file",
            json!({"project_id":id,"folder":frontend,"path":"readme.md"})
        )["text"],
        "frontend fixture",
    );
    assert_eq!(
        reader.succeeds(
            "read_project_file",
            json!({"project_id":id,"path":"readme.md"})
        )["text"],
        "backend fixture",
    );
    assert_eq!(
        reader.succeeds(
            "list_project_directory",
            json!({"project_id":id,"folder":frontend})
        )["entries"][0]["name"],
        "readme.md",
    );
    workspace.approve_project(&mut device, id, &backend)?;
    workspace.approve_project(&mut device, id, &frontend)?;
    let attachment = writer.succeeds(
        "register_project_file",
        json!({"project_id":id,"folder":frontend,"path":"readme.md"}),
    );
    let changed = writer.succeeds(
        "remove_project_folder",
        json!({"project_id":id,"folder":frontend}),
    );
    assert_eq!(changed["working_folders"], json!([backend]));
    let routes = device.status()?.routes;
    assert_eq!(routes.len(), 1);
    assert_eq!(routes[0].path, backend);
    assert_eq!(
        reader.call(
            "read_project_file",
            json!({"project_id":id,"folder":frontend,"path":"readme.md"})
        )["result"]["isError"],
        true,
    );
    assert_eq!(
        workspace.list_project_documents(id)?[0].id,
        attachment["id"]
    );
    assert_eq!(
        std::fs::read_to_string(frontend.join("readme.md"))?,
        "frontend fixture"
    );
    Ok(())
}

#[test]
fn writable_mcp_archives_reviewed_project_metadata_without_deleting_it() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let dir = temp.path().join("activity");
    let folder = temp.path().join("project");
    std::fs::create_dir(&folder)?;
    let workspace = Workspace::init(&temp.path().join("lib"))?;
    let project =
        workspace.create_project_with_directory("Archived route", "", Some(&folder), None)?;
    let mut device = Journal::open_or_setup(&dir)?;
    workspace.approve_project(&mut device, &project.id, &folder)?;
    let start = |writable: bool| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_trusticanum"));
        command
            .env_clear()
            .env("HOME", temp.path())
            .env("TRUSTICANUM_JOURNAL", &dir)
            .arg("--library")
            .arg(workspace.root())
            .arg("mcp");
        if writable {
            command.args(["--allow-writes", "--actor", "Tester"]);
        }
        Mcp::spawn(&mut command)
    };
    let mut reader = start(false);
    assert!(
        !reader
            .tools()
            .iter()
            .any(|tool| tool["name"] == "set_project_archived")
    );
    let mut writer = start(true);
    let tools = writer.tools();
    let tool = tools
        .iter()
        .find(|tool| tool["name"] == "set_project_archived")
        .unwrap();
    assert_eq!(tool["annotations"]["destructiveHint"], false);
    assert_eq!(tool["annotations"]["idempotentHint"], true);
    assert_eq!(
        writer.call(
            "set_project_archived",
            json!({
                "project_id": project.id, "archived": true, "expected_folder": "/wrong/folder",
            })
        )["result"]["isError"],
        true
    );
    assert_eq!(device.status()?.routes.len(), 1);
    let changed = writer.succeeds(
        "set_project_archived",
        json!({
            "project_id": project.id, "archived": true, "expected_folder": folder,
        }),
    );
    assert!(changed["archived_at_ms"].as_i64().unwrap() > 0);
    assert_eq!(changed["working_directory"], json!(folder));
    assert_eq!(
        reader.succeeds("list_projects", json!({}))["projects"][0],
        changed
    );
    assert!(device.status()?.routes.is_empty());
    let restored = writer.succeeds(
        "set_project_archived",
        json!({
            "project_id": project.id, "archived": false, "expected_folder": folder,
        }),
    );
    assert_eq!(restored, serde_json::to_value(project)?);
    assert!(device.status()?.routes.is_empty());
    Ok(())
}

#[test]
fn journal_mcp_recovers_paged_evidence_without_a_desktop_library() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let journal_dir = temp.path().join("journal");
    let absent_library = temp.path().join("absent-library");
    let demo = temp.path().join("demo");
    let other = temp.path().join("other");
    std::fs::create_dir(&demo)?;
    std::fs::create_dir(&other)?;
    let mut journal = Journal::init(&journal_dir, "fixture", Vec::new())?;
    journal.link(&demo, Some("demo"))?;
    journal.link(&other, Some("other"))?;
    let long_arg = "argument".repeat(1_750);
    let argv = ["test-command".to_owned(), long_arg];
    let stdout = "🦀".repeat(3_200) + &"\u{1}".repeat(3_700) + "\n";
    let stderr = "\u{1}".repeat(4_000) + "\nWebKit lookup failed\n";
    let mut record = |dir: &Path, id: &str, stdout: &str, stderr: &str| {
        let capture = journal.prepare(
            dir,
            Origin::Record {
                source_id: id.to_owned(),
                occurred_at_ms: None,
                source_sequence: None,
            },
            "fixture-session".to_owned(),
            None,
            &argv,
        )?;
        journal.finish(
            capture,
            Evidence {
                exit_code: Some(1),
                stdout: stdout.to_owned(),
                stderr: stderr.to_owned(),
                ..Evidence::default()
            },
        )
    };
    let first = record(&demo, "first", "", "earlier error")?.event_id;
    let hidden = record(&other, "hidden", "", "WebKit lookup failed (private)")?.event_id;
    let second = record(&demo, "second", &stdout, &stderr)?.event_id;
    journal.pause(true)?;
    assert!(journal.status()?.paused);
    drop(journal);

    let launch = |path: &Path| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_trusticanum"));
        command
            .current_dir(temp.path())
            .arg("--library")
            .arg(&absent_library)
            .args(["journal", "--dir"])
            .arg(path)
            .args(["mcp", "--project", "demo"]);
        command
    };
    let relative = launch(Path::new("journal")).output()?;
    assert!(!relative.status.success());
    assert!(
        String::from_utf8_lossy(&relative.stderr).contains("use an absolute journal directory")
    );
    #[cfg(unix)]
    {
        let link = temp.path().join("journal-link");
        std::os::unix::fs::symlink(&journal_dir, &link)?;
        let symlinked = launch(&link).output()?;
        assert!(!symlinked.status.success());
        assert!(
            String::from_utf8_lossy(&symlinked.stderr)
                .contains("journal directory must not be a symlink")
        );
    }

    let mut reader = Mcp::spawn(&mut launch(&journal_dir));
    let tools = reader.tools();
    assert_eq!(tools.len(), 2);
    for name in ["list_journal_events", "get_journal_event"] {
        let tool = tools.iter().find(|tool| tool["name"] == name).unwrap();
        assert_eq!(tool["annotations"]["readOnlyHint"], true);
        assert_eq!(tool["inputSchema"]["additionalProperties"], false);
    }
    let newest = reader.succeeds("list_journal_events", json!({"limit": 1}));
    assert_eq!(newest["events"].as_array().unwrap().len(), 1);
    assert_eq!(newest["events"][0]["event_id"], second);
    assert_eq!(newest["events"][0]["project_id"], "demo");
    let older = reader.succeeds(
        "list_journal_events",
        json!({"limit": 1, "before": newest["next_before"]}),
    );
    assert_eq!(older["events"].as_array().unwrap().len(), 1);
    assert_eq!(older["events"][0]["event_id"], first);
    assert_eq!(older["next_before"], Value::Null);
    let matches = reader.succeeds("list_journal_events", json!({"query":"webkit"}));
    assert_eq!(matches["events"].as_array().unwrap().len(), 1);
    assert_eq!(matches["events"][0]["event_id"], second);
    let outside = reader.call("get_journal_event", json!({"event_id": hidden}));
    let unknown = reader.call("get_journal_event", json!({"event_id": "0".repeat(64)}));
    assert_eq!(outside["result"]["isError"], true);
    assert_eq!(outside["result"], unknown["result"]);
    for (name, args) in [
        ("list_journal_events", json!({"project_id": "other"})),
        (
            "get_journal_event",
            json!({"event_id": hidden, "project_id": "other"}),
        ),
    ] {
        let rejected = reader.call(name, args);
        assert!(
            rejected["error"]["code"] == -32602 || rejected["result"]["isError"] == true,
            "{rejected}"
        );
    }
    let mut streams = (String::new(), String::new());
    let mut offset = 0;
    let mut complete = false;
    for _ in 0..10 {
        let result = reader.succeeds(
            "get_journal_event",
            json!({"event_id": second, "offset": offset}),
        );
        assert!(serde_json::to_vec(&result)?.len() <= 64 * 1024);
        assert_eq!(result["header"]["event_id"], second);
        assert_eq!(result["evidence"]["argv"], json!(argv));
        assert_eq!(result["evidence"]["exit_code"], 1);
        assert_eq!(result["offset"], offset);
        streams
            .0
            .push_str(result["evidence"]["stdout"].as_str().unwrap());
        streams
            .1
            .push_str(result["evidence"]["stderr"].as_str().unwrap());
        let Some(next) = result["next_offset"].as_u64() else {
            assert_eq!(result["next_offset"], Value::Null);
            complete = true;
            break;
        };
        assert!(next > offset);
        offset = next;
    }
    assert!(complete && offset > 0);
    assert!(
        streams == (stdout, stderr),
        "reassembled output differed from original bytes"
    );
    let invalid = reader.call(
        "get_journal_event",
        json!({"event_id": second, "offset": 1_000_000}),
    );
    assert_eq!(invalid["result"]["isError"], true);
    assert!(!absent_library.exists() && !temp.path().join(".knowledge").exists());
    assert!(demo.read_dir()?.next().is_none() && other.read_dir()?.next().is_none());

    std::fs::rename(&journal_dir, temp.path().join("original-journal"))?;
    // A replacement may reuse the same human-chosen workspace name.
    Journal::init(&journal_dir, "fixture", Vec::new())?;
    let swapped = reader.call("list_journal_events", json!({}));
    assert_eq!(swapped["result"]["isError"], true);
    assert_eq!(
        swapped["result"]["content"][0]["text"],
        "configured journal workspace has changed"
    );
    Ok(())
}

fn write_pdf(path: &Path) {
    let mut pdf = lopdf::Document::with_version("1.5");
    let pages = pdf.new_object_id();
    let page = pdf.add_object(dictionary! { "Type" => "Page", "Parent" => pages });
    pdf.objects.insert(
        pages,
        dictionary! {
            "Type" => "Pages",
            "Kids" => vec![lopdf::Object::Reference(page)],
            "Count" => 1,
        }
        .into(),
    );
    let catalog = pdf.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages });
    pdf.trailer.set("Root", catalog);
    pdf.save(path).unwrap();
}

#[test]
fn workspace_mcp_reuses_approved_projects_but_cannot_grant_or_move_consent() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let base = temp.path();
    let device_dir = base.join("device");
    let code = base.join("code");
    let original = code.join("old");
    let replacement = code.join("new");
    std::fs::create_dir_all(&original)?;
    std::fs::create_dir(&replacement)?;
    let command = || {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_trusticanum"));
        cmd.current_dir(base)
            .env_clear()
            .env("HOME", base)
            .env("PATH", "/usr/bin:/bin")
            .env("TRUSTICANUM_JOURNAL", &device_dir);
        cmd
    };
    let added = command().args(["add", "--apply"]).arg(&original).output()?;
    assert!(added.status.success());
    let result: Value = serde_json::from_slice(&added.stdout)?;
    let id = result["projects"][0]["project_id"].as_str().unwrap();
    let workspace = Workspace::open(Path::new(result["library"].as_str().unwrap()))?;
    let mut device = Journal::open(&device_dir)?;
    let mut mcp = Mcp::spawn(
        command()
            .args([
                "mcp",
                "--workspace",
                "--allow-writes",
                "--actor",
                "Tester",
                "--import-root",
            ])
            .arg(&code),
    );
    assert_eq!(
        mcp.succeeds("list_projects", json!({}))["projects"][0]["id"],
        id
    );
    assert!(!mcp.tools().iter().any(|t| {
        let name = t["name"].as_str().unwrap();
        name.contains("journal") || name.contains("capture") || name.contains("hook")
    }));
    assert_eq!(device.status()?.routes.len(), 1);
    mcp.succeeds(
        "set_project_directory",
        json!({"project_id": id, "working_directory": "new"}),
    );
    assert!(device.status()?.routes.is_empty());
    // Only the local user approves the new path. Removing the project must
    // retire that exact approval, without deleting the directory or evidence.
    workspace.approve_project(&mut device, id, &replacement)?;
    let recorded = command()
        .current_dir(&replacement)
        .args(["journal", "run", "--", "/bin/echo", "keep this proof"])
        .output()?;
    assert!(recorded.status.success());
    mcp.succeeds("remove_project", json!({"project_id": id}));
    assert!(device.status()?.routes.is_empty());
    assert_eq!(device.status()?.events, 1);
    assert!(original.is_dir() && replacement.is_dir());
    Ok(())
}

#[test]
fn stdio_removes_workspace_records_without_removing_source_files() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let directory = temp.path().join("project");
    std::fs::create_dir(&directory)?;
    let source = directory.join("notes.md");
    let content = "# Turbine\n\nCalibration evidence.\n";
    std::fs::write(&source, content)?;

    let workspace = Workspace::init(&temp.path().join("library"))?;
    let project =
        workspace.create_project_with_directory("Remove me", "", Some(&directory), None)?;
    let retained = workspace.create_project("Other project", "")?;
    let document = workspace.register_file(&source, None)?;
    let note = workspace.create_note("Keep me")?;
    workspace.set_project_document(&project.id, &note.id, true)?;
    workspace.set_project_document(&retained.id, &document.id, true)?;
    workspace.add_to_collection(&document.id, "Test collection")?;
    let decision = |title: &str, supersedes| RecordInput {
        title: title.into(),
        summary: "Choose a calibration method".into(),
        rationale: "Use the measured baseline".into(),
        references: vec!["issue-31".into()],
        status: RecordStatus::Accepted,
        supersedes,
        ..RecordInput::default()
    };
    let first = workspace.record_project(
        &project.id,
        RecordKind::Decision,
        decision("First decision", None),
        "Tester",
    )?;
    workspace.record_project(
        &project.id,
        RecordKind::Decision,
        decision("Replacement decision", Some(first.id)),
        "Tester",
    )?;

    let names = ["remove_document", "remove_project"];
    let mut reader = Mcp::start(workspace.root(), &[], None);
    assert!(
        !reader
            .tools()
            .iter()
            .any(|tool| names.iter().any(|name| tool["name"] == *name))
    );
    let mut writer = Mcp::start(
        workspace.root(),
        &["--allow-writes", "--actor", "Tester"],
        None,
    );
    let tools = writer.tools();
    for name in names {
        let tool = tools.iter().find(|tool| tool["name"] == name).unwrap();
        assert_eq!(tool["annotations"]["destructiveHint"], true);
    }
    assert_eq!(
        writer.succeeds("remove_project", json!({"project_id": project.id})),
        json!({"removed": true})
    );
    assert_eq!(
        workspace.list_projects()?.as_slice(),
        std::slice::from_ref(&retained)
    );
    assert!(workspace.inspect(&note.id).is_ok());
    assert_eq!(std::fs::read_to_string(&source)?, content);
    let response = workspace.search("calibration", 10)?;
    assert_eq!(response.results.len(), 1);
    let projected_section = workspace.root().join(format!(
        "derived/projection/{}.md",
        response.results[0].section_id
    ));
    assert!(projected_section.is_file());

    let db = rusqlite::Connection::open(workspace.root().join("library.sqlite"))?;
    for table in [
        "project_records",
        "project_record_versions",
        "project_record_refs",
        "project_record_text",
        "project_documents",
    ] {
        let count = db.query_row(
            &format!("SELECT count(*) FROM {table} WHERE project_id=?1"),
            [&project.id],
            |row| row.get::<_, i64>(0),
        )?;
        assert_eq!(count, 0, "{table}");
    }

    assert_eq!(
        writer.succeeds("remove_document", json!({"document_id": document.id})),
        json!({"removed": true})
    );
    assert!(workspace.inspect(&document.id).is_err());
    assert!(workspace.list_project_documents(&retained.id)?.is_empty());
    assert!(workspace.search("calibration", 10)?.results.is_empty());
    assert!(!projected_section.exists());
    assert_eq!(workspace.collections()?, ["Test collection"]);
    assert_eq!(std::fs::read_to_string(&source)?, content);
    Ok(())
}

#[test]
fn stdio_browses_and_pins_git_from_the_project_working_directory() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("sources");
    let repository = root.join("workspace");
    std::fs::create_dir_all(&repository).unwrap();
    let git = |arguments: &[&str]| {
        let output = Command::new("git")
            .current_dir(&repository)
            .args(arguments)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    };
    git(&["init", "-q"]);
    std::fs::write(
        repository.join("decision.txt"),
        "Recorded in the original commit.\n",
    )
    .unwrap();
    git(&["add", "--", "decision.txt"]);
    git(&[
        "-c",
        "user.name=Workspace demo",
        "-c",
        "user.email=demo@example.invalid",
        "-c",
        "commit.gpgSign=false",
        "commit",
        "-qm",
        "Capture rationale",
    ]);

    let workspace = Workspace::init(&temp.path().join("library")).unwrap();
    let project = workspace
        .create_project_with_directory("Workspace", "", Some(&repository), None)
        .unwrap();
    let mut reader = Mcp::start(workspace.root(), &[], None);
    let listed = reader.call("list_git_repositories", json!({"project_id": project.id}));
    assert_eq!(listed["result"]["isError"], false, "{listed}");
    let repositories: Value =
        serde_json::from_str(listed["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(repositories.as_array().unwrap().len(), 1);
    assert_eq!(repositories[0]["working_directory"], true);

    let mut writer = Mcp::start(
        workspace.root(),
        &["--allow-writes", "--actor", "Workspace demo"],
        Some(&root),
    );
    let pinned = writer.succeeds(
        "pin_git_evidence",
        json!({"project_id": project.id, "input": {
            "repository_id": repositories[0]["id"], "path": "decision.txt", "line_start": 1,
        }}),
    );
    let result = reader.succeeds(
        "open_git_evidence",
        json!({"project_id": project.id, "reference": pinned["reference"]}),
    );
    assert_eq!(result["revision"], pinned["revision"]);
    assert_eq!(result["text"], "Recorded in the original commit.\n");
}

#[test]
fn stdio_project_preview_pages_match_the_desktop_and_reject_mixed_sources() {
    let temp = tempfile::tempdir().unwrap();
    let folder = temp.path().join("sources");
    std::fs::create_dir(&folder).unwrap();
    let workspace = Workspace::init(&temp.path().join("library")).unwrap();
    let project = workspace
        .create_project_with_directory("Project", "", Some(&folder), None)
        .unwrap();
    let mut reader = Mcp::start(workspace.root(), &[], Some(&folder));
    for text in [
        format!("{}💡{}", "\"".repeat(32_639), "\t\n".repeat(33_000)),
        "💡".repeat(131_073),
    ] {
        std::fs::write(folder.join("code.rs"), &text).unwrap();
        std::fs::write(folder.join("other.rs"), &text).unwrap();
        let desktop = workspace
            .read_project_file_at(&project.id, None, "code.rs", Some(&folder))
            .unwrap();
        let mut page = reader.succeeds(
            "read_project_file",
            json!({"project_id": project.id, "path":"code.rs"}),
        );
        let first = page["next_cursor"].as_str().expect("next page").to_owned();
        let mut received = page["text"].as_str().unwrap().to_owned();
        while let Some(cursor) = page["next_cursor"].as_str() {
            assert_eq!(page["truncated"], true);
            page = reader.succeeds(
                "read_project_file",
                json!({"project_id": project.id, "path":"code.rs","cursor":cursor}),
            );
            let chunk = page["text"].as_str().unwrap();
            assert!(!chunk.is_empty());
            received.push_str(chunk);
            assert!(received.len() <= desktop.text.len());
        }
        assert_eq!(received, desktop.text);
        assert_eq!(page["truncated"], desktop.truncated);
        assert_eq!(page["source_truncated"], desktop.truncated);
        std::fs::write(folder.join("code.rs"), format!("!{text}")).unwrap();
        for path in ["code.rs", "other.rs"] {
            assert_eq!(
                reader.call(
                    "read_project_file",
                    json!({"project_id": project.id, "path":path, "cursor":first}),
                )["result"]["isError"],
                true
            );
        }
    }
    assert!(workspace.list().unwrap().is_empty());
}

#[test]
fn stdio_browses_live_project_files_and_files_them_under_the_import_root() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("sources");
    let folder = root.join("workspace");
    let nested = folder.join("docs");
    std::fs::create_dir_all(&nested).unwrap();
    let original = nested.join("guide.md");
    std::fs::write(
        &original,
        "# Guide\n\nDocument still at its original path.\n",
    )
    .unwrap();
    std::fs::write(nested.join("compile.rs"), "fn main() {}\n").unwrap();
    let workspace = Workspace::init(&temp.path().join("library")).unwrap();
    workspace.create_collection("Reference").unwrap();
    let project = workspace
        .create_project_with_directory("Workspace", "", Some(&folder), None)
        .unwrap();
    let mut unscoped = Mcp::start(workspace.root(), &[], None);
    assert!(!unscoped.tools().iter().any(
        |tool| tool["name"] == "list_project_directory" || tool["name"] == "read_project_file"
    ));

    let mut reader = Mcp::start(workspace.root(), &[], Some(&root));
    assert!(
        !reader
            .tools()
            .iter()
            .any(|tool| tool["name"] == "register_project_file")
    );
    let listing = reader.succeeds(
        "list_project_directory",
        json!({"project_id": project.id, "directory": "docs"}),
    );
    let entries = listing["entries"].as_array().unwrap();
    let guide_path = Path::new("docs").join("guide.md");
    let code_path = Path::new("docs").join("compile.rs");
    assert!(
        entries.iter().any(
            |entry| entry["path"] == guide_path.to_str().unwrap() && entry["supported"] == true
        )
    );
    assert!(
        entries.iter().any(
            |entry| entry["path"] == code_path.to_str().unwrap() && entry["supported"] == false
        )
    );
    let preview = reader.succeeds(
        "read_project_file",
        json!({"project_id": project.id, "path": code_path}),
    );
    assert_eq!(
        preview,
        json!({"text": "fn main() {}\n", "truncated": false})
    );
    std::fs::write(folder.join("escapes.json"), "\"".repeat(65_536)).unwrap();
    let preview = reader.succeeds(
        "read_project_file",
        json!({"project_id": project.id, "path": "escapes.json"}),
    );
    assert_eq!(preview["truncated"], true);
    assert!(preview["text"].as_str().unwrap().starts_with('"'));
    assert!(workspace.list().unwrap().is_empty());
    assert_eq!(
        reader.call(
            "list_project_directory",
            json!({"project_id": project.id, "directory": ".."})
        )["result"]["isError"],
        true
    );

    let mut writer = Mcp::start(
        workspace.root(),
        &["--allow-writes", "--actor", "Workspace demo"],
        Some(&root),
    );
    let filed = writer.succeeds(
        "register_project_file",
        json!({"project_id": project.id, "path": "docs/guide.md", "collection": "Reference"}),
    );
    assert_eq!(filed["source_path"], original.to_str().unwrap());
    assert_eq!(filed["collections"], json!(["Reference"]));
    assert_eq!(
        workspace.list_project_documents(&project.id).unwrap()[0].id,
        filed["id"]
    );
}

#[test]
fn stdio_project_directories_and_documents_share_scope_across_sessions() {
    let temp = tempfile::tempdir().unwrap();
    let library = temp.path().join("library");
    let root = temp.path().join("sources");
    let project_directory = root.join("workspace");
    std::fs::create_dir_all(&project_directory).unwrap();
    std::fs::write(
        project_directory.join("decisions.md"),
        "# Decisions\n\nThe verification record documents the design of our quasar component after evaluation.",
    )
    .unwrap();
    std::fs::write(root.join("notes.md"), "# Quasar\n\nQuasar quasar quasar.").unwrap();

    let mut writer = Mcp::start(
        &library,
        &["--init", "--allow-writes", "--actor", "Test agent"],
        Some(&root),
    );
    let project = writer.succeeds(
        "create_project",
        json!({"title": "Project scope", "working_directory": "workspace"}),
    );
    let project_id = &project["id"];
    assert_eq!(
        project["working_directory"].as_str(),
        project_directory.canonicalize().unwrap().to_str()
    );
    assert_eq!(
        writer.call(
            "set_project_directory",
            json!({"project_id": project_id, "working_directory": ".."}),
        )["result"]["isError"],
        true
    );
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(temp.path(), root.join("external-link")).unwrap();
        assert_eq!(
            writer.call(
                "create_project",
                json!({"title": "Escaped directory", "working_directory": "external-link"}),
            )["result"]["isError"],
            true
        );
    }

    let local = writer.succeeds("register_file", json!({"path": "workspace/decisions.md"}));
    let extra = writer.succeeds("register_file", json!({"path": "notes.md"}));
    let mut reader = Mcp::start(&library, &[], None);
    let project_arg = json!({"project_id": project_id});
    let search_args = json!({"project_id": project_id, "query": "quasar"});
    let files = reader.succeeds("list_project_documents", project_arg.clone());
    assert_eq!(files["documents"].as_array().unwrap().len(), 1);
    assert_eq!(files["documents"][0]["id"], local["id"]);
    assert_eq!(
        reader.succeeds("search", json!({"query": "quasar", "limit": 1}))["results"][0]["document_id"],
        extra["id"],
    );
    let results = reader.succeeds(
        "search_project",
        json!({"project_id": project_id, "query": "quasar", "limit": 1}),
    );
    assert_eq!(results["results"].as_array().unwrap().len(), 1);
    assert_eq!(results["results"][0]["document_id"], local["id"]);
    assert_eq!(results["results"][0]["version_id"], local["version_id"]);
    assert!(!reader.tools().iter().any(|tool| {
        tool["name"] == "set_project_directory" || tool["name"] == "set_project_document"
    }));

    let mut writer_without_root =
        Mcp::start(&library, &["--allow-writes", "--actor", "Test agent"], None);
    assert_eq!(
        writer_without_root.call(
            "set_project_directory",
            json!({"project_id": project_id, "working_directory": project_directory}),
        )["result"]["isError"],
        true
    );
    writer_without_root.succeeds(
        "set_project_document",
        json!({"project_id": project_id, "document_id": extra["id"], "attached": true}),
    );
    let files = reader.succeeds(
        "list_project_documents",
        json!({"project_id": project_id, "limit": 1}),
    );
    assert_eq!(files["next_offset"], 1);
    assert_eq!(
        reader.succeeds("search_project", search_args)["results"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    writer_without_root.succeeds("set_project_directory", project_arg.clone());
    let files = reader.succeeds("list_project_documents", project_arg);
    assert_eq!(files["documents"].as_array().unwrap().len(), 1);
    assert_eq!(files["documents"][0]["id"], extra["id"]);
}

#[test]
fn stdio_workspace_operations_share_storage_and_permissions() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("library");
    let input = temp.path().join("documents");
    std::fs::create_dir(&input).unwrap();
    std::fs::write(input.join("runbook.txt"), "A verified runbook.").unwrap();
    std::fs::write(temp.path().join("outside.txt"), "Outside the import root.").unwrap();
    write_pdf(&input.join("source.pdf"));

    let mut write = Mcp::start(
        &root,
        &[
            "--init",
            "--allow-writes",
            "--actor",
            "Test agent",
            "--session",
            "review",
        ],
        Some(&input),
    );
    let info = write.succeeds("library_info", json!({}));
    assert_eq!(info["writes_allowed"], true);
    assert_eq!(info["session"], "review");
    let writes = write.tools();
    assert!(writes.iter().any(|tool| tool["name"] == "import_file"));
    assert!(writes.iter().all(|tool| !matches!(
        tool["name"].as_str(),
        Some("enable_semantic_search" | "disable_semantic_search")
    )));

    for path in ["../outside.txt", "."] {
        let rejected = write.call("import_file", json!({"path": path}));
        assert_eq!(rejected["result"]["isError"], true, "{rejected}");
    }
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(temp.path().join("outside.txt"), input.join("escape.txt"))
            .unwrap();
        let rejected = write.call("import_file", json!({"path": "escape.txt"}));
        assert_eq!(rejected["result"]["isError"], true, "{rejected}");
    }

    let runbook = write.succeeds("import_file", json!({"path": "runbook.txt"}));
    let pdf = write.succeeds("import_file", json!({"path": "source.pdf"}));
    let (pdf_id, pdf_version) = (&pdf["id"], &pdf["version_id"]);
    assert_eq!(
        write.succeeds("list_documents", json!({"limit": 1}))["next_offset"],
        1
    );
    assert_eq!(
        write.succeeds("inspect_document", json!({"document_id": pdf_id}))["versions"][0]["id"],
        *pdf_version,
    );
    assert_eq!(
        write.succeeds(
            "read_preview",
            json!({
                "document_id": runbook["id"], "version_id": runbook["version_id"],
            })
        )["section"]["text"],
        "A verified runbook.",
    );
    let raw = write.succeeds(
        "read_pdf",
        json!({"document_id": pdf_id, "version_id": pdf_version, "length": 5}),
    );
    assert_eq!(raw["data"], "JVBERi0=");
    assert_eq!(raw["next_offset"], 5);

    write.succeeds("create_collection", json!({"name": "Verification"}));
    assert_eq!(
        write.succeeds(
            "add_to_collection",
            json!({"document_id": pdf_id, "name": "Verification"})
        )["collections"],
        json!(["Verification"]),
    );
    assert_eq!(
        write.succeeds(
            "add_tag",
            json!({"document_id": pdf_id, "name": "Evidence"})
        )["tags"],
        json!(["Evidence"]),
    );
    write.succeeds(
        "add_to_collection",
        json!({"document_id": runbook["id"], "name": "Verification"}),
    );
    write.succeeds(
        "add_tag",
        json!({"document_id": runbook["id"], "name": "Evidence"}),
    );
    let search = write.succeeds(
        "search",
        json!({
            "query": "verified runbook", "limit": 30, "collection": "Verification",
            "tag": "Evidence", "kind": "text",
        }),
    );
    assert_eq!(search["results"][0]["document_id"], runbook["id"]);
    for filters in [
        json!({"collection": "Wrong collection"}),
        json!({"tag": "Wrong tag"}),
        json!({"kind": "pdf"}),
    ] {
        let mut arguments = json!({"query": "verified runbook"});
        arguments
            .as_object_mut()
            .unwrap()
            .extend(filters.as_object().unwrap().clone());
        assert_eq!(write.succeeds("search", arguments)["results"], json!([]));
    }

    let mark = write.succeeds(
        "create_pdf_highlight",
        json!({
            "document_id": pdf_id, "version_id": pdf_version,
            "input": { "page": 1, "quote": "Evidence quote", "color": "#ffcf3b",
                "rects": [{"x": 0.1, "y": 0.2, "width": 0.3, "height": 0.1}] },
        }),
    );
    let mark_id = &mark["id"];
    write.succeeds("update_pdf_highlight_note", json!({
        "document_id": pdf_id, "version_id": pdf_version, "highlight_id": mark_id, "note": "Recorded rationale.",
    }));
    assert_eq!(
        write.succeeds(
            "list_pdf_highlights",
            json!({"document_id": pdf_id, "version_id": pdf_version})
        )["highlights"][0]["note"],
        "Recorded rationale.",
    );
    let drawing = write.succeeds(
        "create_pdf_drawing",
        json!({
            "document_id": pdf_id, "version_id": pdf_version,
            "input": { "kind": "note", "page": 1, "color": "#ffcf3b", "width": 0.01,
                "points": [{"x": 0.1, "y": 0.2}], "note": "Page evidence." },
        }),
    );
    assert_eq!(
        write.succeeds(
            "list_pdf_drawings",
            json!({"document_id": pdf_id, "version_id": pdf_version})
        )["drawings"][0]["id"],
        drawing["id"],
    );

    let note = write.succeeds("create_note", json!({"title": "Handoff"}));
    let note_id = &note["id"];
    let cited = write.succeeds(
        "send_highlight_to_note",
        json!({
            "document_id": pdf_id, "version_id": pdf_version, "highlight_id": mark_id,
            "note_id": note_id, "expected_version_id": note["version_id"],
        }),
    );
    assert_ne!(cited["version_id"], note["version_id"]);
    let uri = format!(
        "knowledge://pdf/{}/{}/1",
        pdf_id.as_str().unwrap(),
        pdf_version.as_str().unwrap()
    );
    let body = write.succeeds(
        "get_note",
        json!({
            "document_id": note_id, "version_id": cited["version_id"],
        }),
    );
    let body = body["text"].as_str().unwrap();
    assert!(
        body.contains("Evidence quote")
            && body.contains("Recorded rationale.")
            && body.contains(&uri)
    );
    let resolved = write.succeeds(
        "resolve_pdf_citation",
        json!({"uri": uri.to_ascii_uppercase()}),
    );
    assert_eq!(resolved["page"], 1);
    assert_eq!(resolved["version_id"], *pdf_version);
    assert_eq!(
        write.succeeds("pdf_backlinks", json!({"document_id": pdf_id}))["backlinks"][0]["note_id"],
        *note_id,
    );
    let duplicated = write.succeeds(
        "cite_page",
        json!({
            "document_id": pdf_id, "version_id": pdf_version, "page": 1,
            "note_id": note_id, "expected_version_id": cited["version_id"],
        }),
    );
    assert_eq!(duplicated["version_id"], cited["version_id"]);
    let stale = write.call(
        "save_note",
        json!({
            "document_id": note_id, "expected_version_id": note["version_id"], "content": "stale",
        }),
    );
    assert_eq!(stale["result"]["isError"], true, "{stale}");

    write.succeeds(
        "erase_pdf_marks",
        json!({
            "document_id": pdf_id, "version_id": pdf_version,
            "input": {"highlight_ids": [mark_id], "drawing_ids": [drawing["id"]]},
        }),
    );
    assert_eq!(
        write.succeeds(
            "list_pdf_drawings",
            json!({"document_id": pdf_id, "version_id": pdf_version})
        )["drawings"],
        json!([]),
    );
    let session = json!({
        "tabs": [{
            "id": pdf_id, "version": pdf_version, "page": 1,
            "reader": {"layout": "vertical", "fit": "width", "zoom": 1},
        }],
        "primary": pdf_id, "active": "primary", "split": 50,
        "detailsOpen": true, "theme": "dark",
    });
    write.succeeds("save_workspace_session", json!({"session": session}));
    assert_eq!(
        write.succeeds("get_workspace_session", json!({}))["session"],
        session
    );

    let desktop = Workspace::open(&root).unwrap();
    assert_eq!(desktop.get_session("review").unwrap(), Some(session));
    assert_eq!(
        desktop
            .get_note(
                note_id.as_str().unwrap(),
                cited["version_id"].as_str().unwrap()
            )
            .unwrap(),
        body,
    );

    let mut read = Mcp::start(&root, &[], None);
    assert!(
        read.tools()
            .iter()
            .all(|tool| tool["annotations"]["readOnlyHint"] == true)
    );
    let denied = read.call("create_note", json!({"title": "Denied"}));
    assert!(denied.get("error").is_some(), "{denied}");
    let denied = read.call("enable_semantic_search", json!({}));
    assert!(denied.get("error").is_some(), "{denied}");
    let semantic = read.succeeds("semantic_search_status", json!({}));
    assert_eq!(semantic["available"], cfg!(feature = "inference"));
    assert_eq!(
        read.succeeds("library_info", json!({}))["writes_allowed"],
        false
    );
}

#[test]
fn registered_files_are_discoverable_to_readers_and_mutations_stay_in_scope() {
    let data = tempfile::tempdir().unwrap();
    let library = data.path().join("library");
    let sources = data.path().join("sources");
    std::fs::create_dir(&sources).unwrap();
    let first = sources.join("original.md");
    let moved = sources.join("relocated.md");
    let outside = data.path().join("private.md");
    std::fs::write(
        &first,
        "# Registering files\nPaper provenance resides on disk.",
    )
    .unwrap();
    std::fs::write(&outside, "Confined access").unwrap();
    let mut writer = Mcp::start(
        &library,
        &["--init", "--allow-writes", "--actor", "File curator"],
        Some(&sources),
    );
    let outside_path = outside.to_str().unwrap();
    let denied = writer.call("register_file", json!({"path": outside_path}));
    assert_eq!(denied["result"]["isError"], true, "{denied}");
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&outside, sources.join("redirect.md")).unwrap();
        let denied = writer.call("register_file", json!({"path": "redirect.md"}));
        assert_eq!(denied["result"]["isError"], true, "{denied}");
    }
    let item = writer.succeeds("register_file", json!({"path": "original.md"}));
    assert_eq!(item["source_path"], first.to_str().unwrap());
    assert_eq!(item["managed"], false);
    assert_eq!(
        std::fs::read_dir(library.join("originals"))
            .unwrap()
            .count(),
        0
    );

    let mut reader = Mcp::start(&library, &[], None);
    let results = reader.succeeds("search", json!({"query": "provenance"}));
    assert_eq!(results["results"][0]["document_id"], item["id"]);
    let denied = reader.call("register_file", json!({"path": "original.md"}));
    assert!(denied.get("error").is_some(), "{denied}");
    std::fs::rename(first, &moved).unwrap();
    let denied = writer.call(
        "relink_registered_file",
        json!({"document_id": item["id"], "path": outside_path}),
    );
    assert_eq!(denied["result"]["isError"], true, "{denied}");
    let linked = writer.succeeds(
        "relink_registered_file",
        json!({"document_id": item["id"], "path": "relocated.md"}),
    );
    assert_eq!(linked["id"], item["id"]);
    assert_eq!(linked["version_id"], item["version_id"]);
    assert_eq!(linked["source_path"], moved.to_str().unwrap());
    std::fs::write(
        &moved,
        "# Refreshed\nLater observations supersede the first version.",
    )
    .unwrap();
    let refreshed = writer.succeeds(
        "refresh_registered_file",
        json!({"document_id": item["id"]}),
    );
    assert_ne!(refreshed["version_id"], item["version_id"]);
    let results = reader.succeeds("search", json!({"query": "observations"}));
    assert_eq!(results["results"][0]["version_id"], refreshed["version_id"]);
}

#[cfg(feature = "inference")]
#[test]
fn writing_a_note_via_mcp_schedules_the_bundled_index() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("library");
    let mut writer = Mcp::start(
        &root,
        &["--init", "--allow-writes", "--actor", "Test writer"],
        None,
    );
    let note = writer.succeeds("create_note", json!({"title":"Divider reference"}));
    writer.succeeds(
        "save_note",
        json!({
            "document_id":note["id"],
            "expected_version_id":note["version_id"],
            "content":"A splitter's pointer target extends past its narrow visible divider."
        }),
    );

    let mut reader = Mcp::start(&root, &[], None);
    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    loop {
        let status = reader.succeeds("semantic_search_status", json!({}));
        if status["ready"] == true {
            assert_eq!(status["model_installed"], true);
            break;
        }
        assert!(std::time::Instant::now() < deadline, "{status}");
        std::thread::sleep(Duration::from_millis(100));
    }

    let result = reader.succeeds("query", json!({"query":"bigger grab area","limit":1}));
    assert_eq!(result["effective_mode"], "hybrid");
    assert_eq!(result["results"][0]["document_id"], note["id"]);
}

#[test]
fn limited_context_keeps_a_short_blocker_and_accounts_for_every_rank() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let workspace = Workspace::init(&temp.path().join("library"))?;
    let project = workspace.create_project("Release", "Handoff")?;
    let blocker = workspace.record_project(
        &project.id,
        RecordKind::Iteration,
        RecordInput {
            title: "Rollout".into(),
            summary: "Paused".into(),
            open_work: vec!["Resolve the timeout before rollout".into()],
            ..Default::default()
        },
        "Dev",
    )?;
    for i in 1..20 {
        workspace.record_project(
            &project.id,
            RecordKind::Decision,
            RecordInput {
                title: format!("Attempt {i}"),
                summary: "a".repeat(8000),
                rationale: "é".repeat(4000),
                verification: vec!["v".repeat(1000); 7],
                status: RecordStatus::Accepted,
                ..Default::default()
            },
            "Dev",
        )?;
    }

    let ranked = workspace
        .get_project_context(&project.id, "", None, 20)?
        .records;
    let mut reader = Mcp::start(workspace.root(), &[], None);
    let context = reader.succeeds(
        "get_project_context",
        json!({"project_id": project.id, "limit": 20}),
    );
    assert!(serde_json::to_vec(&context)?.len() <= 64 * 1024);
    assert_eq!(context["truncated"], true);
    let full = context["records"].as_array().unwrap();
    assert_eq!(full.last().unwrap()["id"], blocker.id);
    assert_eq!(full.len(), 3);
    let omitted = context["omitted_records"].as_array().unwrap();
    assert_eq!(full.len() + omitted.len(), 20);
    assert_eq!(full[0]["version_id"], ranked[0].version_id);
    assert_eq!(full[1]["version_id"], ranked[1].version_id);
    // A concurrent edit must not change the evidence a reader reopens.
    workspace.record_project(
        &project.id,
        RecordKind::Decision,
        RecordInput {
            record_id: Some(ranked[2].id.clone()),
            expected_version_id: Some(ranked[2].version_id.clone()),
            title: "Later revision".into(),
            summary: "Changed after lookup".into(),
            ..Default::default()
        },
        "Dev",
    )?;
    for (rank, item) in (3..20).zip(omitted) {
        let expected = &ranked[rank - 1];
        assert_eq!(
            item,
            &json!({
                "rank": rank, "record_id": expected.id, "version_id": expected.version_id,
                "context_status": expected.status,
            })
        );
        let reopened = reader.succeeds(
            "get_project_record",
            json!({"project_id": project.id, "record_id": item["record_id"], "version_id": item["version_id"]}),
        );
        assert_eq!(reopened, serde_json::to_value(expected)?);
    }

    // A snapshot can say "accepted" even though it has since been superseded.
    let original = &ranked[18];
    workspace.record_project(
        &project.id,
        RecordKind::Decision,
        RecordInput {
            record_id: Some(ranked[0].id.clone()),
            expected_version_id: Some(ranked[0].version_id.clone()),
            title: "Replacement".into(),
            summary: "Roll back the experiment".into(),
            rationale: "Timeouts persisted".into(),
            status: RecordStatus::Accepted,
            supersedes: Some(original.id.clone()),
            ..Default::default()
        },
        "Dev",
    )?;
    let current = reader.succeeds(
        "get_project_context",
        json!({"project_id": project.id, "limit": 20}),
    );
    let reference = current["omitted_records"]
        .as_array()
        .unwrap()
        .last()
        .unwrap();
    assert_eq!(reference["version_id"], original.version_id);
    assert_eq!(reference["context_status"], "superseded");
    let snapshot = reader.succeeds(
        "get_project_record",
        json!({"project_id": project.id, "record_id": original.id, "version_id": original.version_id}),
    );
    assert_eq!(snapshot["status"], "accepted");
    Ok(())
}

#[test]
fn independent_stdio_sessions_retrieve_saved_project_decisions() {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path().join("library");
    let mut author = Mcp::start(
        &root,
        &["--init", "--allow-writes", "--actor", "Planning agent"],
        None,
    );
    assert!(
        !author
            .tools()
            .iter()
            .any(|tool| tool["name"] == "import_file")
    );
    let project = author.succeeds(
        "create_project",
        json!({
            "title": "Trusticanum", "brief": "Keep the reasoning behind UI changes.",
        }),
    );
    let project_id = project["id"].as_str().unwrap();
    let decision = author.succeeds("record_decision", json!({
        "project_id": project_id,
        "input": {
            "title": "Keep a one pixel divider",
            "summary": "Widen its drag target separately.",
            "rationale": "A wider target improves resizing while preserving the original visual balance.",
            "alternatives": ["Use a thick visible divider"],
            "references": ["apps/frontend/src/style.css", "PR#12"],
            "verification": ["Resizing passed in the AppImage."],
            "revision": "old-commit",
            "status": "accepted",
        },
    }));
    let record_id = decision["id"].as_str().unwrap();
    let previous_id = decision["version_id"].as_str().unwrap();
    assert_eq!(decision["actor"], "Planning agent");
    assert_eq!(decision["kind"], "decision");
    let iteration = author.succeeds(
        "record_iteration",
        json!({
            "project_id": project_id,
            "input": { "title": "Reader layout", "summary": "Shipped the accessible drag target.",
                "references": [record_id], "verification": ["Reader layout smoke passed."] },
        }),
    );
    assert_eq!(iteration["kind"], "iteration");
    drop(author);

    let workspace = Workspace::open(&root).unwrap();
    let revised = workspace
        .record_project(
            project_id,
            RecordKind::Decision,
            RecordInput {
                record_id: Some(record_id.to_owned()),
                expected_version_id: Some(previous_id.to_owned()),
                title: "Keep a one pixel divider".into(),
                summary: "Retain the wider drag target and add keyboard access.".into(),
                rationale: "Keyboard access reaches the same resize operation.".into(),
                references: vec!["apps/frontend/src/style.css".into()],
                revision: Some("new-commit".into()),
                status: RecordStatus::Accepted,
                ..RecordInput::default()
            },
            "Desktop developer",
        )
        .unwrap();
    assert_ne!(revised.version_id, previous_id);

    let mut reader = Mcp::start(&root, &[], None);
    assert_eq!(
        reader.succeeds("list_projects", json!({}))["projects"][0]["id"],
        project_id
    );
    let first_page = reader.succeeds(
        "list_project_records",
        json!({"project_id": project_id, "limit": 1}),
    );
    assert_eq!(first_page["next_offset"], 1);
    assert_eq!(first_page["records"].as_array().unwrap().len(), 1);
    let current = reader.succeeds(
        "get_project_context",
        json!({
            "project_id": project_id, "query": "apps/frontend/src/style.css",
        }),
    );
    assert_eq!(current["records"][0]["version_id"], revised.version_id);
    assert_eq!(current["records"][0]["actor"], "Desktop developer");
    assert_eq!(current["truncated"], false);
    assert_eq!(current["omitted_records"], json!([]));
    let historical = reader.succeeds("get_project_context", json!({
        "project_id": project_id, "query": "apps/frontend/src/style.css", "revision": "old-commit",
    }));
    assert_eq!(historical["records"][0]["version_id"], previous_id);
    assert_eq!(historical["records"][0]["rationale"], decision["rationale"]);
    assert_eq!(
        reader.succeeds(
            "get_project_record",
            json!({"project_id": project_id, "record_id": record_id, "version_id": previous_id}),
        )["rationale"],
        decision["rationale"],
    );
    assert_eq!(
        reader.succeeds(
            "list_project_record_versions",
            json!({"project_id": project_id, "record_id": record_id})
        )["versions"]
            .as_array()
            .unwrap()
            .len(),
        2,
    );
}

#[test]
fn journal_mcp_finds_hook_text_and_pages_evidence_by_unicode_character_and_time()
-> anyhow::Result<()> {
    use rusty_knowledge::journal::{CodexObservation, Kind};
    let temp = tempfile::tempdir()?;
    let cwd = temp.path().join("checkout");
    std::fs::create_dir(&cwd)?;
    let dir = temp.path().join("journal");
    let mut journal = Journal::init(&dir, "demo", vec![])?;
    journal.link(&cwd, Some("demo"))?;
    journal.set_codex_enabled(true)?;
    let text = "Δ".repeat(3005) + " unexpected return";
    let observation = CodexObservation {
        cwd,
        workspace_cwd: None,
        session_id: "s1".into(),
        turn_id: "t1".into(),
        source_id: "prompt:t1".into(),
        kind: Kind::Prompt,
        text: Some(text.clone()),
        tool: None,
        output: None,
    };
    journal.capture_codex(observation)?;
    let entry = journal.list(None, None, None, 1)?.events.remove(0);
    let time = entry.header.observed_at_ms;
    let id = entry.header.event_id;
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_trusticanum"));
    cmd.args(["journal", "--dir"])
        .arg(&dir)
        .args(["mcp", "--project", "demo"]);
    let mut mcp = Mcp::spawn(&mut cmd);
    let hits = mcp.succeeds(
        "list_journal_events",
        json!({"query":"unexpected return","since_ms":time,"until_ms":time+1}),
    );
    assert_eq!(hits["events"][0]["event_id"], id);
    let before = mcp.succeeds("list_journal_events", json!({"until_ms":time}));
    assert_eq!(before["events"], json!([]));
    let first = mcp.succeeds("get_journal_event", json!({"event_id":id}));
    let second = mcp.succeeds(
        "get_journal_event",
        json!({"event_id":id,"offset":first["next_offset"]}),
    );
    assert_eq!(second["next_offset"], Value::Null);
    assert_eq!(
        first["evidence"]["text"].as_str().unwrap().to_owned()
            + second["evidence"]["text"].as_str().unwrap(),
        text
    );
    Ok(())
}

#[test]
#[cfg(feature = "inference")]
fn decision_only_workspace_prepares_the_model_without_requiring_a_document() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("library");
    let mut writer = Mcp::start(
        &root,
        &["--allow-writes", "--actor", "Engineer", "--init"],
        None,
    );
    let project = writer.succeeds(
        "create_project",
        json!({"title":"Decisions only","brief":""}),
    );
    let project_id = &project["id"];
    let decision=writer.succeeds("record_decision",json!({
        "project_id":project_id,"input":{
            "title":"Keep a one pixel divider",
            "summary":"Widen its drag target separately.",
            "rationale":"A wider target improves resizing while preserving the original visual balance.",
            "status":"accepted"
        }
    }));
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    loop {
        let status = writer.succeeds("semantic_search_status", json!({}));
        if status["ready"] == true {
            break;
        }
        assert!(
            status["job"].is_object() && std::time::Instant::now() < deadline,
            "{status}"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
    let mut reader = Mcp::start(&root, &[], None);
    let context=reader.succeeds("get_project_context",json!({
        "project_id":project_id,"query":"Why did we retain a narrow separator between reading areas?"
    }));
    assert_eq!(context["records"][0]["id"], decision["id"], "{context}");
    assert!(Workspace::open(&root).unwrap().list().unwrap().is_empty());
}
