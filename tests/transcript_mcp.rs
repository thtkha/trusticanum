#![cfg(unix)]

use anyhow::{Context, Result, ensure};
use rusty_knowledge::journal::{Journal, historical::Provider};
use serde_json::{Value, json};
use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Output, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::time::Duration;

const PROJECT: &str = "checkout";
const SERVER: &str = "11445566778899001144556677889900";
const ORIGIN: &str = "https://127.0.0.1:18443";
const BODY: &str = "PRIVATE-TRANSCRIPT-FIXTURE-NOT-IN-TOOL-METADATA";

struct Fixture {
    temp: tempfile::TempDir,
    journal: PathBuf,
    folder: PathBuf,
    file: PathBuf,
}

impl Fixture {
    fn new() -> Result<Self> {
        let temp = tempfile::tempdir()?;
        let journal = temp.path().join("journal");
        let folder = temp.path().join("working");
        let file = temp.path().join("rollout.jsonl");
        fs::create_dir(&folder)?;
        let mut device = Journal::init(&journal, "engineering", vec![])?;
        device.link(&folder, Some(PROJECT))?;
        Ok(Self {
            temp,
            journal,
            folder,
            file,
        })
    }

    fn shell(&self) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_trusticanum"));
        cmd.env_clear()
            .env("HOME", self.temp.path())
            .env("PATH", "/usr/bin:/bin")
            .env("TRUSTICANUM_JOURNAL", &self.journal)
            .current_dir(self.temp.path());
        cmd
    }

    fn cmd(&self, file: &Path, project: &str, extra: &[&str]) -> Command {
        let mut cmd = self.shell();
        cmd.args([
            "transcript-mcp",
            "--assistant",
            "codex",
            "--project",
            project,
        ])
        .arg("--file")
        .arg(file)
        .arg("--folder")
        .arg(&self.folder)
        .args(extra);
        cmd
    }

    fn mcp(&self, extra: &[&str]) -> Result<Mcp> {
        Mcp::start(self.cmd(&self.file, PROJECT, extra))
    }

    fn refusal(&self, file: &Path, project: &str, extra: &[&str]) -> Result<Output> {
        let out = self.cmd(file, project, extra).output()?;
        assert!(!out.status.success());
        assert!(
            out.stdout.is_empty(),
            "a refused launcher must not serve MCP"
        );
        Ok(out)
    }

    fn init_rollout(&self) -> Result<()> {
        append(
            &self.file,
            &[
                self.session("trace", None),
                event("user_message", json!({"message":BODY}), 1),
            ],
        )
    }

    fn session(&self, id: &str, parent: Option<&str>) -> Value {
        row(
            "session_meta",
            json!({
                "id":id, "cwd":self.folder, "source":"cli", "forked_from_id":parent
            }),
            0,
        )
    }

    fn state(&self) -> Result<(i64, i64)> {
        let info = Journal::open_read_only(&self.journal)?.status()?;
        Ok((info.events, info.sync.pending))
    }

    // Exercise local enqueue/identity checks without a listener or a real
    // invitation. No token, endpoint communication or automatic sync.
    fn binding(&self, server: &str, origin: &str, receive_only: bool) -> Result<()> {
        let conn = rusqlite::Connection::open(self.journal.join("journal.sqlite"))?;
        conn.execute(
            "INSERT INTO remote(singleton,host,server_id,receive_only)
             VALUES(1,?1,?2,?3)
             ON CONFLICT(singleton) DO UPDATE SET host=excluded.host,server_id=excluded.server_id,
             receive_only=excluded.receive_only",
            rusqlite::params![origin, server, receive_only],
        )?;
        Ok(())
    }
}

fn row(kind: &str, payload: Value, second: u8) -> Value {
    json!({"type":kind,"payload":payload,"timestamp":format!("2026-03-10T01:02:{second:02}Z")})
}

