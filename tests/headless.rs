use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::time::Duration;

use lopdf::content::{Content, Operation};
use lopdf::{Document, Stream, dictionary};
use serde_json::{Value, json};

fn cli(root: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_trusticanum"));
    command
        .arg("--library")
        .arg(root)
        // Even a read-only status call can discover an existing device. A
        // failed test must never print the developer's activity configuration.
        .env("XDG_STATE_HOME", root.with_extension("test-state"))
        .env_remove("TRUSTICANUM_JOURNAL")
        .env_remove("RUSTY_KNOWLEDGE_JOURNAL")
        .env_remove("RUSTY_KNOWLEDGE_MODEL")
        .env_remove("TRUSTICANUM_MODEL");
    command
}

fn run(command: &mut Command) -> Vec<u8> {
    let output = command.output().unwrap();
    assert!(
        output.status.success(),
        "{command:?}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    output.stdout
}

fn json(command: &mut Command) -> Value {
    serde_json::from_slice(&run(command)).unwrap()
}

#[test]
fn explicit_and_current_library_settings_take_precedence_over_the_legacy_name() {
    let temp = tempfile::tempdir().unwrap();
    let legacy = temp.path().join("legacy");
    let renamed = temp.path().join("renamed");
    let explicit = temp.path().join("explicit");
    let command = || {
        let mut command = Command::new(env!("CARGO_BIN_EXE_trusticanum"));
        command
            .current_dir(temp.path())
            .env("RUSTY_KNOWLEDGE_LIBRARY", &legacy)
            .env_remove("TRUSTICANUM_LIBRARY");
        command
    };
    run(command()
        .env("TRUSTICANUM_LIBRARY", &renamed)
        .args(["init", "--library"])
        .arg(&explicit));
    assert!(explicit.join("library.sqlite").is_file());
    assert!(!renamed.exists() && !legacy.exists());
    run(command().env("TRUSTICANUM_LIBRARY", &renamed).arg("init"));
    assert!(renamed.join("library.sqlite").is_file());
    assert!(!legacy.exists());
    run(command().arg("init"));
    assert!(legacy.join("library.sqlite").is_file());
    assert!(!temp.path().join(".knowledge").exists());
}

fn write_pdf(path: &Path) {
    let mut pdf = Document::with_version("1.5");
    let pages = pdf.new_object_id();
    let font = pdf.add_object(dictionary! {
        "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica",
    });
    let content = Content {
        operations: vec![
            Operation::new("BT", vec![]),
            Operation::new("Tf", vec!["F1".into(), 12.into()]),
            Operation::new("Td", vec![72.into(), 700.into()]),
            Operation::new(
                "Tj",
                vec![lopdf::Object::string_literal(
                    "A capybara is a large rodent. Its habitat includes rivers and wetlands in South America.",
                )],
            ),
            Operation::new("ET", vec![]),
        ],
    };
    let content = pdf.add_object(Stream::new(dictionary! {}, content.encode().unwrap()));
    let page = pdf.add_object(dictionary! {
        "Type" => "Page", "Parent" => pages, "Contents" => content,
        "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
        "Resources" => dictionary! { "Font" => dictionary! { "F1" => font } },
    });
    pdf.objects.insert(
        pages,
        dictionary! {
            "Type" => "Pages", "Kids" => vec![page.into()], "Count" => 1,
        }
        .into(),
    );
    let catalog = pdf.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages });
    pdf.trailer.set("Root", catalog);
    pdf.save(path).unwrap();
}

fn populate(root: &Path) -> (Value, Value) {
    let input = root.parent().unwrap();
    let pdf = input.join("field-notes.pdf");
    let markdown = input.join("runbook.md");
    write_pdf(&pdf);
    std::fs::write(&markdown, "# Service handbook\n\n## Recovery\n\nThe checkpoint journal records the latest successful data import. Restart from the journal after an outage.\n").unwrap();
    run(cli(root).arg("init"));
    let paper = json(cli(root).arg("import").arg(pdf));
    let runbook = json(cli(root).arg("import").arg(markdown));
    (paper, runbook)
}

