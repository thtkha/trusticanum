#![cfg(target_os = "linux")]

use std::fs::{self, DirBuilder};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use rusty_knowledge::journal::{Evidence, Journal, Origin, backup};
use rusty_knowledge::portable::{self, Policy, VersionStatus};
use rusty_knowledge::projects::{RecordInput, RecordKind, RecordStatus};
use rusty_knowledge::recall::{Category, Request, Response};
use rusty_knowledge::search::SearchMode;
use rusty_knowledge::workspace::Workspace;
use serde_json::{Value, json};

const WORKSPACE: &str = "recovery-lab";

// Keep system CA files, external DNS and host keys entirely out of the rehearsal.
fn certificates(root: &Path) -> Result<()> {
    let openssl = |args: &[&str]| -> Result<()> {
        let result = Command::new("openssl")
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .current_dir(root)
            .args(args)
            .output()
            .context("the HTTPS rehearsal requires openssl")?;
        ensure!(
            result.status.success(),
            "test certificate generation failed: {}",
            String::from_utf8_lossy(&result.stderr)
        );
        Ok(())
    };
    openssl(&[
        "req",
        "-x509",
        "-newkey",
        "ec",
        "-pkeyopt",
        "ec_paramgen_curve:prime256v1",
        "-nodes",
        "-days",
        "1",
        "-keyout",
        "ca.key",
        "-out",
        "ca.pem",
        "-subj",
        "/CN=Disposable recovery test",
        "-addext",
        "basicConstraints=critical,CA:TRUE",
    ])?;
    openssl(&[
        "req",
        "-newkey",
        "ec",
        "-pkeyopt",
        "ec_paramgen_curve:prime256v1",
        "-nodes",
        "-keyout",
        "server.key",
        "-out",
        "server.csr",
        "-subj",
        "/CN=localhost",
    ])?;
    fs::write(
        root.join("extensions"),
        "basicConstraints=critical,CA:FALSE\nsubjectAltName=IP:127.0.0.1\nextendedKeyUsage=serverAuth\n",
    )?;
    openssl(&[
        "x509",
        "-req",
        "-in",
        "server.csr",
        "-CA",
        "ca.pem",
        "-CAkey",
        "ca.key",
        "-CAcreateserial",
        "-out",
        "server.pem",
        "-days",
        "1",
        "-extfile",
        "extensions",
    ])?;
    Ok(())
}

struct ServerProcess(Child);

impl Drop for ServerProcess {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct RecallMcp {
    _process: ServerProcess,
    input: ChildStdin,
    responses: Receiver<Result<Value>>,
    id: u64,
}

impl RecallMcp {
    fn open(home: &Path, journal: &Path, project: &str) -> Result<Self> {
        let mut process = ServerProcess(
            Command::new(env!("CARGO_BIN_EXE_trusticanum"))
                .env_clear()
                .env("HOME", home)
                .env("TRUSTICANUM_JOURNAL", journal)
                .current_dir(home)
                .args(["recall", "mcp", "--remote", "--project", project])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()?,
        );
        let input = process.0.stdin.take().context("missing MCP stdin")?;
        let output = process.0.stdout.take().context("missing MCP stdout")?;
        let (send, receive) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(output).lines() {
                let result = line
                    .map_err(anyhow::Error::from)
                    .and_then(|line| Ok(serde_json::from_str(&line)?));
                if send.send(result).is_err() {
                    break;
                }
            }
        });
        let mut peer = Self {
            _process: process,
            input,
            responses: receive,
            id: 0,
        };
        let init = peer.request(
            "initialize",
            json!({
                "protocolVersion":"2025-11-25", "capabilities":{},
                "clientInfo":{"name":"remote-browse-rehearsal","version":"0.9"}
            }),
        )?;
        assert_eq!(init["result"]["protocolVersion"], "2025-11-25");
        writeln!(
            peer.input,
            "{}",
            json!({"jsonrpc":"2.0","method":"notifications/initialized"})
        )?;
        Ok(peer)
    }

    fn request(&mut self, method: &str, params: Value) -> Result<Value> {
        self.id += 1;
        writeln!(
            self.input,
            "{}",
            json!({
                "jsonrpc":"2.0", "id":self.id, "method":method, "params":params
            })
        )?;
        let reply = self.responses.recv_timeout(Duration::from_secs(10))??;
        assert_eq!(reply["id"], self.id);
        Ok(reply)
    }

    fn call(&mut self, name: &str, arguments: Value) -> Result<Value> {
        self.request(
            "tools/call",
            json!({ "name": name, "arguments": arguments }),
        )
    }
}

