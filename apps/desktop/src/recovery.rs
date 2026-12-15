//! Library migration is owner-initiated. No IPC argument selects an arbitrary
//! upload source, restore destination, or filesystem path to open.
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLockReadGuard};

use anyhow::{Context, Result, ensure};
use rusty_knowledge::journal::{
    Journal,
    https::{Overview, Snapshot},
};
use rusty_knowledge::portable::{self, LocalReview, Policy, Preview};
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Manager, State, WebviewWindow};
use tauri_plugin_dialog::DialogExt;

use super::{CommandResult, DesktopState, run_blocking, write_json};

#[derive(Serialize, Deserialize)]
struct Entry {
    path: PathBuf,
    sha256: Option<String>,
}

#[derive(Serialize)]
pub(super) struct SavedLibrary {
    id: String,
    path: PathBuf,
    sha256: Option<String>,
    active: bool,
}

#[derive(Serialize)]
pub(super) struct Restoration {
    library: SavedLibrary,
    preview: Preview,
}

#[derive(Clone, Default)]
pub(super) struct LocalSnapshotSelection(Arc<Mutex<Option<SelectedSnapshot>>>);

struct SelectedSnapshot {
    path: PathBuf,
    digest: String,
}

#[derive(Serialize)]
pub(super) struct SnapshotFile {
    path: PathBuf,
    preview: Preview,
}

impl Entry {
    fn view(&self, index: usize, active: &Path) -> SavedLibrary {
        SavedLibrary {
            id: format!("library-{index}"),
            path: self.path.clone(),
            sha256: self.sha256.clone(),
            active: self.path == active,
        }
    }
}

fn journal() -> Result<Journal> {
    Journal::open(&Journal::default_directory()?)
}

impl DesktopState {
    fn current_root(&self, expected: Option<&Path>) -> Result<RwLockReadGuard<'_, PathBuf>> {
        let path = self
            .library
            .read()
            .map_err(|_| anyhow::anyhow!("Cannot read current library"))?;
        ensure!(
            expected.is_none_or(|value| value == path.as_path()) && path.canonicalize()? == *path,
            "The library changed. Review the open library again."
        );
        Ok(path)
    }

    fn catalog_path(&self) -> PathBuf {
        self.preferences.with_file_name("recovery-libraries.json")
    }

    fn catalog(&self, current: &Path) -> Result<Vec<Entry>> {
        let path = self.catalog_path();
        let mut entries: Vec<Entry> = match fs::symlink_metadata(&path) {
            Ok(meta) => {
                ensure!(
                    meta.is_file() && meta.len() <= super::MAX_SESSION_STORE_BYTES,
                    "Invalid library catalog"
                );
                serde_json::from_slice(&fs::read(path)?)
                    .context("Read the recovery library catalog")?
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(e) => return Err(e.into()),
        };
        if !entries.iter().any(|e| e.path == current) {
            entries.push(Entry {
                path: current.to_owned(),
                sha256: None,
            });
        }
        Ok(entries)
    }

    fn catalog_views(&self) -> Result<Vec<SavedLibrary>> {
        let current = self.current_root(None)?;
        Ok(self
            .catalog(&current)?
            .iter()
            .enumerate()
            .map(|(index, entry)| entry.view(index, &current))
            .collect())
    }

    fn remember_copy(&self, path: PathBuf, digest: String) -> Result<SavedLibrary> {
        let current = self.current_root(None)?;
        let store = self.catalog_path();
        fs::create_dir_all(store.parent().context("No library settings directory")?)?;
        let lock = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(store.with_extension("lock"))?;
        lock.try_lock()
            .context("Another library recovery is completing")?;
        let mut catalog = self.catalog(&current)?;
        let copy = Entry {
            path,
            sha256: Some(digest),
        };
        let view = copy.view(catalog.len(), &current);
        catalog.push(copy);
        ensure!(
            serde_json::to_vec(&catalog)?.len() as u64 <= super::MAX_SESSION_STORE_BYTES,
            "The recovery library catalog is full"
        );
        write_json(&store, &catalog)?;
        Ok(view)
    }

    fn switch_to(&self, id: &str, expected: &Path) -> Result<()> {
        let copy = self
            .catalog_views()?
            .into_iter()
            .find(|it| it.id == id && !it.active)
            .context("Choose an existing library from the recovery list")?;
        self.select_checked(&copy.path, Some(expected))?;
        Ok(())
    }
}

