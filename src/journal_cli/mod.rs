use std::io::{self, Read};
use std::path::PathBuf;

use anyhow::{Context, Result, ensure};
use clap::Subcommand;
use serde::Deserialize;

use rusty_knowledge::journal::{
    ConnectMode, Evidence, Journal, MAX_STREAM_BYTES, Origin, StreamState, historical,
};
use rusty_knowledge::mcp;

use crate::print_json;

mod claude;
mod codex;
mod remote;
mod run;

#[derive(clap::Args)]
#[command(
    after_help = "Journal state is separate from --library and --model. Assistant capture and remote sync require explicit setup. No service is installed."
)]
pub(super) struct Args {
    /// Private absolute directory; defaults to the user's state directory, never the current directory.
    #[arg(long, global = true)]
    dir: Option<PathBuf>,
    #[command(subcommand)]
    command: Action,
}

#[derive(Subcommand)]
enum Action {
    /// Initialize private state on this device. Does not install a listener.
    Init {
        #[arg(long)]
        workspace: String,
        /// Mask this environment variable's literal value in stored arguments and output. Repeatable.
        #[arg(long)]
        redact_env: Vec<String>,
    },
    /// Approve a project folder for explicit capture. No files are added to it.
    Link {
        project: String,
        #[arg(default_value = ".")]
        directory: PathBuf,
    },
    /// Preview direct, non-hidden child folders as projects. Pass --apply to approve the mapping.
    LinkChildren {
        directory: PathBuf,
        #[arg(long)]
        apply: bool,
    },
    /// Configure opt-in local Codex hooks (never reads stored conversations).
    Codex {
        #[command(subcommand)]
        action: codex::Action,
    },
    #[command(hide = true)]
    CodexHook,
    /// Configure opt-in local Claude Code hooks (never reads stored conversations).
    Claude {
        #[command(subcommand)]
        action: claude::Action,
    },
    #[command(hide = true)]
    ClaudeHook,
    /// Server: authorize one device and print its forced-command key restriction.
    Grant {
        device: String,
        #[arg(long)]
        read_only: bool,
    },
    /// Server: revoke access, including for running sessions on their next operation.
    Revoke { device: String },
    /// Server: list current device grants.
    Devices,
    /// Server: receive one authenticated device over SSH forced-command stdio.
    Serve {
        #[arg(long)]
        device: String,
    },
    /// Pin an SSH host alias. Existing local history stays local by default.
    Connect {
        host: String,
        #[arg(long, conflicts_with = "receive_only")]
        include_existing: bool,
        /// Keep local captures private even with a writable server grant.
        #[arg(long)]
        receive_only: bool,
        /// Explicitly turn publishing back on after a receive-only connection.
        #[arg(long, conflicts_with = "receive_only")]
        allow_uploads: bool,
    },
    /// Stop publishing. Keep queued work and receipts for the same server.
    Disconnect,
    /// Preview local history deletion. No server, library or backup is deleted.
    DeleteLocal {
        /// Apply only after pausing, disconnecting, and resolving all pending work.
        #[arg(long, requires = "confirm")]
        apply: bool,
        /// Confirmation hash returned by the latest eligible preview.
        #[arg(long, requires = "apply")]
        confirm: Option<String>,
    },
    /// Send queued events and recover confirmed history. --watch retries until interrupted.
    Sync {
        #[arg(long)]
        watch: bool,
        #[arg(long,default_value_t=5,value_parser=clap::value_parser!(u64).range(1..=3600))]
        interval: u64,
    },
    /// Block capture in a subfolder of an approved project.
    Exclude { directory: PathBuf },
    /// Remove a folder approval or exclusion, retaining its history.
    Unlink {
        #[arg(default_value = ".")]
        directory: PathBuf,
    },
    /// Refuse new captures and imports until resumed.
    Pause,
    /// Re-enable explicit capture in approved folders.
    Resume,
    /// Show device identity, capture settings, pending work and last remote confirmation.
    Status,
    /// Execute a command once, forward its streams, and record its result. Example: run -- cargo test
    Run {
        #[arg(long, default_value = "shell")]
        session: String,
        #[arg(long)]
        actor: Option<String>,
        /// Program followed by its arguments. No implicit shell.
        #[arg(last = true, required = true, num_args = 1..)]
        argv: Vec<String>,
    },
    /// Ingest one JSON command result from stdin in an approved folder. Never executes it.
    Record,
    /// List recent occurrences, optionally matching literal text in arguments or output.
    List {
        #[arg(long)]
        project: Option<String>,
        #[arg(long)]
        query: Option<String>,
        #[arg(long)]
        before: Option<i64>,
        /// Earliest source or observation timestamp to include (Unix milliseconds).
        #[arg(long)]
        since_ms: Option<i64>,
        /// Exclusive end of the time range (Unix milliseconds).
        #[arg(long)]
        until_ms: Option<i64>,
        #[arg(long, default_value_t = 20)]
        limit: usize,
    },
    /// Read one event including its retained evidence.
    Show { event_id: String },
    /// Write a checksummed JSON Lines history to stdout, without device settings.
    Export {
        #[arg(long)]
        project: Option<String>,
    },
    /// Restore a trusted journal export from stdin, atomically and without duplicates.
    Import,
    /// Review one selected local assistant transcript. No settings or source files are changed.
    ImportTranscript {
        #[arg(value_enum)]
        provider: historical::Provider,
        file: PathBuf,
        /// Directly approved absolute folder recorded in this transcript.
        #[arg(long)]
        folder: PathBuf,
        /// Import after reviewing the file and effect. Omit for read-only preview.
        #[arg(long, requires = "confirm")]
        apply: bool,
        /// The confirmation from the latest matching preview.
        #[arg(long, requires = "apply")]
        confirm: Option<String>,
        /// Queue for the current writable workspace. Default is local only.
        #[arg(long)]
        publish: bool,
    },
    /// Serve one project's history read-only via MCP stdio.
    Mcp {
        #[arg(long)]
        project: String,
    },
}

