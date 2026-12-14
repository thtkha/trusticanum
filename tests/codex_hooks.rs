#![cfg(unix)]

use std::fs;
use std::io::Write;
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use serde_json::{Value, json};

const SECRET: &str = "synthetic-trusticanum-no-store-176";
const TOKEN: &str = "TRUSTICANUM_CODEX_TEST_TOKEN";

struct Fixture {
    tmp: tempfile::TempDir,
    journal: PathBuf,
    codex: PathBuf,
    home: PathBuf,
    project: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let project = tmp.path().join("project");
        fs::create_dir(&home).unwrap();
        fs::create_dir(&project).unwrap();

        // Bourne-shell metacharacters must survive as part of one argument.
        let journal = tmp.path().join("journal ' with $ spaces &");
        let codex = tmp.path().join("codex settings");
        Self {
            tmp,
            journal,
            codex,
            home,
            project,
        }
    }

    fn cli(&self) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_trusticanum"));
        command
            .args(["journal", "--dir"])
            .arg(&self.journal)
            .current_dir(&self.project)
            .env("CODEX_HOME", &self.codex)
            .env("HOME", &self.home)
            .env("XDG_STATE_HOME", self.tmp.path().join("not-default-state"))
            .env_remove("TRUSTICANUM_JOURNAL")
            .env_remove("RUSTY_KNOWLEDGE_JOURNAL")
            .env_remove("TRUSTICANUM_CODEX_CAPTURE")
            .env_remove(TOKEN);
        command
    }

    fn run(&self, args: &[&str]) -> Output {
        self.cli().args(args).output().unwrap()
    }

    fn init(&self, redact: bool) {
        let mut cmd = self.cli();
        cmd.args(["init", "--workspace", "team"]);
        if redact {
            cmd.args(["--redact-env", TOKEN]);
        }
        success(cmd.output().unwrap());
        success(self.run(&["link", "compiler"]));
    }

    fn status(&self) -> Value {
        parse(self.run(&["status"]))
    }

    fn saved(&self) -> Vec<Value> {
        let listed = parse(self.run(&["list"]));
        listed["events"]
            .as_array()
            .unwrap()
            .iter()
            .map(|event| parse(self.run(&["show", event["event_id"].as_str().unwrap()])))
            .collect()
    }

    fn config(&self) -> PathBuf {
        self.codex.join("hooks.json")
    }

    fn send(&self, value: &Value) {
        let mut cmd = self.cli();
        cmd.arg("codex-hook").env(TOKEN, SECRET);
        silent(input(&mut cmd, &serde_json::to_vec(value).unwrap()));
    }

    fn send_through_installed_hook(&self, value: &Value) {
        let config: Value = serde_json::from_slice(&fs::read(self.config()).unwrap()).unwrap();
        let event = value["hook_event_name"].as_str().unwrap();
        let command = config["hooks"][event][0]["hooks"][0]["command"]
            .as_str()
            .unwrap();
        let mut hook = Command::new("/bin/sh");
        hook.args(["-c", command])
            .current_dir(&self.project)
            .env("HOME", &self.home)
            .env("CODEX_HOME", &self.codex);
        silent(input(&mut hook, &serde_json::to_vec(value).unwrap()));
    }

    fn integration(&self) -> Value {
        parse(self.run(&["codex", "status"]))
    }
}

fn input(cmd: &mut Command, body: &[u8]) -> Output {
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(body).unwrap();
    child.wait_with_output().unwrap()
}

fn success(out: Output) -> Vec<u8> {
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    out.stdout
}

fn fail(out: Output) {
    assert!(!out.status.success());
    assert!(!String::from_utf8_lossy(&out.stderr).contains(SECRET));
}

fn silent(out: Output) {
    assert!(out.status.success());
    assert!(out.stdout.is_empty());
    assert!(out.stderr.is_empty());
}

fn parse(out: Output) -> Value {
    serde_json::from_slice(&success(out)).unwrap()
}

fn prompt(cwd: &Path) -> Value {
    json!({
        "session_id":"fixture-session", "turn_id":"turn-1",
        "cwd":cwd, "hook_event_name":"UserPromptSubmit",
        "prompt":"Why is WebKit lookup failing?"
    })
}

