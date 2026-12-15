//! Only explicit user actions may grant a project, modify hooks or pair a
//! receiver. Opening History provisions local storage, not capture.
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use rusty_knowledge::journal::{
    ConnectMode, Event, ExclusionReview, Journal, Page, activity::ActivityStatus, historical,
    https, integration,
};
use rusty_knowledge::{handoff, projects::ProjectApproval, recall, workspace::Workspace};
use tauri::{State, WebviewWindow};
use tauri_plugin_dialog::DialogExt;

use super::{CommandResult, DesktopState, choose_project_directory, run_blocking};

static HELPER: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/trusticanum-activity"));

fn status(journal: &Journal) -> Result<ActivityStatus> {
    journal.activity_status(!HELPER.is_empty())
}

fn current() -> Result<Journal> {
    Journal::inspect_or_setup(&Journal::default_directory()?)
}

/// No login service is installed. Restore an opted-in receiver on desktop
/// startup without waiting for the user to open History, or enabling an old
/// manual-only connection during an upgrade.
pub(super) fn resume_sync() -> Result<()> {
    let dir = Journal::default_directory()?;
    if !dir.join("journal.sqlite").try_exists()? {
        return Ok(());
    }
    let journal = Journal::open_read_only(&dir)?;
    if journal.automatic_sync()? {
        let path = journal.install_activity_helper(HELPER)?;
        journal.start_worker(&path)?;
    }
    Ok(())
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct PairedWorkspace {
    name: String,
    browse_only: bool,
}

/// Only inspect a pre-existing, active HTTPS pairing. This path must not
/// provision storage, inspect integrations or start a network connection.
fn paired_status(dir: &Path) -> Result<Option<PairedWorkspace>> {
    let file = dir.join("journal.sqlite");
    if !file.try_exists()? || file.symlink_metadata()?.len() == 0 {
        return Ok(None);
    }
    let journal = Journal::open_read_only(dir)?;
    if journal.connected_server().is_err() {
        return Ok(None);
    }
    Ok(Some(PairedWorkspace {
        name: journal.workspace_id().to_owned(),
        browse_only: journal.browse_only()?,
    }))
}

#[tauri::command]
pub(super) async fn history_pairing() -> CommandResult<Option<PairedWorkspace>> {
    run_blocking(|| paired_status(&Journal::default_directory()?)).await
}

#[tauri::command]
pub(super) async fn history_open_workspace(server_id: String, origin: String) -> CommandResult<()> {
    run_blocking(move || {
        let journal = Journal::open_read_only(&Journal::default_directory()?)?;
        let paired = journal.connected_https_origin(&server_id)?;
        ensure!(
            origin == paired,
            "The paired address changed. Refresh History first."
        );
        super::workspace_browser::open(&paired)
    })
    .await
}

#[tauri::command]
pub(super) async fn history_exclusion_preview(
    window: WebviewWindow,
) -> CommandResult<Option<ExclusionReview>> {
    run_blocking(move || {
        let dir = Journal::default_directory()?;
        let routes = Journal::open_read_only(&dir)?.status()?.routes;
        let mut approved = routes.iter().filter(|route| route.project_id.is_some());
        let first = approved.next();
        let mut chooser = window
            .dialog()
            .file()
            .set_parent(&window)
            .set_title("Choose a subfolder to exclude from recording");
        if let Some(route) = first
            && approved.next().is_none()
            && route.path.is_dir()
        {
            chooser = chooser.set_directory(&route.path);
        }
        let folder = chooser.blocking_pick_folder();
        folder
            .map(|folder| Journal::open_read_only(&dir)?.preview_exclusion(&folder.into_path()?))
            .transpose()
    })
    .await
}

#[tauri::command]
pub(super) async fn history_exclude_folder(
    review: ExclusionReview,
) -> CommandResult<ActivityStatus> {
    run_blocking(move || {
        let mut journal = Journal::open(&Journal::default_directory()?)?;
        journal.apply_exclusion(&review)?;
        status(&journal)
    })
    .await
}

#[tauri::command]
pub(super) async fn history_remove_exclusion(
    path: PathBuf,
    device_id: String,
) -> CommandResult<ActivityStatus> {
    run_blocking(move || {
        let mut journal = Journal::open(&Journal::default_directory()?)?;
        journal.remove_exclusion(&path, &device_id)?;
        status(&journal)
    })
    .await
}

#[tauri::command]
pub(super) async fn history_status() -> CommandResult<ActivityStatus> {
    run_blocking(|| status(&current()?)).await
}

#[tauri::command]
pub(super) async fn history_pair_preview(
    url: String,
    code: String,
    receive_only: bool,
) -> CommandResult<https::Pairing> {
    run_blocking(move || {
        current()?.preview_https(&url, &code, receive_only, https::configured_ca().as_deref())
    })
    .await
}

#[tauri::command]
pub(super) async fn history_pair_confirm(
    review: https::Pairing,
    code: String,
    browse_only: Option<bool>,
) -> CommandResult<ActivityStatus> {
    run_blocking(move || {
        let mut journal = Journal::open_or_setup(&Journal::default_directory()?)?;
        if browse_only == Some(true) {
            journal.pair_https_browse(&review, &code, https::configured_ca().as_deref())?;
            return status(&journal);
        }
        let worker = (!HELPER.is_empty())
            .then(|| journal.install_activity_helper(HELPER))
            .transpose()?;
        journal.pair_https(
            &review,
            &code,
            https::configured_ca().as_deref(),
            worker.as_deref(),
        )?;
        status(&journal)
    })
    .await
}

#[tauri::command]
pub(super) async fn history_action(
    state: State<'_, DesktopState>,
    window: WebviewWindow,
    action: String,
    value: Option<String>,
    expected_folder: Option<String>,
    receive_only: Option<bool>,
    projects: Option<Vec<ProjectApproval>>,
) -> CommandResult<ActivityStatus> {
    let library = state.library_path()?;
    let selection = if action == "link" {
        choose_project_directory(window).await?
    } else {
        None
    };
    run_blocking(move || {
        let dir = Journal::default_directory()?;
        let required = || {
            value
                .as_deref()
                .filter(|v| !v.is_empty())
                .context("Missing activity setting")
        };
        let mut journal = Journal::open_or_setup(&dir)?;
        match action.as_str() {
            "pause" => journal.pause(true)?,
            "resume" => journal.pause(false)?,
            "codex_on" => journal.set_codex_enabled(true)?,
            "codex_off" => journal.set_codex_enabled(false)?,
            "codex_install" => {
                let path = journal.install_activity_helper(HELPER)?;
                integration::install(&journal, &path)?;
            }
            "codex_uninstall" => integration::uninstall(&journal)?,
            "claude_on" => journal.set_claude_enabled(true)?,
            "claude_off" => journal.set_claude_enabled(false)?,
            "claude_install" => {
                let path = journal.install_activity_helper(HELPER)?;
                integration::claude::install(&journal, &path)?;
            }
            "claude_uninstall" => integration::claude::uninstall(&journal)?,
            "browse_connect" => journal.connect_browse(required()?)?,
            "link" => {
                if let Some(path) = selection {
                    let path = PathBuf::from(path).canonicalize()?;
                    Workspace::open(&library)?.approve_project_folders(&mut journal, &[path])?;
                }
            }
            "link_project" => {
                let expected = expected_folder
                    .as_deref()
                    .context("Review the project folder first")?;
                Workspace::open(&library)?.approve_project(
                    &mut journal,
                    required()?,
                    Path::new(expected),
                )?;
            }
            "link_projects" => Workspace::open(&library)?.approve_projects(
                &mut journal,
                &projects.context("Review the selected projects first")?,
            )?,
            "unlink_project" => {
                let id = required()?;
                let selection = ProjectApproval {
                    project_id: id.to_owned(),
                    path: expected_folder
                        .context("Review the project folder first")?
                        .into(),
                };
                ensure!(
                    Workspace::open(&library)?.stop_project_recording(
                        &mut journal,
                        id,
                        &[selection]
                    )? == 1,
                    "The project permission changed. Refresh and review it again."
                );
            }
            "connect" => {
                let mode = if receive_only == Some(true) {
                    ConnectMode::ReceiveOnly
                } else {
                    ConnectMode::Default
                };
                let worker = if HELPER.is_empty() {
                    None
                } else {
                    Some(journal.install_activity_helper(HELPER)?)
                };
                journal.connect_and_sync(required()?, mode, worker.as_deref())?;
            }
            "disconnect" => journal.disconnect()?,
            "auto_on" => {
                let path = journal.install_activity_helper(HELPER)?;
                journal.enable_automatic_sync(&path)?;
            }
            "auto_off" => journal.disable_automatic_sync()?,
            "sync" => {
                if let Err(error) = journal.sync() {
                    // Show partial receipts even after a broken connection.
                    let state = status(&journal)?;
                    if state.journal.sync.delivery == "connected"
                        && state.journal.sync.last_error.is_some()
                    {
                        return Ok(state);
                    }
                    return Err(error);
                }
            }
            _ => anyhow::bail!("Unknown History action"),
        }
        status(&journal)
    })
    .await
}

#[tauri::command]
pub(super) async fn recall_evidence(
    state: State<'_, DesktopState>,
    request: recall::Request,
    server: Option<String>,
) -> CommandResult<recall::Response> {
    let path = state.library_path()?;
    run_blocking(move || {
        let journal = current()?;
        if let Some(server) = server {
            ensure!(
                journal.connected_server()? == server,
                "The connected workspace changed"
            );
            journal.remote_recall(&request)
        } else {
            recall::execute_local(Some(&journal), Some(&path), &request, true)
        }
    })
    .await
}

#[tauri::command]
pub(super) async fn project_handoff(
    state: State<'_, DesktopState>,
    project: String,
    server: String,
    offset: usize,
) -> CommandResult<handoff::Report> {
    let path = state.library_path()?;
    let expected = path.clone();
    let report = run_blocking(move || {
        ensure!(path.canonicalize()? == path, "The library location changed");
        let journal = Journal::open_read_only(&Journal::default_directory()?)?;
        ensure!(
            journal.connected_server()? == server,
            "The connected workspace changed"
        );
        handoff::check(&journal, &path, &project, &server, offset)
    })
    .await?;
    // Do not hold the active library lock while waiting on the network.
    if state.library_path()? != expected {
        return Err("The open library changed. Check the handoff again.".to_owned());
    }
    Ok(report)
}

#[tauri::command]
pub(super) async fn handoff_version(
    state: State<'_, DesktopState>,
    project: String,
    record: String,
    citation: String,
    sha256: String,
    server: Option<String>,
) -> CommandResult<rusty_knowledge::projects::ProjectRecord> {
    let path = state.library_path()?;
    let expected = path.clone();
    let version = run_blocking(move || {
        ensure!(path.canonicalize()? == path, "The library location changed");
        let journal = Journal::open_read_only(&Journal::default_directory()?)?;
        handoff::open_version(
            &journal,
            &path,
            &project,
            &record,
            &citation,
            &sha256,
            server.as_deref(),
        )
    })
    .await?;
    if state.library_path()? != expected {
        return Err("The open library changed. Check the handoff again.".to_owned());
    }
    Ok(version)
}

#[tauri::command]
pub(super) async fn recall_cache_project(
    server: String,
    project: String,
) -> CommandResult<https::CacheReport> {
    run_blocking(move || {
        let mut journal = Journal::open(&Journal::default_directory()?)?;
        journal.cache_remote_project_pinned(&project, &server, None)
    })
    .await
}

#[tauri::command]
pub(super) async fn transcript_review(
    window: WebviewWindow,
    provider: historical::Provider,
    folder: PathBuf,
    publish: bool,
) -> CommandResult<Option<historical::Review>> {
    run_blocking(move || {
        let file = window
            .dialog()
            .file()
            .set_parent(&window)
            .set_title("Choose one assistant session")
            .add_filter("Session transcript", &["jsonl"])
            .blocking_pick_file();
        let Some(file) = file else {
            return Ok(None);
        };
        let j = current()?;
        Ok(Some(j.review_transcript(
            provider,
            &file.into_path()?,
            &folder,
            publish,
        )?))
    })
    .await
}

#[tauri::command]
pub(super) async fn transcript_import(
    provider: historical::Provider,
    file: PathBuf,
    folder: PathBuf,
    publish: bool,
    confirmation: String,
) -> CommandResult<historical::Report> {
    run_blocking(move || {
        Journal::open(&Journal::default_directory()?)?.import_transcript(
            provider,
            &file,
            &folder,
            &confirmation,
            publish,
        )
    })
    .await
}

#[tauri::command]
pub(super) async fn history_list(
    project: Option<String>,
    query: Option<String>,
    before: Option<i64>,
    since_ms: Option<i64>,
    until_ms: Option<i64>,
) -> CommandResult<Page> {
    run_blocking(move || {
        Journal::open_read_only(&Journal::default_directory()?)?.list_during(
            project.as_deref(),
            query.as_deref(),
            before,
            30,
            since_ms,
            until_ms,
        )
    })
    .await
}

#[tauri::command]
pub(super) async fn history_get(event_id: String, project: Option<String>) -> CommandResult<Event> {
    run_blocking(move || {
        Journal::open_read_only(&Journal::default_directory()?)?.get(project.as_deref(), &event_id)
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn landing_probe_does_not_initialize_or_pair_a_profile() -> Result<()> {
        let home = tempfile::tempdir()?;
        let dir = home.path().join("journal");
        assert!(paired_status(&dir)?.is_none());
        assert!(!dir.exists());
        let device = Journal::open_or_setup(&dir)?.device_id().to_owned();
        assert!(paired_status(&dir)?.is_none());
        let after = Journal::open_read_only(&dir)?;
        assert_eq!(after.device_id(), device);
        assert!(after.connected_server().is_err());
        assert!(!after.automatic_sync()?);
        Ok(())
    }
}
