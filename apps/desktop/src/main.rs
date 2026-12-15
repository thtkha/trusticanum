#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod history;
mod history_archive;
mod markdown_math;
mod recovery;
mod source_highlight;
mod team;
mod workspace_browser;

use std::collections::BTreeMap;
use std::fs;
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::RwLock;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Context, Result, ensure};
use rusty_knowledge::citations::{CitationTarget, remove_citation_from_draft};
use rusty_knowledge::git_evidence::{GitEvidence, GitExcerpt, GitPin, GitRepository};
use rusty_knowledge::journal::Journal;
use rusty_knowledge::library::{Document, PdfBacklink, Section};
use rusty_knowledge::project_tree::ProjectDirectoryEntry;
use rusty_knowledge::projects::{Project, ProjectContext, ProjectRecord, RecordInput, RecordKind};
use rusty_knowledge::search::SearchResponse;
use rusty_knowledge::semantic_job::{self, SemanticStatus};
use rusty_knowledge::workspace::{
    DocumentDetails, PdfDrawing, PdfDrawingInput, PdfEraseInput, PdfHighlight, PdfHighlightInput,
    Workspace,
};
use serde::Serialize;
use serde_json::Value;
use tauri::{
    AppHandle, DragDropEvent, Emitter, EventTarget, Manager, State, WebviewWindow, Window,
    WindowEvent, async_runtime, ipc::Response,
};
use tauri_plugin_dialog::{DialogExt, FilePath};

type CommandResult<T> = Result<T, String>;

const DESKTOP_SESSION: &str = "desktop";
const MAX_SESSION_STORE_BYTES: u64 = 2 * 1024 * 1024;

struct DesktopState {
    library: RwLock<PathBuf>,
    preferences: PathBuf,
    importing_drop: AtomicBool,
}

impl DesktopState {
    fn library_path(&self) -> CommandResult<PathBuf> {
        self.library
            .read()
            .map(|path| path.clone())
            .map_err(|_| "Could not read the active library".to_owned())
    }

    fn info(&self) -> Result<LibraryInfo> {
        let mut active = self
            .library
            .write()
            .map_err(|_| anyhow::anyhow!("Could not read the active library"))?;
        let workspace = open_or_init(&active)?;
        let info = LibraryInfo::load(&workspace, self.session(&workspace)?)?;
        if !cfg!(test) {
            let _ = semantic_job::start(workspace.root());
        }
        *active = workspace.root().to_path_buf();
        Ok(info)
    }

    fn select(&self, path: &Path) -> Result<LibraryInfo> {
        self.select_checked(path, None)
    }

    fn select_checked(&self, path: &Path, expected: Option<&Path>) -> Result<LibraryInfo> {
        let mut active = self
            .library
            .write()
            .map_err(|_| anyhow::anyhow!("Could not update the active library"))?;
        let workspace = if let Some(expected) = expected {
            ensure!(
                *active == expected && !self.importing_drop.load(Ordering::Acquire),
                "The open library changed or is importing. Review the switch again."
            );
            // Opening an inspected copy should never re-create a missing library.
            ensure!(path.canonicalize()? == path, "The library location changed");
            Workspace::open(path)?
        } else {
            open_or_init(path)?
        };
        let info = LibraryInfo::load(&workspace, self.session(&workspace)?)?;
        if !cfg!(test) {
            let _ = semantic_job::start(workspace.root());
        }
        write_json(&self.preferences, workspace.root()).context("Save the selected library")?;
        *active = workspace.root().to_path_buf();
        Ok(info)
    }

    fn session(&self, workspace: &Workspace) -> Result<Option<Value>> {
        if let Some(session) = workspace.get_session(DESKTOP_SESSION)? {
            return Ok(Some(session));
        }
        let store = self.preferences.with_file_name("workspace-sessions.json");
        Ok(read_sessions(&store).ok().and_then(|mut sessions| {
            workspace
                .root()
                .to_str()
                .and_then(|path| sessions.remove(path))
        }))
    }

    fn save_session(&self, library_path: &str, session: Value) -> Result<()> {
        // Hold the library guard through publication so a late save can never
        // write on behalf of a different active library.
        let active = self
            .library
            .read()
            .map_err(|_| anyhow::anyhow!("Could not read the active library"))?;
        if active.to_str() != Some(library_path) {
            return Ok(());
        }

        Workspace::open(&active)?.save_session(DESKTOP_SESSION, session)
    }

    fn read_session_for(&self, library_path: &str) -> Result<Option<Value>> {
        let active = self
            .library
            .read()
            .map_err(|_| anyhow::anyhow!("Could not read the active library"))?;
        if active.to_str() != Some(library_path) {
            return Ok(None);
        }
        self.session(&Workspace::open(&active)?)
    }

    fn for_semantic_library<T>(
        &self,
        library_path: &str,
        action: impl FnOnce(&Path) -> Result<T>,
    ) -> Result<T> {
        let active = self
            .library
            .read()
            .map_err(|_| anyhow::anyhow!("Could not read the active library"))?;
        ensure!(
            active.to_str() == Some(library_path),
            "The selected library changed"
        );
        action(&active)
    }
}