struct Lab {
    _process: ServerProcess,
    root: tempfile::TempDir,
    state: PathBuf,
    ca: PathBuf,
    server: Journal,
    origin: String,
}

impl Lab {
    fn new() -> Result<Self> {
        let root = tempfile::tempdir()?;
        let state = root.path().join("server");
        let mut server = Journal::init(&state, WORKSPACE, vec![])?;
        server.prepare_server()?;
        let cert = root.path().join("server.pem");
        let key = root.path().join("server.key");
        let ca = root.path().join("ca.pem");
        certificates(root.path())?;

        let mut process = ServerProcess(
            Command::new(env!("CARGO_BIN_EXE_trusticanum"))
                .args(["server", "--dir"])
                .arg(&state)
                .args(["serve", "--listen", "127.0.0.1:0", "--cert"])
                .arg(&cert)
                .arg("--key")
                .arg(&key)
                .env_clear()
                .current_dir(root.path())
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .spawn()?,
        );
        let stderr = process.0.stderr.take().context("missing server stderr")?;
        let (send, receive) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut line = String::new();
            let result = BufReader::new(stderr).read_line(&mut line).map(|_| line);
            let _ = send.send(result);
        });
        let ready = receive.recv_timeout(Duration::from_secs(10))??;
        let address: std::net::SocketAddr = ready
            .strip_prefix("Trusticanum HTTPS ready on ")
            .and_then(|line| line.split_whitespace().next())
            .with_context(|| format!("HTTPS receiver did not start: {ready}"))?
            .parse()?;
        ensure!(address.ip().is_loopback(), "test server must be local");

        Ok(Self {
            _process: process,
            root,
            state,
            ca,
            server,
            origin: format!("https://{address}"),
        })
    }

    fn path(&self, name: &str) -> PathBuf {
        self.root.path().join(name)
    }

    fn client(&self, name: &str) -> Result<Journal> {
        Journal::init(&self.path(name), WORKSPACE, vec![])
    }

    fn pair(&mut self, device: &mut Journal, read_only: bool) -> Result<()> {
        let code = self.server.pairing_code(read_only, 60)?.code;
        let review = device.preview_https(&self.origin, &code, read_only, Some(&self.ca))?;
        assert_eq!(review.grant.server_id, self.server.device_id());
        assert_eq!(review.grant.read_only, read_only);
        device.pair_https(&review, &code, Some(&self.ca), None)?;
        Ok(())
    }

    fn pair_browse(&mut self, device: &mut Journal) -> Result<()> {
        let code = self.server.pairing_code(false, 60)?.code;
        // A writable offer cannot be approved by a browse-only UI.
        let writable = device.preview_https(&self.origin, &code, false, Some(&self.ca))?;
        assert!(
            device
                .pair_https_browse(&writable, &code, Some(&self.ca))
                .is_err()
        );
        let reviewed = device.preview_https(&self.origin, &code, true, Some(&self.ca))?;
        device.pair_https_browse(&reviewed, &code, Some(&self.ca))
    }

    fn pair_browse_cli(&mut self, device: &Journal) -> Result<()> {
        let code = self.server.pairing_code(false, 60)?.code;
        let mut child = Command::new(env!("CARGO_BIN_EXE_trusticanum"))
            .env_clear()
            .env("HOME", self.root.path())
            .env("TRUSTICANUM_JOURNAL", device.status()?.directory)
            .args([
                "connect",
                &self.origin,
                "--browse-only",
                "--code-stdin",
                "--workspace",
                WORKSPACE,
                "--ca",
            ])
            .arg(&self.ca)
            .current_dir(self.root.path())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        writeln!(
            child.stdin.take().context("missing pairing stdin")?,
            "{code}"
        )?;
        let output = child.wait_with_output()?;
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(!stderr.contains(&code));
        ensure!(
            output.status.success(),
            "CLI browse pairing failed: {stderr}"
        );
        let status: serde_json::Value = serde_json::from_slice(&output.stdout)?;
        assert_eq!(status["activity"]["browse_only"], true);
        assert_eq!(status["activity"]["events"], 0);
        assert!(!String::from_utf8_lossy(&output.stdout).contains(&code));
        Ok(())
    }
}

