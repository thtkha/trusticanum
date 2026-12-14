//! User-facing setup. Advanced journal commands still accept explicit state IDs
//! and stay independent from any desktop or library.
use std::io::{self, IsTerminal, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use clap::{Args, Subcommand};
use serde_json::json;

use rusty_knowledge::journal::{ConnectMode, Journal, activity::ActivityStatus, integration};
use rusty_knowledge::workspace::Workspace;
use rusty_knowledge::{library::LibraryStatus, search::SearchStatus};

use crate::print_json;

pub(super) mod pairing;
mod projects;

#[derive(Subcommand)]
pub(super) enum Setup {
    /// List projects, link working folders, archive, restore, or review recording.
    #[command(visible_alias = "projects")]
    Activity {
        #[command(subcommand)]
        change: Option<projects::Change>,
    },
    /// Review and approve a project for activity capture. Does not change the working tree.
    Add {
        folder: PathBuf,
        /// Review direct child folders, excluding hidden entries and symlinks.
        #[arg(long)]
        discover: bool,
        /// Approve the listed folders without an interactive prompt.
        #[arg(long)]
        apply: bool,
    },
    /// Connect an HTTPS workspace URL or a preauthorized SSH alias.
    Connect {
        host: String,
        /// Do not publish this device's activity.
        #[arg(long)]
        receive_only: bool,
        /// Only sync on request after the first recovery.
        #[arg(long)]
        manual: bool,
        /// Browse an HTTPS workspace without publishing or syncing its history.
        #[arg(long)]
        browse_only: bool,
        /// Read the single-use HTTPS pairing code from stdin, never a command-line argument.
        #[arg(long, requires = "workspace")]
        code_stdin: bool,
        /// Require an exact workspace name when pairing non-interactively.
        #[arg(long, requires = "code_stdin")]
        workspace: Option<String>,
        /// Pair again after the workspace owner has revoked this device.
        #[arg(long)]
        pair: bool,
        /// Private CA bundle (PEM) to trust for this endpoint on first pairing.
        #[arg(long)]
        ca: Option<PathBuf>,
    },
    /// Stop automatic delivery, keeping the local history and pending work.
    Disconnect,
    /// Sync now, or enable/stop automatic transfers to an already paired workspace.
    Sync {
        #[arg(long, conflicts_with = "off")]
        on: bool,
        #[arg(long)]
        off: bool,
    },
    /// Configure an integration on this device. Does not read historical chats.
    Integrate {
        #[command(subcommand)]
        source: Source,
    },
}

#[derive(Subcommand)]
pub(super) enum Source {
    /// Review, install, check or remove the managed local Codex hooks.
    Codex(Integration),
    /// Review, install, check or remove the managed local Claude Code hooks.
    Claude(Integration),
}

#[derive(Args)]
#[group(multiple = false)]
pub(super) struct Integration {
    /// Install and consent to capturing plaintext in approved folders without a prompt.
    #[arg(long)]
    apply: bool,
    /// Inspect the hook configuration and last recorded local event.
    #[arg(long)]
    check: bool,
    /// Stop this integration and remove just this device's managed hooks.
    #[arg(long)]
    remove: bool,
}

fn journal() -> Result<Journal> {
    Journal::open_or_setup(&Journal::default_directory()?)
}

pub(super) fn confirmed(apply: bool, message: &str) -> Result<bool> {
    if apply {
        return Ok(true);
    }
    if !io::stdin().is_terminal() || !io::stderr().is_terminal() {
        return Ok(false);
    }
    eprint!("{message} [y/N] ");
    io::stderr().flush()?;
    let mut line = String::new();
    io::stdin().read_line(&mut line)?;
    Ok(matches!(
        line.trim().to_ascii_lowercase().as_str(),
        "y" | "yes"
    ))
}

// Existing explicitly selected and legacy libraries keep working. Never
// implicitly create .knowledge in the project being approved.
pub(super) fn project_library(explicit: Option<&Path>) -> Result<PathBuf> {
    if let Some(path) = explicit {
        return std::path::absolute(path).map_err(Into::into);
    }
    if Path::new(".knowledge/library.sqlite").try_exists()? {
        return Ok(std::path::absolute(".knowledge")?);
    }
    desktop_library()
}

pub(super) fn desktop_library() -> Result<PathBuf> {
    fn base(variable: &str, fallback: &str) -> Result<PathBuf> {
        let home = std::env::var_os(variable)
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .or_else(|| std::env::var_os("HOME").map(|p| PathBuf::from(p).join(fallback)))
            .context("Set HOME, XDG directories or --library to store projects")?;
        ensure!(home.is_absolute(), "Expected an absolute home directory");
        Ok(home.join("org.rustyknowledge.workspace"))
    }
    let pref = base("XDG_CONFIG_HOME", ".config")?.join("library.json");
    if pref.try_exists()? {
        let selected: PathBuf = serde_json::from_slice(&std::fs::read(pref)?)?;
        ensure!(
            selected.is_absolute(),
            "Invalid library location. Specify --library explicitly."
        );
        return Ok(selected);
    }
    Ok(base("XDG_DATA_HOME", ".local/share")?.join("library"))
}

fn folders(folder: &Path, discover: bool) -> Result<Vec<PathBuf>> {
    let root = folder.canonicalize().context("Open the folder to review")?;
    ensure!(
        root.is_dir() && root.parent().is_some(),
        "Choose a project folder, not the filesystem root"
    );
    if !discover {
        return Ok(vec![root]);
    }
    let mut folders = Vec::new();
    for entry in std::fs::read_dir(root)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() && !entry.file_name().to_string_lossy().starts_with('.') {
            folders.push(entry.path());
        }
    }
    folders.sort();
    Ok(folders)
}

