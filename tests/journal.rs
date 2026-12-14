//! All fixtures use disposable non-Git directories. The desktop, model, document
//! library and user's real journal are absent, including during recovery.
#![cfg(unix)]

use std::fs;
use std::io::Write;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use rusty_knowledge::journal::{Evidence, Journal, MAX_STREAM_BYTES, Origin};
use serde_json::{Value, json};

const SECRET: &str = "synthetic-42108-never-persist";
const TOKEN: &str = "JOURNAL_TEST_TOKEN";

fn cli(dir: &Path, cwd: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_trusticanum"));
    cmd.arg("journal")
        .current_dir(cwd)
        .env("RUSTY_KNOWLEDGE_JOURNAL", dir)
        .env_remove("RUSTY_KNOWLEDGE_MODEL")
        .env_remove("RUSTY_KNOWLEDGE_LIBRARY")
        .env_remove(TOKEN);
    cmd
}

fn invoke(cmd: &mut Command, input: &[u8]) -> Output {
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut pipe = child.stdin.take().unwrap();
    std::thread::scope(|s| {
        s.spawn(move || {
            // A rejected input may close its pipe before we finish sending.
            if let Err(e) = pipe.write_all(input) {
                assert_eq!(e.kind(), std::io::ErrorKind::BrokenPipe);
            }
        });
        child.wait_with_output().unwrap()
    })
}

fn success(out: Output) -> Vec<u8> {
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    out.stdout
}

fn ok(cmd: &mut Command, input: &[u8]) -> Value {
    serde_json::from_slice(&success(invoke(cmd, input))).unwrap()
}

fn rejected(cmd: &mut Command, input: &[u8]) -> String {
    let out = invoke(cmd, input);
    assert!(!out.status.success());
    assert!(out.stdout.is_empty());
    let message = String::from_utf8(out.stderr).unwrap();
    assert!(!message.contains(SECRET), "diagnostic exposed a secret");
    message
}

struct Fixture {
    _tmp: tempfile::TempDir,
    state: PathBuf,
    work: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let state = tmp.path().join("state");
        let work = tmp.path().join("checkout");
        fs::create_dir(&work).unwrap();
        Self {
            _tmp: tmp,
            state,
            work,
        }
    }

    fn init(&self, workspace: &str) -> Value {
        self.json(&["init", "--workspace", workspace])
    }

    fn linked() -> Self {
        let f = Self::new();
        f.init("team");
        f.json(&["link", "compiler"]);
        f
    }

    fn cmd(&self) -> Command {
        cli(&self.state, &self.work)
    }

    fn json(&self, args: &[&str]) -> Value {
        ok(self.cmd().args(args), b"")
    }

    fn export(&self) -> Vec<u8> {
        success(self.cmd().arg("export").output().unwrap())
    }

    fn record(&self, body: &Value) -> Value {
        ok(self.cmd().arg("record"), &serde_json::to_vec(body).unwrap())
    }
}

fn result(id: &str) -> Value {
    json!({
        "session_id":"job.4", "source_id":id, "source_sequence":41, "actor":"build-bot",
        "occurred_at_ms": 1780000000123_i64,
        "argv":["/bin/sh","-c","touch MUST_NOT_EXECUTE"], "exit_code":1,
        "stderr":"Package webkit2gtk-4.1 was not found\n"
    })
}

