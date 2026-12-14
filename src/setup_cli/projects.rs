use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result, ensure};
use clap::Subcommand;
use rusty_knowledge::journal::{Journal, activity::ActivityStatus};
use rusty_knowledge::projects::{Project, ProjectApproval};
use rusty_knowledge::workspace::Workspace;
use serde_json::json;

use super::{confirmed, print_json};

#[derive(Subcommand)]
pub(crate) enum Change {
    /// Create a folder-bound project without granting activity recording.
    Create {
        title: String,
        folder: PathBuf,
        #[arg(long, default_value = "")]
        brief: String,
        #[arg(long)]
        apply: bool,
    },
    /// Review one or more existing projects and approve their current folders together.
    On {
        #[arg(required = true)]
        projects: Vec<String>,
        /// Exact folder to approve, for a single project with multiple working folders.
        #[arg(long)]
        folder: Option<PathBuf>,
        /// Consent without an interactive prompt.
        #[arg(long)]
        apply: bool,
    },
    /// Stop recording in a directly approved project, keeping the project and its history.
    Off {
        project: String,
        /// Exact folder to stop; omit to stop all matching project approvals on this device.
        #[arg(long)]
        folder: Option<PathBuf>,
        #[arg(long)]
        apply: bool,
    },
    /// Archive a project without deleting its records, links, or files.
    Archive {
        project: String,
        /// Apply without an interactive prompt.
        #[arg(long)]
        apply: bool,
    },
    /// Restore an archived project without re-enabling recording.
    Restore {
        project: String,
        /// Apply without an interactive prompt.
        #[arg(long)]
        apply: bool,
    },
    /// Link a folder to an existing project without granting recording permission.
    Link {
        project: String,
        folder: PathBuf,
        #[arg(long)]
        apply: bool,
    },
    /// Remove one reviewed folder binding and its matching device recording approval.
    Unlink {
        project: String,
        folder: PathBuf,
        #[arg(long)]
        apply: bool,
    },
    /// Suggest local projects that already use this path or the same Git origin, without linking.
    Suggest { folder: PathBuf },
}

/// Resolve the existing portion of a config-selected library path without
/// creating anything in a reviewed working folder through an alias.
fn storage_path(root: &Path) -> Result<PathBuf> {
    for ancestor in root.ancestors() {
        match ancestor.canonicalize() {
            Ok(existing) => {
                let tail = root.strip_prefix(ancestor)?;
                ensure!(
                    existing.is_dir()
                        && tail.components().all(|c| matches!(c, Component::Normal(_))),
                    "Choose a directory for Trusticanum storage"
                );
                return Ok(existing.join(tail));
            }
            Err(error)
                if error.kind() == ErrorKind::NotFound
                    && ancestor
                        .symlink_metadata()
                        .is_err_and(|e| e.kind() == ErrorKind::NotFound) => {}
            Err(error) => return Err(error).context("Resolve the Trusticanum storage path"),
        }
    }
    anyhow::bail!("Cannot resolve the Trusticanum storage path")
}

fn create(root: &Path, title: &str, path: &Path, brief: &str, apply: bool) -> Result<()> {
    let folder = path.canonicalize().context("Open the working folder")?;
    let root = storage_path(root)?;
    let activity = storage_path(&Journal::default_directory()?)?;
    let separate = |storage: &Path| !folder.starts_with(storage) && !storage.starts_with(&folder);
    ensure!(
        folder.is_dir() && folder.parent().is_some() && separate(&root) && separate(&activity),
        "Choose a working folder separate from Trusticanum storage"
    );
    if !apply {
        eprintln!("  {title:?} — {folder:?}");
    }
    let review = "Create this project with the displayed working folder? No new recording permission is granted.";
    let applied = confirmed(apply, review)?;
    let mut created = None;
    if applied {
        ensure!(
            folder.canonicalize()? == folder && folder.is_dir(),
            "The working folder changed; review it again"
        );
        let workspace = if root.join("library.sqlite").try_exists()? {
            Workspace::open_or_upgrade(&root)?
        } else {
            Workspace::init(&root)?
        };
        let exact = folder.to_str().context("Choose a UTF-8 folder path")?;
        ensure!(
            !workspace
                .list_projects()?
                .iter()
                .any(|project| project.working_folders.iter().any(|known| known == exact)),
            "This folder is already linked; use its existing project"
        );
        created =
            Some(workspace.create_project_with_directory(title, brief, Some(&folder), None)?);
    }
    print_json(
        &json!({"applied":applied, "requested":"create", "project":created, "title":title,
        "folder":folder, "library":root,"review":review}),
    )
}