#[test]
#[ignore = "run explicitly with openssl and permission to bind a loopback listener"]
fn https_publication_requires_exact_review_and_current_remote_head() -> Result<()> {
    let mut lab = Lab::new()?;
    let mut writer = lab.client("writer")?;
    let mut second_writer = lab.client("other-writer")?;
    lab.pair(&mut writer, false)?;
    lab.pair(&mut second_writer, false)?;
    let server = writer.connected_server()?;

    let source = lab.path("library");
    let other_source = lab.path("other-library");
    let first = Workspace::init(&source)?;
    let other = Workspace::init(&other_source)?;
    let ignored = lab.path("ignored.md");
    let selected = lab.path("selected.md");
    fs::write(&ignored, "unselected original")?;
    fs::write(&selected, "selected original")?;
    let ignored = first.register_file(&ignored, None)?;
    let chosen = first.register_file(&selected, None)?;
    other.create_note("A second writer")?;

    let policy = Policy {
        originals: vec![chosen.id.clone()],
        ..Policy::default()
    };
    let review = portable::preview(&source, &policy)?;
    let stale_base = portable::preview(&other_source, &Policy::default())?;
    let mismatched = writer
        .publish_library(
            &server,
            &source,
            &Policy::default(),
            &review.content_sha256,
            None,
        )
        .unwrap_err();
    assert!(mismatched.to_string().contains("Review the preview again"));
    assert!(writer.recovery_overview(&server)?.snapshots.is_empty());

    let saved = writer.publish_library(&server, &source, &policy, &review.content_sha256, None)?;
    assert_eq!(saved.sequence, 1);
    assert_eq!(saved.sha256, review.content_sha256);
    // Retrying after a lost publication result does not create another snapshot.
    assert_eq!(
        writer.publish_library(&server, &source, &policy, &review.content_sha256, None)?,
        saved
    );

    let rejected = second_writer
        .publish_library(
            &server,
            &other_source,
            &Policy::default(),
            &stale_base.content_sha256,
            None,
        )
        .unwrap_err();
    assert!(rejected.to_string().contains("different snapshot"));
    assert_eq!(writer.recovery_overview(&server)?.snapshots, vec![saved]);

    let old_destination = lab.path("historical-library");
    let result =
        second_writer.recover_library(&server, &review.content_sha256, &old_destination)?;
    assert_eq!(result, review);
    let restored = Workspace::open(&old_destination)?;
    assert_eq!(
        restored.get_note(&chosen.id, &chosen.version_id)?,
        "selected original"
    );
    assert!(restored.get_note(&ignored.id, &ignored.version_id).is_err());
    assert_eq!(
        restored.search("unselected original", 3)?.results[0].document_id,
        ignored.id
    );
    assert!(
        restored
            .inspect(&ignored.id)?
            .document
            .source_path
            .is_none()
    );
    assert_eq!(
        result
            .versions_detail
            .iter()
            .find(|row| row.document_id == ignored.id)
            .unwrap()
            .status,
        VersionStatus::ReferenceOnly
    );

    let new = second_writer.publish_library(
        &server,
        &other_source,
        &Policy::default(),
        &stale_base.content_sha256,
        Some(&review.content_sha256),
    )?;
    assert_eq!(new.sequence, 2);
    let overview = writer.recovery_overview(&server)?;
    assert_eq!(overview.snapshots[0], new);
    assert_eq!(overview.snapshots[1].sha256, review.content_sha256);
    Ok(())
}

