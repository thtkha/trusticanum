use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use clap::{Args, Parser, Subcommand};
use serde::Serialize;

use rusty_knowledge::library::Library;
use rusty_knowledge::lock::LibraryLock;
use rusty_knowledge::search::{self, SearchMode};
use rusty_knowledge::{mcp, research, semantic_job};

mod handoff_cli;
mod journal_cli;
mod library_cli;
mod recall_cli;
mod server_cli;
mod setup_cli;
mod team_cli;
#[cfg(unix)]
mod transcript_cli;

#[derive(Parser)]
#[command(version, about)]
struct Cli {
    /// Document library (defaults to an existing .knowledge, otherwise the desktop library).
    #[arg(long, short = 'L', global = true, env = "TRUSTICANUM_LIBRARY")]
    library: Option<PathBuf>,
    /// Override the bundled model with a local GGUF (legacy RUSTY_KNOWLEDGE_MODEL is accepted).
    #[arg(long, global = true, env = "TRUSTICANUM_MODEL")]
    model: Option<PathBuf>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    #[command(flatten)]
    Setup(setup_cli::Setup),
    /// Record and recover command evidence, independently of any document library.
    Journal(journal_cli::Args),
    /// Join, read or contribute to a single selectively shared project.
    Team(team_cli::Args),
    #[cfg(unix)]
    /// Review or import one launcher-selected assistant transcript over MCP stdio.
    TranscriptMcp(transcript_cli::Args),
    /// Administer a private HTTPS workspace and project memberships without a desktop.
    Server(server_cli::Args),
    /// Preview, export, publish or recover a document and project library.
    Library(library_cli::Args),
    /// Find a symptom, phrase or issue across activity, decisions, documents and Git evidence.
    Find(recall_cli::FindArgs),
    /// Walk recorded activity and decision history in chronological order.
    Timeline(recall_cli::TimelineArgs),
    /// Resume one project with current decisions, follow-ups and cited attempts.
    Resume(recall_cli::resume::Args),
    /// Review a week or compare a period with what became known later.
    Review(recall_cli::review::Args),
    /// Check what a reader of the paired workspace can see for a local project.
    Handoff(handoff_cli::Args),
    /// Browse projects, follow citations, cache activity, or serve evidence over MCP.
    Recall(recall_cli::Args),
    /// Initialize a library.
    Init,
    /// Import a local Markdown, text, HTML, or PDF file.
    Import {
        path: PathBuf,
        /// Keep the original in place and record its local path.
        #[arg(long)]
        linked: bool,
    },
    /// Resolve a DOI or arXiv identifier and optionally attach a local PDF.
    ImportPaper {
        identifier: String,
        #[arg(long)]
        attachment: Option<PathBuf>,
    },
    /// List documents and export their metadata as JSON.
    List,
    /// Show a document and its versions.
    Inspect { document: String },
    /// List the source sections in the current document version.
    Sections { document: String },
    /// Read a specific source section.
    Section { document: String, section: String },
    /// Add a tag to a document.
    Tag { document: String, name: String },
    /// Add a document to a named collection.
    Collect { document: String, name: String },
    /// List collections.
    Collections,
    /// Remove a document from the library.
    Remove { document: String },
    /// Search by keyword.
    Search(SearchArgs),
    /// Search by meaning using the local embedding index.
    Vsearch(SearchArgs),
    /// Combine keyword and vector search.
    Query(SearchArgs),
    /// Catch up the derived search index, including bundled model embeddings.
    Index,
    /// Rebuild the derived search data from the library.
    Rebuild,
    /// Check device, capture and synchronization status, plus the library if present.
    Status {
        /// Print the full machine-readable report (the default when piped).
        #[arg(long)]
        json: bool,
    },
    /// Serve the selected library over MCP on stdin and stdout.
    Mcp(McpArgs),
}

#[derive(Args)]
struct McpArgs {
    /// Explicitly expose the user's desktop library instead of a project-local .knowledge.
    #[arg(long)]
    workspace: bool,
    /// Enable the library write operations for this server process.
    #[arg(long, requires = "actor")]
    allow_writes: bool,
    /// Actor name attributed to project records created through MCP.
    #[arg(long, requires = "allow_writes")]
    actor: Option<String>,
    /// Directory this server may browse and, when writes are enabled, import from.
    #[arg(long)]
    import_root: Option<PathBuf>,
    /// Workspace session used by the session read and write tools.
    #[arg(long, default_value = "desktop")]
    session: String,
    /// Initialize the selected library if it does not exist.
    #[arg(long, requires = "allow_writes")]
    init: bool,
}

#[derive(Args)]
struct SearchArgs {
    query: String,
    #[arg(long, default_value_t = 10, value_parser = clap::value_parser!(u32).range(1..=100))]
    limit: u32,
}