#[tauri::command]
pub(super) async fn recovery_overview(server_id: String) -> CommandResult<Overview> {
    run_blocking(move || journal()?.recovery_overview(&server_id)).await
}

#[tauri::command]
pub(super) async fn recovery_preview(
    app: AppHandle,
    library_path: PathBuf,
    policy: Policy,
) -> CommandResult<LocalReview> {
    run_blocking(move || {
        let state = app.state::<DesktopState>();
        let current = state.current_root(Some(&library_path))?;
        portable::review(&current, &policy)
    })
    .await
}

#[tauri::command]
pub(super) async fn recovery_publish(
    app: AppHandle,
    server_id: String,
    library_path: PathBuf,
    policy: Policy,
    reviewed_hash: String,
    base: Option<String>,
) -> CommandResult<Snapshot> {
    run_blocking(move || {
        let state = app.state::<DesktopState>();
        let current = state.current_root(Some(&library_path))?;
        journal()?.publish_library(
            &server_id,
            &current,
            &policy,
            &reviewed_hash,
            base.as_deref(),
        )
    })
    .await
}

#[tauri::command]
pub(super) async fn recovery_restore(
    app: AppHandle,
    server_id: String,
    snapshot: String,
) -> CommandResult<Restoration> {
    run_blocking(move || {
        restore_copy(&app, &snapshot, |copy| {
            journal()?.recover_library(&server_id, &snapshot, copy)
        })
    })
    .await
}

fn restore_copy(
    app: &AppHandle,
    digest: &str,
    build: impl FnOnce(&Path) -> Result<Preview>,
) -> Result<Restoration> {
    let root = app.path().app_local_data_dir()?.join("recovered-libraries");
    fs::create_dir_all(&root)?;
    ensure!(
        root.is_absolute() && root.canonicalize()? == root,
        "Invalid recovery storage"
    );
    // Random and private, with no path supplied by the WebView. Verify and
    // rebuild the separate copy before it can appear in the switcher.
    let mut builder = tempfile::Builder::new();
    builder.prefix("recovery-").rand_bytes(16);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(fs::Permissions::from_mode(0o700));
    }
    let stage = builder.tempdir_in(root)?;
    let copy = stage.path().join("library");
    let preview = build(&copy)?;
    ensure!(
        preview.content_sha256 == digest,
        "The recovered library does not match the reviewed snapshot"
    );
    let _dir = stage.keep();
    let library = app
        .state::<DesktopState>()
        .remember_copy(copy.clone(), digest.to_owned())
        .with_context(|| {
            format!(
                "Verified copy retained at {} but not added to the switcher",
                copy.display()
            )
        })?;
    Ok(Restoration { library, preview })
}

#[tauri::command]
pub(super) async fn recovery_export_local(
    app: AppHandle,
    window: WebviewWindow,
    library_path: PathBuf,
    policy: Policy,
    reviewed_hash: String,
) -> CommandResult<Option<SnapshotFile>> {
    run_blocking(move || {
        let dest = window
            .dialog()
            .file()
            .set_parent(&window)
            .set_title("Save a private library snapshot")
            .set_file_name("trusticanum-library.tc")
            .add_filter("Trusticanum library snapshot", &["tc"])
            .blocking_save_file();
        let Some(dest) = dest else {
            return Ok(None);
        };
        let path = dest.into_path()?;
        ensure!(path.to_str().is_some(), "Choose a UTF-8 snapshot path");
        let state = app.state::<DesktopState>();
        let current = state.current_root(Some(&library_path))?;
        let preview = portable::export_reviewed(&current, &policy, &path, &reviewed_hash)?;
        Ok(Some(SnapshotFile { path, preview }))
    })
    .await
}

