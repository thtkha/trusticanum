//! Device-local evidence export and import. Native dialogs select the paths;
//! the webview cannot use these commands as an arbitrary file reader/writer.
use std::fs::File;
use std::io::{BufReader, Read, Seek};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result, ensure};
use rusty_knowledge::journal::{
    ArchiveReview, ImportReport, Journal, review_archive_file, verify_archive,
};
use serde::Serialize;
use tauri::{State, WebviewWindow};
use tauri_plugin_dialog::DialogExt;

use super::{CommandResult, run_blocking};

#[derive(Clone, Default)]
pub(super) struct ArchiveSelection(Arc<Mutex<Selection>>);

#[derive(Default)]
struct Selection {
    generation: u64,
    pending: Option<Pending>,
}

struct Pending {
    device_id: String,
    target_workspace: String,
    restore_new: bool,
    length: u64,
    review: ArchiveReview,
    file: File,
}

#[derive(Serialize)]
pub(super) struct Review {
    selection: u64,
    path: PathBuf,
    target_workspace: String,
    restore_new: bool,
    #[serde(flatten)]
    archive: ArchiveReview,
}

#[derive(Serialize)]
pub(super) struct SavedArchive {
    path: PathBuf,
    #[serde(flatten)]
    archive: ArchiveReview,
}

// NamedTempFile creates a private file. Only a complete, verified archive is
// made visible under the requested name. No existing file can be replaced.
fn export_file(journal: &Journal, path: &Path, project: Option<&str>) -> Result<SavedArchive> {
    let parent = path
        .parent()
        .context("Choose a destination folder")?
        .canonicalize()?;
    let dest = parent.join(path.file_name().context("Choose a file name")?);
    let status = journal.status()?;
    ensure!(dest.to_str().is_some(), "Choose a UTF-8 archive filename");
    ensure!(
        !dest.starts_with(status.directory),
        "Choose a location outside the live History store."
    );
    ensure!(
        !status
            .routes
            .iter()
            .any(|route| route.project_id.is_some() && dest.starts_with(&route.path)),
        "Choose a private location outside folders approved for recording. An archive can contain sensitive evidence."
    );
    ensure!(
        !dest.try_exists()?,
        "An archive or another file already has that name. Choose a new name."
    );
    let mut temporary = tempfile::NamedTempFile::new_in(&parent)?;
    journal.export(project, temporary.as_file_mut())?;
    temporary.as_file_mut().rewind()?;
    let archive = verify_archive(BufReader::new(temporary.as_file()))?;
    temporary.as_file().sync_all()?;
    temporary
        .persist_noclobber(&dest)
        .map_err(|error| error.error)
        .context("Save a new history archive without replacing any files")?;
    #[cfg(unix)]
    File::open(&parent)
        .and_then(|directory| directory.sync_all())
        .context(
            "Archive saved, but the filesystem did not confirm the directory entry is durable",
        )?;
    Ok(SavedArchive {
        path: dest,
        archive,
    })
}

#[tauri::command]
pub(super) async fn history_archive_export(
    window: WebviewWindow,
    project: Option<String>,
    device_id: String,
    workspace_id: String,
) -> CommandResult<Option<SavedArchive>> {
    run_blocking(move || {
        let destination = window
            .dialog()
            .file()
            .set_parent(&window)
            .set_title("Export a private History archive")
            .set_file_name("trusticanum-history.jsonl")
            .add_filter("History archive", &["jsonl"])
            .blocking_save_file();
        let Some(destination) = destination else {
            return Ok(None);
        };
        let journal = Journal::open_read_only(&Journal::default_directory()?)?;
        ensure!(
            journal.device_id() == device_id && journal.workspace_id() == workspace_id,
            "The activity device or workspace changed. Refresh History first."
        );
        Ok(Some(export_file(
            &journal,
            &destination.into_path()?,
            project.as_deref(),
        )?))
    })
    .await
}