fn read_sessions(path: &Path) -> Result<BTreeMap<String, Value>> {
    let file = match fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(BTreeMap::new()),
        Err(error) => return Err(error.into()),
    };
    let mut bytes = Vec::new();
    file.take(MAX_SESSION_STORE_BYTES + 1)
        .read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 <= MAX_SESSION_STORE_BYTES,
        "The workspace session store exceeds the size limit"
    );
    Ok(serde_json::from_slice(&bytes).unwrap_or_default())
}

fn write_json(path: &Path, data: &(impl Serialize + ?Sized)) -> Result<()> {
    let parent = path
        .parent()
        .context("Desktop settings directory is unavailable")?;
    fs::create_dir_all(parent)?;
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    serde_json::to_writer(&mut file, data)?;
    file.flush()?;
    file.as_file().sync_all()?;
    file.persist(path)?;
    #[cfg(unix)]
    fs::File::open(parent)?.sync_all()?;
    Ok(())
}

#[derive(Serialize)]
struct LibraryInfo {
    path: String,
    documents: Vec<Document>,
    collections: Vec<String>,
    session: Option<Value>,
}

impl LibraryInfo {
    fn load(workspace: &Workspace, session: Option<Value>) -> Result<Self> {
        Ok(Self {
            path: workspace.root().display().to_string(),
            documents: workspace.list()?,
            collections: workspace.collections()?,
            session,
        })
    }
}

#[derive(Clone, Default, Serialize)]
struct ImportResult {
    documents: Vec<Document>,
    errors: Vec<String>,
}

#[derive(Clone, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
enum FileDropEvent {
    Hover {
        count: usize,
    },
    Leave,
    Importing {
        library_path: String,
        count: usize,
    },
    Finished {
        library_path: String,
        result: CommandResult<ImportResult>,
    },
    Rejected {
        message: &'static str,
    },
}

fn emit_file_drop(window: &Window, event: FileDropEvent) {
    let _ = window.emit_to(
        EventTarget::labeled(window.label()),
        "workspace-file-drop",
        event,
    );
}

fn handle_file_drop(window: &Window, event: &DragDropEvent) {
    match event {
        DragDropEvent::Enter { paths, .. } if !paths.is_empty() => {
            emit_file_drop(window, FileDropEvent::Hover { count: paths.len() });
        }
        DragDropEvent::Leave => emit_file_drop(window, FileDropEvent::Leave),
        DragDropEvent::Drop { paths, .. } if paths.is_empty() => {
            emit_file_drop(window, FileDropEvent::Leave);
        }
        DragDropEvent::Drop { paths, .. } => {
            let state = window.state::<DesktopState>();
            let Ok(library) = state.library.try_read().map(|path| path.clone()) else {
                emit_file_drop(
                    window,
                    FileDropEvent::Rejected {
                        message: "Wait for the library to finish opening, then drop the files again.",
                    },
                );
                return;
            };
            if state.importing_drop.swap(true, Ordering::AcqRel) {
                emit_file_drop(
                    window,
                    FileDropEvent::Rejected {
                        message: "Wait for the current import to finish, then drop the files again.",
                    },
                );
                return;
            }
            let library_path = library.display().to_string();
            emit_file_drop(
                window,
                FileDropEvent::Importing {
                    library_path: library_path.clone(),
                    count: paths.len(),
                },
            );
            let window = window.clone();
            let paths = paths.clone();
            async_runtime::spawn(async move {
                let result = run_blocking(move || {
                    import_selection(&library, paths.into_iter().map(FilePath::Path), true, None)
                })
                .await;
                emit_file_drop(
                    &window,
                    FileDropEvent::Finished {
                        library_path,
                        result,
                    },
                );
                window
                    .state::<DesktopState>()
                    .importing_drop
                    .store(false, Ordering::Release);
            });
        }
        _ => {}
    }
}

fn open_or_init(path: &Path) -> Result<Workspace> {
    if path.join("library.sqlite").try_exists()? {
        Workspace::open_or_upgrade(path)
    } else {
        Workspace::init(path)
    }
}

async fn run_blocking<T: Send + 'static>(
    operation: impl FnOnce() -> Result<T> + Send + 'static,
) -> CommandResult<T> {
    async_runtime::spawn_blocking(operation)
        .await
        .map_err(|error| error.to_string())?
        .map_err(|error| format!("{error:#}"))
}

async fn in_workspace<T: Send + 'static>(
    state: &DesktopState,
    operation: impl FnOnce(Workspace) -> Result<T> + Send + 'static,
) -> CommandResult<T> {
    let path = state.library_path()?;
    run_blocking(move || operation(Workspace::open(&path)?.with_automatic_semantic_index())).await
}

#[tauri::command]
async fn library_info(app: AppHandle) -> CommandResult<LibraryInfo> {
    run_blocking(move || app.state::<DesktopState>().info()).await
}