/// The caller supplies the original occurrence ID, not a hash of the result.
/// Source clocks and order are optional; unknown evidence is not an empty stream.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ResultInput {
    session_id: String,
    source_id: String,
    actor: Option<String>,
    occurred_at_ms: Option<i64>,
    source_sequence: Option<i64>,
    argv: Vec<String>,
    exit_code: i32,
    stdout: Option<String>,
    stderr: Option<String>,
    #[serde(default)]
    stdout_truncated: bool,
    #[serde(default)]
    stderr_truncated: bool,
}

fn read_result() -> Result<ResultInput> {
    let max = 12 * MAX_STREAM_BYTES + 64 * 1024;
    let mut buffer = Vec::new();
    io::stdin()
        .lock()
        .take(max as u64 + 1)
        .read_to_end(&mut buffer)?;
    ensure!(buffer.len() <= max, "record input is too large");
    serde_json::from_slice(&buffer)
        .ok()
        .context("expected one JSON command result with session_id, source_id, argv and exit_code")
}

fn provided(text: Option<String>, truncated: bool) -> (String, StreamState) {
    match text {
        Some(text) if truncated => (text, StreamState::Truncated),
        Some(text) => (text, StreamState::Complete),
        None => (String::new(), StreamState::Unavailable),
    }
}

fn captured(stream: run::Stream) -> (String, StreamState) {
    let state = if stream.non_utf8 {
        StreamState::OmittedNonUtf8
    } else if stream.truncated || stream.bytes > MAX_STREAM_BYTES as u64 {
        StreamState::TailOnly
    } else {
        StreamState::Complete
    };
    (stream.text, state)
}