#[test]
#[ignore = "run explicitly with openssl and permission to bind a loopback listener"]
fn receive_only_recovery_neither_overwrites_libraries_nor_survives_revocation() -> Result<()> {
    let mut lab = Lab::new()?;
    let mut writer = lab.client("writer")?;
    let mut reader = lab.client("reader")?;
    lab.pair(&mut writer, false)?;
    lab.pair(&mut reader, true)?;
    let server = writer.connected_server()?;
    let source = lab.path("library");
    Workspace::init(&source)?.create_note("A preserved record")?;
    let policy = Policy::default();
    let review = portable::preview(&source, &policy)?;
    let saved = writer.publish_library(&server, &source, &policy, &review.content_sha256, None)?;
    let denied = reader
        .publish_library(&server, &source, &policy, &review.content_sha256, None)
        .unwrap_err();
    assert!(denied.to_string().contains("Receive-only"));
    let recovered = lab.path("clean-destination");
    assert_eq!(
        reader.recover_library(&server, &saved.sha256, &recovered)?,
        review
    );
    assert!(
        reader
            .recover_library(&server, &saved.sha256, &recovered)
            .is_err()
    );
    assert_eq!(Workspace::open(&recovered)?.list()?.len(), 1);
    assert!(reader.activity_status(false)?.journal.routes.is_empty());

    let stored = lab
        .state
        .join("libraries")
        .join(format!("{}.tc", saved.sha256));
    let pristine = fs::read(&stored)?;
    let mut damaged = pristine.clone();
    damaged[0] ^= 1;
    fs::write(&stored, &damaged)?;
    let untouched = lab.path("failed-restore");
    assert!(
        reader
            .recover_library(&server, &saved.sha256, &untouched)
            .is_err()
    );
    assert!(
        !untouched.exists(),
        "corruption must not publish the new library"
    );
    fs::write(&stored, &pristine)?;

    lab.server.revoke(reader.device_id())?;
    assert!(reader.recovery_overview(&server).is_err());
    assert!(
        reader
            .recover_library(&server, &saved.sha256, &untouched)
            .is_err()
    );
    assert!(!untouched.exists());
    assert_eq!(
        Workspace::open(&recovered)?.list()?.len(),
        1,
        "revocation must not delete an existing offline library"
    );

    let mut replacement = lab.client("replacement")?;
    lab.pair(&mut replacement, true)?;
    assert_eq!(
        replacement.recover_library(&server, &saved.sha256, &untouched)?,
        review
    );
    Ok(())
}

fn record(device: &mut Journal, folder: &Path, failure: &str) -> Result<String> {
    let run = device.prepare(folder, Origin::Run, "shell".into(), None, &["check".into()])?;
    Ok(device
        .finish(
            run,
            Evidence {
                exit_code: Some(23),
                stderr: failure.into(),
                ..Evidence::default()
            },
        )?
        .event_id)
}