#[tauri::command]
async fn open_library(window: WebviewWindow) -> CommandResult<Option<LibraryInfo>> {
    run_blocking(move || {
        let selected = window
            .dialog()
            .file()
            .set_parent(&window)
            .set_title("Choose or create a knowledge library folder")
            .blocking_pick_folder();
        let Some(selected) = selected else {
            return Ok(None);
        };
        let info = window
            .state::<DesktopState>()
            .select(&selected.into_path()?)?;
        Ok(Some(info))
    })
    .await
}

#[tauri::command]
async fn list_documents(state: State<'_, DesktopState>) -> CommandResult<Vec<Document>> {
    in_workspace(&state, |workspace| workspace.list()).await
}

#[tauri::command]
async fn remove_document(state: State<'_, DesktopState>, document_id: String) -> CommandResult<()> {
    in_workspace(&state, move |workspace| {
        workspace.remove_document(&document_id)
    })
    .await
}

#[tauri::command]
async fn create_collection(
    state: State<'_, DesktopState>,
    name: String,
) -> CommandResult<Vec<String>> {
    in_workspace(&state, move |workspace| workspace.create_collection(&name)).await
}

#[tauri::command]
async fn add_to_collection(
    state: State<'_, DesktopState>,
    document_id: String,
    name: String,
) -> CommandResult<Document> {
    in_workspace(&state, move |workspace| {
        workspace.add_to_collection(&document_id, &name)
    })
    .await
}

#[tauri::command]
async fn add_tag(
    state: State<'_, DesktopState>,
    document_id: String,
    name: String,
) -> CommandResult<Document> {
    in_workspace(&state, move |workspace| {
        workspace.add_tag(&document_id, &name)
    })
    .await
}

#[tauri::command]
async fn pdf_backlinks(
    state: State<'_, DesktopState>,
    document_id: String,
) -> CommandResult<Vec<PdfBacklink>> {
    in_workspace(&state, move |workspace| {
        workspace.pdf_backlinks(&document_id)
    })
    .await
}

#[tauri::command]
async fn save_workspace_session(
    app: AppHandle,
    library_path: String,
    session: Value,
) -> CommandResult<()> {
    run_blocking(move || {
        app.state::<DesktopState>()
            .save_session(&library_path, session)
    })
    .await
}

#[tauri::command]
async fn read_workspace_session(
    app: AppHandle,
    library_path: String,
) -> CommandResult<Option<Value>> {
    run_blocking(move || app.state::<DesktopState>().read_session_for(&library_path)).await
}

#[tauri::command]
async fn list_projects(state: State<'_, DesktopState>) -> CommandResult<Vec<Project>> {
    in_workspace(&state, |workspace| workspace.list_projects()).await
}

#[tauri::command]
async fn set_project_archived(
    state: State<'_, DesktopState>,
    project_id: String,
    archived: bool,
    expected_folder: Option<String>,
    expected_folders: Option<Vec<String>>,
) -> CommandResult<Project> {
    in_workspace(&state, move |workspace| {
        let activity = archived.then(Journal::default_directory).transpose()?;
        let folders = expected_folders.unwrap_or_else(|| expected_folder.into_iter().collect());
        workspace.set_project_archived_folders_on_device(
            &project_id,
            archived,
            &folders,
            activity.as_deref(),
        )
    })
    .await
}

#[tauri::command]
async fn remove_project(state: State<'_, DesktopState>, project_id: String) -> CommandResult<()> {
    in_workspace(&state, move |workspace| {
        workspace.remove_project_on_device(&project_id, Some(&Journal::default_directory()?))
    })
    .await
}

#[tauri::command]
async fn list_git_repositories(
    state: State<'_, DesktopState>,
    project_id: String,
) -> CommandResult<Vec<GitRepository>> {
    in_workspace(&state, move |workspace| {
        workspace.list_git_repositories(&project_id)
    })
    .await
}

#[tauri::command]
async fn link_git_repository(
    state: State<'_, DesktopState>,
    project_id: String,
    path: String,
) -> CommandResult<GitRepository> {
    in_workspace(&state, move |workspace| {
        workspace.link_git_repository(&project_id, Path::new(&path), None)
    })
    .await
}

#[tauri::command]
async fn pin_git_evidence(
    state: State<'_, DesktopState>,
    project_id: String,
    input: GitPin,
) -> CommandResult<GitEvidence> {
    in_workspace(&state, move |workspace| {
        workspace.pin_git_evidence(&project_id, input, None)
    })
    .await
}

#[tauri::command]
async fn open_git_evidence(
    state: State<'_, DesktopState>,
    project_id: String,
    reference: String,
) -> CommandResult<GitExcerpt> {
    in_workspace(&state, move |workspace| {
        workspace.open_git_evidence(&project_id, &reference)
    })
    .await
}

#[tauri::command]
async fn create_project(
    state: State<'_, DesktopState>,
    title: String,
    brief: String,
    working_directory: String,
) -> CommandResult<Project> {
    in_workspace(&state, move |workspace| {
        workspace.create_project_with_directory(
            &title,
            &brief,
            Some(Path::new(&working_directory)),
            None,
        )
    })
    .await
}