fn event(kind: &str, fields: Value, second: u8) -> Value {
    let mut payload = json!({"type":kind});
    payload
        .as_object_mut()
        .unwrap()
        .extend(fields.as_object().unwrap().clone());
    row("event_msg", payload, second)
}

fn turn(id: &str, text: &str, start: u8) -> Vec<Value> {
    vec![
        event("task_started", json!({"turn_id":id}), start),
        event(
            "user_message",
            json!({"turn_id":id,"message":text}),
            start + 1,
        ),
        event(
            "agent_message",
            json!({"turn_id":id,"message":"Reviewed."}),
            start + 2,
        ),
        event("task_complete", json!({"turn_id":id}), start + 3),
    ]
}

fn append(path: &Path, rows: &[Value]) -> Result<()> {
    let mut out = OpenOptions::new().create(true).append(true).open(path)?;
    for item in rows {
        writeln!(out, "{item}")?;
    }
    Ok(())
}

struct Mcp {
    child: Child,
    input: ChildStdin,
    response: Receiver<Value>,
    id: u64,
}

impl Mcp {
    fn start(mut cmd: Command) -> Result<Self> {
        let mut child = cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).spawn()?;
        let input = child.stdin.take().context("missing MCP stdin")?;
        let stdout = child.stdout.take().context("missing MCP stdout")?;
        let (send, response) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                let Ok(message) = serde_json::from_str(&line) else {
                    break;
                };
                if send.send(message).is_err() {
                    break;
                }
            }
        });
        let mut client = Self {
            child,
            input,
            response,
            id: 0,
        };
        let hello = client.request(
            "initialize",
            json!({
                "protocolVersion":"2025-11-25","capabilities":{},
                "clientInfo":{"name":"transcript-parity-test","version":"1.0.0"}
            }),
        )?;
        ensure!(
            hello["result"]["protocolVersion"] == "2025-11-25",
            "unexpected handshake: {hello}"
        );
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
        let reply = self.response.recv_timeout(Duration::from_secs(10))?;
        ensure!(reply["id"] == self.id, "unexpected response: {reply}");
        Ok(reply)
    }

    fn call(&mut self, name: &str, arguments: Value) -> Result<Value> {
        self.request("tools/call", json!({"name":name,"arguments":arguments}))
    }

    fn good(&mut self, name: &str, arguments: Value) -> Result<Value> {
        let reply = self.call(name, arguments)?;
        assert_eq!(reply["result"]["isError"], false, "{reply}");
        Ok(reply["result"]["structuredContent"].clone())
    }

    fn refused(&mut self, name: &str, arguments: Value) -> Result<Value> {
        let reply = self.call(name, arguments)?;
        assert!(
            reply["result"]["isError"] == true || reply["error"].is_object(),
            "{reply}"
        );
        assert!(
            !reply.to_string().contains(BODY),
            "denial exposed raw transcript text"
        );
        Ok(reply)
    }

    fn review(&mut self) -> Result<Value> {
        let data = self.good("review_transcript", json!({}))?;
        assert!(
            !data.to_string().contains(BODY),
            "review exposed raw transcript text"
        );
        Ok(data)
    }

    fn apply(&mut self, review: &Value) -> Result<Value> {
        self.good(
            "import_transcript",
            json!({"confirmation":review["confirmation"]}),
        )
    }
}

