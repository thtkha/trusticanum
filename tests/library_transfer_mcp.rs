#![cfg(target_os = "linux")]

use std::{
    fs,
    io::{self, BufRead, BufReader, Write},
    os::unix::{fs::PermissionsExt, fs::symlink},
    path::{Path, PathBuf},
    process::{Child, ChildStdin, Command, Stdio},
    sync::mpsc::{self, Receiver},
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use rusty_knowledge::{
    journal::{Evidence, Journal, Origin},
    library::{Library, ResearchMetadata},
    lock::LibraryLock,
    portable::{self, Policy, VersionStatus},
    workspace::Workspace,
};
use serde_json::{Value, json};

const TIMEOUT: Duration = Duration::from_secs(30);

struct ChildGuard(Child);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct Mcp {
    _child: ChildGuard,
    input: ChildStdin,
    response: Receiver<Value>,
    id: u64,
}

impl Mcp {
    fn start(root: &Path, args: &[&str]) -> Result<Self> {
        Self::launch(command(root, args), "trusticanum-library-transfer")
    }

    fn launch(mut command: Command, server: &str) -> Result<Self> {
        let mut child = ChildGuard(
            command
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()?,
        );
        let input = child.0.stdin.take().context("missing MCP stdin")?;
        let output = child.0.stdout.take().context("missing MCP stdout")?;
        let (sender, response) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(output).lines().map_while(Result::ok) {
                let value = serde_json::from_str(&line).expect("MCP protocol JSON");
                if sender.send(value).is_err() {
                    break;
                }
            }
        });
        let mut own = Self {
            _child: child,
            input,
            response,
            id: 0,
        };
        let hello = own.rpc(
            "initialize",
            json!({
                "protocolVersion":"2025-11-25","capabilities":{},
                "clientInfo":{"name":"transfer-parity", "version":"1.0"}
            }),
        )?;
        assert_eq!(hello["result"]["serverInfo"]["name"], server);
        writeln!(
            own.input,
            "{}",
            json!({"jsonrpc":"2.0","method":"notifications/initialized"})
        )?;
        Ok(own)
    }

    fn rpc(&mut self, method: &str, params: Value) -> Result<Value> {
        self.id += 1;
        writeln!(
            self.input,
            "{}",
            json!({"jsonrpc":"2.0","id":self.id,"method":method,"params":params})
        )?;
        let response = self.response.recv_timeout(TIMEOUT)?;
        assert_eq!(response["id"], self.id);
        Ok(response)
    }

    fn invoke(&mut self, name: &str, arguments: Value) -> Result<Value> {
        self.rpc("tools/call", json!({"name":name,"arguments":arguments}))
    }

    fn success(&mut self, name: &str, arguments: Value) -> Result<Value> {
        let value = self.invoke(name, arguments)?;
        assert_eq!(value["result"]["isError"], false, "{name}: {value}");
        Ok(value["result"]["structuredContent"].clone())
    }

    fn denies(&mut self, name: &str, arguments: Value) -> Result<()> {
        let value = self.invoke(name, arguments)?;
        assert!(
            value["result"]["isError"] == true || value["error"].is_object(),
            "{name}: {value}"
        );
        assert!(value["result"]["structuredContent"].is_null());
        Ok(())
    }

    fn tools(&mut self) -> Result<Vec<String>> {
        let value = self.rpc("tools/list", json!({}))?;
        Ok(value["result"]["tools"]
            .as_array()
            .context("missing tools")?
            .iter()
            .map(|x| x["name"].as_str().expect("tool name").to_owned())
            .collect())
    }

    fn preview(&mut self) -> Result<String> {
        let value = self.success("preview_library_transfer", json!({}))?;
        Ok(value["review"]["content_sha256"]
            .as_str()
            .context("missing SHA-256")?
            .to_owned())
    }
}

fn binary() -> &'static str {
    env!("CARGO_BIN_EXE_trusticanum")
}

fn command(root: &Path, args: &[&str]) -> Command {
    let mut command = profile_command(root);
    command.args(["library", "mcp"]).args(args);
    command
}

fn profile_command(root: &Path) -> Command {
    let mut command = Command::new(binary());
    command
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", root)
        .env("TRUSTICANUM_JOURNAL", root.join("owner"))
        .env("TRUSTICANUM_LIBRARY", root.join("library"))
        .current_dir(root);
    command
}

