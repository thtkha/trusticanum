use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use anyhow::{Result, ensure};
use rusty_knowledge::journal::{Event, Journal, Kind, Source, StreamState};
use serde_json::{Value, json};

const SECRET: &str = "private-fixture-key-010";
const EXE: &str = env!("CARGO_BIN_EXE_trusticanum");

struct Fixture {
    root: tempfile::TempDir,
    dir: PathBuf,
    workspace: PathBuf,
    config: PathBuf,
}

impl Fixture {
    fn new() -> Result<Self> {
        let root = tempfile::tempdir()?;
        let dir = root.path().join("activity; private");
        let workspace = root.path().join("working");
        let config = root.path().join("claude's profile");
        for path in [&workspace, &config] {
            fs::create_dir(path)?;
        }
        let this = Self {
            root,
            dir,
            workspace,
            config,
        };
        this.journal([
            "init",
            "--workspace",
            "research",
            "--redact-env",
            "TC_TEST_SECRET",
        ])?;
        this.journal(["link", "platform", this.workspace.to_str().unwrap()])?;
        Ok(this)
    }

    fn cli(&self) -> Command {
        let mut command = Command::new(EXE);
        command
            .env_clear()
            .env("HOME", self.root.path())
            .env("PATH", "/usr/bin:/bin")
            .env("TC_TEST_SECRET", SECRET)
            .env("CLAUDE_CONFIG_DIR", &self.config)
            .env("XDG_STATE_HOME", self.root.path().join("xdg-state"));
        command
    }

    fn run(&self, args: impl IntoIterator<Item = impl AsRef<std::ffi::OsStr>>) -> Output {
        self.cli()
            .args(["journal", "--dir"])
            .arg(&self.dir)
            .args(args)
            .output()
            .unwrap()
    }

    fn journal(
        &self,
        args: impl IntoIterator<Item = impl AsRef<std::ffi::OsStr>>,
    ) -> Result<Value> {
        checked(self.run(args))
    }

    fn live(&self, hook: &str, envelope: Value) -> Result<()> {
        let mut child = Command::new("/bin/sh")
            .args(["-c", hook])
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", self.root.path())
            .env("TC_TEST_SECRET", SECRET)
            .env("CLAUDE_CONFIG_DIR", &self.config)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        serde_json::to_writer(child.stdin.take().unwrap(), &envelope)?;
        let output = child.wait_with_output()?;
        ensure!(
            output.status.success() && output.stdout.is_empty() && output.stderr.is_empty(),
            "capture hook must not emit anything or change the assistant's control flow"
        );
        Ok(())
    }

    fn event(&self, name: &str, session: &str, more: Value) -> Value {
        let mut row = json!({
            "hook_event_name": name, "session_id": session, "cwd": self.workspace,
            "transcript_path": self.root.path().join("NEVER_FOLLOW.jsonl"),
            "unrelated": {"secret": "IGNORE_UNRECOGNIZED_FIELD"}
        });
        row.as_object_mut()
            .unwrap()
            .extend(more.as_object().unwrap().clone());
        row
    }
}

fn checked(output: Output) -> Result<Value> {
    ensure!(
        output.status.success(),
        "CLI failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    if output.stdout.is_empty() {
        Ok(Value::Null)
    } else {
        Ok(serde_json::from_slice(&output.stdout)?)
    }
}