fn add(folder: &Path, discover: bool, apply: bool, library: Option<&Path>) -> Result<()> {
    let folders = folders(folder, discover)?;
    let root = project_library(library)?;
    let dir = Journal::default_directory()?;
    for path in &folders {
        ensure!(
            !root.starts_with(path)
                && !path.starts_with(&root)
                && !dir.starts_with(path)
                && !path.starts_with(&dir),
            "Keep Trusticanum storage separate from project folders: {}",
            path.display()
        );
        if !apply {
            eprintln!("  {path:?}");
        }
    }
    if folders.is_empty()
        || !confirmed(
            apply,
            "Add these projects and allow activity capture in these folders and their subfolders? Enabled integrations may store plaintext. Publishing devices will sync new events.",
        )?
    {
        if io::stdout().is_terminal() {
            println!("No new folders approved.");
            return Ok(());
        }
        return print_json(&json!({"applied":false, "folders":folders, "library":root,
            "next":"No permission was granted. To approve the current selection, repeat with --apply."}));
    }
    let mut journal = Journal::open_or_setup(&dir)?;
    let workspace = if root.join("library.sqlite").try_exists()? {
        Workspace::open_or_upgrade(&root)?
    } else {
        Workspace::init(&root)?
    };
    let approvals = workspace.approve_project_folders(&mut journal, &folders)?;
    if io::stdout().is_terminal() {
        println!(
            "Approved {} folder(s). The original files have not changed.",
            approvals.len()
        );
        return show_status(false, true, Some(workspace.root()), None);
    }
    print_json(
        &json!({"applied":true, "projects":approvals, "library":workspace.root(),
        "next": guidance(&journal.activity_status(true)?)}),
    )
}

fn guidance(activity: &ActivityStatus) -> &'static str {
    let s = &activity.journal;
    if s.sync.browse_only && s.sync.delivery == "connected" {
        "Browse the remote workspace or save a project's activity for offline reading. Full sync is off."
    } else if s.paused {
        "Capture is paused. Use 'trusticanum journal resume' to resume."
    } else if s.events > 0 && !s.routes.iter().any(|r| r.project_id.is_some()) {
        "Use 'trusticanum journal list' to read history. No project folder is needed for recovery."
    } else if !s.routes.iter().any(|r| r.project_id.is_some()) {
        "No folders approved. Use 'trusticanum add FOLDER' to review a project."
    } else if !(s.codex_enabled && activity.integration.installed
        || activity.claude_enabled && activity.claude.installed)
    {
        "Use 'trusticanum integrate codex' or 'trusticanum integrate claude' to review assistant setup. 'trusticanum journal run -- COMMAND' works without an assistant."
    } else if !(s.codex_enabled && activity.integration.last_event_ms.is_some()
        || activity.claude_enabled && activity.claude.last_event_ms.is_some())
    {
        "Restart the configured assistant, review the Trusticanum entries in /hooks, and start a fresh session in an approved folder."
    } else {
        "Local assistant activity was observed. Use 'trusticanum journal list' to inspect recent activity."
    }
}

fn status() -> Result<ActivityStatus> {
    let dir = Journal::default_directory()?;
    let journal = Journal::inspect_or_setup(&dir)?;
    journal.activity_status(true)
}