#[test]
fn keyword_search_and_citations_survive_rebuild() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("library");
    let (paper, runbook) = populate(&root);

    let lexical = json(cli(&root).args(["search", "capybara"]));
    let hit = &lexical["results"][0];
    assert_eq!(hit["document_id"], paper["id"]);
    assert_eq!(hit["page"], 1);
    let section = json(cli(&root).args([
        "section",
        hit["document_id"].as_str().unwrap(),
        hit["section_id"].as_str().unwrap(),
    ]));
    assert_eq!(section["version_id"], hit["version_id"]);
    assert!(section["text"].as_str().unwrap().contains("wetlands"));

    let missing_model = temp.path().join("unavailable.gguf");
    let fallback = json(
        cli(&root)
            .arg("--model")
            .arg(&missing_model)
            .args(["query", "checkpoint journal"]),
    );
    assert_eq!(fallback["effective_mode"], "keyword");
    assert_eq!(fallback["fallback_used"], true);
    assert_eq!(fallback["results"][0]["document_id"], runbook["id"]);
    assert_eq!(fallback["results"][0]["heading"], "Recovery");
    let semantic = cli(&root)
        .arg("--model")
        .arg(&missing_model)
        .args(["vsearch", "capybara"])
        .output()
        .unwrap();
    assert!(!semantic.status.success());
    let error = String::from_utf8_lossy(&semantic.stderr).to_lowercase();
    assert!(
        error.contains("model") || error.contains("semantic"),
        "{error}"
    );

    run(cli(&root).arg("rebuild"));
    assert_eq!(json(cli(&root).args(["search", "capybara"])), lexical);
    run(cli(&root).args(["remove", paper["id"].as_str().unwrap()]));
    assert_eq!(
        json(cli(&root).args(["search", "capybara"]))["results"],
        serde_json::json!([])
    );
}

#[test]
fn stdio_mcp_returns_the_same_citation_as_the_cli() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("library");
    populate(&root);
    let cli_result = json(cli(&root).args(["search", "capybara"]));
    let mut mcp = McpProcess::start(&root);
    mcp.request(
        1,
        "initialize",
        json!({
            "protocolVersion": "2025-11-25",
            "capabilities": {},
            "clientInfo": { "name": "acceptance-test", "version": "0.1.0" },
        }),
    );
    mcp.send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
    let tools = mcp.request(2, "tools/list", json!({}));
    assert!(
        tools["tools"]
            .as_array()
            .unwrap()
            .iter()
            .all(|tool| { tool["annotations"]["readOnlyHint"] == true })
    );
    let lexical = mcp.request(
        3,
        "tools/call",
        json!({
            "name": "search", "arguments": {"query": "capybara"},
        }),
    );
    assert_eq!(lexical["structuredContent"]["fallback_used"], false);
    assert_eq!(
        lexical["structuredContent"]["results"],
        cli_result["results"]
    );
    let hit = &cli_result["results"][0];
    let section = mcp.request(
        4,
        "tools/call",
        json!({
            "name": "get_section",
            "arguments": {"document_id": hit["document_id"], "section_id": hit["section_id"]},
        }),
    );
    assert_eq!(
        section["structuredContent"]["version_id"],
        hit["version_id"]
    );
    assert_eq!(section["structuredContent"]["source"], hit["source"]);
    assert_eq!(section["structuredContent"]["page"], 1);
}

struct McpProcess {
    child: Child,
    input: ChildStdin,
    messages: Receiver<Value>,
}

impl McpProcess {
    fn start(root: &Path) -> Self {
        let mut child = cli(root)
            .arg("mcp")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let input = child.stdin.take().unwrap();
        let stdout = child.stdout.take().unwrap();
        let (sender, messages) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let message = serde_json::from_str(&line.unwrap()).unwrap();
                if sender.send(message).is_err() {
                    break;
                }
            }
        });
        Self {
            child,
            input,
            messages,
        }
    }

    fn send(&mut self, message: Value) {
        writeln!(self.input, "{message}").unwrap();
    }

    fn request(&mut self, id: u64, method: &str, params: Value) -> Value {
        self.send(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
        let response = self.messages.recv_timeout(Duration::from_secs(10)).unwrap();
        assert_eq!(response["id"], id);
        assert!(response.get("result").is_some(), "{response}");
        response["result"].clone()
    }
}