pub(super) fn run(args: Args) -> Result<i32> {
    let dir = match args.dir {
        Some(path) => path,
        None => Journal::default_directory()?,
    };
    match args.command {
        Action::Init {
            workspace,
            redact_env,
        } => {
            print_json(&Journal::init(&dir, &workspace, redact_env)?.status()?)?;
        }
        Action::Status => print_json(&Journal::open_read_only(&dir)?.status()?)?,
        Action::Codex { action } => codex::configure(&dir, action)?,
        Action::CodexHook => codex::hook(&dir),
        Action::Claude { action } => claude::configure(&dir, action)?,
        Action::ClaudeHook => rusty_knowledge::journal::integration::claude::hook(&dir),
        Action::LinkChildren { directory, apply } => {
            print_json(&Journal::open(&dir)?.link_children(&directory, apply)?)?;
        }
        Action::Grant { device, read_only } => remote::grant(&dir, &device, read_only)?,
        Action::Devices => print_json(&Journal::open_read_only(&dir)?.devices()?)?,
        Action::Revoke { device } => Journal::open(&dir)?.revoke(&device)?,
        Action::Serve { device } => {
            Journal::open(&dir)?.serve_stdio(&device, io::stdin().lock(), io::stdout().lock())?
        }
        Action::Connect {
            host,
            include_existing,
            receive_only,
            allow_uploads,
        } => {
            let mode = if receive_only {
                ConnectMode::ReceiveOnly
            } else if allow_uploads {
                ConnectMode::AllowUploads
            } else {
                ConnectMode::Default
            };
            let mut journal = Journal::open(&dir)?;
            journal.connect_remote(&host, include_existing, mode)?;
            print_json(&journal.status()?)?;
        }
        Action::Disconnect => Journal::open(&dir)?.disconnect()?,
        Action::DeleteLocal { apply, confirm } => {
            let mut journal = if apply {
                Journal::open(&dir)?
            } else {
                Journal::open_read_only(&dir)?
            };
            print_json(&journal.delete_local(confirm.as_deref())?)?;
        }
        Action::Sync { watch, interval } => remote::sync(&dir, watch, interval)?,
        Action::Mcp { project } => mcp::journal::run(&dir, &project)?,
        Action::List {
            project,
            query,
            before,
            limit,
            since_ms,
            until_ms,
        } => {
            print_json(&Journal::open_read_only(&dir)?.list_during(
                project.as_deref(),
                query.as_deref(),
                before,
                limit,
                since_ms,
                until_ms,
            )?)?;
        }
        Action::Show { event_id } => {
            print_json(&Journal::open_read_only(&dir)?.get(None, &event_id)?)?
        }
        Action::Export { project } => {
            Journal::open_read_only(&dir)?.export(project.as_deref(), io::stdout().lock())?;
        }
        Action::Import => print_json(&Journal::open(&dir)?.import(io::stdin().lock())?)?,
        Action::ImportTranscript {
            provider,
            file,
            folder,
            apply,
            confirm,
            publish,
        } => {
            if apply {
                let confirm = confirm
                    .as_deref()
                    .context("Review the transcript before importing")?;
                print_json(
                    &Journal::open(&dir)?
                        .import_transcript(provider, &file, &folder, confirm, publish)?,
                )?;
            } else {
                print_json(
                    &Journal::open_read_only(&dir)?
                        .review_transcript(provider, &file, &folder, publish)?,
                )?;
            }
        }
        Action::Record => {
            let mut journal = Journal::open(&dir)?;
            let input = read_result()?;
            let origin = Origin::Record {
                source_id: input.source_id,
                occurred_at_ms: input.occurred_at_ms,
                source_sequence: input.source_sequence,
            };
            let capture = journal.prepare(
                &std::env::current_dir()?,
                origin,
                input.session_id,
                input.actor,
                &input.argv,
            )?;
            let (stdout, stdout_state) = provided(input.stdout, input.stdout_truncated);
            let (stderr, stderr_state) = provided(input.stderr, input.stderr_truncated);
            let receipt = journal.finish(
                capture,
                Evidence {
                    stdout,
                    stderr,
                    stdout_state,
                    stderr_state,
                    exit_code: Some(input.exit_code),
                    ..Default::default()
                },
            )?;
            journal.resume_after_capture();
            print_json(&receipt)?;
        }
        Action::Run {
            session,
            actor,
            argv,
        } => {
            let mut journal = Journal::open(&dir)?;
            let capture = journal.prepare(
                &std::env::current_dir()?,
                Origin::Run,
                session,
                actor,
                &argv,
            )?;
            let result = run::execute(&argv, capture.stream_window())?;
            let code = result.exit_code.unwrap_or_else(|| {
                if let Some(signal) = result.signal {
                    128 + signal
                } else if result.spawn_error.as_deref() == Some("not_found") {
                    127
                } else {
                    126
                }
            });
            let stdout_bytes = Some(result.stdout.bytes);
            let stderr_bytes = Some(result.stderr.bytes);
            let (stdout, stdout_state) = captured(result.stdout);
            let (stderr, stderr_state) = captured(result.stderr);
            let incomplete =
                stdout_state != StreamState::Complete || stderr_state != StreamState::Complete;
            let receipt = journal
                .finish(
                    capture,
                    Evidence {
                        stdout,
                        stderr,
                        stdout_bytes,
                        stderr_bytes,
                        stdout_state,
                        stderr_state,
                        exit_code: result.exit_code,
                        signal: result.signal,
                        spawn_error: result.spawn_error.clone(),
                        ..Default::default()
                    },
                )
                .with_context(|| {
                    format!("command finished (status {code}) but could not be recorded")
                })?;
            journal.resume_after_capture();
            if let Some(kind) = result.spawn_error {
                eprintln!(
                    "journal: command could not start ({kind}); event {}",
                    receipt.event_id
                );
            } else if incomplete {
                eprintln!(
                    "journal: only the last 4 MiB of long streams are kept; non-UTF-8 streams are omitted; event {}",
                    receipt.event_id
                );
            }
            return Ok(code);
        }
        action @ (Action::Link { .. }
        | Action::Unlink { .. }
        | Action::Exclude { .. }
        | Action::Pause
        | Action::Resume) => {
            let mut journal = Journal::open(&dir)?;
            match action {
                Action::Link { project, directory } => journal.link(&directory, Some(&project))?,
                Action::Exclude { directory } => journal.link(&directory, None)?,
                Action::Unlink { directory } => journal.unlink(&directory)?,
                Action::Pause => journal.pause(true)?,
                Action::Resume => journal.pause(false)?,
                _ => unreachable!("only capture settings reach this branch"),
            }
            print_json(&journal.status()?)?;
        }
    }
    Ok(0)
}