#[test]
#[ignore = "run explicitly with openssl and permission to bind a loopback listener"]
fn browse_pairing_and_project_cache_do_not_advance_the_full_pull_cursor() -> Result<()> {
    let mut lab = Lab::new()?;
    let mut writer = lab.client("writer")?;
    lab.pair(&mut writer, false)?;
    let alpha = lab.path("first-checkout");
    let beta = lab.path("unrelated-checkout");
    fs::create_dir(&alpha)?;
    fs::create_dir(&beta)?;
    writer.link(&alpha, Some("kestrel"))?;
    writer.link(&beta, Some("other"))?;
    let first = record(&mut writer, &alpha, "Manifest absent during startup")?;
    let unrelated = record(&mut writer, &beta, "Unrelated project")?;
    let second = record(&mut writer, &alpha, "Manifest loaded after repair")?;
    assert_eq!(writer.sync()?.acknowledged, 3);

    let reader = lab.client("reader")?;
    lab.pair_browse_cli(&reader)?;
    // The test-created client uses the final workspace name already. Reopen
    // as a separate user process would, rather than relying on cached state.
    let mut reader = Journal::open(&lab.path("reader"))?;
    let initial = reader.activity_status(false)?;
    assert!(!initial.auto_sync && !initial.sync_running);
    assert!(initial.journal.sync.browse_only && initial.journal.sync.receive_only);
    assert_eq!(initial.journal.events, 0);
    assert!(initial.journal.routes.is_empty());
    assert!(reader.sync().is_err());
    assert!(
        reader
            .enable_automatic_sync(Path::new("/not-needed"))
            .is_err()
    );

    let remote_inventory = Request::Browse {
        project: "kestrel".into(),
        category: Some(Category::Activity),
        offset: 0,
    };
    let Response::Browse { items, next_offset } = reader.remote_recall(&remote_inventory)? else {
        anyhow::bail!("Expected browsable project evidence");
    };
    assert!(next_offset.is_none());
    assert_eq!(items.len(), 2);
    assert!(
        items
            .iter()
            .all(|i| i.project_id.as_deref() == Some("kestrel"))
    );
    assert!(items.iter().any(|i| i.key == format!("event:{first}")));
    assert!(items.iter().any(|i| i.key == format!("event:{second}")));

    let mut mcp = RecallMcp::open(lab.root.path(), &lab.path("reader"), "kestrel")?;
    let inventory = mcp.call("browse_evidence", json!({"category":"activity"}))?;
    assert_eq!(inventory["result"]["isError"], false, "{inventory}");
    let inventory = inventory["result"]["structuredContent"]["items"]
        .as_array()
        .context("missing scoped MCP inventory")?;
    assert_eq!(inventory.len(), 2);
    assert!(inventory.iter().all(|item| item["project_id"] == "kestrel"));
    let forbidden = mcp.call(
        "read_evidence",
        json!({"key": format!("event:{unrelated}")}),
    )?;
    assert_eq!(forbidden["result"]["isError"], true, "{forbidden}");
    let widened = mcp.call("browse_evidence", json!({"project": "other"}))?;
    assert_eq!(widened["result"]["isError"], true, "{widened}");

    let read = Request::Read {
        project: Some("kestrel".into()),
        key: format!("event:{first}"),
        offset: 0,
    };
    let Response::Evidence { text, .. } = reader.remote_recall(&read)? else {
        anyhow::bail!("Expected original event evidence");
    };
    assert!(text.contains("Manifest absent during startup"));
    let scoped_wrong = Request::Read {
        project: Some("other".into()),
        key: format!("event:{first}"),
        offset: 0,
    };
    let wrong = reader.remote_recall(&scoped_wrong).unwrap_err();
    assert!(
        wrong.to_string().contains("citation could not be opened"),
        "{wrong}"
    );
    assert_eq!(
        reader.status()?.events,
        0,
        "online reads must not copy events"
    );

    let saved = reader.cache_remote_project("kestrel")?;
    assert_eq!(
        (saved.verified, saved.recovered, saved.through_sequence),
        (2, 2, 3)
    );
    assert_eq!(reader.cache_remote_project("kestrel")?.recovered, 0);
    assert_eq!(reader.status()?.events, 2);
    assert_eq!(reader.get(None, &first)?, writer.get(None, &first)?);
    assert_eq!(reader.get(None, &second)?, writer.get(None, &second)?);
    assert!(reader.get(None, &unrelated).is_err());
    assert_eq!(lab.server.status()?.events, 3);

    reader.disconnect()?;
    assert!(reader.remote_recall(&read).is_err());
    assert!(
        reader.get(None, &first).is_ok(),
        "an offline copy still opens"
    );
    reader.connect_browse(&lab.origin)?;
    assert_eq!(reader.status()?.events, 2);
    assert!(
        reader.sync().is_err(),
        "browse preference survived reconnect"
    );
    reader.connect_and_sync(
        &lab.origin,
        rusty_knowledge::journal::ConnectMode::ReceiveOnly,
        None,
    )?;
    assert!(!reader.browse_only()?);
    assert_eq!(reader.status()?.events, 3);
    assert_eq!(reader.get(None, &unrelated)?, writer.get(None, &unrelated)?);
    assert_eq!(reader.sync()?.recovered, 0);

    reader.connect_browse(&lab.origin)?;
    lab.server.revoke(reader.device_id())?;
    let refused = reader.remote_recall(&read).unwrap_err();
    assert!(
        refused.to_string().contains("workspace denied browsing"),
        "{refused:#}"
    );
    let refused_missing = reader.remote_recall(&scoped_wrong).unwrap_err();
    assert_eq!(refused.to_string(), refused_missing.to_string());
    assert!(reader.remote_recall(&remote_inventory).is_err());
    let revoked = mcp.call("browse_evidence", json!({"category":"activity"}))?;
    assert_eq!(revoked["result"]["isError"], true, "{revoked}");
    assert!(reader.cache_remote_project("kestrel").is_err());
    assert_eq!(reader.get(None, &first)?, writer.get(None, &first)?);

    // Selective caching obeys the receiving device's configured policy, not
    // just the sender's redaction. These are synthetic bytes, not a real key.
    let restricted_dir = lab.path("restricted-reader");
    let mut restricted = Journal::init(
        &restricted_dir,
        WORKSPACE,
        vec!["REHEARSAL_REDACTION".into()],
    )?;
    lab.pair_browse(&mut restricted)?;
    let fixture_secret = "fake-value-for-project-cache-redaction-test";
    record(&mut writer, &beta, fixture_secret)?;
    writer.sync()?;
    let output = Command::new(env!("CARGO_BIN_EXE_trusticanum"))
        .env_clear()
        .env("HOME", lab.root.path())
        .env("TRUSTICANUM_JOURNAL", &restricted_dir)
        .env("REHEARSAL_REDACTION", fixture_secret)
        .current_dir(lab.root.path())
        .args(["recall", "cache", "other"])
        .output()?;
    assert!(!output.status.success());
    let diagnostic = String::from_utf8_lossy(&output.stderr);
    assert!(diagnostic.contains("Local redaction policy blocked this evidence"));
    assert!(!diagnostic.contains(fixture_secret));
    let prior = restricted.list(Some("other"), None, None, 10)?;
    assert_eq!(
        prior.events.len(),
        1,
        "only the compliant first event was cached"
    );
    assert_eq!(prior.events[0].header.event_id, unrelated);
    Ok(())
}