#[tauri::command]
async fn choose_project_directory(window: WebviewWindow) -> CommandResult<Option<String>> {
    run_blocking(move || {
        window
            .dialog()
            .file()
            .set_parent(&window)
            .set_title("Choose an existing project directory")
            .blocking_pick_folder()
            .map(|selected| {
                selected
                    .into_path()?
                    .canonicalize()
                    .context("Open the selected project directory")?
                    .into_os_string()
                    .into_string()
                    .map_err(|_| anyhow::anyhow!("The project directory path must be UTF-8"))
            })
            .transpose()
    })
    .await
}

#[tauri::command]
async fn open_project_directory(
    state: State<'_, DesktopState>,
    project_id: String,
    folder: Option<String>,
) -> CommandResult<()> {
    in_workspace(&state, move |workspace| {
        let path = workspace.project_working_folder_path(&project_id, folder.as_deref(), None)?;
        let program = if cfg!(target_os = "macos") {
            "open"
        } else if cfg!(target_os = "windows") {
            "explorer.exe"
        } else {
            "xdg-open"
        };
        let mut command = rusty_knowledge::host::command(program)?;
        command.arg(path).stdin(Stdio::null());
        let mut child = command.spawn().context("Start the desktop file manager")?;
        async_runtime::spawn_blocking(move || {
            let _ = child.wait();
        });
        Ok(())
    })
    .await
}

#[tauri::command]
async fn set_project_directory(
    state: State<'_, DesktopState>,
    project_id: String,
    working_directory: Option<String>,
) -> CommandResult<Project> {
    in_workspace(&state, move |workspace| {
        workspace.set_project_directory_on_device(
            &project_id,
            working_directory.as_deref().map(Path::new),
            None,
            Some(&Journal::default_directory()?),
        )
    })
    .await
}

#[tauri::command]
async fn add_project_folder(
    state: State<'_, DesktopState>,
    project_id: String,
    folder: String,
) -> CommandResult<Project> {
    in_workspace(&state, move |workspace| {
        workspace.add_project_folder(
            &project_id,
            Path::new(&folder),
            None,
            Some(&Journal::default_directory()?),
        )
    })
    .await
}

#[tauri::command]
async fn remove_project_folder(
    state: State<'_, DesktopState>,
    project_id: String,
    folder: String,
) -> CommandResult<Project> {
    in_workspace(&state, move |workspace| {
        workspace.remove_project_folder_on_device(
            &project_id,
            &folder,
            None,
            Some(&Journal::default_directory()?),
        )
    })
    .await
}

#[tauri::command]
async fn suggest_projects_for_folder(
    state: State<'_, DesktopState>,
    folder: String,
) -> CommandResult<Vec<Project>> {
    in_workspace(&state, move |workspace| {
        workspace.suggest_projects_for_folder(Path::new(&folder))
    })
    .await
}

#[tauri::command]
async fn list_project_documents(
    state: State<'_, DesktopState>,
    project_id: String,
) -> CommandResult<Vec<Document>> {
    in_workspace(&state, move |workspace| {
        workspace.list_project_documents(&project_id)
    })
    .await
}

#[tauri::command]
async fn list_project_directory(
    state: State<'_, DesktopState>,
    project_id: String,
    directory: Option<String>,
    folder: Option<String>,
) -> CommandResult<Vec<ProjectDirectoryEntry>> {
    in_workspace(&state, move |workspace| {
        workspace.list_project_directory_at(
            &project_id,
            folder.as_deref(),
            directory.as_deref(),
            None,
        )
    })
    .await
}

#[tauri::command]
async fn read_project_file(
    state: State<'_, DesktopState>,
    project_id: String,
    path: String,
    folder: Option<String>,
) -> CommandResult<source_highlight::HighlightedPreview> {
    in_workspace(&state, move |workspace| {
        let preview =
            workspace.read_project_file_at(&project_id, folder.as_deref(), &path, None)?;
        Ok(source_highlight::HighlightedPreview::new(
            Path::new(&path),
            preview,
        ))
    })
    .await
}

#[tauri::command]
async fn register_project_file(
    state: State<'_, DesktopState>,
    project_id: String,
    path: String,
    collection: Option<String>,
    folder: Option<String>,
) -> CommandResult<Document> {
    in_workspace(&state, move |workspace| {
        workspace.register_project_file_at(
            &project_id,
            folder.as_deref(),
            &path,
            collection.as_deref(),
            None,
        )
    })
    .await
}

#[tauri::command]
async fn set_project_document(
    state: State<'_, DesktopState>,
    project_id: String,
    document_id: String,
    attached: bool,
) -> CommandResult<()> {
    in_workspace(&state, move |workspace| {
        workspace.set_project_document(&project_id, &document_id, attached)?;
        Ok(())
    })
    .await
}

#[tauri::command]
async fn list_project_records(
    state: State<'_, DesktopState>,
    project_id: String,
    offset: usize,
    limit: usize,
) -> CommandResult<Vec<ProjectRecord>> {
    in_workspace(&state, move |workspace| {
        workspace.list_project_records(&project_id, offset, limit)
    })
    .await
}