fn folder_row(p: &Project, folder: Option<&str>, activity: &ActivityStatus) -> serde_json::Value {
    let path = folder.map(Path::new);
    let status = &activity.journal;
    let route = path.and_then(|folder| {
        status
            .routes
            .iter()
            .filter(|r| folder.starts_with(&r.path))
            .max_by_key(|r| (r.project_id.is_none(), r.path.components().count()))
    });
    let id = route.and_then(|r| r.project_id.as_deref());
    let last = activity.project_activity.get(id.unwrap_or(&p.id));
    let state = match (path, route, id) {
        _ if p.archived_at_ms.is_some() => "archived",
        (None, _, _) => "unlinked",
        (_, None, _) => "off",
        (_, _, None) => "excluded",
        (Some(path), Some(r), _) if path != r.path => "inherited",
        (_, _, Some(id)) if id != p.id => "other_route",
        _ if status.paused => "paused",
        _ if !(status.codex_enabled && activity.integration.installed
            || activity.claude_enabled && activity.claude.installed) =>
        {
            "setup_needed"
        }
        _ if last.is_none() => "waiting",
        _ => "observed",
    };
    json!({"project_id": p.id, "title":p.title, "path":path, "state":state,
        "archived_at_ms": p.archived_at_ms, "approved": id.is_some(),
        "history_project":if p.archived_at_ms.is_some() {p.id.as_str()} else {id.unwrap_or(&p.id)},
        "last_recorded_ms":last})
}

fn row(p: &Project, activity: &ActivityStatus) -> serde_json::Value {
    let mut row = folder_row(p, p.working_folders.first().map(String::as_str), activity);
    row["working_folders"] = json!(p.working_folders);
    row["folder_activity"] = json!(
        p.working_folders
            .iter()
            .map(|folder| folder_row(p, Some(folder), activity))
            .collect::<Vec<_>>()
    );
    row
}

fn archive(ws: &Workspace, id: &str, archived: bool, apply: bool) -> Result<()> {
    let project = ws.get_project(id)?;
    if !apply {
        eprintln!("  {:?} — {:?}", project.title, project.working_folders);
    }
    let question = if archived {
        "Archive this project and stop recording approved through it on this device? Files, links, decisions, iterations and recorded activity are kept. Other folder approvals and devices are unchanged."
    } else {
        "Restore this project to the active list? This grants no new recording permission."
    };
    let applied = confirmed(apply, question)?;
    let project = if applied {
        let activity = archived.then(Journal::default_directory).transpose()?;
        ws.set_project_archived_folders_on_device(
            id,
            archived,
            &project.working_folders,
            activity.as_deref(),
        )?
    } else {
        project
    };
    print_json(
        &json!({"applied":applied,"requested":if archived {"archive"} else {"restore"},"project":project,"review":question}),
    )
}

fn change_folder(ws: &Workspace, id: &str, path: &Path, link: bool, apply: bool) -> Result<()> {
    let project = ws.get_project(id)?;
    let folder = if link {
        path.canonicalize().context("Open the folder to link")?
    } else {
        path.to_owned()
    };
    let exact = folder.to_str().context("Choose a UTF-8 folder path")?;
    if !link {
        ensure!(
            project.working_folders.iter().any(|known| known == exact),
            "Use the exact linked path listed in 'trusticanum projects' to unlink it"
        );
    }
    if !apply {
        eprintln!("  {:?} — {:?}", project.title, folder);
    }
    let question = if link {
        "Link this working folder? Linking does not turn on recording."
    } else {
        "Unlink this working folder and stop its matching recording approval on this device? Files and recorded history stay."
    };
    let applied = confirmed(apply, question)?;
    let project = if applied {
        let activity = Journal::default_directory()?;
        if link {
            ws.add_project_folder(id, &folder, None, Some(&activity))?
        } else {
            ws.remove_project_folder_on_device(id, exact, None, Some(&activity))?
        }
    } else {
        project
    };
    print_json(
        &json!({"applied":applied, "requested":if link {"link"} else {"unlink"},
        "folder":folder,"project":project,"review":question}),
    )
}