fn fail_to_start(root: &Path, args: &[&str]) -> Result<()> {
    let result = command(root, args).stdin(Stdio::null()).output()?;
    assert!(!result.status.success(), "Launcher must fail for {args:?}");
    assert!(
        result.stdout.is_empty(),
        "Reject before serving MCP requests"
    );
    Ok(())
}

#[test]
fn preview_defaults_to_read_only_with_fixed_disclosure() -> Result<()> {
    let root = tempfile::tempdir()?;
    let ws = Workspace::init(&root.path().join("library"))?;
    let path = root.path().join("linked.md");
    fs::write(
        &path,
        "Only the record metadata and extracted version are included by default.\n",
    )?;
    let linked = ws.register_file(&path, Some(root.path()))?;
    let reference = portable::preview(ws.root(), &Policy::default())?;
    assert_eq!(
        reference.versions_detail[0].status,
        VersionStatus::ReferenceOnly
    );
    let mut mcp = Mcp::start(root.path(), &[])?;
    assert_eq!(mcp.tools()?, ["preview_library_transfer"]);
    assert_eq!(reference.content_sha256, mcp.preview()?);
    let p = mcp.success("preview_library_transfer", json!({"limit":1}))?;
    assert!(p["review"].get("linked_paths").is_none());
    mcp.denies(
        "preview_library_transfer",
        json!({"originals":[linked.id],"file":path}),
    )?;
    mcp.denies(
        "publish_reviewed_library",
        json!({"reviewed":reference.content_sha256}),
    )?;
    let mut selected = Mcp::start(root.path(), &["--original", &linked.id])?;
    assert_ne!(selected.preview()?, reference.content_sha256);
    let reviewed = selected.success("preview_library_transfer", json!({}))?;
    assert_eq!(
        reviewed["review"]["versions_detail"][0]["status"],
        "original_preserved"
    );
    assert_eq!(reviewed["review"]["git_excerpts_preserved"], 0);
    fail_to_start(root.path(), &["--export-to", "would-export.tc"])?;
    fail_to_start(
        root.path(),
        &["--without-local-preview", "--original", &linked.id],
    )?;
    fail_to_start(root.path(), &["--allow-writes", "--restore-to", "no-input"])?;
    assert!(!root.path().join("owner").exists());
    Ok(())
}

#[test]
fn local_transfers_check_review_and_never_switch_or_replace() -> Result<()> {
    let root = tempfile::tempdir()?;
    let p = root.path();
    let ws = Workspace::init(&p.join("library"))?;
    ws.create_note("Original record")?;
    let archive = p.join("archived.tc");
    let mut writer = Mcp::start(p, &["--allow-writes", "--export-to", "archived.tc"])?;
    let first = writer.preview()?;
    ws.create_note("Changed after first review")?;
    writer.denies("export_reviewed_library", json!({"reviewed":first}))?;
    assert!(!archive.exists());
    let approved = writer.preview()?;
    assert_ne!(first, approved);
    writer.denies(
        "export_reviewed_library",
        json!({"reviewed":approved,"to":"must-not-write.tc"}),
    )?;
    assert!(!p.join("must-not-write.tc").exists());
    assert_eq!(
        writer.success("export_reviewed_library", json!({"reviewed":approved}))?["content_sha256"],
        approved
    );
    assert_eq!(archive.metadata()?.permissions().mode() & 0o077, 0);
    assert_eq!(portable::verify(&archive)?.content_sha256, approved);
    writer.denies("export_reviewed_library", json!({"reviewed":approved}))?;
    let saved = fs::read(&archive)?;

    // The operator-provided file path is fixed even if the caller asks for a different file.
    let mut reader = Mcp::start(
        p,
        &["--without-local-preview", "--inspect-file", "archived.tc"],
    )?;
    assert_eq!(reader.tools()?, ["verify_library_transfer"]);
    let page = reader.success("verify_library_transfer", json!({"limit":1}))?;
    assert_eq!(page["review"]["content_sha256"], approved);
    assert_eq!(page["next_offset"], 1);
    reader.denies("verify_library_transfer", json!({"offset":1}))?;
    assert_eq!(
        reader.success(
            "verify_library_transfer",
            json!({
                "offset":1,"reviewed":approved
            })
        )?["offset"],
        1
    );
    reader.denies("verify_library_transfer", json!({"file":"unrelated.tc"}))?;

    let mut recovery = Mcp::start(
        p,
        &[
            "--without-local-preview",
            "--inspect-file",
            "archived.tc",
            "--allow-writes",
            "--restore-to",
            "restored",
        ],
    )?;
    recovery.denies("restore_reviewed_library", json!({"reviewed":first}))?;
    assert!(!p.join("restored").exists());
    let restored = recovery.success("restore_reviewed_library", json!({"reviewed":approved}))?;
    assert_eq!(restored["content_sha256"], approved);
    assert_eq!(restored["documents"], 2);
    assert!(p.join("restored/library.sqlite").is_file());
    assert!(ws.root().join("library.sqlite").is_file());
    recovery.denies("restore_reviewed_library", json!({"reviewed":approved}))?;
    assert_eq!(fs::read(&archive)?, saved);
    Ok(())
}