#[test]
fn local_deletion_requires_fresh_review_and_never_targets_server_or_pending_data() {
    let f = Fixture::linked();
    f.record(&result("first"));
    let view = f.json(&["delete-local"]);
    assert_eq!(view["events"], 1);
    assert!(view["confirmation"].is_null());
    success(f.cmd().arg("pause").output().unwrap());
    let review = f.json(&["delete-local"]);
    let token = review["confirmation"].as_str().unwrap();
    assert_eq!(f.json(&["status"])["events"], 1);
    success(f.cmd().arg("resume").output().unwrap());
    f.record(&result("second"));
    success(f.cmd().arg("pause").output().unwrap());
    rejected(
        f.cmd()
            .args(["delete-local", "--apply", "--confirm", token]),
        b"",
    );
    let newer = f.json(&["delete-local"]);
    let token = newer["confirmation"].as_str().unwrap();
    assert_eq!(newer["events"], 2);
    assert_eq!(
        f.json(&["delete-local", "--apply", "--confirm", token])["deleted"],
        2
    );
    let status = f.json(&["status"]);
    assert_eq!(status["events"], 0);
    assert_eq!(status["evidence_sets"], 0);
    assert_eq!(status["routes"].as_array().unwrap().len(), 1);
    assert_eq!(status["paused"], true);
    let receiver = Fixture::new();
    receiver.init("team");
    let mut server = Journal::open(&receiver.state).unwrap();
    server.prepare_server().unwrap();
    server.pause(true).unwrap();
    assert!(rejected(receiver.cmd().arg("delete-local"), b"").contains("server"));
    let pending = Fixture::linked();
    pending.record(&result("pending"));
    success(pending.cmd().arg("pause").output().unwrap());
    let db = rusqlite::Connection::open(pending.state.join("journal.sqlite")).unwrap();
    db.execute_batch(
        "INSERT INTO remote(singleton,host,server_id,receive_only,active)
        VALUES(1,'work','0123456789abcdef0123456789abcdef',0,0);
        INSERT INTO deliveries(event_id) SELECT event_id FROM events;",
    )
    .unwrap();
    let review = pending.json(&["delete-local"]);
    assert!(review["confirmation"].is_null());
    assert_eq!(review["pending"], 1);
    assert_eq!(pending.json(&["status"])["events"], 1);
}

#[test]
fn recover_two_actual_attempts_from_an_archive_with_the_source_gone() {
    let second = Fixture::new();
    let destination = second.init("team");
    let (page, archive) = {
        let first = Fixture::linked();
        let args = [
            "run",
            "--session",
            "build",
            "--",
            "/bin/sh",
            "-c",
            "printf 'source\\r\\n'; printf 'Package webkit2gtk-4.1 was not found\\n' >&2; exit 17",
        ];
        for _ in 0..2 {
            let out = first.cmd().args(args).output().unwrap();
            assert_eq!(out.status.code(), Some(17));
            assert_eq!(out.stdout, b"source\r\n");
            assert_eq!(out.stderr, b"Package webkit2gtk-4.1 was not found\n");
        }
        let status = first.json(&["status"]);
        assert_eq!(status["events"], 2);
        assert_eq!(status["evidence_sets"], 1);
        assert_eq!(status["delivery"], "local_only");
        assert_ne!(status["device_id"], destination["device_id"]);
        let page = first.json(&["list", "--query", "Webkit2GTK-4.1"]);
        assert_eq!(page["events"].as_array().unwrap().len(), 2);
        assert_ne!(page["events"][0]["event_id"], page["events"][1]["event_id"]);
        assert_eq!(fs::read_dir(&first.work).unwrap().count(), 0);
        let archive = first.export();
        assert!(!String::from_utf8_lossy(&archive).contains(first.work.to_str().unwrap()));
        (page, archive)
    };
    for (added, replayed) in [(2, 0), (0, 2)] {
        let report = ok(second.cmd().arg("import"), &archive);
        assert_eq!(report, json!({"inserted":added, "replayed":replayed}));
    }
    assert_eq!(page, second.json(&["list", "--project", "compiler"]));
    assert_eq!(second.export(), archive);
    assert_eq!(second.json(&["status"])["routes"], json!([]));
    let event = second.json(&["show", page["events"][0]["event_id"].as_str().unwrap()]);
    assert_eq!(event["evidence"]["exit_code"], 17);
    assert_eq!(event["evidence"]["stdout"], "source\r\n");
    assert_eq!(
        event["evidence"]["stderr"],
        "Package webkit2gtk-4.1 was not found\n"
    );
    assert_eq!(event["header"]["session_id"], "build");
    assert!(event["header"]["started_at_ms"].is_number());
    assert!(event["header"]["observed_at_ms"].is_number());
    assert!(event["header"]["occurred_at_ms"].is_number());
}