pub(super) fn show_status(
    as_json: bool,
    include_device: bool,
    root: Option<&Path>,
    documents: Option<(LibraryStatus, SearchStatus)>,
) -> Result<()> {
    let device = include_device.then(status).transpose()?;
    if as_json || !io::stdout().is_terminal() {
        let mut report = json!({});
        if let Some(activity) = device {
            report["next"] = json!(guidance(&activity));
            report["activity"] = json!(activity);
        }
        if let Some(path) = root {
            report["library_path"] = json!(path);
        }
        if let Some((library, search)) = documents {
            report["library"] = json!(library);
            report["search"] = json!(search);
        }
        return print_json(&report);
    }
    if let Some((library, search)) = documents {
        let semantic = if search.semantic_ready {
            "ready"
        } else {
            "not ready"
        };
        println!(
            "Documents  {} · semantic search {semantic}",
            library.documents
        );
    }
    if let Some(activity) = device {
        let s = &activity.journal;
        let folders = s.routes.iter().filter(|r| r.project_id.is_some()).count();
        let capture = if s.paused {
            "paused"
        } else if folders == 0 {
            "off"
        } else {
            "allowed"
        };
        let assistant_state = |i: &integration::IntegrationStatus, enabled| match (i, enabled) {
            (i, _) if !i.installed => "not set up",
            (_, false) => "disabled",
            (_, true) if s.paused => "paused",
            (_, true) if folders == 0 => "no approved folders",
            (i, true) if i.last_event_ms.is_some() => "activity observed on this device",
            _ => "waiting for first activity",
        };
        let sync = &s.sync;
        println!(
            "Activity   {} events · capture {capture} · {folders} approved folders",
            s.events
        );
        for (name, integration, enabled) in [
            ("Codex", &activity.integration, s.codex_enabled),
            ("Claude", &activity.claude, activity.claude_enabled),
        ] {
            println!("{name:10} {}", assistant_state(integration, enabled));
            if let Some(problem) = integration.problem {
                println!("           {problem}");
            }
        }
        if s.capture_gaps > 0 {
            println!(
                "           {} capture gaps; check permissions and redaction settings",
                s.capture_gaps
            );
        }
        if let Some(host) = &sync.remote_host {
            let mode = if sync.delivery != "connected" {
                "disconnected"
            } else if sync.browse_only {
                "browse only"
            } else if sync.receive_only {
                "receive only"
            } else {
                "send and receive"
            };
            let worker = match (activity.auto_sync, activity.sync_running, sync.browse_only) {
                (_, true, true) | (false, true, false) => "stopping",
                (_, false, true) => "off (browse only)",
                (true, true, false) => "automatic",
                (true, false, false) => "inactive; run 'trusticanum sync --on' to restart",
                (false, false, false) => "manual",
            };
            println!("Workspace  {} via {host} · {mode}", s.workspace_id);
            println!(
                "Sync       {worker} · {} pending · {} confirmed",
                sync.pending, sync.confirmed
            );
            if let Some(error) = &sync.last_error {
                println!("           {error}");
            }
            if let Some(p) = &sync.protection {
                if let Some(point) = &p.backup {
                    println!(
                        "Backup     Last verified {} · {} events and {} snapshots included",
                        point.id, point.events, point.snapshots
                    );
                    println!(
                        "           {} newer workspace events · {} newer snapshots not covered",
                        p.through_sequence - point.through_sequence,
                        p.library_sequence - point.library_sequence
                    );
                } else {
                    println!("Backup     No verified restore point reported");
                }
                if p.backup_problem.is_some() {
                    println!("           Latest backup attempt failed; check server status");
                }
            } else {
                println!("Backup     No protection report · confirmation alone is not a backup");
            }
        } else {
            println!("Workspace  Local only · not protected against device loss");
            if activity.workspace_pending {
                println!(
                    "           For remote recovery, use 'trusticanum connect https://HOST' before recording."
                );
            } else {
                println!(
                    "           Choose a receiver for workspace '{}'.",
                    s.workspace_id
                );
            }
        }
        println!("Device ID  {}", s.device_id);
        println!("\n{}", guidance(&activity));
    }
    Ok(())
}

pub(super) fn existing_device() -> Result<bool> {
    if std::env::var_os("TRUSTICANUM_JOURNAL").is_some()
        || std::env::var_os("RUSTY_KNOWLEDGE_JOURNAL").is_some()
    {
        return Ok(true);
    }
    Ok(match Journal::default_directory() {
        Ok(dir) => dir.join("journal.sqlite").try_exists()?,
        Err(_) => false,
    })
}