#[test]
#[ignore = "run explicitly with openssl and permission to bind a loopback listener"]
fn remote_recall_browses_the_latest_reviewed_library_without_restoring_a_client() -> Result<()> {
    let mut lab = Lab::new()?;
    let mut writer = lab.client("writer")?;
    let mut reader = lab.client("reader")?;
    lab.pair(&mut writer, false)?;
    lab.pair_browse(&mut reader)?;
    let server = writer.connected_server()?;
    let library = lab.path("library");
    let ws = Workspace::init(&library)?;
    let project = ws.create_project("Kestrel engineering", "Project without a checkout")?;
    let notes = ws.create_note("Manifest storage")?;
    ws.save_note(
        &notes.id,
        &notes.version_id,
        "# Manifest storage\n\nArchive handoff checklist",
    )?;
    ws.set_project_document(&project.id, &notes.id, true)?;
    ws.record_project(
        &project.id,
        RecordKind::Decision,
        RecordInput {
            title: "Keep a bounded retry budget".into(),
            summary: "Retain the original diagnostic before retry".into(),
            rationale: "Avoid hiding the first timeout".into(),
            status: RecordStatus::Accepted,
            ..Default::default()
        },
        "owner",
    )?;
    let policy = Policy::default();
    let repo = portable::preview(&library, &policy)?;
    let first = writer.publish_library(&server, &library, &policy, &repo.content_sha256, None)?;

    let catalog = Request::Projects {
        project: None,
        offset: 0,
    };
    let derived = lab.state.join(".browse-derived");
    DirBuilder::new().mode(0o700).create(&derived)?;
    let held_by_another_listener = fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(derived.join("lock"))?;
    held_by_another_listener.try_lock()?;
    let busy = reader.remote_recall(&catalog).unwrap_err();
    assert!(busy.to_string().contains("busy loading evidence"), "{busy}");
    drop(held_by_another_listener);

    let Response::Projects { projects, .. } = reader.remote_recall(&catalog)? else {
        anyhow::bail!("Expected project catalog");
    };
    assert!(projects.iter().any(|entry| {
        entry.id == project.id
            && entry.title == "Kestrel engineering"
            && entry.records == 1
            && entry.documents == 1
    }));
    let Response::Browse { items, .. } = reader.remote_recall(&Request::Browse {
        project: project.id.clone(),
        category: Some(Category::Documents),
        offset: 0,
    })?
    else {
        anyhow::bail!("Expected document evidence inventory");
    };
    assert!(
        items
            .iter()
            .any(|hit| hit.document_id.as_deref() == Some(&notes.id))
    );
    for (query, category, expected) in [
        (
            "handoff checklist",
            Category::Documents,
            "Archive handoff checklist",
        ),
        (
            "first timeout",
            Category::Records,
            "Avoid hiding the first timeout",
        ),
    ] {
        let query = Request::Find {
            project: Some(project.id.clone()),
            query: query.to_owned(),
            mode: SearchMode::Keyword,
            limit: 5,
            category: Some(category),
        };
        let Response::Matches { results, .. } = reader.remote_recall(&query)? else {
            anyhow::bail!("Expected project evidence search");
        };
        let hit = results
            .first()
            .context("missing evidence from published library")?;
        let Response::Evidence { text, .. } = reader.remote_recall(&Request::Read {
            project: Some(project.id.clone()),
            key: hit.key.clone(),
            offset: 0,
        })?
        else {
            anyhow::bail!("Expected original retained text");
        };
        assert!(
            text.contains(expected),
            "Remote view lost the original text"
        );
    }
    #[cfg(not(feature = "inference"))]
    {
        let query = Request::Find {
            project: Some(project.id.clone()),
            query: "handoff checklist".into(),
            mode: SearchMode::Semantic,
            limit: 3,
            category: Some(Category::Documents),
        };
        let semantic = reader.remote_recall(&query).unwrap_err();
        assert!(semantic.to_string().contains("Try keyword search"));
    }

    let generation = fs::read_dir(&derived)?
        .filter_map(std::result::Result::ok)
        .find(|e| e.file_name().to_string_lossy().starts_with("projection-"))
        .context("missing server projection")?
        .path();
    assert_eq!(
        fs::read_dir(generation.join("originals"))?.count(),
        0,
        "the browse view must not duplicate originals"
    );
    assert!(!lab.path("reader").join("libraries").exists());
    assert!(!lab.path("reader").join("library.sqlite").exists());
    assert_eq!(reader.status()?.events, 0);

    let replacement = lab.path("next-library");
    let next = Workspace::init(&replacement)?.create_project("New head", "Another project")?;
    let published = portable::preview(&replacement, &policy)?;
    let updated = writer.publish_library(
        &server,
        &replacement,
        &policy,
        &published.content_sha256,
        Some(&first.sha256),
    )?;
    let object = lab
        .state
        .join("libraries")
        .join(format!("{}.tc", updated.sha256));
    let pristine = fs::read(&object)?;
    let mut damaged = pristine.clone();
    damaged[0] ^= 1;
    fs::write(&object, damaged)?;
    let unavailable = reader.remote_recall(&catalog).unwrap_err().to_string();
    assert!(unavailable.contains("could not load evidence"));
    assert!(!unavailable.contains(&updated.sha256));
    assert!(!unavailable.contains(&object.display().to_string()));
    fs::write(&object, pristine)?;
    let Response::Projects { projects, .. } = reader.remote_recall(&catalog)? else {
        anyhow::bail!("Expected latest project catalog");
    };
    assert!(projects.iter().any(|entry| entry.id == next.id));
    assert!(!projects.iter().any(|entry| entry.id == project.id));
    assert!(
        !generation.exists(),
        "obsolete projection should not accumulate"
    );
    Ok(())
}

