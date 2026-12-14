use std::path::PathBuf;

use anyhow::Result;
use rusty_knowledge::{
    journal::{Journal, historical::Provider},
    mcp::transcript,
};

#[derive(clap::Args)]
pub(super) struct Args {
    /// One explicitly selected regular JSONL transcript, not a directory or symlink.
    #[arg(long)]
    file: PathBuf,
    /// Its directly approved absolute working folder.
    #[arg(long)]
    folder: PathBuf,
    #[arg(long, value_enum)]
    assistant: Provider,
    /// Exact approved project ID.
    #[arg(long)]
    project: String,
    /// For a supported Codex fork, pin its previously imported parent session ID.
    #[arg(long)]
    parent: Option<String>,
    /// Enable import of this source after an explicit review.
    #[arg(long)]
    allow_writes: bool,
    /// Also queue imports to the pinned workspace. Without this, import only locally.
    #[arg(long, requires_all = ["allow_writes", "server"])]
    publish: bool,
    /// Device ID of the paired writable HTTPS server, as shown by status.
    #[arg(long, requires = "publish")]
    server: Option<String>,
}

pub(super) fn run(args: Args) -> Result<()> {
    transcript::run(
        &Journal::default_directory()?,
        transcript::Options {
            file: args.file,
            folder: args.folder,
            provider: args.assistant,
            project: args.project,
            parent: args.parent,
            allow_writes: args.allow_writes,
            publish_to: args.server,
        },
    )
}