#[test]
fn stdin_replay_is_idempotent_and_a_conflict_never_changes_the_original() {
    let f = Fixture::linked();
    let mut body = result("call-1");
    let receipt = f.record(&body);
    let id = receipt["event_id"].as_str().unwrap();
    assert_eq!(receipt["inserted"], true);
    let original = f.json(&["show", id]);
    assert_eq!(original["header"]["occurred_at_ms"], body["occurred_at_ms"]);
    assert_eq!(original["header"]["source_sequence"], 41);
    assert_eq!(original["evidence"]["stdout_state"], "unavailable");
    assert_eq!(
        f.record(&body),
        json!({"event_id":id, "inserted":false, "redacted":false})
    );
    for (field, value) in [
        ("exit_code", json!(0)),
        ("actor", json!("someone-else")),
        ("stderr", json!("different")),
    ] {
        let mut changed = body.clone();
        changed[field] = value;
        let err = rejected(
            f.cmd().arg("record"),
            &serde_json::to_vec(&changed).unwrap(),
        );
        assert!(err.contains("conflict"));
    }
    assert_eq!(original, f.json(&["show", id]));
    body["source_id"] = json!("call-2");
    let other = f.record(&body);
    assert_ne!(other["event_id"], id);
    let first = f.json(&["list", "--query", "MUST_NOT_EXECUTE", "--limit", "1"]);
    assert_eq!(first["events"][0]["event_id"], other["event_id"]);
    let tail = f.json(&[
        "list",
        "--before",
        &first["next_before"].to_string(),
        "--limit",
        "1",
    ]);
    assert_eq!(tail["events"][0]["event_id"], id);
    assert!(tail["next_before"].is_null());
    assert_eq!(f.json(&["status"])["evidence_sets"], 1);
    assert_eq!(fs::read_dir(&f.work).unwrap().count(), 0);
}

#[test]
fn state_is_private_explicit_and_never_uses_the_cwd_library_or_model() {
    let f = Fixture::new();
    let default = || {
        let mut c = f.cmd();
        c.env_remove("RUSTY_KNOWLEDGE_JOURNAL")
            .env("XDG_STATE_HOME", &f.state)
            .env("RUSTY_KNOWLEDGE_LIBRARY", f.work.join("do-not-open"))
            .env("RUSTY_KNOWLEDGE_MODEL", f.work.join("model-not-present"));
        c
    };
    rejected(default().arg("status"), b"");
    assert!(!f.state.exists());
    let init = ok(default().args(["init", "--workspace", "demo"]), b"");
    let dir = Path::new(init["directory"].as_str().unwrap());
    assert!(dir.starts_with(&f.state));
    for (path, mode) in [(dir.to_owned(), 0o700), (dir.join("journal.sqlite"), 0o600)] {
        assert_eq!(
            fs::metadata(path).unwrap().permissions().mode() & 0o777,
            mode
        );
    }
    assert_eq!(
        ok(default().args(["init", "--workspace", "demo"]), b""),
        init
    );
    rejected(default().args(["init", "--workspace", "other"]), b"");
    rejected(default().args(["link", "demo"]).arg(&f.state), b"");
    rejected(
        default().args(["--dir", "relative", "init", "--workspace", "demo"]),
        b"",
    );
    assert_eq!(fs::read_dir(&f.work).unwrap().count(), 0);
    let alias = f.state.join("alias");
    symlink(dir, &alias).unwrap();
    rejected(default().arg("--dir").arg(alias).arg("status"), b"");
    fs::set_permissions(dir, fs::Permissions::from_mode(0o755)).unwrap();
    rejected(default().arg("status"), b"");
}

