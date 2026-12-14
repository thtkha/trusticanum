use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use clap::Subcommand;
use rusty_knowledge::{
    journal::Journal,
    mcp,
    recall::{self, Category, Request, TimelineSource},
    search::SearchMode,
    workspace::Workspace,
};

use crate::{print_json, setup_cli};

pub(super) mod resume;
pub(super) mod review;

#[derive(clap::Args)]
pub(super) struct Args {
    #[command(subcommand)]
    action: Action,
}

#[derive(clap::Args)]
struct Scope {
    /// Limit evidence to this project ID. Inside a linked folder the project is inferred.
    #[arg(long, conflicts_with = "all")]
    project: Option<String>,
    /// Deliberately include every project in this workspace.
    #[arg(long)]
    all: bool,
    /// Read directly from the paired HTTPS workspace, not local copies.
    #[arg(long)]
    remote: bool,
}

#[derive(clap::Args)]
pub(super) struct FindArgs {
    /// A symptom, issue, command, or question. Returns evidence, not generated claims.
    query: String,
    #[command(flatten)]
    scope: Scope,
    #[arg(long, value_enum, default_value_t=SearchMode::Hybrid)]
    mode: SearchMode,
    #[arg(long, value_enum)]
    category: Option<Category>,
    #[arg(long, default_value_t=10, value_parser=clap::value_parser!(u32).range(1..=20))]
    limit: u32,
}

#[derive(clap::Args)]
pub(super) struct TimelineArgs {
    #[command(flatten)]
    scope: Scope,
    /// Start date (inclusive), YYYY-MM-DD at midnight UTC.
    #[arg(long, value_parser = utc_date, conflicts_with = "since_ms")]
    since: Option<i64>,
    /// End date (exclusive), YYYY-MM-DD at midnight UTC.
    #[arg(long, value_parser = utc_date, conflicts_with = "until_ms")]
    until: Option<i64>,
    /// Start in Unix milliseconds (inclusive).
    #[arg(long)]
    since_ms: Option<i64>,
    /// End in Unix milliseconds (exclusive).
    #[arg(long)]
    until_ms: Option<i64>,
    /// Filter by source. Codex and Claude include their imported transcripts.
    #[arg(long, value_enum)]
    source: Option<TimelineSource>,
    /// Restrict to activity on this device ID.
    #[arg(long)]
    device_id: Option<String>,
    /// Restrict to activity in this session ID.
    #[arg(long)]
    session_id: Option<String>,
    /// Match literal text without semantic ranking or merging repeated entries.
    #[arg(long)]
    query: Option<String>,
    /// Continue with next_cursor from a previous page using the same scope, filters and order.
    #[arg(long)]
    cursor: Option<String>,
    #[arg(long, default_value_t = 20, value_parser = clap::value_parser!(u32).range(1..=50))]
    limit: u32,
    /// Show oldest entries first (default: newest first).
    #[arg(long)]
    oldest_first: bool,
}

fn utc_date(input: &str) -> Result<i64> {
    // SQLite is already bundled. Check canonical Gregorian form so that
    // invalid inputs (such as February 30) cannot silently advance a day.
    let bytes = input.as_bytes();
    ensure!(
        bytes.len() == 10
            && bytes.iter().enumerate().all(|(i, b)| {
                if matches!(i, 4 | 7) {
                    *b == b'-'
                } else {
                    b.is_ascii_digit()
                }
            }),
        "Expected a UTC date in YYYY-MM-DD format"
    );
    rusqlite::Connection::open_in_memory()?
        .query_row(
            "SELECT CASE WHEN date(?1,'+0 days')=?1 THEN unixepoch(?1)*1000 END",
            [input],
            |r| r.get::<_, Option<i64>>(0),
        )?
        .filter(|ms| *ms >= 0)
        .context("Expected a valid UTC date on or after 1970-01-01")
}

