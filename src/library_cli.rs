//! Migration is an explicit action. Neither pairing nor journal sync ever
//! chooses a document library, requests original files, or switches a client.
use std::path::{Path, PathBuf};

use anyhow::Result;
use rusty_knowledge::{
    journal::Journal,
    portable::{self, Policy},
};

use crate::{print_json, setup_cli::project_library};

#[derive(clap::Args)]
pub(super) struct Args {
    #[command(subcommand)]
    action: Action,
}

#[derive(clap::Args)]
struct Selection {
    /// Preserve available original bytes for this linked document ID (repeatable).
    /// Extracted text, metadata and managed originals are already part of a snapshot.
    #[arg(long = "original", value_name = "DOCUMENT_ID")]
    originals: Vec<String>,
    /// Include pinned Git excerpts only, never an entire repository.
    #[arg(long)]
    git_excerpts: bool,
}

impl From<Selection> for Policy {
    fn from(value: Selection) -> Self {
        Self {
            originals: value.originals,
            git_excerpts: value.git_excerpts,
        }
    }
}

#[derive(clap::Subcommand)]
enum Action {
    /// Expose operator-pinned library transfer tools over stdio (read-only by default).
    #[cfg(target_os = "linux")]
    Mcp(McpArgs),
    /// Review versions, unavailable originals, references and the exact prospective SHA-256.
    Preview(Selection),
    /// Create a private, portable file. No network; destination must be new.
    Export {
        #[arg(long)]
        to: PathBuf,
        #[command(flatten)]
        selection: Selection,
    },
    /// Validate a local portable file, its data and the integrity of included originals.
    Verify { file: PathBuf },
    /// Restore a local file into a NEW library and rebuild search. Do not switch.
    Restore {
        file: PathBuf,
        #[arg(long)]
        to: PathBuf,
    },
    /// List immutable workspace snapshots newest first and the last verified backup.
    Snapshots,
    /// Send only a reviewed library to the connected HTTPS workspace.
    Publish {
        /// Pinned server ID shown by 'library snapshots'.
        #[arg(long)]
        server: String,
        /// Full content_sha256 from 'library preview' with the same selection.
        #[arg(long)]
        reviewed: String,
        /// Current newest workspace SHA-256. Omit only for an empty workspace.
        #[arg(long)]
        base: Option<String>,
        #[command(flatten)]
        selection: Selection,
    },
    /// Verify and recover a workspace snapshot into a NEW directory. No implicit switch.
    Recover {
        /// Full snapshot SHA-256 shown in 'library snapshots'.
        snapshot: String,
        #[arg(long)]
        to: PathBuf,
    },
}

#[cfg(target_os = "linux")]
#[derive(clap::Args)]
struct McpArgs {
    /// Serve only explicitly selected remote or portable-file data, not the current library.
    #[arg(long, conflicts_with_all = ["originals", "git_excerpts", "allow_publish", "export_to"])]
    without_local_preview: bool,
    /// Pin the paired owner-workspace server ID. No remote calls without this option.
    #[arg(long)]
    server: Option<String>,
    /// Inspect one regular portable file fixed at launch, not one chosen by a tool call.
    #[arg(long)]
    inspect_file: Option<PathBuf>,
    #[command(flatten)]
    selection: Selection,
    /// Enable only the write operations selected below. Defaults to no write tools.
    #[arg(long)]
    allow_writes: bool,
    /// Publish an exactly reviewed whole-library snapshot; requires current base and server ID.
    #[arg(long, requires_all = ["allow_writes", "server"])]
    allow_publish: bool,
    /// Allow one reviewed export to this previously unused path.
    #[arg(long, requires = "allow_writes")]
    export_to: Option<PathBuf>,
    /// Allow restoration of the inspected file into one new library directory.
    #[arg(long, requires_all = ["allow_writes", "inspect_file"])]
    restore_to: Option<PathBuf>,
    /// Allow recovery of a pinned server snapshot into one new library directory.
    #[arg(long, requires_all = ["allow_writes", "server"])]
    recover_to: Option<PathBuf>,
}

pub(super) fn run(args: Args, library: Option<&Path>) -> Result<()> {
    let device = || Journal::open(&Journal::default_directory()?);
    match args.action {
        #[cfg(target_os = "linux")]
        Action::Mcp(args) => rusty_knowledge::mcp::library_transfer::run(
            rusty_knowledge::mcp::library_transfer::Options {
                library: (!args.without_local_preview)
                    .then(|| project_library(library))
                    .transpose()?,
                server: args.server,
                policy: args.selection.into(),
                inspect_file: args.inspect_file,
                allow_publish: args.allow_publish,
                export_to: args.export_to,
                restore_to: args.restore_to,
                recover_to: args.recover_to,
            },
        ),
        Action::Preview(policy) => print_json(&portable::review(
            &project_library(library)?,
            &policy.into(),
        )?),
        Action::Export { to, selection } => print_json(&portable::export(
            &project_library(library)?,
            &selection.into(),
            &to,
        )?),
        Action::Verify { file } => print_json(&portable::verify(&file)?),
        Action::Restore { file, to } => print_json(&portable::restore(&file, &to)?),
        Action::Snapshots => {
            let journal = device()?;
            print_json(&journal.recovery_overview(&journal.connected_server()?)?)
        }
        Action::Publish {
            server,
            reviewed,
            base,
            selection,
        } => print_json(&device()?.publish_library(
            &server,
            &project_library(library)?,
            &selection.into(),
            &reviewed,
            base.as_deref(),
        )?),
        Action::Recover { snapshot, to } => {
            let journal = device()?;
            print_json(&journal.recover_library(&journal.connected_server()?, &snapshot, &to)?)
        }
    }
}