#[test]
fn authorization_and_pause_are_checked_before_execution_and_again_before_commit() {
    let f = Fixture::linked();
    let sub = f.work.join("private");
    let outside = f.work.with_file_name("outside");
    fs::create_dir(&sub).unwrap();
    fs::create_dir(&outside).unwrap();
    symlink(&outside, f.work.join("alias")).unwrap();
    rejected(f.cmd().args(["link", "nested", "private"]), b"");
    f.json(&["exclude", "private"]);
    let attempt = ["run", "--", "/bin/sh", "-c", "touch DO_NOT_RUN"];
    for cwd in [&sub, &outside, &f.work.join("alias")] {
        rejected(f.cmd().current_dir(cwd).args(attempt), b"");
        assert!(!cwd.join("DO_NOT_RUN").exists());
    }
    let mut open = Journal::open(&f.state).unwrap();
    let ticket = open
        .prepare(&f.work, Origin::Run, "shell".into(), None, &["echo".into()])
        .unwrap();
    f.json(&["pause"]);
    rejected(f.cmd().args(attempt), b"");
    assert!(!f.work.join("DO_NOT_RUN").exists());
    rejected(
        f.cmd().arg("record"),
        &serde_json::to_vec(&result("pause")).unwrap(),
    );
    f.json(&["resume"]);
    let err = open
        .finish(
            ticket,
            Evidence {
                exit_code: Some(0),
                ..Default::default()
            },
        )
        .unwrap_err();
    assert!(err.to_string().contains("policy changed"));
    assert_eq!(f.json(&["status"])["events"], 0);
    f.json(&["unlink", "private"]);
    ok(
        f.cmd().current_dir(&sub).arg("record"),
        &serde_json::to_vec(&result("ok")).unwrap(),
    );
    f.json(&["unlink"]);
    rejected(f.cmd().args(attempt), b"");
    assert_eq!(f.json(&["status"])["events"], 1);
}