#[test]
fn symlink_substitution_cannot_redirect_fixed_paths() -> Result<()> {
    let root = tempfile::tempdir()?;
    let p = root.path();
    let ws = Workspace::init(&p.join("library"))?;
    ws.create_note("Keep this private copy")?;
    let archive = p.join("known.tc");
    let audit = portable::export(ws.root(), &Policy::default(), &archive)?;
    symlink(&archive, p.join("alias.tc"))?;
    fail_to_start(p, &["--inspect-file", "alias.tc"])?;
    fail_to_start(p, &["--allow-writes", "--export-to", "library/inside.tc"])?;

    fs::create_dir(p.join("exports"))?;
    let mut mcp = Mcp::start(p, &["--allow-writes", "--export-to", "exports/new.tc"])?;
    fs::rename(p.join("exports"), p.join("original-output-dir"))?;
    fs::create_dir(p.join("redirect-here"))?;
    symlink(p.join("redirect-here"), p.join("exports"))?;
    mcp.denies(
        "export_reviewed_library",
        json!({"reviewed":audit.content_sha256}),
    )?;
    assert!(!p.join("redirect-here/new.tc").exists());
    assert!(!p.join("original-output-dir/new.tc").exists());
    fail_to_start(p, &["--allow-writes", "--export-to", "exports/again.tc"])?;

    let mut mcp = Mcp::start(p, &["--allow-writes", "--export-to", "new-alias.tc"])?;
    symlink(&archive, p.join("new-alias.tc"))?;
    mcp.denies(
        "export_reviewed_library",
        json!({"reviewed":audit.content_sha256}),
    )?;
    assert_eq!(
        portable::verify(&archive)?.content_sha256,
        audit.content_sha256
    );
    Ok(())
}