#[derive(Subcommand)]
enum Action {
    /// Browse a project's evidence even without a search term or a local checkout.
    Browse {
        #[arg(long)]
        project: String,
        #[arg(long)]
        remote: bool,
        #[arg(long, value_enum)]
        category: Option<Category>,
        #[arg(long, default_value_t = 0)]
        offset: usize,
    },
    /// List projects, evidence counts and observed date ranges, without a checkout.
    Projects {
        #[arg(long)]
        remote: bool,
        #[arg(long)]
        project: Option<String>,
        #[arg(long, default_value_t = 0)]
        offset: usize,
    },
    /// Reopen explicit citations from a single decision or iteration version.
    Check {
        /// Exact record: key, not a moving record ID.
        key: String,
        /// Select a project; infer it only inside a uniquely linked folder.
        #[arg(long)]
        project: Option<String>,
        /// Check the paired workspace, including any original-file receipts.
        #[arg(long)]
        remote: bool,
    },
    /// Read a retained citation, including original-file proof from a paired workspace.
    Read {
        key: String,
        #[command(flatten)]
        scope: Scope,
        /// Character offset returned in next_offset.
        #[arg(long, default_value_t = 0)]
        offset: usize,
    },
    /// Locate a document's retained original versions in a paired HTTPS workspace.
    ///
    /// Check availability for the result, not status (latest publication only).
    /// For check_earlier specify --version, for continue_search add --cursor.
    /// Open proof.key with recall read --remote --project ID to recheck the bytes.
    Originals {
        /// Exact document ID from a project-scoped evidence result, not a local path.
        document_id: String,
        /// Select one project; infer it only inside a uniquely linked folder.
        #[arg(long)]
        project: Option<String>,
        /// Read only from the paired HTTPS workspace.
        #[arg(long, required = true)]
        remote: bool,
        /// Look for this exact version across retained snapshots.
        #[arg(long = "version", value_name = "VERSION_ID")]
        version_id: Option<String>,
        /// Continue with next_offset and the first page's --head.
        #[arg(long, default_value_t = 0)]
        offset: usize,
        /// Require this exact publication (head_sha256 from the first page).
        #[arg(long = "head", value_name = "SHA256")]
        head_sha256: Option<String>,
        /// Continue searching older snapshots with next_cursor and the same version.
        #[arg(long)]
        cursor: Option<String>,
    },
    /// Keep a project's confirmed activity locally for offline reading. No library restore.
    Cache { project: String },
    /// Give an agent permission to keep one project's activity on this device.
    #[cfg(target_os = "linux")]
    CacheMcp {
        /// Exact currently paired HTTPS server ID.
        #[arg(long)]
        server: String,
        /// Exact project ID; no inference or workspace-wide fallback.
        #[arg(long)]
        project: String,
        /// Acknowledge local plaintext persistence. Previously cached copies cannot be recalled remotely.
        #[arg(long, required = true)]
        allow_writes: bool,
    },
    /// Serve read-only evidence tools over stdio. Project-scoped unless explicitly expanded.
    Mcp {
        #[command(flatten)]
        scope: Scope,
        /// Let the agent request other projects; keep the starting project as its default.
        #[arg(long, conflicts_with = "all")]
        allow_workspace: bool,
        /// Allow a local author to check handoff readiness against this paired HTTPS workspace.
        #[arg(long, conflicts_with = "remote")]
        allow_handoff: bool,
    },
}

struct Reader {
    journal: Option<Journal>,
    library: Option<PathBuf>,
    remote: bool,
}

impl Reader {
    fn open(selected: Option<&Path>, remote: bool) -> Result<Self> {
        let journal = if remote || setup_cli::existing_device()? {
            Some(Journal::open_read_only(&Journal::default_directory()?)?)
        } else {
            None
        };
        let library = if remote {
            None
        } else {
            let path = setup_cli::project_library(selected)?;
            if path.join("library.sqlite").try_exists()? {
                Some(path.canonicalize()?)
            } else {
                // A browse-only device may have an explicit future restore
                // destination but already hold verified, cached activity.
                ensure!(
                    selected.is_none() || journal.is_some(),
                    "No library at the selected path"
                );
                None
            }
        };
        Ok(Self {
            journal,
            library,
            remote,
        })
    }

    fn project(&self, scope: Scope) -> Result<Option<String>> {
        if scope.all || scope.project.is_some() {
            return Ok(scope.project);
        }
        self.infer_project(true).map(Some)
    }

    fn infer_project(&self, allow_all: bool) -> Result<String> {
        let cwd = std::env::current_dir()?.canonicalize()?;
        let all_hint = if allow_all { " or --all" } else { "" };
        let mut ids = BTreeSet::new();
        if let Some(journal) = &self.journal {
            for rule in journal.status()?.routes {
                if cwd.starts_with(&rule.path) {
                    ids.insert(rule.project_id.with_context(|| {
                        format!(
                            "This folder is excluded. Select --project ID{all_hint} explicitly."
                        )
                    })?);
                }
            }
        }
        // Open a local document library only for local requests. A remote
        // request never submits a filesystem path, or consults a checkout.
        if let Some(root) = &self.library {
            for p in Workspace::open(root)?.list_projects()? {
                if p.archived_at_ms.is_none()
                    && p.working_folders.iter().any(|path| cwd.starts_with(path))
                {
                    ids.insert(p.id);
                }
            }
        }
        ensure!(
            ids.len() == 1,
            "No unique current project. Use --project ID{all_hint}; see 'trusticanum recall projects{}'.",
            if self.remote { " --remote" } else { "" }
        );
        ids.pop_first().context("No current project")
    }