#[test]
fn sensitive_claude_tool_id_is_never_written_to_pending_state() -> Result<()> {
    let f = Fixture::new()?;
    let hooks = f.journal(["claude", "print"])?;
    f.journal(["claude", "install"])?;
    let send = |name: &str, data: Value| {
        f.live(
            hooks["hooks"][name][0]["hooks"][0]["command"]
                .as_str()
                .unwrap(),
            f.event(name, "claude-fixture", data),
        )
    };
    send("SessionStart", json!({"source": "startup"}))?;
    send("UserPromptSubmit", json!({"prompt": "Run a test"}))?;
    let db = rusqlite::Connection::open_with_flags(
        f.dir.join("journal.sqlite"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?;
    let pending = |id: &str| {
        db.query_row(
            "SELECT count(*) FROM claude_pending_tools WHERE tool_id=?1",
            [id],
            |r| r.get::<_, i64>(0),
        )
    };
    let call =
        |id| json!({"tool_name":"Bash","tool_use_id":id,"tool_input":{"command":"cargo test"}});
    send("PreToolUse", call("safe-id"))?;
    assert_eq!(pending("safe-id")?, 1);
    // Interrupt here, with no PostToolUse to remove the pending identity.
    send("PreToolUse", call(SECRET))?;
    assert_eq!(pending(SECRET)?, 0);
    assert_eq!(f.journal(["status"])?["events"], 1);
    Ok(())
}

fn append_file(path: &Path, rows: &[Value]) -> Result<()> {
    let mut file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?;
    for row in rows {
        serde_json::to_writer(&mut file, row)?;
        file.write_all(b"\n")?;
    }
    Ok(())
}

#[test]
fn paginated_codex_masks_structured_arguments_before_json_escaping() -> Result<()> {
    let f = Fixture::new()?;
    let secret = "fixture [\"quote\"]\\path\n🔐end";
    let file = f.root.path().join("paginated-private.jsonl");
    append_file(
        &file,
        &[
            codex_row(
                "session_meta",
                json!({"id":"paged-private","cwd":f.workspace,"source":"exec","history_mode":"paginated"}),
                0,
            ),
            codex_row(
                "event_msg",
                json!({"type":"item_completed","thread_id":"paged-private","turn_id":"turn-1","item":{
                    "type":"CommandExecution","id":"command-1","cwd":f.workspace,
                    "command":["cargo", format!("--fixture={secret}"), "--test", "cache"],
                    "status":"completed","exit_code":0,"aggregated_output":"test passed"
                }}),
                1,
            ),
        ],
    )?;
    let invoke = |extra: &[&str]| {
        checked(
            f.cli()
                .env("TC_TEST_SECRET", secret)
                .args(["journal", "--dir"])
                .arg(&f.dir)
                .args(["import-transcript", "codex"])
                .arg(&file)
                .arg("--folder")
                .arg(&f.workspace)
                .args(extra)
                .output()?,
        )
    };
    let review = invoke(&[])?;
    assert_eq!(review["redacted_events"], 1);
    let confirm = review["confirmation"].as_str().unwrap();
    assert_eq!(invoke(&["--apply", "--confirm", confirm])?["inserted"], 1);
    assert_eq!(invoke(&["--apply", "--confirm", confirm])?["replayed"], 1);
    let status = f.journal(["status"])?;
    let event: Event =
        serde_json::from_value(f.journal(["show", status["latest_event_id"].as_str().unwrap()])?)?;
    assert!(event.evidence.redacted);
    assert!(event.evidence.argv.is_empty());
    let retained: Vec<String> = serde_json::from_str(event.evidence.text.as_deref().unwrap())?;
    assert_eq!(
        retained,
        ["cargo", "--fixture=[REDACTED]", "--test", "cache"]
    );
    assert_eq!(event.evidence.stdout, "test passed");
    Ok(())
}

#[test]
fn installed_claude_hooks_record_a_failed_command_before_stop() -> Result<()> {
    let f = Fixture::new()?;
    let settings = f.config.join("settings.json");
    let initial = json!({
        "permissions": {"allow":["Read"]},
        "hooks":{"Stop":[{"hooks":[{"type":"command","command":"unrelated configuration"}]}]}
    });
    fs::write(&settings, serde_json::to_vec(&initial)?)?;
    let before = fs::read(&settings)?;
    let fragment = f.journal(["claude", "print"])?;
    assert_eq!(fs::read(&settings)?, before);
    let command = fragment["hooks"]["SessionStart"][0]["hooks"][0]["command"]
        .as_str()
        .unwrap();
    assert!(command.contains("journal --dir"));
    let preview_only = f
        .cli()
        .args(["integrate", "claude"])
        .env("TRUSTICANUM_JOURNAL", &f.dir)
        .output()?;
    assert!(preview_only.status.success());
    assert_eq!(fs::read(&settings)?, before);
    assert_eq!(f.journal(["claude", "status"])?["enabled"], false);
    f.journal(["claude", "install"])?;
    let edited: Value = serde_json::from_slice(&fs::read(&settings)?)?;
    assert_eq!(edited["permissions"], initial["permissions"]);
    assert_eq!(edited["hooks"]["Stop"][0], initial["hooks"]["Stop"][0]);
    assert_eq!(
        f.journal(["claude", "status"])?["integration"]["last_event_ms"],
        Value::Null
    );
    f.journal(["claude", "install"])?;
    let again: Value = serde_json::from_slice(&fs::read(&settings)?)?;
    assert_eq!(edited, again);

    let session = "claude-fixture";
    let send = |name, more| f.live(command, f.event(name, session, more));
    send("UserPromptSubmit", json!({"prompt": "not a fresh session"}))?;
    send("SessionStart", json!({"source": "startup"}))?;
    send(
        "UserPromptSubmit",
        json!({"prompt": format!("Check offline login; {SECRET}")}),
    )?;
    send(
        "PostToolUse",
        json!({"tool_name":"Bash","tool_use_id":"orphan","tool_input":{"command":"cargo test"},
        "tool_response":{"stdout":"orphan output"}}),
    )?;
    send(
        "PreToolUse",
        json!({"tool_name":"Bash","tool_use_id":"tool-1","tool_input":{"command":"cargo test"},
        "agent_id":"subagent"}),
    )?;
    send(
        "PostToolUse",
        json!({"tool_name":"Bash","tool_use_id":"tool-1","tool_input":{"command":"cargo test"},
        "tool_response":{"stdout":"do not take output from a subagent tool"}}),
    )?;
    let args =
        json!({"tool_name":"Bash","tool_use_id":"test1","tool_input":{"command":"cargo test"}});
    send("PreToolUse", args.clone())?;
    let mut failure = args.clone();
    failure["error"] = json!(format!(
        "Exit code 17\nE-204: bundle manifest missing\n{SECRET}"
    ));
    send("PostToolUseFailure", failure.clone())?;
    send("PostToolUseFailure", failure)?;
    let before_stop = f.journal([
        "list",
        "--query",
        "bundle manifest",
        "--project",
        "platform",
    ])?;
    let hit = &before_stop["events"][0];
    assert_eq!(hit["source"], "claude");
    assert_eq!(hit["tool_reported_error"], true);
    assert_eq!(before_stop["events"].as_array().unwrap().len(), 1);
    let event: Event =
        serde_json::from_value(f.journal(["show", hit["event_id"].as_str().unwrap()])?)?;
    assert_eq!(
        event.evidence.stdout,
        "Exit code 17\nE-204: bundle manifest missing\n[REDACTED]"
    );
    assert_eq!(event.evidence.exit_code, None);
    assert_eq!(event.evidence.stdout_state, StreamState::SourceBounded);
    assert!(event.evidence.redacted && event.evidence.combined_output);
    assert_eq!(f.journal(["list"])?["events"].as_array().unwrap().len(), 2);

    send("Interrupt", json!({"reason":"interrupted"}))?;
    send(
        "UserPromptSubmit",
        json!({"prompt":"Document why this failed"}),
    )?;
    send(
        "Stop",
        json!({"last_assistant_message":"The packaging trial omitted the bundle manifest."}),
    )?;
    send("SessionEnd", json!({"reason":"other"}))?;
    let status = f.journal(["claude", "status"])?;
    assert_eq!(status["integration"]["installed"], true);
    assert!(status["integration"]["last_event_ms"].is_i64());
    f.journal(["claude", "uninstall"])?;
    let removed: Value = serde_json::from_slice(&fs::read(&settings)?)?;
    assert_eq!(removed["permissions"], initial["permissions"]);
    assert_eq!(removed["hooks"]["Stop"], initial["hooks"]["Stop"]);
    assert_eq!(f.journal(["claude", "status"])?["enabled"], false);
    assert_eq!(f.journal(["list"])?["events"].as_array().unwrap().len(), 5);
    Ok(())
}

#[test]
fn claude_capture_requires_fresh_approved_matching_turn() -> Result<()> {
    let f = Fixture::new()?;
    let excluded = f.workspace.join("excluded");
    fs::create_dir(&excluded)?;
    f.journal(["exclude", excluded.to_str().unwrap()])?;
    f.journal(["claude", "install"])?;
    let command = f.journal(["claude", "print"])?["hooks"]["Stop"][0]["hooks"][0]["command"]
        .as_str()
        .unwrap()
        .to_owned();
    let run = |hook, session, more| f.live(&command, f.event(hook, session, more));
    run("SessionStart", "prior", json!({"source":"resume"}))?;
    run(
        "UserPromptSubmit",
        "prior",
        json!({"prompt":"Do not reattach an old chat"}),
    )?;
    run(
        "SessionStart",
        "excluded",
        json!({"source":"startup","cwd":excluded}),
    )?;
    run(
        "UserPromptSubmit",
        "excluded",
        json!({"prompt":"Do not record an excluded session"}),
    )?;
    run("SessionStart", "approved", json!({"source":"startup"}))?;
    run(
        "UserPromptSubmit",
        "approved",
        json!({"prompt":"legitimate prompt"}),
    )?;
    run("CwdChanged", "approved", json!({"new_cwd":excluded}))?;
    run(
        "Stop",
        "approved",
        json!({"last_assistant_message":"do not retain this tail"}),
    )?;
    run(
        "UserPromptSubmit",
        "approved",
        json!({"prompt":"require a fresh session again"}),
    )?;
    run("SessionStart", "stale", json!({"source":"startup"}))?;
    run(
        "UserPromptSubmit",
        "stale",
        json!({"prompt":"before pausing"}),
    )?;
    f.journal(["pause"])?;
    f.journal(["resume"])?;
    run(
        "Stop",
        "stale",
        json!({"last_assistant_message":"consent changed mid-turn"}),
    )?;
    let events = f.journal(["list"])?;
    let events = events["events"].as_array().unwrap();
    assert_eq!(events.len(), 2);
    assert!(events.iter().all(|hit| hit["kind"] == "prompt"));
    Ok(())
}

fn codex_row(kind: &str, payload: Value, second: u8) -> Value {
    json!({"type":kind, "payload":payload, "timestamp": format!("2026-03-10T01:02:{second:02}.123400+02:00")})
}

#[test]
fn resume_selects_a_same_turn_reply_not_the_adjacent_claim() -> Result<()> {
    let f = Fixture::new()?;
    let file = f.root.path().join("exchange.jsonl");
    let msg = |payload, second| codex_row("event_msg", payload, second);
    append_file(
        &file,
        &[
            codex_row(
                "session_meta",
                json!({"id":"questions","cwd":f.workspace,"source":"cli"}),
                0,
            ),
            msg(json!({"type":"task_started","turn_id":"report"}), 1),
            msg(
                json!({"type":"user_message","message":format!("Why was it held? {SECRET}")}),
                2,
            ),
            msg(
                json!({"type":"agent_message","message":"Waiting for review."}),
                2,
            ),
            msg(json!({"type":"task_started","turn_id":"different"}), 3),
            msg(
                json!({"type":"agent_message","message":"Unrelated success."}),
                4,
            ),
        ],
    )?;
    let args = [
        "import-transcript",
        "codex",
        file.to_str().unwrap(),
        "--folder",
        f.workspace.to_str().unwrap(),
    ];
    let preview = f.journal(args)?;
    let confirm = preview["confirmation"].as_str().unwrap();
    f.journal(args.into_iter().chain(["--apply", "--confirm", confirm]))?;
    let brief = checked(
        f.cli()
            .env("TRUSTICANUM_JOURNAL", &f.dir)
            .args(["resume", "--project", "platform", "--json"])
            .output()?,
    )?;
    let exchange = &brief["exchange"];
    assert_eq!(exchange["source"], "codex_transcript");
    assert!(
        exchange["prompt"]["excerpt"]
            .as_str()
            .unwrap()
            .contains("Why was it held?")
    );
    assert!(
        exchange["reply"]["excerpt"]
            .as_str()
            .unwrap()
            .contains("Waiting for review.")
    );
    assert_eq!(
        exchange["prompt"]["timestamp_ms"],
        exchange["reply"]["timestamp_ms"]
    );
    assert!(!brief.to_string().contains(SECRET));
    assert!(!brief.to_string().contains("Unrelated success"));
    assert_eq!(brief["decisions"], json!([]));
    assert_eq!(brief["attempts"], json!([]));
    Ok(())
}

#[test]
fn codex_preview_and_import_are_date_preserving_atomic_and_local_by_default() -> Result<()> {
    let f = Fixture::new()?;
    let file = f.root.path().join("old-rollout.jsonl");
    append_file(
        &file,
        &[
            codex_row(
                "session_meta",
                json!({"id":"codex-old","cwd":f.workspace,"source":"cli",
            "base_instructions":"FORBIDDEN_INTERNAL"}),
                0,
            ),
            codex_row(
                "response_item",
                json!({"type":"message","role":"developer","content":[
            {"type":"input_text","text":"FORBIDDEN_SYSTEM"}]}),
                1,
            ),
            codex_row(
                "event_msg",
                json!({"type":"user_message","message":"Why does search see duplicate decisions?"}),
                2,
            ),
            codex_row(
                "response_item",
                json!({"type":"reasoning","encrypted_content":"FORBIDDEN_REASONING"}),
                3,
            ),
            codex_row(
                "response_item",
                json!({"type":"function_call","name":"read_file","call_id":"read",
            "arguments":"{}"}),
                4,
            ),
            codex_row(
                "response_item",
                json!({"type":"function_call_output","call_id":"read","output":"FORBIDDEN_CREDENTIAL_FILE"}),
                5,
            ),
            codex_row(
                "response_item",
                json!({"type":"function_call","name":"exec_command","call_id":"shell",
            "arguments": serde_json::to_string(&json!({"cmd":"cargo test --test index","workdir":f.workspace}))?}),
                6,
            ),
            codex_row(
                "response_item",
                json!({"type":"function_call_output","call_id":"shell","output":
            format!("E-42: two indistinguishable search hits\n{SECRET}")}),
                7,
            ),
            codex_row(
                "event_msg",
                json!({"type":"agent_message","message":"An aborted write indexed the previous result twice."}),
                8,
            ),
        ],
    )?;
    let path = file.to_str().unwrap();
    let folder = f.workspace.to_str().unwrap();
    let args = ["import-transcript", "codex", path, "--folder", folder];
    let review = f.journal(args)?;
    assert_eq!(review["event_count"], 3);
    assert_eq!(review["first_source_ms"], 1_773_097_322_123i64);
    assert_eq!(review["redacted_events"], 1);
    assert_eq!(review["publish_to"], Value::Null);
    assert_eq!(f.journal(["list"])?["events"], json!([]));
    let old_confirmation = review["confirmation"].as_str().unwrap();
    append_file(
        &file,
        &[codex_row("event_msg", json!({"type":"turn_aborted"}), 9)],
    )?;
    assert!(
        !f.run(
            args.into_iter()
                .chain(["--apply", "--confirm", old_confirmation])
        )
        .status
        .success()
    );
    assert_eq!(f.journal(["list"])?["events"], json!([]));
    let second = f.journal(args)?;
    let confirmation = second["confirmation"].as_str().unwrap();
    let report = f.journal(
        args.into_iter()
            .chain(["--apply", "--confirm", confirmation]),
    )?;
    assert_eq!(report["inserted"], 4);
    assert_eq!(report["queued"], 0);
    assert_eq!(f.journal(args)?["already_present"], 4);
    let report = f.journal(
        args.into_iter()
            .chain(["--apply", "--confirm", confirmation]),
    )?;
    assert_eq!(report["replayed"], 4);
    assert_eq!(report["inserted"], 0);
    let hits = f.journal(["list", "--query", "two indistinguishable"])?;
    let hit = &hits["events"][0];
    assert_eq!(hit["source"], "codex_transcript");
    assert_eq!(hit["delivery"], "local_only");
    let raw = f.journal(["show", hit["event_id"].as_str().unwrap()])?;
    assert_eq!(
        raw["evidence"]["stdout"],
        "E-42: two indistinguishable search hits\n[REDACTED]"
    );
    assert_eq!(raw["evidence"]["exit_code"], Value::Null);
    assert!(
        f.journal(["list", "--query", "FORBIDDEN_"])?["events"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert!(
        !f.run(args.into_iter().chain(["--publish"]))
            .status
            .success()
    );
    assert!(!f.run(args.into_iter().chain(["--apply"])).status.success());
    f.journal(["pause"])?;
    assert!(!f.run(args).status.success());
    Ok(())
}

#[test]
fn claude_transcript_parser_excludes_unapproved_directories_and_reasoning() -> Result<()> {
    let f = Fixture::new()?;
    let file = f.root.path().join("claude-old.jsonl");
    let msg = |role: &str, id: &str, content: Value, dir: &Path| {
        json!({
            "type": role,"timestamp":"2026-02-05T13:15:01Z","uuid":id,"sessionId":"old-claude",
            "cwd":dir,"message":{"role":role,"content":content},
        })
    };
    append_file(
        &file,
        &[
            msg("user", "m1", json!("Check workspace handoff"), &f.workspace),
            msg(
                "assistant",
                "m2",
                json!([
                    {"type":"thinking","thinking":"FORBIDDEN_REASONING"},
                    {"type":"text","text":"I will run the workflow locally."},
                    {"type":"tool_use","id":"bash-1","name":"Bash","input":{"command":"cargo test"}},
                    {"type":"tool_use","id":"read","name":"Read","input":{"file_path":"secret-file"}},
                ]),
                &f.workspace,
            ),
            msg(
                "user",
                "m3",
                json!([
                    {"type":"tool_result","tool_use_id":"bash-1","is_error":true,"content":[
                        {"type":"text","text":"fatal: stale schema"},
                        {"type":"image","source":{"data":"FORBIDDEN_IMAGE"}}
                    ]},
                    {"type":"tool_result","tool_use_id":"read","content":"FORBIDDEN_CREDENTIAL_FILE"},
                ]),
                &f.workspace,
            ),
        ],
    )?;
    let args = [
        "import-transcript",
        "claude",
        file.to_str().unwrap(),
        "--folder",
        f.workspace.to_str().unwrap(),
    ];
    let mut missing_redaction = f.cli();
    let missing_redaction = missing_redaction
        .env_remove("TC_TEST_SECRET")
        .args(["journal", "--dir"])
        .arg(&f.dir)
        .args(args)
        .output()?;
    assert!(!missing_redaction.status.success());
    let review = f.journal(args)?;
    assert_eq!(review["event_count"], 3);
    let confirmation = review["confirmation"].as_str().unwrap();
    let excluded = f.workspace.join("excluded");
    fs::create_dir(&excluded)?;
    f.journal(["exclude", excluded.to_str().unwrap()])?;
    let disallowed = f.root.path().join("mixed.jsonl");
    fs::copy(&file, &disallowed)?;
    append_file(
        &disallowed,
        &[msg(
            "assistant",
            "m4",
            json!("from excluded folder"),
            &excluded,
        )],
    )?;
    assert!(
        !f.run([
            "import-transcript",
            "claude",
            disallowed.to_str().unwrap(),
            "--folder",
            f.workspace.to_str().unwrap()
        ])
        .status
        .success()
    );
    assert!(
        !f.run(
            args.into_iter()
                .chain(["--apply", "--confirm", confirmation])
        )
        .status
        .success()
    );
    let review = f.journal(args)?;
    f.journal(args.into_iter().chain([
        "--apply",
        "--confirm",
        review["confirmation"].as_str().unwrap(),
    ]))?;
    let hits = f.journal(["list", "--project", "platform"])?;
    let row = hits["events"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["kind"] == "command")
        .unwrap();
    let event: Event =
        serde_json::from_value(f.journal(["show", row["event_id"].as_str().unwrap()])?)?;
    assert_eq!(event.header.source, Source::ClaudeTranscript);
    assert_eq!(event.header.kind, Kind::Command);
    assert!(event.evidence.tool_reported_error && event.evidence.combined_output);
    assert_eq!(event.evidence.stdout, "fatal: stale schema");
    assert_eq!(event.evidence.exit_code, None);
    assert!(
        f.journal(["list", "--query", "FORBIDDEN"])?["events"]
            .as_array()
            .unwrap()
            .is_empty()
    );

    let exported = f.run(["export"]);
    assert!(exported.status.success());
    let reader = f.root.path().join("reader");
    let mut restored = Journal::init(&reader, "research", vec![])?;
    let receipt = restored.import(std::io::Cursor::new(exported.stdout))?;
    assert_eq!(receipt.inserted, 3);
    assert_eq!(
        restored.get(Some("platform"), &event.header.event_id)?,
        event
    );
    Ok(())
}

#[test]
fn paginated_codex_transcript_reads_typed_items_and_local_file_uri() -> Result<()> {
    let f = Fixture::new()?;
    let project_subdir = f.workspace.join("spaced directory");
    fs::create_dir(&project_subdir)?;
    let uri = url::Url::from_directory_path(&project_subdir).unwrap();
    let file = f.root.path().join("paginated-rollout.jsonl");
    let item = |value: Value, second| {
        codex_row(
            "event_msg",
            json!({"type":"item_completed","thread_id":"paged-codex","turn_id":"turn-7","item":value}),
            second,
        )
    };
    append_file(
        &file,
        &[
            codex_row(
                "session_meta",
                json!({
                    "id":"paged-codex","cwd":f.workspace,"source":"exec","history_mode":"paginated"
                }),
                0,
            ),
            item(
                json!({"type":"UserMessage","id":"prompt-7","content":[
                    {"type":"text","text":"Does incremental warmup fix the stale cache?"}
                ]}),
                1,
            ),
            item(
                json!({"type":"Reasoning","id":"hidden","raw_content":["FORBIDDEN_REASONING"]}),
                2,
            ),
            item(
                json!({"type":"CommandExecution","id":"command-7","cwd":uri.as_str(),
                    "command":["cargo","test","--test","cache"],"status":"failed","exit_code":2,
                    "aggregated_output":"expected 1 hit, got 2\n<system-reminder>literal stdout marker",
                    "interaction_input":"FORBIDDEN_TERMINAL_INPUT"
                }),
                3,
            ),
            item(
                json!({"type":"AgentMessage","id":"reply-7","content":[
                    {"type":"Text","text":"Invalidating on reconnect was necessary."}
                ]}),
                4,
            ),
        ],
    )?;
    let args = [
        "import-transcript",
        "codex",
        file.to_str().unwrap(),
        "--folder",
        f.workspace.to_str().unwrap(),
    ];
    let review = f.journal(args)?;
    assert_eq!(review["event_count"], 3);
    let confirm = review["confirmation"].as_str().unwrap();
    f.journal(args.into_iter().chain(["--apply", "--confirm", confirm]))?;
    let rows = f.journal(["list", "--query", "literal stdout marker"])?;
    let row = &rows["events"][0];
    let event: Event =
        serde_json::from_value(f.journal(["show", row["event_id"].as_str().unwrap()])?)?;
    assert_eq!(
        event.evidence.stdout,
        "expected 1 hit, got 2\n<system-reminder>literal stdout marker"
    );
    assert_eq!(event.evidence.exit_code, None);
    assert!(event.evidence.tool_reported_error);
    assert_eq!(
        event.evidence.text.as_deref(),
        Some(r#"["cargo","test","--test","cache"]"#)
    );
    assert!(
        f.journal(["list", "--query", "FORBIDDEN"])?["events"]
            .as_array()
            .unwrap()
            .is_empty()
    );

    f.journal(["exclude", project_subdir.to_str().unwrap()])?;
    assert!(!f.run(args).status.success());
    Ok(())
}

#[test]
fn historical_review_rejects_malformed_dates_and_final_symlinks() -> Result<()> {
    let f = Fixture::new()?;
    let file = f.root.path().join("bad-clock.jsonl");
    let mut invalid = codex_row(
        "event_msg",
        json!({"type":"user_message","message":"clock test"}),
        1,
    );
    invalid["timestamp"] = json!("2026-02-31T23:59:59.9998Z");
    append_file(
        &file,
        &[
            codex_row(
                "session_meta",
                json!({"id":"bad-clock","cwd":f.workspace}),
                0,
            ),
            invalid,
        ],
    )?;
    let args = [
        "import-transcript",
        "codex",
        file.to_str().unwrap(),
        "--folder",
        f.workspace.to_str().unwrap(),
    ];
    let bad_time = f.run(args);
    assert!(!bad_time.status.success());
    assert!(String::from_utf8_lossy(&bad_time.stderr).contains("Invalid transcript timestamp"));
    let link = f.root.path().join("another.jsonl");
    std::os::unix::fs::symlink(&file, &link)?;
    let bad_link = f.run([
        "import-transcript",
        "codex",
        link.to_str().unwrap(),
        "--folder",
        f.workspace.to_str().unwrap(),
    ]);
    assert!(!bad_link.status.success());
    assert!(
        String::from_utf8_lossy(&bad_link.stderr).contains("Open the selected transcript file")
    );
    assert_eq!(f.journal(["list"])?["events"], json!([]));
    Ok(())
}

fn codex_import_args<'a>(f: &'a Fixture, file: &'a Path) -> [&'a str; 5] {
    [
        "import-transcript",
        "codex",
        file.to_str().unwrap(),
        "--folder",
        f.workspace.to_str().unwrap(),
    ]
}

fn codex_meta(f: &Fixture, session: &str, from: Option<&str>) -> Value {
    codex_row(
        "session_meta",
        json!({"id":session,"cwd":f.workspace,"source":"cli","forked_from_id":from}),
        0,
    )
}

fn codex_explicit_turn(f: &Fixture, turn: &str, call: &str, start: u8) -> Vec<Value> {
    let event = |kind, more: Value, second| {
        let mut data = json!({"type":kind,"turn_id":turn});
        data.as_object_mut()
            .unwrap()
            .extend(more.as_object().unwrap().clone());
        codex_row("event_msg", data, start + second)
    };
    vec![
        event("task_started", json!({}), 0),
        event("user_message", json!({"message":"Check the deployment"}), 1),
        codex_row(
            "response_item",
            json!({"type":"function_call","name":"exec_command","call_id":call,
                "arguments":json!({"cmd":"cargo test --locked","workdir":f.workspace}).to_string()}),
            start + 2,
        ),
        codex_row(
            "response_item",
            json!({"type":"function_call_output","call_id":call,"output":"same result"}),
            start + 3,
        ),
        event("agent_message", json!({"message":"The check ran."}), 4),
        event("task_complete", json!({}), 5),
    ]
}

fn apply_codex(f: &Fixture, file: &Path) -> Result<Value> {
    let args = codex_import_args(f, file);
    let review = f.journal(args)?;
    f.journal(args.into_iter().chain([
        "--apply",
        "--confirm",
        review["confirmation"].as_str().unwrap(),
    ]))
}

#[test]
fn copied_codex_fork_inherits_only_exact_complete_turns_and_preserves_a_repeated_command()
-> Result<()> {
    let f = Fixture::new()?;
    let parent = f.root.path().join("parent.jsonl");
    let branch = f.root.path().join("branch.jsonl");
    let inherited = codex_explicit_turn(&f, "base-turn", "original-call", 1);
    let alternative = codex_explicit_turn(&f, "parent-next", "parent-call", 7);
    let divergent = codex_explicit_turn(&f, "new-turn", "fresh-call", 7);
    append_file(&parent, &[codex_meta(&f, "original", None)])?;
    append_file(&parent, &inherited)?;
    append_file(&parent, &alternative)?;
    append_file(
        &branch,
        &[
            codex_meta(&f, "branch", Some("original")),
            codex_meta(&f, "original", None), // a copied parent header shifts the raw row numbers
        ],
    )?;
    append_file(&branch, &inherited)?;
    append_file(&branch, &divergent)?;
    let original_parent = fs::read(&parent)?;
    let original_branch = fs::read(&branch)?;
    let args = codex_import_args(&f, &branch);
    assert!(!f.run(args).status.success());
    assert_eq!(f.journal(["status"])?["events"], 0);
    assert_eq!(
        f.journal(codex_import_args(&f, &parent))?["new_complete_turns"],
        2
    );
    assert_eq!(apply_codex(&f, &parent)?["inserted"], 6);
    let preview = f.journal(args)?;
    assert_eq!(preview["event_count"], 3);
    assert_eq!(preview["fork"]["parent_session_id"], "original");
    assert_eq!(preview["fork"]["inherited_turns"], 1);
    assert_eq!(preview["fork"]["inherited_events"], 3);
    let last = preview["fork"]["last_inherited_evidence"]
        .as_str()
        .unwrap()
        .strip_prefix("event:")
        .unwrap();
    assert_eq!(
        f.journal(["show", last])?["header"]["session_id"],
        "original"
    );
    assert_eq!(f.journal(["status"])?["events"], 6);
    let report = apply_codex(&f, &branch)?;
    assert_eq!(report["fork"], preview["fork"]);
    assert_eq!(report["inserted"], 3);
    assert_eq!(report["queued"], 0);
    assert_eq!(apply_codex(&f, &branch)?["replayed"], 3);
    let activity = f.journal(["list", "--query", "same result"])?;
    let events = activity["events"].as_array().unwrap();
    assert_eq!(events.len(), 3); // original attempt and two independent attempts
    assert_eq!(
        events
            .iter()
            .filter(|e| e["session_id"] == "branch")
            .count(),
        1
    );
    assert_eq!(f.journal(["status"])?["events"], 9);
    assert_eq!(fs::read(parent)?, original_parent);
    assert_eq!(fs::read(branch)?, original_branch);
    Ok(())
}

#[test]
fn codex_fork_rejects_changed_partial_cross_project_and_referenced_ancestry() -> Result<()> {
    let f = Fixture::new()?;
    let parent = f.root.path().join("parent.jsonl");
    let inherited = codex_explicit_turn(&f, "base-turn", "original-call", 1);
    append_file(&parent, &[codex_meta(&f, "parent", None)])?;
    append_file(&parent, &inherited)?;
    assert_eq!(apply_codex(&f, &parent)?["inserted"], 3);
    let branch = |label, meta: Value, copied: &[Value]| -> Result<PathBuf> {
        let path = f.root.path().join(format!("{label}.jsonl"));
        append_file(&path, &[meta])?;
        append_file(&path, copied)?;
        append_file(&path, &codex_explicit_turn(&f, "new-turn", "new-call", 7))?;
        Ok(path)
    };
    let mut rewritten = inherited.clone();
    rewritten[3]["payload"]["output"] = json!("not the parent's result");
    let mut ambiguous_suffix = inherited.clone();
    ambiguous_suffix.extend(codex_explicit_turn(&f, "base-turn", "different-call", 7));
    let mut referenced = codex_meta(&f, "referenced", Some("parent"));
    referenced["payload"]["history_base"] = json!({"thread_id":"parent","end_ordinal_exclusive":7});
    let mut wrong_cutoff = codex_meta(&f, "wrong-cutoff", Some("parent"));
    wrong_cutoff["payload"]["forked_from_ordinal_exclusive"] = json!(9999);
    let mut unknown = codex_meta(&f, "unknown", Some("parent"));
    unknown["payload"]["thread_source"] = json!("guardian_review");
    for (name, meta, parent_rows) in [
        (
            "edited",
            codex_meta(&f, "edited", Some("parent")),
            rewritten.as_slice(),
        ),
        (
            "missing-end",
            codex_meta(&f, "missing-end", Some("parent")),
            &inherited[..5],
        ),
        (
            "reused-turn",
            codex_meta(&f, "reused-turn", Some("parent")),
            ambiguous_suffix.as_slice(),
        ),
        ("referenced", referenced, inherited.as_slice()),
        ("wrong-cutoff", wrong_cutoff, inherited.as_slice()),
        ("unknown", unknown, inherited.as_slice()),
    ] {
        let path = branch(name, meta, parent_rows)?;
        assert!(
            !f.run(codex_import_args(&f, &path)).status.success(),
            "{name}"
        );
    }

    let another = f.root.path().join("another-project");
    fs::create_dir(&another)?;
    let folder = another.to_str().unwrap();
    f.journal(["link", "different", folder])?;
    // Keep the copied evidence but change only the source directories in
    // this fixture. A matching turn fingerprint alone cannot cross projects.
    let mixed = branch("mixed", codex_meta(&f, "mixed", Some("parent")), &inherited)?;
    let cross = f.root.path().join("cross-project.jsonl");
    fs::write(
        &cross,
        fs::read_to_string(mixed)?.replace(f.workspace.to_str().unwrap(), folder),
    )?;
    assert!(
        !f.run([
            "import-transcript",
            "codex",
            cross.to_str().unwrap(),
            "--folder",
            folder
        ])
        .status
        .success()
    );
    assert_eq!(f.journal(["status"])?["events"], 3);
    Ok(())
}

#[test]
fn copied_codex_fork_does_not_infer_exact_ancestry_from_masked_output() -> Result<()> {
    let f = Fixture::new()?;
    let plain = f.root.path().join("masked-parent.jsonl");
    let branch = f.root.path().join("masked-branch.jsonl");
    let mut shared = codex_explicit_turn(&f, "base", "call", 1);
    shared[3]["payload"]["output"] = json!(format!("private output: {SECRET}"));
    append_file(&plain, &[codex_meta(&f, "parent", None)])?;
    append_file(&plain, &shared)?;
    let review = f.journal(codex_import_args(&f, &plain))?;
    assert_eq!(review["redacted_events"], 1);
    assert!(review.get("new_complete_turns").is_none());
    assert_eq!(apply_codex(&f, &plain)?["inserted"], 3);
    append_file(&branch, &[codex_meta(&f, "branch", Some("parent"))])?;
    append_file(&branch, &shared)?;
    append_file(
        &branch,
        &codex_explicit_turn(&f, "divergent", "new-call", 7),
    )?;
    let failure = f.run(codex_import_args(&f, &branch));
    assert!(!failure.status.success());
    let diagnostic = String::from_utf8_lossy(&failure.stderr);
    assert!(diagnostic.contains("Cannot prove a copied prefix"));
    assert!(!diagnostic.contains(SECRET));
    assert_eq!(f.journal(["status"])?["events"], 3);
    Ok(())
}

#[test]
fn transcript_tool_id_reuse_does_not_pair_the_wrong_output() -> Result<()> {
    let f = Fixture::new()?;
    let path = f.root.path().join("ambiguous-codex.jsonl");
    let mut turn = codex_explicit_turn(&f, "first", "duplicate", 1);
    let mut unknown = turn[2].clone();
    unknown["payload"]["name"] = json!("other-tool");
    turn.insert(3, unknown);
    append_file(&path, &[codex_meta(&f, "codex-double", None)])?;
    append_file(&path, &turn)?;
    let error = f.run(codex_import_args(&f, &path));
    assert!(!error.status.success());
    assert!(
        String::from_utf8_lossy(&error.stderr).contains("Ambiguous transcript tool call identity")
    );

    let path = f.root.path().join("ambiguous-claude.jsonl");
    let msg = |role: &str, id: &str, content: Value| {
        json!({
            "type":role,"timestamp":"2026-03-16T08:42:01Z",
            "uuid":id,"sessionId":"claude-double","cwd":f.workspace,
            "message":{"role":role,"content":content}
        })
    };
    append_file(
        &path,
        &[
            msg("user", "m1", json!("Check it")),
            msg(
                "assistant",
                "m2",
                json!([
                    {"type":"tool_use","id":"bash-1","name":"Bash","input":{"command":"cargo test"}}
                ]),
            ),
            msg(
                "user",
                "m3",
                json!([
                    {"type":"tool_result","tool_use_id":"bash-1","content":"first result"},
                    {"type":"tool_result","tool_use_id":"bash-1","content":"ambiguous result"}
                ]),
            ),
        ],
    )?;
    let error = f.run([
        "import-transcript",
        "claude",
        path.to_str().unwrap(),
        "--folder",
        f.workspace.to_str().unwrap(),
    ]);
    assert!(!error.status.success());
    assert!(
        String::from_utf8_lossy(&error.stderr)
            .contains("Ambiguous transcript tool result identity")
    );
    assert_eq!(f.journal(["status"])?["events"], 0);
    Ok(())
}

#[test]
fn receiver_and_assistant_recording_remain_separate() -> Result<()> {
    let f = Fixture::new()?;
    let path = f.root.path().join("receiver");
    let mut receiver = Journal::init(&path, "research", vec![])?;
    receiver.require_server()?;
    receiver.set_claude_enabled(true)?;
    assert!(receiver.require_server().is_err());
    receiver.set_claude_enabled(false)?;
    receiver.require_server()?;
    let device = Journal::open_read_only(&f.dir)?;
    receiver.grant(device.device_id(), false)?;
    let result = f
        .cli()
        .args(["journal", "--dir"])
        .arg(&path)
        .args(["claude", "install"])
        .output()?;
    assert!(!result.status.success());
    assert!(!f.config.join("settings.json").exists());
    assert!(!receiver.claude_enabled()?);
    receiver.require_server()?;
    Ok(())
}