#[test]
fn large_research_metadata_has_a_bounded_exact_review() -> Result<()> {
    let root = tempfile::tempdir()?;
    let dir = root.path().join("library");
    Workspace::init(&dir)?;
    let mut library = Library::open(&dir)?;
    // Less than the research resolver's 2 MiB response limit; intentionally
    // large enough that escaping alone exceeds a single MCP reply.
    let title = "水🔍 \"quoted\": \x01\t\n".repeat(8500);
    library.import_research(
        ResearchMetadata {
            identifier: "doi:10.5555/copy-test".into(),
            title: title.clone(),
            authors: vec!["Disposable fixture".into()],
            published: None,
            source_url: "https://example.invalid/research".into(),
        },
        None,
    )?;
    let archive = root.path().join("large.tc");
    let expected = portable::export(&dir, &Policy::default(), &archive)?;
    assert_eq!(expected.versions_detail[0].title, title);
    let mut mcp = Mcp::start(root.path(), &["--inspect-file", "large.tc"])?;
    for method in ["preview_library_transfer", "verify_library_transfer"] {
        let mut reply = mcp.success(method, json!({"limit":1}))?;
        let first = &reply["detail_chunk"];
        let first_part = first["record_json"].as_str().context("missing large row")?;
        let (_, multi_char) = first_part
            .char_indices()
            .find(|(_, ch)| ch.len_utf8() > 1)
            .context("fixture needs UTF-8")?;
        let middle = first_part
            .find(multi_char)
            .context("find multibyte character")?
            + 1;
        mcp.denies(
            method,
            json!({
                "offset":0, "detail_offset":middle, "reviewed":expected.content_sha256
            }),
        )?;
        mcp.denies(method, json!({"offset":0, "detail_offset":12}))?;
        mcp.denies(
            method,
            json!({"offset":0, "detail_offset":12,"reviewed":"0".repeat(64)}),
        )?;
        let total = first["total_bytes"]
            .as_u64()
            .context("missing detail size")?;
        assert!(total > 128 * 1024);
        let mut reassembled = String::new();
        loop {
            assert_eq!(reply["review"]["content_sha256"], expected.content_sha256);
            assert_eq!(reply["review"]["versions_detail"], json!([]));
            assert_eq!(reply["detail_total"], 1);
            let section = &reply["detail_chunk"];
            assert_eq!(section["total_bytes"], total);
            assert_eq!(section["byte_offset"], reassembled.len());
            assert!(serde_json::to_vec(&reply)?.len() < 128 * 1024);
            reassembled.push_str(section["record_json"].as_str().context("missing chunk")?);
            let Some(next) = section["next_byte_offset"].as_u64() else {
                break;
            };
            assert_eq!(next, reassembled.len() as u64);
            assert!(next < total && reply["next_offset"].is_null());
            reply = mcp.success(
                method,
                json!({
                    "offset":0, "detail_offset":next, "reviewed":expected.content_sha256
                }),
            )?;
        }
        assert_eq!(reassembled.len() as u64, total);
        let value: Value = serde_json::from_str(&reassembled)?;
        assert_eq!(value["kind"], "version");
        assert_eq!(
            value["value"],
            serde_json::to_value(&expected.versions_detail[0])?
        );
    }
    Ok(())
}

struct ReceiverLab {
    _child: ChildGuard,
    receiver: Journal,
    port: std::net::SocketAddr,
    ca: PathBuf,
}