fn main() -> Result<()> {
    if let Some(result) = rusty_knowledge::journal::activity::worker_if_requested() {
        return result;
    }
    if let Some(result) = semantic_job::worker_if_requested() {
        return result;
    }
    let cli = Cli::parse();
    let selected = configured_path(cli.library, "RUSTY_KNOWLEDGE_LIBRARY");
    let model = configured_path(cli.model, "RUSTY_KNOWLEDGE_MODEL");
    let model = model.as_deref();
    match cli.command {
        Command::Find(args) => return recall_cli::find(args, selected.as_deref()),
        Command::Timeline(args) => return recall_cli::timeline(args, selected.as_deref()),
        Command::Resume(args) => return recall_cli::resume::run(args, selected.as_deref()),
        Command::Review(args) => return recall_cli::review::run(args, selected.as_deref()),
        Command::Handoff(args) => return handoff_cli::run(args, selected.as_deref()),
        Command::Recall(args) => return recall_cli::run(args, selected.as_deref()),
        Command::Server(args) => return server_cli::run(args),
        Command::Team(args) => return team_cli::run(args, selected.as_deref()),
        #[cfg(unix)]
        Command::TranscriptMcp(args) => return transcript_cli::run(args),
        Command::Library(args) => return library_cli::run(args, selected.as_deref()),
        Command::Setup(action) => return setup_cli::run(action, selected.as_deref()),
        Command::Journal(args) => {
            let code = journal_cli::run(args)?;
            std::process::exit(code);
        }
        Command::Mcp(args) => {
            // A previously unconfigured agent must never inherit the user's
            // entire desktop library just because no local library exists.
            let root = match selected {
                Some(path) => path,
                None if args.workspace => setup_cli::desktop_library()?,
                None if args.init || Path::new(".knowledge/library.sqlite").try_exists()? => {
                    PathBuf::from(".knowledge")
                }
                None => anyhow::bail!(
                    "Choose --library PATH or use 'mcp --workspace' to share the desktop library"
                ),
            };
            return mcp::run(
                &root,
                model,
                mcp::Options {
                    write_actor: args.allow_writes.then_some(args.actor).flatten(),
                    import_root: args.import_root,
                    session: args.session,
                    init: args.init,
                },
            );
        }
        _ => {}
    }
    let root = setup_cli::project_library(selected.as_deref())?;
    let root = root.as_path();
    match cli.command {
        Command::Status { json } if !root.join("library.sqlite").try_exists()? => {
            return setup_cli::show_status(json, true, Some(root), None);
        }
        Command::Init => {
            let _lock = LibraryLock::write(root, true)?;
            let library = Library::init(root)?;
            search::index(&library, None)?;
            return print_json(&library.status()?);
        }
        Command::Index | Command::Rebuild => {
            return semantic_job::refresh(root, model, matches!(cli.command, Command::Rebuild));
        }
        _ => {}
    }
    if model.is_none() && matches!(cli.command, Command::Query(_) | Command::Vsearch(_)) {
        let _ = semantic_job::start(root);
    }

    let research = match &cli.command {
        Command::ImportPaper { identifier, .. } => Some(research::resolve(identifier)?),
        _ => None,
    };
    let write = matches!(
        cli.command,
        Command::Import { .. }
            | Command::ImportPaper { .. }
            | Command::Tag { .. }
            | Command::Collect { .. }
            | Command::Remove { .. }
    );
    let lock = if write {
        LibraryLock::write(root, false)?
    } else {
        LibraryLock::read(root)?
    };
    let mut library = if write {
        Library::open(root)?
    } else {
        Library::open_read_only(root)?
    };

    match cli.command {
        Command::Import { path, linked } => {
            let document = library.import_file(&path, linked)?;
            update_after_change(library, lock, model)?;
            print_json(&document)
        }
        Command::ImportPaper { attachment, .. } => {
            let document = library.import_research(
                research.context("No resolved research metadata")?,
                attachment.as_deref(),
            )?;
            update_after_change(library, lock, model)?;
            print_json(&document)
        }
        Command::List => print_json(&library.list()?),
        Command::Inspect { document } => print_json(&serde_json::json!({
            "document": library.document(&document)?,
            "versions": library.versions(&document)?,
        })),
        Command::Sections { document } => print_json(&library.sections(&document)?),
        Command::Section { document, section } => {
            print_json(&library.section(&document, &section)?)
        }
        Command::Tag { document, name } => library.add_tag(&document, &name),
        Command::Collect { document, name } => library.add_to_collection(&document, &name),
        Command::Collections => print_json(&library.collections()?),
        Command::Remove { document } => {
            library.remove(&document)?;
            update_after_change(library, lock, model)
        }
        Command::Search(ref args) | Command::Vsearch(ref args) | Command::Query(ref args) => {
            let mode = match cli.command {
                Command::Search(_) => SearchMode::Keyword,
                Command::Vsearch(_) => SearchMode::Semantic,
                _ => SearchMode::Hybrid,
            };
            print_json(&search::search(
                &library,
                mode,
                &args.query,
                model,
                args.limit as usize,
            )?)
        }
        Command::Status { json } => {
            // Explicit document-only clients keep their existing status contract,
            // without provisioning an unrelated device in the user's home.
            setup_cli::show_status(
                json,
                selected.is_none() || setup_cli::existing_device()?,
                Some(library.root()),
                Some((library.status()?, search::status(&library, model))),
            )
        }
        #[cfg(unix)]
        Command::TranscriptMcp(_) => unreachable!("handled before opening the library"),
        Command::Init
        | Command::Find(_)
        | Command::Timeline(_)
        | Command::Resume(_)
        | Command::Review(_)
        | Command::Handoff(_)
        | Command::Recall(_)
        | Command::Server(_)
        | Command::Team(_)
        | Command::Library(_)
        | Command::Setup(_)
        | Command::Mcp(_)
        | Command::Journal(_)
        | Command::Index
        | Command::Rebuild => {
            unreachable!("handled before opening the library")
        }
    }
}

fn configured_path(explicit: Option<PathBuf>, legacy_env: &str) -> Option<PathBuf> {
    explicit.or_else(|| std::env::var_os(legacy_env).map(PathBuf::from))
}

fn update_after_change(library: Library, lock: LibraryLock, model: Option<&Path>) -> Result<()> {
    search::index(&library, None).context("Library change saved. Run `index` to retry indexing")?;
    let root = library.root().to_path_buf();
    drop(library);
    drop(lock);
    if model.is_none() {
        let _ = semantic_job::start(&root);
    }
    Ok(())
}

fn print_json(value: &impl Serialize) -> Result<()> {
    println!("{}", serde_json::to_string_pretty(value)?);
    Ok(())
}