#[test]
#[ignore = "run explicitly with openssl and permission to bind a loopback listener"]
fn backup_badges_follow_server_receipts_not_local_insertion_order() -> Result<()> {
    let mut lab = Lab::new()?;
    let mut writer = lab.client("writer")?;
    let checkout = lab.path("checkout");
    fs::create_dir(&checkout)?;
    writer.link(&checkout, Some("kestrel"))?;
    let private = record(&mut writer, &checkout, "Record before pairing stays local")?;
    lab.pair(&mut writer, false)?;
    let server = writer.connected_server()?;
    let sync_one = record(&mut writer, &checkout, "Manifest missing")?;
    writer.sync()?;
    let view = writer.recovery_overview(&server)?;
    assert_eq!(view.protection.events, 1);
    assert!(view.protection.backup.is_none());

    let backup_root = lab.path("independent-backup");
    DirBuilder::new().mode(0o700).create(&backup_root)?;
    let point = lab.server.backup(&backup_root)?;
    let sync_two = record(&mut writer, &checkout, "Retry exhausted")?;
    writer.sync()?;
    assert_eq!(backup::verify(&backup_root.join(&point.id))?, point);
    let cached = writer
        .status()?
        .sync
        .protection
        .context("successful sync did not refresh backup coverage")?;
    assert_eq!(cached.through_sequence, 2);
    assert_eq!(cached.backup, Some(point.clone()));
    assert_eq!(point.through_sequence, 1);
    let page = writer.list(None, None, None, 10)?;
    let find = |id: &str| {
        page.events
            .iter()
            .find(|row| row.header.event_id == id)
            .unwrap()
    };
    assert_eq!(find(&private).delivery, "local_only");
    assert!(!find(&private).backed_up);
    assert_eq!(find(&sync_one).delivery, "confirmed");
    assert!(
        find(&sync_one).backed_up,
        "this backup covers server sequence 1, despite local sequence 2"
    );
    assert_eq!(find(&sync_two).delivery, "confirmed");
    assert!(
        !find(&sync_two).backed_up,
        "confirmation alone is not protection"
    );

    let failed = lab.path("unavailable-volume");
    assert!(lab.server.backup(&failed).is_err());
    writer.sync()?;
    let protection = writer.status()?.sync.protection.unwrap();
    assert_eq!(protection.backup, Some(point));
    assert!(
        protection.backup_problem.is_some(),
        "failed attempt is reported separately"
    );
    Ok(())
}