#[tauri::command]
pub(super) async fn recovery_verify_local(
    window: WebviewWindow,
    selection: State<'_, LocalSnapshotSelection>,
) -> CommandResult<Option<SnapshotFile>> {
    let shared = selection.inner().0.clone();
    run_blocking(move || {
        // A second picker cannot race the previous review's restore. Drop the
        // reviewed input during selection and never accept a WebView path.
        let mut selected = shared
            .try_lock()
            .map_err(|_| anyhow::anyhow!("Wait for the current snapshot review"))?;
        *selected = None;
        let input = window
            .dialog()
            .file()
            .set_parent(&window)
            .set_title("Choose one library snapshot to verify")
            .add_filter("Trusticanum library snapshot", &["tc"])
            .blocking_pick_file();
        let Some(input) = input else {
            return Ok(None);
        };
        let path = input.into_path()?;
        ensure!(path.to_str().is_some(), "Choose a UTF-8 snapshot path");
        let preview = portable::verify(&path)?;
        *selected = Some(SelectedSnapshot {
            path: path.clone(),
            digest: preview.content_sha256.clone(),
        });
        Ok(Some(SnapshotFile { path, preview }))
    })
    .await
}

#[tauri::command]
pub(super) fn recovery_cancel_local(selection: State<'_, LocalSnapshotSelection>, digest: String) {
    if let Ok(mut selected) = selection.inner().0.try_lock()
        && selected.as_ref().is_some_and(|s| s.digest == digest)
    {
        *selected = None;
    }
}

#[tauri::command]
pub(super) async fn recovery_restore_local(
    app: AppHandle,
    selection: State<'_, LocalSnapshotSelection>,
    digest: String,
) -> CommandResult<Restoration> {
    let shared = selection.inner().0.clone();
    run_blocking(move || {
        let selected = {
            let mut active = shared
                .try_lock()
                .map_err(|_| anyhow::anyhow!("Wait for the current snapshot review"))?;
            ensure!(
                active.as_ref().is_some_and(|s| s.digest == digest),
                "The snapshot review expired. Verify the file again."
            );
            active.take().context("Verify the snapshot first")?
        };
        restore_copy(&app, &digest, |copy| {
            portable::restore_reviewed(&selected.path, copy, &digest)
        })
    })
    .await
}

#[tauri::command]
pub(super) async fn recovery_libraries(app: AppHandle) -> CommandResult<Vec<SavedLibrary>> {
    run_blocking(move || app.state::<DesktopState>().catalog_views()).await
}

#[tauri::command]
pub(super) async fn recovery_open(
    app: AppHandle,
    id: String,
    library_path: PathBuf,
) -> CommandResult<()> {
    run_blocking(move || app.state::<DesktopState>().switch_to(&id, &library_path)).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusty_knowledge::workspace::Workspace;
    use std::sync::{RwLock, atomic::AtomicBool};

    #[test]
    fn inspected_copy_is_separate_and_switch_is_reversible_and_guarded() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let original = tmp.path().join("original");
        let recovered = tmp.path().join("recovered");
        Workspace::init(&original)?;
        Workspace::init(&recovered)?;
        let state = DesktopState {
            library: RwLock::new(original.clone()),
            preferences: tmp.path().join("preferences/library.json"),
            importing_drop: AtomicBool::new(false),
        };
        let view = state.remember_copy(recovered.clone(), "a".repeat(64))?;
        assert!(!view.active);
        assert!(state.current_root(Some(&recovered)).is_err());
        assert!(state.switch_to(&view.id, &recovered).is_err());
        assert!(
            state
                .switch_to(recovered.to_str().unwrap(), &original)
                .is_err()
        );
        assert!(!state.preferences.exists());
        state.switch_to(&view.id, &original)?;
        assert_eq!(
            serde_json::from_slice::<PathBuf>(&fs::read(&state.preferences)?)?,
            recovered
        );
        let known = state.catalog_views()?;
        assert_eq!(known.len(), 2);
        assert!(!known[0].active && known[1].active);
        state.switch_to(&known[0].id, &recovered)?;
        fs::rename(&recovered, tmp.path().join("removed"))?;
        assert!(state.switch_to(&view.id, &original).is_err());
        assert!(!recovered.exists());
        assert_eq!(*state.current_root(None)?, original);
        Ok(())
    }
}