#[tauri::command]
pub(super) async fn history_archive_review(
    window: WebviewWindow,
    selection: State<'_, ArchiveSelection>,
) -> CommandResult<Option<Review>> {
    let shared = selection.inner().0.clone();
    run_blocking(move || {
        let generation = {
            let mut selected = shared
                .lock()
                .map_err(|_| anyhow::anyhow!("Could not clear the archive review"))?;
            selected.pending = None;
            selected.generation = selected
                .generation
                .checked_add(1)
                .context("Restart Trusticanum to review another archive")?;
            selected.generation
        };
        let source = window
            .dialog()
            .file()
            .set_parent(&window)
            .set_title("Choose one History archive to verify")
            .add_filter("History archive", &["jsonl"])
            .blocking_pick_file();
        let Some(source) = source else {
            return Ok(None);
        };
        let path = source.into_path()?;
        ensure!(path.to_str().is_some(), "Choose a UTF-8 archive filename");
        let (file, archive) = review_archive_file(&path)?;
        let journal = Journal::open_read_only(&Journal::default_directory()?)?;
        let restore_new = archive.workspace_id != journal.workspace_id()
            && archive.events > 0
            && journal.can_restore_new_history()?;
        let reply = Review {
            selection: generation,
            path,
            target_workspace: journal.workspace_id().to_owned(),
            restore_new,
            archive,
        };
        if restore_new || reply.archive.workspace_id == reply.target_workspace {
            let mut selected = shared
                .lock()
                .map_err(|_| anyhow::anyhow!("Could not save the archive review"))?;
            ensure!(
                selected.generation == generation,
                "The archive selection changed. Verify it again."
            );
            selected.pending = Some(Pending {
                device_id: journal.device_id().to_owned(),
                target_workspace: reply.target_workspace.clone(),
                restore_new,
                length: file.metadata()?.len(),
                review: reply.archive.clone(),
                file,
            });
        }
        Ok(Some(reply))
    })
    .await
}

#[tauri::command]
pub(super) fn history_archive_cancel(selection: State<'_, ArchiveSelection>, ticket: u64) {
    if let Ok(mut selected) = selection.inner().0.lock()
        && selected.generation == ticket
    {
        selected.pending = None;
    }
}

#[tauri::command]
pub(super) async fn history_archive_import(
    selection: State<'_, ArchiveSelection>,
    ticket: u64,
    sha256: String,
) -> CommandResult<ImportReport> {
    let shared = selection.inner().0.clone();
    run_blocking(move || {
        let pending = {
            let mut selected = shared
                .lock()
                .map_err(|_| anyhow::anyhow!("Could not read the archive review"))?;
            ensure!(
                selected.generation == ticket
                    && selected
                        .pending
                        .as_ref()
                        .is_some_and(|p| p.review.sha256 == sha256),
                "The archive review expired. Verify the archive again."
            );
            selected
                .pending
                .take()
                .context("Verify the archive first")?
        };
        let mut journal = Journal::open(&Journal::default_directory()?)?;
        ensure!(
            journal.device_id() == pending.device_id
                && journal.workspace_id() == pending.target_workspace,
            "The activity workspace or device changed. Verify the archive again."
        );
        ensure!(
            pending.file.metadata()?.len() == pending.length,
            "The archive file changed. Verify it again before importing."
        );
        let archive = BufReader::new(pending.file.take(pending.length.saturating_add(1)));
        if pending.restore_new {
            journal.restore_new_history(archive, &pending.review)
        } else {
            journal.import_reviewed(archive, &pending.review)
        }
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exports_are_private_and_never_overwrite_an_existing_file() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let journal = Journal::init(&temp.path().join("journal"), "product", vec![])?;
        let dest = temp.path().join("history.jsonl");
        let result = export_file(&journal, &dest, None)?;
        assert_eq!(result.path, dest);
        assert_eq!(result.archive.workspace_id, "product");
        assert_eq!(result.archive.events, 0);
        let bytes = std::fs::read(&dest)?;
        assert!(export_file(&journal, &dest, Some("different")).is_err());
        assert_eq!(bytes, std::fs::read(&dest)?);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&dest)?.permissions().mode() & 0o777,
                0o600
            );
        }
        Ok(())
    }

    #[test]
    fn export_avoids_live_history_and_approved_project_folders() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let journal_path = temp.path().join("journal");
        let mut journal = Journal::init(&journal_path, "product", vec![])?;
        let project = temp.path().join("project");
        std::fs::create_dir(&project)?;
        journal.link(&project, Some("test"))?;
        for folder in [&journal_path, &project] {
            let wrong = folder.join("accidental-export.jsonl");
            assert!(export_file(&journal, &wrong, None).is_err());
            assert!(!wrong.exists());
        }
        Ok(())
    }
}