impl Drop for McpProcess {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[cfg(feature = "inference")]
#[test]
fn bundled_model_indexes_automatically_and_mcp_retrieves_the_same_passage() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("library");
    let (paper, _) = populate(&root);
    let offline = || {
        let mut command = cli(&root);
        command
            .env("HTTP_PROXY", "http://127.0.0.1:1")
            .env("HTTPS_PROXY", "http://127.0.0.1:1")
            .env("ALL_PROXY", "http://127.0.0.1:1")
            .env("NO_PROXY", "");
        command
    };

    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    loop {
        let readiness = json(offline().arg("status"));
        assert_eq!(
            readiness["search"]["inference_enabled"], true,
            "The CLI was built without inference; avoid concurrent Cargo builds with different features in this target directory"
        );
        if readiness["search"]["semantic_ready"] == true {
            break;
        }
        assert!(std::time::Instant::now() < deadline, "{readiness}");
        std::thread::sleep(Duration::from_millis(100));
    }

    let query = "Where does the biggest type of semi-aquatic guinea pig live?";
    for (command, mode) in [("vsearch", "semantic"), ("query", "hybrid")] {
        let result = json(offline().args([command, query]));
        assert_eq!(result["effective_mode"], mode);
        assert_eq!(result["fallback_used"], false);
        assert_eq!(result["results"][0]["document_id"], paper["id"]);
        assert_eq!(result["results"][0]["page"], 1);
    }
    let first = json(offline().args(["query", query]));
    let bundled = root.join("models/bge-small-en-v1.5-q8_0.gguf");
    let missing = temp.path().join("missing-model.gguf");
    let mixed = json(
        offline()
            .env("TRUSTICANUM_MODEL", &bundled)
            .env("RUSTY_KNOWLEDGE_MODEL", &missing)
            .args(["query", query]),
    );
    assert_eq!(mixed, first);
    let overridden = json(
        offline()
            .env("TRUSTICANUM_MODEL", &bundled)
            .arg("--model")
            .arg(&missing)
            .args(["query", query]),
    );
    assert_eq!(overridden["effective_mode"], "keyword");
    run(offline().arg("rebuild"));
    assert_eq!(json(offline().args(["query", query])), first);

    let mut mcp = McpProcess::start(&root);
    mcp.request(
        1,
        "initialize",
        json!({
            "protocolVersion": "2025-11-25",
            "capabilities": {},
            "clientInfo": {"name": "bundled-search-test", "version": "0.7.0"},
        }),
    );
    mcp.send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
    let hybrid = mcp.request(
        2,
        "tools/call",
        json!({
            "name": "query", "arguments": {"query": query},
        }),
    );
    assert_eq!(hybrid["structuredContent"], first);
}

#[test]
fn read_only_mcp_does_not_materialize_or_index_a_model() {
    use rusty_knowledge::{library::Library, search};

    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("library");
    // Simulate a previously populated keyword-only library, without the
    // write-authorized runtime's automatic scheduling.
    let mut library = Library::init(&root).unwrap();
    let source = temp.path().join("readme.txt");
    std::fs::write(&source, "Snowmelt feeds the river in spring.").unwrap();
    library.import_file(&source, false).unwrap();
    search::index(&library, None).unwrap();
    drop(library);
    std::fs::File::create(root.join("library.lock")).unwrap();

    let mut mcp = McpProcess::start(&root);
    mcp.request(
        1,
        "initialize",
        json!({
            "protocolVersion": "2025-11-25",
            "capabilities": {},
            "clientInfo": {"name": "readonly-search-test", "version": "0.7.0"},
        }),
    );
    mcp.send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
    let search = mcp.request(
        2,
        "tools/call",
        json!({
            "name": "query", "arguments": {"query": "snowmelt"},
        }),
    );
    assert_eq!(search["structuredContent"]["effective_mode"], "keyword");
    assert_eq!(search["structuredContent"]["results"][0]["title"], "readme");
    drop(mcp);
    assert!(!root.join("models").exists());
    assert!(!root.join(".semantic-job.lock").exists());
    assert!(!root.join(".semantic-job.json").exists());
}