#[test]
fn redact_before_disk_even_across_pipe_buffers_and_fail_closed_when_missing() {
    let f = Fixture::new();
    f.json(&["init", "--workspace", "private", "--redact-env", TOKEN]);
    f.json(&["link", "demo"]);
    rejected(
        f.cmd().args(["run", "--", "/bin/sh", "-c", "touch BOOM"]),
        b"",
    );
    assert!(!f.work.join("BOOM").exists());
    let script = "printf '%08187d%s' 0 \"$1\"; printf '%s' \"$1\" >&2";
    let out = f
        .cmd()
        .env(TOKEN, SECRET)
        .args(["run", "--", "/bin/sh", "-c", script, "sh", SECRET])
        .output()
        .unwrap();
    assert!(out.status.success());
    // Forwarding is not a terminal filter; only the stored copy is sanitized.
    assert!(out.stdout.ends_with(SECRET.as_bytes()));
    assert_eq!(out.stderr, SECRET.as_bytes());
    let status = f.json(&["status"]);
    let item = f.json(&["show", status["latest_event_id"].as_str().unwrap()]);
    assert_eq!(item["evidence"]["redacted"], true);
    assert_eq!(item["evidence"]["argv"][4], "[REDACTED]");
    assert_eq!(item["evidence"]["stderr"], "[REDACTED]");
    assert!(
        item["evidence"]["stdout"]
            .as_str()
            .unwrap()
            .ends_with("[REDACTED]")
    );
    rejected(
        f.cmd().arg("record").env(TOKEN, SECRET),
        &serde_json::to_vec(&result(SECRET)).unwrap(),
    );
    rejected(
        f.cmd().arg("record").env(TOKEN, SECRET),
        format!(r#"{{"{SECRET}":1}}"#).as_bytes(),
    );
    assert!(!String::from_utf8_lossy(&f.export()).contains(SECRET));
    for file in fs::read_dir(&f.state).unwrap() {
        let bytes = fs::read(file.unwrap().path()).unwrap();
        assert!(!bytes.windows(SECRET.len()).any(|b| b == SECRET.as_bytes()));
    }
}

#[test]
fn damaged_or_wrong_scope_archives_are_atomic_and_never_rebind_projects() {
    let f = Fixture::linked();
    f.record(&result("a"));
    f.json(&["unlink"]);
    f.json(&["link", "second"]);
    f.record(&result("b"));
    let archive = f.export();
    let mut corrupted = String::from_utf8(archive.clone())
        .unwrap()
        .replacen("Package", "Changed", 1)
        .into_bytes();
    let dest = Fixture::new();
    dest.init("team");
    assert!(rejected(dest.cmd().arg("import"), &corrupted).contains("checksum"));
    rejected(dest.cmd().arg("import"), &archive[..archive.len() - 10]);
    corrupted = archive.clone();
    corrupted.extend_from_slice(b"trailing\n");
    rejected(dest.cmd().arg("import"), &corrupted);
    assert_eq!(dest.json(&["status"])["events"], 0);
    assert_eq!(dest.json(&["status"])["evidence_sets"], 0);
    let wrong = Fixture::new();
    wrong.init("elsewhere");
    assert!(rejected(wrong.cmd().arg("import"), &archive).contains("workspace"));
    let limited = success(
        f.cmd()
            .args(["export", "--project", "compiler"])
            .output()
            .unwrap(),
    );
    assert_eq!(ok(dest.cmd().arg("import"), &limited)["inserted"], 1);
    assert_eq!(
        dest.json(&["list", "--project", "second"])["events"],
        json!([])
    );
    assert_eq!(
        ok(dest.cmd().arg("import"), &archive),
        json!({"inserted":1,"replayed":1})
    );
    assert_eq!(dest.json(&["status"])["evidence_sets"], 2);
    assert_eq!(fs::read_dir(&dest.work).unwrap().count(), 0);
}

#[test]
fn concurrent_delivery_of_one_occurrence_only_inserts_once() {
    let f = Fixture::linked();
    let bytes = serde_json::to_vec(&result("shared")).unwrap();
    let receipts: Vec<_> = std::thread::scope(|s| {
        let workers: Vec<_> = (0..8)
            .map(|_| s.spawn(|| ok(f.cmd().arg("record"), &bytes)))
            .collect();
        workers.into_iter().map(|h| h.join().unwrap()).collect()
    });
    assert_eq!(receipts.iter().filter(|r| r["inserted"] == true).count(), 1);
    assert!(
        receipts
            .iter()
            .all(|r| r["event_id"] == receipts[0]["event_id"])
    );
    assert_eq!(f.json(&["status"])["events"], 1);
}

#[test]
fn oversized_stream_keeps_the_error_tail_and_masks_a_secret_crossing_the_cut() {
    let f = Fixture::new();
    f.json(&["init", "--workspace", "team", "--redact-env", TOKEN]);
    f.json(&["link", "compiler"]);
    // The final 4 MiB begins exactly eight bytes from the end of the literal.
    let count = (MAX_STREAM_BYTES - 12).to_string();
    let out = f
        .cmd()
        .env(TOKEN, SECRET)
        .args([
            "run",
            "--",
            "/bin/sh",
            "-c",
            "printf '%08192d%s' 0 \"$2\"; head -c \"$1\" /dev/zero | tr '\\000' x; printf 'END\\n'; printf '\\377' >&2",
            "sh",
            &count,
            SECRET,
        ])
        .output()
        .unwrap();
    assert!(out.status.success());
    assert_eq!(out.stdout.len(), 8192 + SECRET.len() + MAX_STREAM_BYTES - 8);
    assert_eq!(out.stderr[0], 0xff);
    let status = f.json(&["status"]);
    let item = f.json(&["show", status["latest_event_id"].as_str().unwrap()]);
    assert_eq!(item["evidence"]["stdout_state"], "tail_only");
    assert_eq!(item["evidence"]["stdout_bytes"], out.stdout.len());
    assert_eq!(item["evidence"]["stderr_bytes"], 1);
    assert_eq!(item["evidence"]["stderr_state"], "omitted_non_utf8");
    let tail = item["evidence"]["stdout"].as_str().unwrap();
    assert_eq!(tail.len(), MAX_STREAM_BYTES);
    assert!(tail.starts_with("********xxx") && tail.ends_with("END\n"));
    assert_eq!(item["evidence"]["stderr"], "");
    let out = f
        .cmd()
        .env(TOKEN, SECRET)
        .args(["run", "--", "./not-present"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(127));
    let status = f.json(&["status"]);
    let item = f.json(&["show", status["latest_event_id"].as_str().unwrap()]);
    assert_eq!(item["evidence"]["spawn_error"], "not_found");
}

#[test]
fn an_occurrence_cannot_be_replayed_into_a_different_project_after_relinking() {
    let f = Fixture::linked();
    let body = result("retry-offline");
    let id = f.record(&body)["event_id"].clone();
    f.json(&["unlink"]);
    f.json(&["link", "different"]);
    assert!(
        rejected(f.cmd().arg("record"), &serde_json::to_vec(&body).unwrap()).contains("conflict")
    );
    assert_eq!(
        f.json(&["list", "--project", "different"])["events"],
        json!([])
    );
    assert_eq!(
        f.json(&["show", id.as_str().unwrap()])["header"]["project_id"],
        "compiler"
    );
    f.json(&["unlink"]);
    f.json(&["link", "compiler"]);
    assert_eq!(f.record(&body)["inserted"], false);
}

#[test]
fn masking_keeps_large_attempts_and_summary_never_joins_separate_arguments_as_a_secret() {
    let f = Fixture::new();
    f.json(&["init", "--workspace", "private", "--redact-env", TOKEN]);
    f.json(&["link", "demo"]);
    let mut body = result("split");
    body["argv"] = json!(["tool", "synthetic", "two", "words"]);
    let multiword = "synthetic two words";
    ok(
        f.cmd().arg("record").env(TOKEN, multiword),
        &serde_json::to_vec(&body).unwrap(),
    );
    assert!(!f.json(&["list"]).to_string().contains(multiword));
    let token = "TOKEN1";
    body["source_id"] = json!("large");
    body["stderr"] = json!(token.repeat(500_000));
    let res = ok(
        f.cmd().arg("record").env(TOKEN, token),
        &serde_json::to_vec(&body).unwrap(),
    );
    assert_eq!(res["redacted"], true);
    let item = f.json(&["show", res["event_id"].as_str().unwrap()]);
    assert!(!item.to_string().contains(token));
    assert_eq!(item["evidence"]["exit_code"], 1);
    assert_eq!(f.json(&["status"])["events"], 2);
}

#[test]
fn streaming_an_archive_does_not_hold_a_lock_while_waiting_for_external_io() {
    use std::io::{BufReader, Read};
    struct Probed<'a> {
        db: rusqlite::Connection,
        lines: std::str::Lines<'a>,
        buffer: Vec<u8>,
        checks: usize,
    }
    impl<'a> Probed<'a> {
        fn new(f: &Fixture, text: &'a str) -> Self {
            let db = rusqlite::Connection::open(f.state.join("journal.sqlite")).unwrap();
            db.busy_timeout(std::time::Duration::ZERO).unwrap();
            Self {
                db,
                lines: text.lines(),
                buffer: Vec::new(),
                checks: 0,
            }
        }
        fn check(&mut self) {
            self.db
                .execute_batch("BEGIN EXCLUSIVE; ROLLBACK;")
                .expect("archive external I/O blocked a recorder");
            self.checks += 1;
        }
    }
    impl Write for Probed<'_> {
        fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
            self.check();
            self.buffer.extend_from_slice(data);
            Ok(data.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    impl Read for Probed<'_> {
        fn read(&mut self, mut into: &mut [u8]) -> std::io::Result<usize> {
            self.check();
            if let Some(line) = self.lines.next() {
                writeln!(into, "{line}")?;
                Ok(line.len() + 1)
            } else {
                Ok(0)
            }
        }
    }
    let source = Fixture::linked();
    source.record(&result("early"));
    let mut writer = Probed::new(&source, "");
    Journal::open_read_only(&source.state)
        .unwrap()
        .export(None, &mut writer)
        .unwrap();
    assert!(writer.checks >= 3);
    let dest = Fixture::new();
    dest.init("team");
    let mut reader = Probed::new(&dest, std::str::from_utf8(&writer.buffer).unwrap());
    Journal::open(&dest.state)
        .unwrap()
        .import(BufReader::new(&mut reader))
        .unwrap();
    assert!(reader.checks >= 3);
    assert_eq!(dest.json(&["status"])["events"], 1);
}

#[test]
fn restored_history_is_not_a_new_approval_and_a_conflicting_replay_rolls_back() {
    use sha2::{Digest, Sha256};

    let source = Fixture::linked();
    source.record(&result("first"));
    source.json(&["unlink"]);
    source.json(&["link", "late"]);
    let mut partial = result("last");
    partial["stderr_truncated"] = json!(true);
    partial["stdout"] = json!("");
    partial.as_object_mut().unwrap().remove("occurred_at_ms");
    let last = source.record(&partial);
    let late = success(
        source
            .cmd()
            .args(["export", "--project", "late"])
            .output()
            .unwrap(),
    );
    let receiver = Fixture::new();
    receiver.init("team");
    ok(receiver.cmd().arg("import"), &late);
    let show = receiver.json(&["show", last["event_id"].as_str().unwrap()]);
    assert!(show["header"]["occurred_at_ms"].is_null());
    assert_eq!(show["evidence"]["stderr_state"], "truncated");
    assert_eq!(show["evidence"]["stdout_state"], "complete");
    rejected(
        receiver.cmd().args(["run", "--", "touch", "unexpected"]),
        b"",
    );
    assert!(!receiver.work.join("unexpected").exists());

    // A valid envelope with a conflicting last event must roll back earlier
    // events even after all checksum and framing checks have succeeded.
    let all = String::from_utf8(source.export()).unwrap();
    let mut lines: Vec<_> = all.lines().map(String::from).collect();
    lines[2] = lines[2].replace("Package webkit2gtk", "Different webkit2gtk");
    let mut changed = lines[..3].join("\n") + "\n";
    let digest = format!("{:x}", Sha256::digest(changed.as_bytes()));
    changed += &json!({"end":{"events":2,"sha256":digest}}).to_string();
    changed.push('\n');
    assert!(rejected(receiver.cmd().arg("import"), changed.as_bytes()).contains("conflict"));
    assert_eq!(receiver.json(&["status"])["events"], 1);
    assert_eq!(receiver.json(&["status"])["evidence_sets"], 1);
    assert_eq!(
        receiver.json(&["show", last["event_id"].as_str().unwrap()]),
        show
    );
}

#[test]
fn incoming_archives_must_pass_the_receiving_devices_redaction_policy() {
    let source = Fixture::linked();
    source.record(&result("safe"));
    let mut sensitive = result("unsafe");
    sensitive["stderr"] = json!(SECRET);
    source.record(&sensitive);
    let archive = source.export();
    let receiver = Fixture::new();
    receiver.json(&["init", "--workspace", "team", "--redact-env", TOKEN]);
    rejected(receiver.cmd().arg("import"), &archive);
    let denied = rejected(receiver.cmd().arg("import").env(TOKEN, SECRET), &archive);
    assert!(denied.contains("redaction policy"));
    assert_eq!(receiver.json(&["status"])["events"], 0);
    for file in fs::read_dir(&receiver.state).unwrap() {
        let bytes = fs::read(file.unwrap().path()).unwrap();
        assert!(!bytes.windows(SECRET.len()).any(|b| b == SECRET.as_bytes()));
    }
}

#[test]
fn link_children_previews_an_atomic_one_level_mapping_without_modifying_a_checkout() {
    let f = Fixture::new();
    f.init("team");
    for name in ["alpha/sub", "beta", ".hidden"] {
        fs::create_dir_all(f.work.join(name)).unwrap();
    }
    symlink(f.work.join("alpha"), f.work.join("alias")).unwrap();
    fs::write(f.work.join("README.md"), "not a project").unwrap();
    let preview = f.json(&["link-children", "."]);
    assert_eq!(preview.as_array().unwrap().len(), 2);
    assert_eq!(preview[0]["project_id"], "alpha");
    assert_eq!(preview[1]["project_id"], "beta");
    assert_eq!(f.json(&["status"])["routes"], json!([]));
    f.json(&["link", "existing", "beta"]);
    rejected(f.cmd().args(["link-children", ".", "--apply"]), b"");
    assert_eq!(f.json(&["status"])["projects"], json!(["existing"]));
    f.json(&["unlink", "beta"]);
    assert_eq!(f.json(&["link-children", ".", "--apply"]), preview);
    assert_eq!(f.json(&["status"])["routes"], preview);
    assert_eq!(fs::read_dir(f.work.join("alpha")).unwrap().count(), 1);
    assert_eq!(fs::read_dir(f.work.join("beta")).unwrap().count(), 0);
}

#[test]
fn list_intervals_are_half_open_and_use_source_time_when_available() {
    let f = Fixture::linked();
    for (id, millis) in [("older", 1), ("middle", 2), ("end", 3)] {
        let mut data = result(id);
        data["occurred_at_ms"] = json!(millis);
        f.record(&data);
    }
    let page = f.json(&["list", "--since-ms", "2", "--until-ms", "3"]);
    assert_eq!(page["events"].as_array().unwrap().len(), 1);
    assert_eq!(page["events"][0]["source_id"], "middle");
    rejected(
        f.cmd()
            .args(["list", "--since-ms", "42", "--until-ms", "42"]),
        b"",
    );
    let status = f.json(&["status"]);
    assert_eq!(status["delivery"], "local_only");
    assert_eq!(status["pending"], 0);
    assert_eq!(status["confirmed"], 0);
}

#[test]
fn upgrading_an_alpha_device_is_lazy_and_preserves_its_evidence() {
    let f = Fixture::linked();
    let original = f.record(&result("old"));
    let status = f.json(&["status"]);
    let db = rusqlite::Connection::open(f.state.join("journal.sqlite")).unwrap();
    // Alpha had neither connector metadata nor any remote configuration.
    db.execute_batch(
        "DROP TABLE codex_turns; DROP TABLE codex_sessions; DROP TABLE remote;
        DROP TABLE deliveries; DROP TABLE grants;
        ALTER TABLE device DROP COLUMN codex_enabled;
        ALTER TABLE device DROP COLUMN capture_gaps;
        ALTER TABLE device DROP COLUMN last_gap_ms;
        UPDATE events SET header=json_remove(header,'$.kind','$.turn_id');
        PRAGMA user_version=1;",
    )
    .unwrap();
    let version = || {
        db.query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
            .unwrap()
    };
    let old = f.json(&["status"]);
    assert_eq!(old["device_id"], status["device_id"]);
    assert_eq!(version(), 1);
    f.json(&["resume"]);
    assert_eq!(version(), 2);
    assert_eq!(f.json(&["status"]), status);
    let id = original["event_id"].as_str().unwrap();
    let event = f.json(&["show", id]);
    assert_eq!(event["header"]["event_id"], id);
    assert_eq!(event["evidence"]["stderr"], result("old")["stderr"]);
    assert_eq!(event["header"]["kind"], "command");
}