impl ReceiverLab {
    fn new(root: &Path) -> Result<Self> {
        let state = root.join("server");
        let mut receiver = Journal::init(&state, "transfer-test", vec![])?;
        receiver.prepare_server()?;
        let openssl = |args: &[&str]| -> Result<()> {
            let r = Command::new("openssl")
                .env_clear()
                .env("PATH", "/usr/bin:/bin")
                .current_dir(root)
                .args(args)
                .output()?;
            ensure!(
                r.status.success(),
                "Disposable test certificate: {}",
                String::from_utf8_lossy(&r.stderr)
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
            "/CN=Transfer test CA",
            "-addext",
            "basicConstraints=critical,CA:TRUE",
            "-addext",
            "keyUsage=critical,keyCertSign,cRLSign",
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
        let (child, port) = Self::listen(root)?;
        Ok(Self {
            _child: child,
            receiver,
            port,
            ca: root.join("ca.pem"),
        })
    }

    fn listen(root: &Path) -> Result<(ChildGuard, std::net::SocketAddr)> {
        let state = root.join("server");
        let mut child = ChildGuard(
            Command::new(binary())
                .env_clear()
                .current_dir(root)
                .args(["server", "--dir"])
                .arg(&state)
                .args([
                    "serve",
                    "--listen",
                    "127.0.0.1:0",
                    "--cert",
                    "server.pem",
                    "--key",
                    "server.key",
                ])
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .spawn()?,
        );
        let err = child.0.stderr.take().context("missing server stderr")?;
        let (send, receive) = mpsc::channel();
        std::thread::spawn(move || {
            let mut line = String::new();
            if BufReader::new(err).read_line(&mut line).is_ok() {
                let _ = send.send(line);
            }
        });
        let line = receive.recv_timeout(TIMEOUT)?;
        let port = line
            .strip_prefix("Trusticanum HTTPS ready on ")
            .and_then(|line| line.split_whitespace().next())
            .context(line.clone())?
            .parse()?;
        Ok((child, port))
    }

    fn pair(&mut self, root: &Path) -> Result<Journal> {
        let mut owner = Journal::init(&root.join("owner"), "transfer-test", vec![])?;
        let origin = format!("https://{}", self.port);
        let code = self.receiver.pairing_code(false, 60)?.code;
        let review = owner.preview_https(&origin, &code, false, Some(&self.ca))?;
        owner.pair_https(&review, &code, Some(&self.ca), None)?;
        Ok(owner)
    }
}

#[test]
fn offline_activity_launcher_requires_explicit_write_permission() -> Result<()> {
    let root = tempfile::tempdir()?;
    let p = root.path();
    let id = "1".repeat(32);
    let launch = profile_command(p)
        .args([
            "recall",
            "cache-mcp",
            "--server",
            &id,
            "--project",
            "kestrel",
        ])
        .stdin(Stdio::null())
        .output()?;
    assert!(!launch.status.success());
    assert!(launch.stdout.is_empty());
    assert!(
        String::from_utf8_lossy(&launch.stderr).contains("--allow-writes"),
        "{launch:?}"
    );
    assert!(!p.join("owner").exists(), "no profile opened or written");
    Ok(())
}

#[test]
#[ignore = "run explicitly with openssl and permission to bind a loopback listener"]
fn offline_activity_mcp_is_project_pinned_local_only_and_idempotent() -> Result<()> {
    let root = tempfile::tempdir()?;
    let p = root.path();
    let mut server = ReceiverLab::new(p)?;
    let id = server.receiver.device_id().to_owned();
    let origin = format!("https://{}", server.port);
    let library = Workspace::init(&p.join("writer-library"))?;
    let title = "Kestrel engineering";
    let project = library.create_project(title, "")?;
    let document = library.create_note("Private document not restored by activity caching")?;
    library.set_project_document(&project.id, &document.id, true)?;
    let mut writer = Journal::init(&p.join("writer"), "transfer-test", vec![])?;
    let invitation = server.receiver.pairing_code(false, 60)?.code;
    let offer = writer.preview_https(&origin, &invitation, false, Some(&server.ca))?;
    writer.pair_https(&offer, &invitation, Some(&server.ca), None)?;
    let mut create = |project: &str, body: &str| -> Result<String> {
        let folder = p.join(project);
        fs::create_dir(&folder)?;
        writer.link(&folder, Some(project))?;
        let prepared = writer.prepare(
            &folder,
            Origin::Run,
            "shell".into(),
            None,
            &["check".into()],
        )?;
        Ok(writer
            .finish(
                prepared,
                Evidence {
                    stderr: body.into(),
                    exit_code: Some(23),
                    ..Evidence::default()
                },
            )?
            .event_id)
    };
    let first = create(&project.id, "disposable exact compiler failure")?;
    let other = create("unrelated", "disposable other project's failure")?;
    assert_eq!(writer.sync()?.acknowledged, 2);
    let policy = Policy::default();
    let preview = portable::preview(library.root(), &policy)?;
    writer.publish_library(&id, library.root(), &policy, &preview.content_sha256, None)?;

    let mut reader = Journal::init(&p.join("owner"), "transfer-test", vec![])?;
    let invitation = server.receiver.pairing_code(true, 60)?.code;
    let offer = reader.preview_https(&origin, &invitation, true, Some(&server.ca))?;
    reader.pair_https_browse(&offer, &invitation, Some(&server.ca))?;
    assert!(reader.browse_only()?);
    let mut command = profile_command(p);
    command.args(["recall", "mcp", "--remote", "--project", &project.id]);
    let mut recall = Mcp::launch(command, "trusticanum-evidence")?;
    let selection = json!({"server":id,"project":project.id});
    let tool = "cache_project_activity";
    assert!(!recall.tools()?.contains(&tool.to_owned()));
    recall.denies(tool, selection.clone())?;
    assert_eq!(reader.status()?.events, 0);

    let mut command = profile_command(p);
    command.args([
        "recall",
        "cache-mcp",
        "--server",
        &id,
        "--project",
        &project.id,
        "--allow-writes",
    ]);
    let mut cache = Mcp::launch(command, "trusticanum-offline-activity")?;
    assert_eq!(cache.tools()?, [tool]);
    cache.denies(tool, json!({"server":id,"project":"unrelated"}))?;
    cache.denies(tool, json!({"server":"0".repeat(32),"project":project.id}))?;
    cache.denies(
        tool,
        json!({"server":id,"project":project.id,"path":"other"}),
    )?;
    cache.denies(tool, json!({"project":project.id}))?;
    assert_eq!(reader.status()?.events, 0);
    assert_eq!(
        cache.success(tool, selection.clone())?,
        json!({"verified":1,"recovered":1})
    );
    assert_eq!(
        cache.success(tool, selection.clone())?,
        json!({"verified":1,"recovered":0})
    );
    assert_eq!(reader.status()?.events, 1);
    assert_eq!(reader.get(None, &first)?, writer.get(None, &first)?);
    assert!(reader.get(None, &other).is_err());
    assert_eq!(server.receiver.status()?.events, 2);
    assert!(
        !p.join("library").exists(),
        "no library or original restored"
    );
    let local = profile_command(p)
        .args(["recall", "projects", "--project", &project.id])
        .output()?;
    assert!(local.status.success(), "{local:?}");
    let local: Value = serde_json::from_slice(&local.stdout)?;
    assert_eq!(local["projects"][0]["title"], title);
    assert_eq!(local["projects"][0]["documents"], 0);

    // Keep the receiver's server ID but issue a fresh credential at a new
    // origin. The old launcher must reject, not silently use the new origin.
    let (_second_listener, port) = ReceiverLab::listen(p)?;
    let second = format!("https://{port}");
    server.receiver.revoke(reader.device_id())?;
    let invitation = server.receiver.pairing_code(true, 60)?.code;
    let offer = reader.preview_https(&second, &invitation, true, Some(&server.ca))?;
    assert_eq!(offer.grant.server_id, id);
    reader.pair_https_browse(&offer, &invitation, Some(&server.ca))?;
    cache.denies(tool, selection)?;
    assert_eq!(reader.status()?.events, 1);
    assert!(reader.get(None, &other).is_err());
    Ok(())
}

#[test]
#[ignore = "run explicitly with openssl and permission to bind a loopback listener"]
fn real_tls_publication_and_recovery_require_review_and_owner_scope() -> Result<()> {
    let root = tempfile::tempdir()?;
    let p = root.path();
    let ws = Workspace::init(&p.join("library"))?;
    ws.create_note("Only first intended release")?;
    let mut server = ReceiverLab::new(p)?;
    let owner = server.pair(p)?;
    let id = server.receiver.device_id().to_owned();
    let wrong = "1".repeat(32);
    fail_to_start(p, &["--server", &wrong])?;
    let receipt_before = owner.status()?.sync.protection;
    let mut read = Mcp::start(p, &["--server", &id, "--without-local-preview"])?;
    assert_eq!(read.tools()?, ["list_library_snapshots"]);
    assert_eq!(
        read.success("list_library_snapshots", json!({"server":id}))?["snapshots"],
        json!([])
    );
    assert_eq!(owner.status()?.sync.protection, receipt_before);
    let mut publish = Mcp::start(p, &["--server", &id, "--allow-writes", "--allow-publish"])?;
    let tools = publish.rpc("tools/list", json!({}))?;
    let schema = &tools["result"]["tools"]
        .as_array()
        .context("missing tools")?
        .iter()
        .find(|tool| tool["name"] == "publish_reviewed_library")
        .context("missing write tool")?["inputSchema"];
    assert!(
        schema["required"]
            .as_array()
            .context("missing required fields")?
            .contains(&json!("base"))
    );
    assert!(schema.to_string().contains(r#""type":"null""#), "{schema}");
    let first = publish.preview()?;
    publish.denies(
        "publish_reviewed_library",
        json!({"server":id,"reviewed":first}),
    )?;
    publish.denies(
        "publish_reviewed_library",
        json!({"server":wrong,"reviewed":first,"base":null}),
    )?;
    publish.denies(
        "publish_reviewed_library",
        json!({"server":id,"reviewed":"0".repeat(64),"base":null}),
    )?;
    assert_eq!(
        read.success("list_library_snapshots", json!({"server":id}))?["snapshots"],
        json!([])
    );
    let first_receipt = publish.success(
        "publish_reviewed_library",
        json!({"server":id,"reviewed":first,"base":null}),
    )?;
    assert_eq!(first_receipt["sha256"], first);
    assert_eq!(
        publish.success(
            "publish_reviewed_library",
            json!({"server":id,"reviewed":first,"base":null})
        )?,
        first_receipt
    );
    ws.create_note("Later selected release")?;
    let second = publish.preview()?;
    publish.denies(
        "publish_reviewed_library",
        json!({"server":id,"reviewed":second,"base":null}),
    )?;
    assert_eq!(
        publish.success(
            "publish_reviewed_library",
            json!({"server":id,"reviewed":second,"base":first})
        )?["sequence"],
        2
    );
    assert_eq!(
        read.success("list_library_snapshots", json!({"server":id}))?["head"],
        second
    );
    let mut recover = Mcp::start(
        p,
        &[
            "--server",
            &id,
            "--without-local-preview",
            "--allow-writes",
            "--recover-to",
            "earlier",
        ],
    )?;
    recover.denies(
        "recover_library_snapshot",
        json!({"server":wrong,"snapshot":first}),
    )?;
    recover.denies(
        "recover_library_snapshot",
        json!({"server":id,"snapshot":"0".repeat(64)}),
    )?;
    assert!(!p.join("earlier").exists());
    let copied = recover.success(
        "recover_library_snapshot",
        json!({"server":id,"snapshot":first}),
    )?;
    assert_eq!(copied["content_sha256"], first);
    assert_eq!(copied["documents"], 1);
    assert!(p.join("earlier/library.sqlite").exists());
    assert_eq!(
        portable::preview(ws.root(), &Policy::default())?.content_sha256,
        second
    );
    server.receiver.revoke(owner.device_id())?;
    read.denies("list_library_snapshots", json!({"server":id}))?;
    Ok(())
}

#[test]
#[ignore = "run explicitly with openssl and permission to bind a loopback listener"]
fn pinned_publication_refuses_same_server_rebound_during_export() -> Result<()> {
    let root = tempfile::tempdir()?;
    let p = root.path();
    let ws = Workspace::init(&p.join("library"))?;
    ws.create_note("Reviewed only for the first origin")?;
    let mut receiver = ReceiverLab::new(p)?;
    let mut owner = receiver.pair(p)?;
    let id = receiver.receiver.device_id().to_owned();
    let mut mcp = Mcp::start(p, &["--server", &id, "--allow-writes", "--allow-publish"])?;
    let reviewed = mcp.preview()?;
    let (other, port) = ReceiverLab::listen(p)?;
    let blocked = LibraryLock::write(ws.root(), false)?;
    let existing: std::collections::BTreeSet<_> = fs::read_dir(p.join("owner"))?
        .map(|entry| entry.map(|e| e.file_name()))
        .collect::<io::Result<_>>()?;
    let result = std::thread::scope(|scope| {
        let transfer = scope.spawn(|| {
            mcp.invoke(
                "publish_reviewed_library",
                json!({
                    "server":id, "reviewed":reviewed, "base":null
                }),
            )
        });
        // A new staging directory proves admission completed at the first
        // origin. The holding writer stops the export before any upload.
        let rebind = (|| -> Result<()> {
            let when = std::time::Instant::now();
            loop {
                let ready = fs::read_dir(p.join("owner"))?.any(|entry| {
                    entry.is_ok_and(|entry| {
                        !existing.contains(&entry.file_name())
                            && entry.file_type().is_ok_and(|t| t.is_dir())
                    })
                });
                if ready {
                    break;
                }
                ensure!(
                    when.elapsed() < TIMEOUT / 2,
                    "publication did not reach export"
                );
                std::thread::sleep(Duration::from_millis(5));
            }
            let second = format!("https://{port}");
            receiver.receiver.revoke(owner.device_id())?;
            let invitation = receiver.receiver.pairing_code(false, 60)?.code;
            let offer = owner.preview_https(&second, &invitation, false, Some(&receiver.ca))?;
            assert_eq!(offer.grant.server_id, id);
            owner.pair_https(&offer, &invitation, Some(&receiver.ca), None)?;
            assert_eq!(
                owner.status()?.sync.remote_host.as_deref(),
                Some(second.as_str())
            );
            Ok(())
        })();
        drop(blocked);
        rebind?;
        transfer.join().expect("transfer thread")
    })?;
    drop(other);
    assert_eq!(result["result"]["isError"], true, "{result}");
    assert_eq!(receiver.receiver.server_protection()?.library_sequence, 0);
    Ok(())
}