#[tauri::command]
async fn get_project_record(
    state: State<'_, DesktopState>,
    project_id: String,
    record_id: String,
    version_id: Option<String>,
) -> CommandResult<ProjectRecord> {
    in_workspace(&state, move |workspace| {
        workspace.get_project_record(&project_id, &record_id, version_id.as_deref())
    })
    .await
}

#[tauri::command]
async fn list_project_record_versions(
    state: State<'_, DesktopState>,
    project_id: String,
    record_id: String,
) -> CommandResult<Vec<ProjectRecord>> {
    in_workspace(&state, move |workspace| {
        workspace.list_project_record_versions(&project_id, &record_id)
    })
    .await
}

#[tauri::command]
async fn record_project(
    state: State<'_, DesktopState>,
    project_id: String,
    kind: RecordKind,
    input: RecordInput,
    actor: String,
) -> CommandResult<ProjectRecord> {
    in_workspace(&state, move |workspace| {
        workspace.record_project(&project_id, kind, input, &actor)
    })
    .await
}

#[tauri::command]
async fn get_project_context(
    state: State<'_, DesktopState>,
    project_id: String,
    query: String,
    revision: Option<String>,
    limit: usize,
) -> CommandResult<ProjectContext> {
    in_workspace(&state, move |workspace| {
        workspace.get_project_context(&project_id, &query, revision.as_deref(), limit)
    })
    .await
}

#[tauri::command]
async fn compose_citation(
    state: State<'_, DesktopState>,
    pdf_id: String,
    version_id: String,
    target: CitationTarget,
    content: String,
) -> CommandResult<String> {
    in_workspace(&state, move |workspace| {
        workspace.compose_citation(&pdf_id, &version_id, target, &content)
    })
    .await
}

#[tauri::command]
async fn compose_remove_citation(content: String, citation_start: usize) -> CommandResult<String> {
    run_blocking(move || remove_citation_from_draft(&content, citation_start)).await
}

#[tauri::command]
async fn inspect_document(
    state: State<'_, DesktopState>,
    document_id: String,
) -> CommandResult<DocumentDetails> {
    in_workspace(&state, move |workspace| workspace.inspect(&document_id)).await
}

fn import_selection(
    library: &Path,
    selection: impl IntoIterator<Item = FilePath>,
    register: bool,
    project_id: Option<&str>,
) -> Result<ImportResult> {
    let mut workspace = Workspace::open(library)?;
    if !cfg!(test) {
        workspace = workspace.with_automatic_semantic_index();
    }
    if let Some(project_id) = project_id {
        workspace.get_project(project_id)?;
    }
    let mut result = ImportResult::default();
    for selected in selection {
        let display = selected.to_string();
        let document = (|| {
            let path = selected.into_path()?;
            if register {
                return workspace.register_file(&path, None);
            }
            ensure!(
                path.metadata()?.is_file(),
                "Choose individual files to import"
            );
            workspace.import_file(&path)
        })();
        match document {
            Ok(document) => {
                if let Some(project_id) = project_id
                    && let Err(error) =
                        workspace.set_project_document(project_id, &document.id, true)
                {
                    result.errors.push(format!(
                        "{display}: Registered but could not attach to project: {error:#}"
                    ));
                }
                result.documents.push(document);
            }
            Err(error) => result.errors.push(format!("{display}: {error:#}")),
        }
    }
    Ok(result)
}

#[tauri::command]
async fn import_files(
    window: WebviewWindow,
    state: State<'_, DesktopState>,
) -> CommandResult<ImportResult> {
    let path = state.library_path()?;
    run_blocking(move || {
        let Some(selected) = pick_document_files(&window, "Import documents", None) else {
            return Ok(ImportResult::default());
        };
        import_selection(&path, selected, false, None)
    })
    .await
}

fn pick_document_files(
    window: &WebviewWindow,
    title: &str,
    directory: Option<&Path>,
) -> Option<Vec<FilePath>> {
    let dialog = window
        .dialog()
        .file()
        .set_parent(window)
        .set_title(title)
        .add_filter(
            "Documents",
            &["pdf", "md", "markdown", "txt", "text", "html", "htm"],
        );
    let dialog = if let Some(directory) = directory.filter(|directory| directory.is_dir()) {
        dialog.set_directory(directory)
    } else {
        dialog
    };
    dialog.blocking_pick_files()
}

#[tauri::command]
async fn register_files(
    window: WebviewWindow,
    state: State<'_, DesktopState>,
    project_id: Option<String>,
) -> CommandResult<ImportResult> {
    let path = state.library_path()?;
    run_blocking(move || {
        let directory = if let Some(project_id) = project_id.as_deref() {
            Workspace::open(&path)?
                .get_project(project_id)?
                .working_folders
                .into_iter()
                .next()
        } else {
            None
        };
        let Some(selected) = pick_document_files(
            &window,
            "Register documents",
            directory.as_deref().map(Path::new),
        ) else {
            return Ok(ImportResult::default());
        };
        import_selection(&path, selected, true, project_id.as_deref())
    })
    .await
}