pub(super) fn run(change: Option<Change>, root: &Path) -> Result<()> {
    if let Some(Change::Create {
        title,
        folder,
        brief,
        apply,
    }) = change
    {
        return create(root, &title, &folder, &brief, apply);
    }
    let ws = Workspace::open(root)?;
    let change = match change {
        Some(Change::Archive { project, apply }) => return archive(&ws, &project, true, apply),
        Some(Change::Restore { project, apply }) => return archive(&ws, &project, false, apply),
        Some(Change::Link {
            project,
            folder,
            apply,
        }) => return change_folder(&ws, &project, &folder, true, apply),
        Some(Change::Unlink {
            project,
            folder,
            apply,
        }) => return change_folder(&ws, &project, &folder, false, apply),
        Some(Change::Suggest { folder }) => {
            return print_json(&json!({
                "projects": ws.suggest_projects_for_folder(&folder)?,
                "matched": "existing local path or matching Git origin; no folder was linked"
            }));
        }
        change => change,
    };
    let dir = Journal::default_directory()?;
    let status = Journal::inspect_or_setup(&dir)?.activity_status(true)?;
    let projects = ws.list_projects()?;
    let Some(change) = change else {
        let rows: Vec<_> = projects.iter().map(|p| row(p, &status)).collect();
        return print_json(
            &json!({"projects":rows,"workspace":status.journal.workspace_id,
            "delivery":status.journal.sync, "paused":status.journal.paused}),
        );
    };
    let (ids, apply, enable, folder) = match change {
        Change::On {
            projects,
            apply,
            folder,
        } => (projects, apply, true, folder),
        Change::Off {
            project,
            apply,
            folder,
        } => (vec![project], apply, false, folder),
        _ => unreachable!(),
    };
    ensure!(
        folder.is_none() || ids.len() == 1,
        "Use --folder with exactly one project"
    );
    let mut selected = Vec::new();
    for id in ids {
        let p = projects
            .iter()
            .find(|p| p.id == id)
            .context("Unknown project ID. Run 'trusticanum activity' first.")?;
        ensure!(
            !enable || p.archived_at_ms.is_none(),
            "Restore the archived project before enabling capture"
        );
        ensure!(
            !p.working_folders.is_empty(),
            "Project has no linked folder"
        );
        let paths = if let Some(folder) = &folder {
            let path = folder.to_str().context("Expected a UTF-8 folder path")?;
            ensure!(
                p.working_folders.iter().any(|known| known == path),
                "Use the exact linked path listed in 'trusticanum projects' for --folder"
            );
            vec![path]
        } else {
            ensure!(
                !enable || p.working_folders.len() == 1,
                "This project has multiple working folders. Select a specific path with --folder."
            );
            p.working_folders.iter().map(String::as_str).collect()
        };
        for path in paths {
            if !apply {
                eprintln!("  {:?} — {:?}", p.title, path);
            }
            selected.push(ProjectApproval {
                project_id: id.clone(),
                path: path.into(),
            });
        }
    }
    let destination =
        if status.journal.sync.delivery == "connected" && !status.journal.sync.receive_only {
            &status.journal.workspace_id
        } else {
            "this device"
        };
    let question = if enable {
        format!(
            "Allow recording in the displayed folders and their subfolders? Enabled integrations may store plaintext prompts, replies, patches and command output. Destination: {destination}."
        )
    } else {
        "Stop this project's matching recording approvals for the displayed folders, keeping history?".to_string()
    };
    let applied = confirmed(apply, &question)?;
    if applied {
        let mut device = Journal::open(&dir)?;
        if enable {
            ws.approve_projects(&mut device, &selected)?;
        } else {
            let item = &selected[0];
            ensure!(
                ws.stop_project_recording(&mut device, &item.project_id, &selected)? > 0,
                "This project has no matching direct approval. Inspect 'trusticanum status --json' for manual and parent routes."
            );
        }
    }
    print_json(
        &json!({"applied":applied,"requested":if enable {"on"} else {"off"},"projects":selected,
            "destination":destination,"review":question}),
    )
}