    fn run(&self, request: Request) -> Result<()> {
        print_json(&self.execute(&request)?)
    }

    fn execute(&self, request: &Request) -> Result<recall::Response> {
        if self.remote {
            self.journal
                .as_ref()
                .context("Connect to a workspace first")?
                .remote_recall(request)
        } else {
            recall::execute_local(
                self.journal.as_ref(),
                self.library.as_deref(),
                request,
                true,
            )
        }
    }
}

pub(super) fn handoff_target(
    selected: Option<&Path>,
    project: Option<String>,
) -> Result<(Journal, PathBuf, String)> {
    let reader = Reader::open(selected, false)?;
    let project = match project {
        Some(id) => id,
        None => reader.infer_project(false)?,
    };
    Ok((
        reader
            .journal
            .context("Connect to your HTTPS workspace first")?,
        reader
            .library
            .context("Open the local author's library first")?,
        project,
    ))
}

pub(super) fn find(args: FindArgs, selected: Option<&Path>) -> Result<()> {
    let reader = Reader::open(selected, args.scope.remote)?;
    reader.run(Request::Find {
        project: reader.project(args.scope)?,
        query: args.query,
        mode: args.mode,
        limit: args.limit as usize,
        category: args.category,
    })
}

pub(super) fn timeline(args: TimelineArgs, selected: Option<&Path>) -> Result<()> {
    let reader = Reader::open(selected, args.scope.remote)?;
    reader.run(Request::Timeline {
        project: reader.project(args.scope)?,
        since_ms: args.since.or(args.since_ms),
        until_ms: args.until.or(args.until_ms),
        source: args.source,
        device_id: args.device_id,
        session_id: args.session_id,
        query: args.query,
        cursor: args.cursor,
        limit: args.limit as usize,
        oldest_first: args.oldest_first,
    })
}

pub(super) fn run(args: Args, selected: Option<&Path>) -> Result<()> {
    match args.action {
        Action::Check {
            key,
            project,
            remote,
        } => {
            let reader = Reader::open(selected, remote)?;
            let project = match project {
                Some(id) => id,
                None => reader.infer_project(false)?,
            };
            reader.run(Request::CheckCitations { project, key })
        }
        Action::Browse {
            project,
            remote,
            category,
            offset,
        } => Reader::open(selected, remote)?.run(Request::Browse {
            project,
            category,
            offset,
        }),
        Action::Projects {
            remote,
            project,
            offset,
        } => Reader::open(selected, remote)?.run(Request::Projects { project, offset }),
        Action::Cache { project } => print_json(
            &Journal::open(&Journal::default_directory()?)?.cache_remote_project(&project)?,
        ),
        #[cfg(target_os = "linux")]
        Action::CacheMcp {
            server,
            project,
            allow_writes,
        } => {
            ensure!(allow_writes, "Offline activity requires --allow-writes");
            mcp::library_transfer::run_cache(server, project)
        }
        Action::Read { key, scope, offset } => {
            let original = key.starts_with("original:");
            if original {
                ensure!(
                    scope.remote && !scope.all,
                    "Original-file proof needs --remote and one project"
                );
            }
            let reader = Reader::open(selected, scope.remote)?;
            let project = if original && scope.project.is_none() {
                Some(reader.infer_project(false)?)
            } else {
                reader.project(scope)?
            };
            reader.run(Request::Read {
                project,
                key,
                offset,
            })
        }
        Action::Originals {
            document_id,
            project,
            remote,
            version_id,
            head_sha256,
            offset,
            cursor,
        } => {
            ensure!(remote, "Original-file proofs require --remote");
            let reader = Reader::open(selected, remote)?;
            let project = match project {
                Some(id) => id,
                None => reader.infer_project(false)?,
            };
            reader.run(Request::Originals {
                project,
                document_id,
                version_id,
                head_sha256,
                offset,
                cursor,
            })
        }
        Action::Mcp {
            scope,
            allow_workspace,
            allow_handoff,
        } => {
            let reader = Reader::open(selected, scope.remote)?;
            let workspace = allow_workspace || scope.all;
            let project = reader.project(scope)?;
            mcp::recall::run(
                reader.journal,
                reader.library,
                reader.remote,
                project,
                workspace,
                allow_handoff,
            )
        }
    }
}