#[tauri::command]
async fn register_paths(
    state: State<'_, DesktopState>,
    paths: Vec<String>,
    project_id: Option<String>,
) -> CommandResult<ImportResult> {
    let library = state.library_path()?;
    run_blocking(move || {
        import_selection(
            &library,
            paths
                .into_iter()
                .map(|path| FilePath::Path(PathBuf::from(path))),
            true,
            project_id.as_deref(),
        )
    })
    .await
}

#[tauri::command]
async fn refresh_registered_file(
    state: State<'_, DesktopState>,
    document_id: String,
) -> CommandResult<Document> {
    in_workspace(&state, move |workspace| {
        workspace.refresh_registered_file(&document_id, None)
    })
    .await
}

#[tauri::command]
async fn relink_registered_file(
    state: State<'_, DesktopState>,
    document_id: String,
    path: String,
) -> CommandResult<Document> {
    in_workspace(&state, move |workspace| {
        workspace.relink_registered_file(&document_id, Path::new(&path), None)
    })
    .await
}

#[tauri::command]
async fn import_paper(
    state: State<'_, DesktopState>,
    identifier: String,
) -> CommandResult<Document> {
    in_workspace(&state, move |workspace| workspace.import_paper(&identifier)).await
}

#[tauri::command]
async fn create_note(state: State<'_, DesktopState>, title: String) -> CommandResult<Document> {
    in_workspace(&state, move |workspace| workspace.create_note(&title)).await
}

#[tauri::command]
async fn get_note(
    state: State<'_, DesktopState>,
    document_id: String,
    version_id: String,
) -> CommandResult<String> {
    in_workspace(&state, move |workspace| {
        workspace.get_note(&document_id, &version_id)
    })
    .await
}

#[tauri::command]
async fn save_note(
    state: State<'_, DesktopState>,
    document_id: String,
    expected_version_id: String,
    content: String,
) -> CommandResult<Document> {
    in_workspace(&state, move |workspace| {
        workspace.save_note(&document_id, &expected_version_id, &content)
    })
    .await
}

#[tauri::command]
async fn read_pdf(
    state: State<'_, DesktopState>,
    document_id: String,
    version_id: String,
) -> CommandResult<Response> {
    in_workspace(&state, move |workspace| {
        workspace
            .read_pdf(&document_id, &version_id)
            .map(Response::new)
    })
    .await
}

#[tauri::command]
async fn list_pdf_highlights(
    state: State<'_, DesktopState>,
    document_id: String,
    version_id: String,
) -> CommandResult<Vec<PdfHighlight>> {
    in_workspace(&state, move |workspace| {
        workspace.list_pdf_highlights(&document_id, &version_id)
    })
    .await
}

#[tauri::command]
async fn create_pdf_highlight(
    state: State<'_, DesktopState>,
    document_id: String,
    version_id: String,
    input: PdfHighlightInput,
) -> CommandResult<PdfHighlight> {
    in_workspace(&state, move |workspace| {
        workspace.create_pdf_highlight(&document_id, &version_id, input)
    })
    .await
}

#[tauri::command]
async fn update_pdf_highlight_note(
    state: State<'_, DesktopState>,
    document_id: String,
    version_id: String,
    highlight_id: String,
    note: Option<String>,
) -> CommandResult<()> {
    in_workspace(&state, move |workspace| {
        workspace.update_pdf_highlight_note(
            &document_id,
            &version_id,
            &highlight_id,
            note.as_deref(),
        )
    })
    .await
}

#[tauri::command]
async fn remove_pdf_highlight(
    state: State<'_, DesktopState>,
    document_id: String,
    version_id: String,
    highlight_id: String,
) -> CommandResult<()> {
    in_workspace(&state, move |workspace| {
        workspace.remove_pdf_highlight(&document_id, &version_id, &highlight_id)
    })
    .await
}

#[tauri::command]
async fn list_pdf_drawings(
    state: State<'_, DesktopState>,
    document_id: String,
    version_id: String,
) -> CommandResult<Vec<PdfDrawing>> {
    in_workspace(&state, move |workspace| {
        workspace.list_pdf_drawings(&document_id, &version_id)
    })
    .await
}

#[tauri::command]
async fn create_pdf_drawing(
    state: State<'_, DesktopState>,
    document_id: String,
    version_id: String,
    input: PdfDrawingInput,
) -> CommandResult<PdfDrawing> {
    in_workspace(&state, move |workspace| {
        workspace.create_pdf_drawing(&document_id, &version_id, input)
    })
    .await
}

#[tauri::command]
async fn erase_pdf_marks(
    state: State<'_, DesktopState>,
    document_id: String,
    version_id: String,
    input: PdfEraseInput,
) -> CommandResult<()> {
    in_workspace(&state, move |workspace| {
        workspace.erase_pdf_marks(&document_id, &version_id, input)
    })
    .await
}