#[test]
#[ignore = "run explicitly with openssl and permission to bind a loopback listener"]
fn team_grant_cannot_inherit_owner_access_or_publish_unreviewed_evidence() -> Result<()> {
    use rusty_knowledge::journal::{
        https,
        team::{self, Action, Channel, Content, MemberKind, Reply, Role},
    };
    let mut lab = Lab::new()?;
    let mut owner = lab.client("working")?;
    lab.pair(&mut owner, false)?;
    let project = lab.path("active");
    let private = lab.path("private");
    fs::create_dir(&project)?;
    fs::create_dir(&private)?;
    owner.link(&project, Some("kestrel"))?;
    owner.link(&private, Some("different"))?;
    let k = format!(
        "event:{}",
        record(&mut owner, &project, "timeout after 5s")?
    );
    let secret = format!("event:{}", record(&mut owner, &private, "not shared")?);
    assert_eq!(owner.sync()?.acknowledged, 2);
    let invite = lab.server.team_invite(
        "kestrel",
        "Rae",
        MemberKind::Person,
        Role::Editor,
        Channel::Device,
        "dev",
        60,
    )?;
    let ca = Some(lab.ca.as_path());
    let offer = https::preview_team(&lab.origin, &invite.code, ca)?;
    let grant = owner.join_team(&lab.origin, &invite.code, ca, &offer)?;
    let editor = owner.team_client()?.context("missing edit grant")?;
    let missing = lab.path("no-library");
    assert!(team::preview_local(&owner, Some(&missing), &grant, &secret).is_err());
    let p = team::preview_local(&owner, Some(&missing), &grant, &k)?;
    assert!(!missing.exists());
    assert!(p.packet.text.contains("timeout after 5s"));
    let make = |digest: String| Action::Write {
        operation_id: "first-share".into(),
        base: None,
        resolves: None,
        reviewed: Some(digest),
        content: Box::new(Content::Evidence {
            packet: p.packet.clone(),
        }),
    };
    assert!(editor.request(&grant, make("0".repeat(64))).is_err());
    let Reply::Written {
        entry, replayed, ..
    } = editor.request(&grant, make(p.reviewed.clone()))?
    else {
        anyhow::bail!("missing write")
    };
    assert!(!replayed);
    assert!(matches!(
        editor.request(&grant, make(p.reviewed))?,
        Reply::Written { replayed: true, .. }
    ));
    let mut reader = lab.client("team-only")?;
    let second = lab.server.team_invite(
        "kestrel",
        "Ivo",
        MemberKind::Agent,
        Role::Reader,
        Channel::Device,
        "ci",
        60,
    )?;
    let member = reader.join_team(&lab.origin, &second.code, ca, &second.offer)?;
    let c = reader.team_client()?.context("missing read grant")?;
    assert!(reader.connected_server().is_err());
    assert!(reader.sync().is_err());
    for key in [k, secret] {
        assert!(c.request(&member, Action::Read { key }).is_err());
    }
    let read = Action::Read {
        key: entry.key.clone(),
    };
    let Reply::Read { entry: opened, .. } = c.request(&member, read.clone())? else {
        anyhow::bail!("not readable")
    };
    assert_eq!(opened, entry);
    assert!(c.request(&grant, read.clone()).is_err());
    lab.server.team_revoke(&member.grant_id)?;
    assert!(c.request(&member, read).is_err());
    assert!(c.status().is_err());
    assert_eq!(editor.status()?.grant, grant);
    owner.leave_team(&grant.grant_id)?;
    assert!(editor.status().is_err());
    assert!(owner.team_client()?.is_none());
    assert!(owner.connected_server().is_ok());
    Ok(())
}