fn tool(cwd: &Path, name: &str, id: &str, command: &str, output: &str) -> Value {
    json!({
        "session_id":"fixture-session","turn_id":"turn-1", "cwd":cwd,
        "hook_event_name":"PostToolUse", "tool_name":name, "tool_use_id":id,
        "tool_input":{"command":command,"description":"not an evidence field"},
        "tool_response":output
    })
}

#[test]
fn integration_status_distinguishes_settings_from_a_real_local_capture() {
    let f = Fixture::new();
    f.init(false);
    let bin = f.tmp.path().join("bin");
    fs::create_dir(&bin).unwrap();
    let detector = bin.join("codex");
    fs::write(&detector, "#!/bin/sh\nexit 91\n").unwrap();
    let detect = || {
        parse(
            f.cli()
                .env("PATH", &bin)
                .args(["codex", "status"])
                .output()
                .unwrap(),
        )
    };
    assert_eq!(
        detect(),
        json!({"detected":false,"installed":false,"last_event_ms":null,"problem":null})
    );
    fs::set_permissions(&detector, fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(detect()["detected"], true);
    assert!(
        !f.codex.exists(),
        "inspection creates no user configuration"
    );
    success(f.run(&["codex", "enable"]));
    assert_eq!(detect()["installed"], false);
    success(f.run(&["codex", "install"]));
    assert_eq!(detect()["installed"], true);
    assert!(detect()["last_event_ms"].is_null());

    // Neither raw stdin into the diagnostic entry point nor archive ingestion
    // proves that a managed hook delivered a new event on this device.
    let mut unmarked = prompt(&f.project);
    unmarked["turn_id"] = json!("unmarked");
    f.send(&unmarked);
    assert_eq!(f.status()["events"], 1);
    assert!(detect()["last_event_ms"].is_null());
    let original = prompt(&f.project);
    f.send_through_installed_hook(&original);
    let observed_ms = f.saved()[0]["header"]["observed_at_ms"].clone();
    assert_eq!(detect()["last_event_ms"], observed_ms);
    assert!(detect()["problem"].is_null());
    success(f.run(&["codex", "install"]));
    assert_eq!(detect()["last_event_ms"], observed_ms);

    let dest = Fixture::new();
    dest.init(false);
    success(dest.run(&["codex", "install"]));
    let exported = success(f.run(&["export"]));
    success(input(dest.cli().arg("import"), &exported));
    assert_eq!(dest.status()["events"], 2);
    assert!(dest.integration()["last_event_ms"].is_null());

    // A changed installer configuration requires a fresh captured event.
    let config = f.config();
    let mut doc: Value = serde_json::from_slice(&fs::read(&config).unwrap()).unwrap();
    doc["hooks"]["Interrupt"] = json!([]);
    fs::write(&config, serde_json::to_vec(&doc).unwrap()).unwrap();
    assert_eq!(detect()["installed"], false);
    assert!(detect()["problem"].as_str().unwrap().contains("missing"));
    success(f.run(&["codex", "install"]));
    assert_eq!(detect()["installed"], true);
    assert!(detect()["last_event_ms"].is_null());
    f.send_through_installed_hook(&original);
    assert_eq!(f.status()["events"], 2);
    assert!(detect()["last_event_ms"].is_null());
    success(f.run(&["pause"]));
    let mut next = prompt(&f.project);
    next["session_id"] = json!("another-session");
    f.send_through_installed_hook(&next);
    assert_eq!(f.status()["events"], 2);
    assert!(detect()["last_event_ms"].is_null());
    success(f.run(&["resume"]));
    f.send_through_installed_hook(&next);
    assert_eq!(f.status()["events"], 3);
    assert!(detect()["last_event_ms"].is_number());
    success(f.run(&["codex", "uninstall"]));
    assert_eq!(detect()["installed"], false);
    assert!(detect()["last_event_ms"].is_null());
    assert_eq!(f.status()["events"], 3);
}

#[test]
fn integration_status_reports_missing_binary_and_malformed_config_without_leaking_input() {
    let f = Fixture::new();
    f.init(false);
    success(f.run(&["codex", "install"]));
    let config = f.config();
    let mut doc: Value = serde_json::from_slice(&fs::read(&config).unwrap()).unwrap();
    let command = &mut doc["hooks"]["UserPromptSubmit"][0]["hooks"][0]["command"];
    *command = json!(command.as_str().unwrap().replace(
        &format!(
            "'{}'",
            Path::new(env!("CARGO_BIN_EXE_trusticanum"))
                .canonicalize()
                .unwrap()
                .display()
        ),
        &format!("'/missing/{SECRET}'"),
    ));
    fs::write(&config, serde_json::to_vec(&doc).unwrap()).unwrap();
    let status = f.integration();
    assert_eq!(status["installed"], false, "{status}");
    assert!(status["problem"].as_str().unwrap().contains("moved"));
    assert!(!status.to_string().contains(SECRET));
    let bad = format!(r#"{{"hooks": {{"{SECRET}": {{}}}}}}"#);
    fs::write(&config, &bad).unwrap();
    let status = f.integration();
    assert_eq!(status["installed"], false);
    assert!(status["problem"].as_str().unwrap().contains("safely"));
    assert!(!status.to_string().contains(SECRET));
    assert_eq!(fs::read_to_string(&config).unwrap(), bad);
}

#[test]
fn installer_is_explicit_idempotent_and_reversible_without_touching_other_hooks() {
    let f = Fixture::new();
    f.init(false);
    assert_eq!(f.status()["codex_enabled"], false);
    assert!(!f.codex.exists());
    let preview = parse(f.run(&["codex", "print"]));
    assert_eq!(preview["hooks"].as_object().unwrap().len(), 4);
    assert!(!f.codex.exists());
    assert_eq!(f.status()["codex_enabled"], false);

    fs::create_dir(&f.codex).unwrap();
    let original = json!({
        "description":"my untouched config",
        "hooks":{
            "SessionStart":[{"hooks":[{"type":"command","command":"other start tool"}]}],
            "UserPromptSubmit":[],
            "PostToolUse":[{"matcher":"Bash","hooks":[{"type":"command","command":"other observer","timeout":8,"statusMessage":"custom"}]}],
            "Stop":[{"matcher":null,"hooks":[{"type":"command","command":"other stop"}]}]
        }
    });
    let config = f.config();
    fs::write(&config, serde_json::to_vec(&original).unwrap()).unwrap();
    success(f.run(&["codex", "install"]));
    assert_eq!(f.status()["codex_enabled"], true);
    let installed_bytes = fs::read(&config).unwrap();
    let inode = config.metadata().unwrap().ino();
    assert_eq!(
        config.metadata().unwrap().permissions().mode() & 0o777,
        0o600
    );
    let installed: Value = serde_json::from_slice(&installed_bytes).unwrap();
    assert_eq!(installed["description"], original["description"]);
    for key in ["SessionStart", "PostToolUse", "Stop"] {
        assert_eq!(installed["hooks"][key][0], original["hooks"][key][0]);
    }
    assert_eq!(
        installed["hooks"]["PostToolUse"][1]["matcher"],
        "^(Bash|apply_patch)$"
    );
    success(f.run(&["codex", "install"]));
    assert_eq!(fs::read(&config).unwrap(), installed_bytes);
    assert_eq!(config.metadata().unwrap().ino(), inode);

    let cmdline = installed["hooks"]["UserPromptSubmit"][0]["hooks"][0]["command"]
        .as_str()
        .unwrap();
    // Hook runner executes only the quoted executable; evidence never executes.
    let mut hook = Command::new("/bin/sh");
    hook.args(["-c", cmdline])
        .current_dir(&f.project)
        .env("HOME", &f.home)
        .env("CODEX_HOME", &f.codex);
    silent(input(
        &mut hook,
        &serde_json::to_vec(&prompt(&f.project)).unwrap(),
    ));
    assert_eq!(f.status()["events"], 1);

    // Independent journals in the same Codex home own their entries separately.
    let second = Fixture {
        journal: f.tmp.path().join("second journal"),
        codex: f.codex.clone(),
        ..Fixture::new()
    };
    second.init(false);
    success(second.run(&["codex", "install"]));
    success(f.run(&["codex", "disable"]));
    assert_eq!(f.status()["codex_enabled"], false);
    assert_eq!(second.status()["codex_enabled"], true);
    success(f.run(&["codex", "uninstall"]));
    assert_eq!(f.status()["events"], 1);
    let remaining: Value = serde_json::from_slice(&fs::read(&config).unwrap()).unwrap();
    assert_eq!(
        remaining["hooks"]["PostToolUse"].as_array().unwrap().len(),
        2
    );
    assert!(
        remaining["hooks"]["UserPromptSubmit"][0]["hooks"][0]["command"]
            .as_str()
            .unwrap()
            .contains("second journal")
    );
    success(second.run(&["codex", "uninstall"]));
    let cleaned: Value = serde_json::from_slice(&fs::read(&config).unwrap()).unwrap();
    for key in ["SessionStart", "PostToolUse", "Stop"] {
        assert_eq!(cleaned["hooks"][key], original["hooks"][key]);
    }
    assert_eq!(cleaned["description"], original["description"]);
    assert_eq!(cleaned["hooks"]["Interrupt"], json!([]));
    assert_eq!(
        cleaned["hooks"]["UserPromptSubmit"],
        original["hooks"]["UserPromptSubmit"]
    );
    assert!(fs::read_dir(&f.project).unwrap().next().is_none());
}

#[test]
fn installer_rejects_bad_json_symlinks_and_project_config() {
    let f = Fixture::new();
    f.init(false);
    fs::create_dir(&f.codex).unwrap();
    let path = f.config();
    for bytes in [
        &b"{ malformed"[..],
        &b"{\"hooks\":{},\"hooks\":{}}"[..],
        &b"{\"hooks\":{\"OtherEvent\":[{\"hooks\":{\"bad\":true}}]}}"[..],
    ] {
        fs::write(&path, bytes).unwrap();
        fail(f.run(&["codex", "install"]));
        assert_eq!(fs::read(&path).unwrap(), bytes);
        assert_eq!(f.status()["codex_enabled"], false);
    }
    fs::remove_file(&path).unwrap();
    let external = f.home.join("keep.json");
    fs::write(&external, b"{}").unwrap();
    symlink(&external, &path).unwrap();
    fail(f.run(&["codex", "install"]));
    assert!(path.symlink_metadata().unwrap().is_symlink());
    assert_eq!(fs::read(&external).unwrap(), b"{}");

    let linked_home = f.home.join("linked settings");
    symlink(&f.codex, &linked_home).unwrap();
    fail(
        f.cli()
            .env("CODEX_HOME", &linked_home)
            .args(["codex", "install"])
            .output()
            .unwrap(),
    );
    fail(
        f.cli()
            .env("CODEX_HOME", linked_home.join("."))
            .args(["codex", "install"])
            .output()
            .unwrap(),
    );

    let project_home = f.project.join(".codex");
    fail(
        f.cli()
            .env("CODEX_HOME", &project_home)
            .args(["codex", "install"])
            .output()
            .unwrap(),
    );
    assert!(!project_home.exists());
    assert_eq!(f.status()["codex_enabled"], false);

    // Only the explicit install uses HOME when CODEX_HOME is unset.
    success(
        f.cli()
            .env_remove("CODEX_HOME")
            .args(["codex", "install"])
            .output()
            .unwrap(),
    );
    assert!(f.home.join(".codex/hooks.json").is_file());
    assert_eq!(f.status()["codex_enabled"], true);
    assert!(
        f.cli()
            .env_remove("CODEX_HOME")
            .args(["codex", "uninstall"])
            .status()
            .unwrap()
            .success()
    );
    assert_eq!(f.status()["codex_enabled"], false);
}

#[test]
fn installed_hooks_cannot_start_recording_on_a_replacement_journal() {
    let f = Fixture::new();
    f.init(false);
    let original = f.status()["device_id"].clone();
    success(f.run(&["codex", "install"]));
    let installed: Value = serde_json::from_slice(&fs::read(f.config()).unwrap()).unwrap();
    let command = installed["hooks"]["UserPromptSubmit"][0]["hooks"][0]["command"]
        .as_str()
        .unwrap();
    fs::rename(&f.journal, f.tmp.path().join("previous journal")).unwrap();
    f.init(false);
    assert_ne!(f.status()["device_id"], original);
    success(f.run(&["codex", "enable"]));

    let mut stale_hook = Command::new("/bin/sh");
    stale_hook.current_dir(&f.project).args(["-c", command]);
    silent(input(
        &mut stale_hook,
        &serde_json::to_vec(&prompt(&f.project)).unwrap(),
    ));
    assert_eq!(f.status()["events"], 0);
    assert_eq!(f.status()["capture_gaps"], 0);

    // A direct, explicitly selected test input can still be recorded.
    f.send(&prompt(&f.project));
    assert_eq!(f.status()["events"], 1);
}

#[test]
fn hooks_save_supported_observations_and_never_rerun_commands() {
    let f = Fixture::new();
    f.init(true);
    let source = prompt(&f.project);
    f.send(&source);
    assert_eq!(f.status()["events"], 0);
    success(f.run(&["codex", "enable"]));

    let fake_transcript = f.tmp.path().join("never-read-this.jsonl");
    fs::write(&fake_transcript, "transcript contents must not be copied").unwrap();
    let mut source = source;
    source["transcript_path"] = json!(fake_transcript);
    source["model"] = json!("metadata is not evidence");
    source["prompt"] = json!(format!("Why does lookup fail when the token is {SECRET}?"));
    f.send(&source);
    f.send(&source);

    let bash = tool(
        &f.project,
        "Bash",
        "fixture-shell-a",
        "touch SHOULD-NOT-EXIST; exit 23",
        &format!("synthetic-err\nsynthetic-out {SECRET}\n"),
    );
    f.send(&bash);
    f.send(&bash);
    let patch = "*** Begin Patch\n*** Add File: marker.txt\n+synthetic\n*** End Patch";
    f.send(&tool(
        &f.project,
        "apply_patch",
        "fixture-patch-a",
        patch,
        "Success. Updated marker.txt\n",
    ));
    f.send(&json!({"session_id":"fixture-session","turn_id":"turn-1","cwd":f.project,
        "hook_event_name":"Stop","last_assistant_message":"The check failed; try another approach.","stop_hook_active":false}));
    let mut next = prompt(&f.project);
    next["turn_id"] = json!("turn-2");
    f.send(&next);
    f.send(
        &json!({"session_id":"fixture-session","turn_id":"turn-2","cwd":f.project,
        "hook_event_name":"Interrupt"}),
    );
    assert_eq!(f.status()["events"], 6);

    let events = f.saved();
    let kinds: Vec<_> = events
        .iter()
        .map(|e| e["header"]["kind"].as_str().unwrap())
        .collect();
    assert_eq!(
        kinds,
        [
            "interruption",
            "prompt",
            "reply",
            "patch",
            "command",
            "prompt"
        ]
    );
    assert!(
        events
            .iter()
            .all(|e| e["header"]["source"] == "codex" && e["header"]["project_id"] == "compiler")
    );
    let evidence = &events[4]["evidence"];
    assert_eq!(evidence["text"], "touch SHOULD-NOT-EXIST; exit 23");
    assert_eq!(evidence["tool"], "Bash");
    assert_eq!(
        evidence["stdout"],
        "synthetic-err\nsynthetic-out [REDACTED]\n"
    );
    assert_eq!(evidence["stderr"], "");
    assert_eq!(evidence["stdout_state"], "source_bounded");
    assert_eq!(evidence["combined_output"], true);
    assert!(
        evidence["exit_code"].is_null(),
        "hook did not provide an exit code"
    );
    assert_eq!(events[3]["evidence"]["text"], patch);
    let export = String::from_utf8(success(f.run(&["export"]))).unwrap();
    for forbidden in [
        SECRET,
        "transcript contents must not be copied",
        "metadata is not evidence",
        "never-read-this",
        "not an evidence field",
    ] {
        assert!(!export.contains(forbidden));
    }
    assert!(fs::read_dir(&f.project).unwrap().next().is_none());
}

#[test]
fn no_hook_emits_feedback_or_captures_remote_private_and_paused_content() {
    let f = Fixture::new();
    f.init(false);
    success(f.run(&["codex", "enable"]));
    let private = f.project.join("private");
    let other = f.tmp.path().join("other project");
    fs::create_dir(&private).unwrap();
    fs::create_dir(&other).unwrap();
    success(
        f.cli()
            .args(["link", "other"])
            .arg(&other)
            .output()
            .unwrap(),
    );
    success(f.cli().arg("exclude").arg(&private).output().unwrap());

    let mut malformed = tool(&f.project, "Bash", "malformed", "echo OK", "OK");
    malformed["tool_response"] = json!({"unsupported":SECRET});
    f.send(&malformed);
    assert_eq!(f.status()["capture_gaps"], 1);

    let mut remote = tool(&f.project, "Bash", "remote", "echo OK", SECRET);
    remote["tool_target_is_remote"] = json!(true);
    f.send(&remote);
    f.send(&tool(
        &f.project,
        "mcp__raw",
        "unsupported",
        "echo OK",
        SECRET,
    ));
    f.send(&prompt(&f.project));

    f.send(&tool(&private, "Bash", "private", "echo OK", SECRET));
    let mut crossed = tool(&other, "Bash", "crossed", "echo OK", SECRET);
    crossed["workspace_cwd"] = json!(f.project);
    f.send(&crossed);
    f.send(&prompt(&other)); // Same turn must not rebind to another approved folder.
    success(f.run(&["pause"]));
    let mut paused = prompt(&f.project);
    paused["turn_id"] = json!("paused-turn");
    paused["prompt"] = json!(SECRET);
    f.send(&paused);
    success(f.run(&["resume"]));
    assert_eq!(f.status()["events"], 1);
    assert!(f.status()["capture_gaps"].as_u64().unwrap() >= 4);
    assert!(
        !String::from_utf8(success(f.run(&["export"])))
            .unwrap()
            .contains(SECRET)
    );
}

#[test]
fn skipped_remote_results_and_cross_project_sessions_cannot_reenter_via_stop() {
    let f = Fixture::new();
    f.init(false);
    success(f.run(&["codex", "enable"]));
    let other = f.tmp.path().join("new-project");
    fs::create_dir(&other).unwrap();
    success(
        f.cli()
            .args(["link", "other"])
            .arg(&other)
            .output()
            .unwrap(),
    );
    f.send(&prompt(&f.project));
    let mut remote = tool(&f.project, "Bash", "remote", "ignored", SECRET);
    remote["tool_target_is_remote"] = json!(true);
    f.send(&remote);
    f.send(
        &json!({"hook_event_name":"Stop","session_id":"fixture-session","turn_id":"turn-1",
                    "cwd":f.project,"last_assistant_message":SECRET}),
    );
    assert_eq!(f.status()["events"], 1);
    let mut moved = prompt(&other);
    moved["turn_id"] = json!("turn-2");
    moved["prompt"] = json!(SECRET);
    f.send(&moved);
    f.send(
        &json!({"hook_event_name":"Stop","session_id":"fixture-session","turn_id":"turn-2",
                    "cwd":other,"last_assistant_message":SECRET}),
    );
    assert_eq!(f.status()["events"], 1);
    let mut old = prompt(&f.project);
    old["turn_id"] = json!("turn-3");
    old["prompt"] = json!(SECRET);
    f.send(&old);
    assert_eq!(
        f.status()["events"],
        1,
        "going back cannot reopen a blocked conversation"
    );
    moved["session_id"] = json!("separate-session");
    moved["prompt"] = json!("New conversation.");
    f.send(&moved);
    assert_eq!(f.status()["events"], 2);
    assert!(
        !String::from_utf8(success(f.run(&["export"])))
            .unwrap()
            .contains(SECRET)
    );
}

#[test]
fn codex_patch_rejects_exclusions_moves_symlinks_and_parent_traversal() {
    let f = Fixture::new();
    f.init(false);
    let private = f.project.join("private");
    fs::create_dir(&private).unwrap();
    success(f.cli().arg("exclude").arg(&private).output().unwrap());
    std::os::unix::fs::symlink(&private, f.project.join("alias")).unwrap();
    success(f.run(&["codex", "enable"]));
    for (i, target) in [
        "private/file",
        "alias/new",
        "../outside",
        "safe\n*** Move to: private/file",
    ]
    .into_iter()
    .enumerate()
    {
        let mut start = prompt(&f.project);
        start["session_id"] = json!(format!("proj-{i}"));
        f.send(&start);
        let patch =
            format!("*** Begin Patch\n*** Update File: {target}\n@@\n+{SECRET}\n*** End Patch");
        let mut edit = tool(&f.project, "apply_patch", "edit", &patch, "not stored");
        edit["session_id"] = start["session_id"].clone();
        f.send(&edit);
    }
    assert_eq!(f.status()["events"], 4);
    assert_eq!(f.status()["capture_gaps"], 4);
    assert!(
        !String::from_utf8(success(f.run(&["export"])))
            .unwrap()
            .contains(SECRET)
    );
}