pub(super) fn run(action: Setup, library: Option<&Path>) -> Result<()> {
    if let Setup::Activity { change } = action {
        return projects::run(change, &project_library(library)?);
    }
    if let Setup::Add {
        folder,
        discover,
        apply,
    } = action
    {
        return add(&folder, discover, apply, library);
    }
    let mut journal = journal()?;
    let exe = std::env::current_exe()?.canonicalize()?;
    match action {
        Setup::Connect {
            host,
            receive_only,
            manual,
            browse_only,
            code_stdin,
            workspace,
            pair,
            ca,
        } => {
            let mode = if receive_only {
                ConnectMode::ReceiveOnly
            } else {
                ConnectMode::Default
            };
            let worker = (!manual && !browse_only).then_some(exe.as_path());
            if host.contains("://") {
                let origin = rusty_knowledge::journal::https::canonical_origin(&host)?;
                let saved = journal.status()?.sync.remote_host;
                if saved.as_deref() == Some(&origin) && !pair && !code_stdin {
                    ensure!(
                        ca.is_none(),
                        "Reconnect uses the approved CA. Use --pair to change it."
                    );
                    if browse_only {
                        journal.connect_browse(&origin)?;
                    } else {
                        journal.connect_and_sync(&origin, mode, worker)?;
                    }
                } else {
                    pairing::connect(
                        &mut journal,
                        &origin,
                        receive_only,
                        browse_only,
                        workspace.as_deref(),
                        ca,
                        worker,
                    )?;
                }
            } else {
                ensure!(
                    !browse_only && !code_stdin && !pair && ca.is_none(),
                    "Browse and pairing options require an HTTPS URL"
                );
                let device = journal.device_id().to_owned();
                journal.connect_and_sync(&host, mode, worker)
                    .with_context(|| format!("Check SSH alias, host key and server authorization for device {device}. Use 'trusticanum status' to inspect connection state."))?;
            }
        }
        Setup::Disconnect => journal.disconnect()?,
        Setup::Sync { on, off } => {
            if off {
                journal.disable_automatic_sync()?;
            } else if on {
                journal.enable_automatic_sync(&exe)?;
            } else {
                return print_json(&journal.sync()?);
            }
        }
        Setup::Integrate {
            source: Source::Codex(options),
        } => {
            if options.remove {
                integration::uninstall(&journal)?;
            } else if !options.check {
                let info = journal.status()?;
                if !options.apply {
                    for route in &info.routes {
                        if route.project_id.is_some() {
                            eprintln!("  {:?}", route.path);
                        }
                    }
                }
                if !confirmed(
                    options.apply,
                    "Install Codex hooks for this user and allow plaintext prompts, replies, patches and tool output in approved folders? Newly recorded events may sync to the connected workspace.",
                )? {
                    if io::stdout().is_terminal() {
                        println!("Codex settings unchanged.");
                        return Ok(());
                    }
                    return print_json(&json!({"applied":false, "routes":info.routes,
                        "hooks":integration::preview(&journal, &exe)?,
                        "next":"No settings changed. Repeat with --apply to consent and install. Restart Codex and review /hooks."}));
                }
                integration::install(&journal, &exe)?;
                eprintln!(
                    "Restart Codex and review the Trusticanum entries in /hooks. Start a fresh session in an approved folder, then check 'trusticanum status'."
                );
            }
        }
        Setup::Integrate {
            source: Source::Claude(options),
        } => {
            use integration::claude;
            if options.remove {
                claude::uninstall(&journal)?;
            } else if !options.check {
                let info = journal.status()?;
                if !options.apply {
                    for route in &info.routes {
                        if route.project_id.is_some() {
                            eprintln!("  {:?}", route.path);
                        }
                    }
                }
                if !confirmed(
                    options.apply,
                    "Install Claude Code hooks for this user and allow plaintext prompts, replies and Bash output in approved folders? Newly recorded events may sync to the connected workspace.",
                )? {
                    if io::stdout().is_terminal() {
                        println!("Claude Code settings unchanged.");
                        return Ok(());
                    }
                    return print_json(&json!({"applied":false, "routes":info.routes,
                        "hooks":claude::preview(&journal, &exe)?,
                        "next":"No assistant settings changed. Repeat with --apply to consent and install. Restart Claude Code and review /hooks."}));
                }
                claude::install(&journal, &exe)?;
                eprintln!(
                    "Restart Claude Code and review /hooks. Start a fresh session in an approved folder, then check 'trusticanum status'."
                );
            }
        }
        Setup::Add { .. } | Setup::Activity { .. } => unreachable!(),
    }
    show_status(false, true, None, None)
}