impl Drop for Mcp {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn default_transcript_mcp_is_read_only_scoped_and_matches_the_existing_review() -> Result<()> {
    let f = Fixture::new()?;
    f.init_rollout()?;
    let initial_bytes = fs::read(&f.file)?;
    let expect = Journal::open_read_only(&f.journal)?.review_transcript(
        Provider::Codex,
        &f.file,
        &f.folder,
        false,
    )?;
    let mut mcp = f.mcp(&[])?;
    let advertised = mcp.request("tools/list", json!({}))?;
    let tools = advertised["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0]["name"], "review_transcript");
    assert_eq!(tools[0]["annotations"]["readOnlyHint"], true);
    let review = mcp.review()?;
    assert_eq!(review, serde_json::to_value(expect)?);
    assert_eq!(review["project_id"], PROJECT);
    assert_eq!(review["event_count"], 1);
    assert_eq!(review["publish_to"], Value::Null);
    mcp.refused(
        "review_transcript",
        json!({"path":f.file,"project":"other"}),
    )?;
    mcp.refused(
        "import_transcript",
        json!({"confirmation":review["confirmation"]}),
    )?;
    assert_eq!(f.state()?, (0, 0));
    assert_eq!(fs::read(&f.file)?, initial_bytes);
    f.refusal(&f.file, "other", &[])?;
    let symlink = f.temp.path().join("alias.jsonl");
    std::os::unix::fs::symlink(&f.file, &symlink)?;
    f.refusal(&symlink, PROJECT, &[])?;
    Ok(())
}

#[test]
fn local_commit_requires_exact_review_and_never_queues_even_on_a_paired_device() -> Result<()> {
    let f = Fixture::new()?;
    f.init_rollout()?;
    f.binding(SERVER, ORIGIN, false)?;
    let mut mcp = f.mcp(&["--allow-writes"])?;
    let stale = mcp.review()?;
    append(
        &f.file,
        &[event(
            "agent_message",
            json!({"message":"No command was needed."}),
            2,
        )],
    )?;
    let bytes = fs::read(&f.file)?;
    mcp.refused(
        "import_transcript",
        json!({"confirmation":stale["confirmation"]}),
    )?;
    let reviewed = mcp.review()?;
    assert_ne!(reviewed["confirmation"], stale["confirmation"]);
    assert_eq!(reviewed["event_count"], 2);
    mcp.refused(
        "import_transcript",
        json!({"confirmation":reviewed["confirmation"],"publish":true}),
    )?;
    mcp.refused(
        "import_transcript",
        json!({"confirmation":reviewed["confirmation"],"file":f.file}),
    )?;
    assert_eq!(f.state()?, (0, 0));
    let first = mcp.apply(&reviewed)?;
    assert_eq!(first["inserted"], 2);
    assert_eq!(first["queued"], 0);
    let again = mcp.apply(&reviewed)?;
    assert_eq!(again["inserted"], 0);
    assert_eq!(again["replayed"], 2);
    assert_eq!(f.state()?, (2, 0));
    assert_eq!(fs::read(&f.file)?, bytes);
    Ok(())
}

#[test]
fn changed_approval_and_replaced_selected_objects_are_denied() -> Result<()> {
    let f = Fixture::new()?;
    f.init_rollout()?;
    let mut mcp = f.mcp(&["--allow-writes"])?;
    let reviewed = mcp.review()?;
    let mut journal = Journal::open(&f.journal)?;
    journal.unlink(&f.folder)?;
    journal.link(&f.folder, Some("other"))?;
    mcp.refused("review_transcript", json!({}))?;
    mcp.refused(
        "import_transcript",
        json!({"confirmation":reviewed["confirmation"]}),
    )?;
    assert_eq!(f.state()?, (0, 0));
    journal.unlink(&f.folder)?;
    journal.link(&f.folder, Some(PROJECT))?;
    let reviewed = mcp.review()?;
    fs::rename(&f.file, f.temp.path().join("retained-original.jsonl"))?;
    f.init_rollout()?; // exact same contents, different selected filesystem object
    mcp.refused("review_transcript", json!({}))?;
    mcp.refused(
        "import_transcript",
        json!({"confirmation":reviewed["confirmation"]}),
    )?;
    let mut mcp = f.mcp(&["--allow-writes"])?;
    let reviewed = mcp.review()?;
    fs::rename(&f.folder, f.temp.path().join("retained-folder"))?;
    fs::create_dir(&f.folder)?;
    mcp.refused(
        "import_transcript",
        json!({"confirmation":reviewed["confirmation"]}),
    )?;
    assert_eq!(f.state()?, (0, 0));
    Ok(())
}

#[test]
fn publishing_requires_launch_consent_and_same_reviewed_destination() -> Result<()> {
    let f = Fixture::new()?;
    f.init_rollout()?;
    f.binding(SERVER, ORIGIN, false)?;
    f.refusal(&f.file, PROJECT, &["--allow-writes", "--publish"])?;
    f.refusal(&f.file, PROJECT, &["--publish", "--server", SERVER])?;
    f.refusal(
        &f.file,
        PROJECT,
        &["--allow-writes", "--publish", "--server", "different"],
    )?;
    let mut local = f.mcp(&["--allow-writes"])?;
    let local_review = local.review()?;
    assert_eq!(local.apply(&local_review)?["queued"], 0);
    let flags = ["--allow-writes", "--publish", "--server", SERVER];
    let mut publish = f.mcp(&flags)?;
    let reviewed = publish.review()?;
    assert_eq!(
        reviewed["publish_to"],
        json!({"server_id":SERVER,"host":ORIGIN})
    );
    assert_ne!(reviewed["confirmation"], local_review["confirmation"]);
    publish.refused(
        "import_transcript",
        json!({"confirmation":local_review["confirmation"]}),
    )?;
    f.binding(SERVER, "https://127.0.0.1:18444", false)?;
    publish.refused("review_transcript", json!({}))?;
    publish.refused(
        "import_transcript",
        json!({"confirmation":reviewed["confirmation"]}),
    )?;
    f.binding(SERVER, ORIGIN, true)?;
    f.refusal(&f.file, PROJECT, &flags)?;
    publish.refused(
        "import_transcript",
        json!({"confirmation":reviewed["confirmation"]}),
    )?;
    assert_eq!(f.state()?, (1, 0));
    f.binding(SERVER, ORIGIN, false)?;
    let uploaded = publish.apply(&reviewed)?;
    assert_eq!(uploaded["inserted"], 0);
    assert_eq!(uploaded["replayed"], 1);
    assert_eq!(uploaded["queued"], 1);
    assert_eq!(publish.apply(&reviewed)?["queued"], 0);
    assert_eq!(f.state()?, (1, 1));
    Ok(())
}

#[test]
fn codex_fork_requires_an_attested_launcher_pinned_parent_and_writes_only_suffix() -> Result<()> {
    let f = Fixture::new()?;
    let parent = f.temp.path().join("parent.jsonl");
    let prefix = turn("first-turn", "Decide the contract.", 1);
    append(&parent, &[f.session("base", None)])?;
    append(&parent, &prefix)?;
    append(&f.file, &[f.session("branch", Some("base"))])?;
    append(&f.file, &prefix)?;
    append(
        &f.file,
        &turn("second-turn", "Keep only the independent work.", 6),
    )?;
    let mut fork = f.mcp(&["--allow-writes", "--parent", "base"])?;
    fork.refused("review_transcript", json!({}))?;
    let mut standalone = Mcp::start(f.cmd(&parent, PROJECT, &["--allow-writes"]))?;
    let reviewed = standalone.review()?;
    assert_eq!(standalone.apply(&reviewed)?["inserted"], 2);
    f.mcp(&["--allow-writes"])?
        .refused("review_transcript", json!({}))?;
    f.mcp(&["--allow-writes", "--parent", "different"])?
        .refused("review_transcript", json!({}))?;
    let reviewed = fork.review()?;
    assert_eq!(reviewed["fork"]["parent_session_id"], "base");
    assert_eq!(reviewed["fork"]["inherited_turns"], 1);
    assert_eq!(reviewed["event_count"], 2);
    assert_eq!(fork.apply(&reviewed)?["inserted"], 2);
    assert_eq!(fork.apply(&reviewed)?["inserted"], 0);
    assert_eq!(f.state()?, (4, 0));
    Ok(())
}