#[tauri::command]
async fn read_preview(
    state: State<'_, DesktopState>,
    document_id: String,
    version_id: String,
) -> CommandResult<Vec<Section>> {
    in_workspace(&state, move |workspace| {
        workspace.read_preview(&document_id, &version_id)
    })
    .await
}

#[tauri::command]
async fn render_markdown_math(
    formulas: Vec<markdown_math::Formula>,
) -> CommandResult<Vec<Option<String>>> {
    run_blocking(move || markdown_math::render(&formulas)).await
}

#[tauri::command]
async fn search(
    state: State<'_, DesktopState>,
    query: String,
    limit: usize,
    project_id: Option<String>,
) -> CommandResult<SearchResponse> {
    in_workspace(&state, move |workspace| {
        if let Some(project_id) = project_id {
            workspace.search_project(&project_id, &query, limit)
        } else {
            workspace.search(&query, limit)
        }
    })
    .await
}

#[tauri::command]
async fn semantic_status(app: AppHandle, library_path: String) -> CommandResult<SemanticStatus> {
    run_blocking(move || {
        app.state::<DesktopState>()
            .for_semantic_library(&library_path, semantic_job::status)
    })
    .await
}

fn main() {
    if let Some(result) = semantic_job::worker_if_requested() {
        if let Err(error) = result {
            eprintln!("Semantic indexing failed: {error:#}");
            std::process::exit(1);
        }
        return;
    }
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .manage(history_archive::ArchiveSelection::default())
        .manage(recovery::LocalSnapshotSelection::default())
        .setup(|app| {
            let preferences = app.path().app_config_dir()?.join("library.json");
            let appimage = cfg!(target_os = "linux") && std::env::var_os("APPIMAGE").is_some();
            let configured_library = std::env::var_os("TRUSTICANUM_LIBRARY")
                .filter(|path| !path.is_empty())
                .or_else(|| std::env::var_os("RUSTY_KNOWLEDGE_LIBRARY"))
                .map(PathBuf::from)
                .map(|path| {
                    // AppRun can change the working directory inside the image.
                    if appimage
                        && path.is_relative()
                        && let Some(original_dir) = std::env::var_os("OWD")
                    {
                        return PathBuf::from(original_dir).join(path);
                    }
                    path
                })
                .or_else(|| {
                    fs::read(&preferences)
                        .ok()
                        .and_then(|data| serde_json::from_slice(&data).ok())
                });
            let library = match configured_library {
                Some(path) => path,
                None => app.path().app_local_data_dir()?.join("library"),
            };
            app.manage(DesktopState {
                library: RwLock::new(library),
                preferences,
                importing_drop: AtomicBool::new(false),
            });
            async_runtime::spawn_blocking(|| {
                if let Err(error) = history::resume_sync() {
                    eprintln!("Automatic sync did not resume: {error:#}");
                }
            });
            Ok(())
        })
        .on_window_event(|window, event| {
            if window.label() == "main"
                && let WindowEvent::DragDrop(event) = event
            {
                handle_file_drop(window, event);
            }
        })
        .invoke_handler(tauri::generate_handler![
            library_info,
            open_library,
            list_documents,
            remove_document,
            create_collection,
            add_to_collection,
            add_tag,
            pdf_backlinks,
            save_workspace_session,
            read_workspace_session,
            list_projects,
            set_project_archived,
            remove_project,
            list_git_repositories,
            link_git_repository,
            pin_git_evidence,
            open_git_evidence,
            create_project,
            choose_project_directory,
            open_project_directory,
            set_project_directory,
            add_project_folder,
            remove_project_folder,
            suggest_projects_for_folder,
            list_project_documents,
            list_project_directory,
            read_project_file,
            register_project_file,
            set_project_document,
            list_project_records,
            get_project_record,
            list_project_record_versions,
            record_project,
            get_project_context,
            compose_citation,
            compose_remove_citation,
            inspect_document,
            import_files,
            register_files,
            register_paths,
            refresh_registered_file,
            relink_registered_file,
            import_paper,
            create_note,
            get_note,
            save_note,
            read_pdf,
            list_pdf_highlights,
            create_pdf_highlight,
            update_pdf_highlight_note,
            remove_pdf_highlight,
            list_pdf_drawings,
            create_pdf_drawing,
            erase_pdf_marks,
            read_preview,
            render_markdown_math,
            search,
            semantic_status,
            team::team_session,
            team::team_saved,
            team::team_browser_workspace,
            team::team_review_browser_origin,
            team::team_open_in_browser,
            team::team_forget,
            team::team_preview,
            team::team_claim,
            team::team_request,
            team::team_logout,
            team::team_prepare_evidence,
            history::history_status,
            history::history_pairing,
            history::history_open_workspace,
            history::history_exclusion_preview,
            history::history_exclude_folder,
            history::history_remove_exclusion,
            history_archive::history_archive_export,
            history_archive::history_archive_review,
            history_archive::history_archive_cancel,
            history_archive::history_archive_import,
            history::history_pair_preview,
            history::history_pair_confirm,
            history::history_action,
            history::recall_evidence,
            history::project_handoff,
            history::handoff_version,
            history::recall_cache_project,
            history::transcript_review,
            history::transcript_import,
            history::history_list,
            history::history_get,
            recovery::recovery_overview,
            recovery::recovery_preview,
            recovery::recovery_publish,
            recovery::recovery_restore,
            recovery::recovery_export_local,
            recovery::recovery_verify_local,
            recovery::recovery_cancel_local,
            recovery::recovery_restore_local,
            recovery::recovery_libraries,
            recovery::recovery_open,
        ])
        .run(tauri::generate_context!())
        .expect("Could not run Trusticanum");
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn sessions_survive_restart_and_stay_scoped_to_the_active_library() -> Result<()> {
        let config = tempfile::tempdir()?;
        let first = config.path().join("first");
        let second = config.path().join("second");
        let first_library = Workspace::init(&first)?;
        let second_library = Workspace::init(&second)?;
        let preferences = config.path().join("preferences/library.json");
        let state = DesktopState {
            library: RwLock::new(first.clone()),
            preferences: preferences.clone(),
            importing_drop: AtomicBool::new(false),
        };
        let saved_first = json!({"page": 2});
        let saved_second = json!({"page": 7});
        state.save_session(first.to_str().unwrap(), saved_first.clone())?;
        *state.library.write().unwrap() = second.clone();
        state.save_session(first.to_str().unwrap(), json!({"page": 99}))?;
        state.save_session(second.to_str().unwrap(), saved_second.clone())?;
        drop(state);

        let reopened = DesktopState {
            library: RwLock::new(first.clone()),
            preferences,
            importing_drop: AtomicBool::new(false),
        };
        assert_eq!(reopened.session(&first_library)?, Some(saved_first));
        assert_eq!(reopened.session(&second_library)?, Some(saved_second));
        let shared_session = json!({"page": 8});
        first_library.save_session(DESKTOP_SESSION, shared_session.clone())?;
        assert_eq!(
            reopened.read_session_for(first.to_str().unwrap())?,
            Some(shared_session)
        );
        Ok(())
    }

    #[test]
    fn malformed_sessions_do_not_prevent_saving_new_layouts() -> Result<()> {
        let config = tempfile::tempdir()?;
        let path = config.path().join("library");
        let workspace = Workspace::init(&path)?;
        let state = DesktopState {
            library: RwLock::new(path.clone()),
            preferences: config.path().join("library.json"),
            importing_drop: AtomicBool::new(false),
        };
        fs::write(config.path().join("workspace-sessions.json"), b"{")?;
        assert!(state.session(&workspace)?.is_none());
        assert!(
            state
                .save_session(path.to_str().unwrap(), json!([]))
                .is_err()
        );
        let session = json!({"page": 1});
        state.save_session(path.to_str().unwrap(), session.clone())?;
        assert_eq!(state.session(&workspace)?, Some(session));
        Ok(())
    }

    #[test]
    fn import_selection_keeps_supported_files_in_a_mixed_batch() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let library = directory.path().join("library");
        Workspace::init(&library)?;
        let folder = directory.path().join("folder.md");
        fs::create_dir(&folder)?;
        let unsupported = directory.path().join("archive.zip");
        fs::write(&unsupported, b"unsupported")?;
        let note = directory.path().join("field notes.md");
        fs::write(&note, b"# Field notes\n\nDrop verification quartz")?;

        let imported = import_selection(
            &library,
            [folder, unsupported, note].into_iter().map(FilePath::Path),
            false,
            None,
        )?;
        assert_eq!(imported.documents.len(), 1);
        assert!(imported.documents[0].managed);
        assert_eq!(imported.errors.len(), 2);
        assert!(imported.errors[0].contains("Choose individual files to import"));
        assert!(imported.errors[1].contains("archive.zip"));

        let reopened = Workspace::open(&library)?;
        assert_eq!(reopened.list()?[0].id, imported.documents[0].id);
        assert_eq!(
            reopened.search("quartz", 5)?.results[0].document_id,
            imported.documents[0].id
        );
        Ok(())
    }

    #[test]
    fn registering_from_a_project_attaches_a_document_outside_its_directory() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let library = directory.path().join("library");
        let workspace = Workspace::init(&library)?;
        let project_path = directory.path().join("project");
        fs::create_dir(&project_path)?;
        let project = workspace.create_project_with_directory(
            "Field notes",
            "",
            Some(&project_path),
            None,
        )?;
        let external_file = directory.path().join("research.md");
        let original = b"# Field research\n\nEvidence about quartz.";
        fs::write(&external_file, original)?;

        let registered = import_selection(
            &library,
            [FilePath::Path(external_file.clone())],
            true,
            Some(&project.id),
        )?;
        assert!(registered.errors.is_empty());
        assert_eq!(registered.documents.len(), 1);
        assert!(!registered.documents[0].managed);
        assert_eq!(
            workspace.list_project_documents(&project.id)?[0].id,
            registered.documents[0].id
        );
        assert_eq!(fs::read(external_file)?, original);
        Ok(())
    }
}
