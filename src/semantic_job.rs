use std::ffi::OsStr;
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{BufReader, ErrorKind, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};

use crate::{library::Library, lock::LibraryLock, search, semantic};

const WORKER: &str = "--run-semantic-worker";
const JOB_LOCK: &str = ".semantic-job.lock";
const JOB_STATE: &str = ".semantic-job.json";
const STARTUP_GRACE_SECONDS: u64 = 10;

#[derive(Debug, Serialize)]
pub struct SemanticStatus {
    pub enabled: bool,
    pub available: bool,
    pub model_installed: bool,
    pub ready: bool,
    pub job: Option<JobProgress>,
    pub error: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "phase", rename_all = "snake_case")]
pub enum JobProgress {
    #[serde(alias = "downloading")]
    Preparing,
    Indexing {
        completed: u64,
        total: u64,
    },
    Error {
        message: String,
    },
}

#[derive(Deserialize, Serialize)]
struct JobState {
    id: String,
    queued_at: u64,
    progress: JobProgress,
}

impl JobState {
    fn queued(&self) -> bool {
        self.queued_at > 0
            && seconds_since_epoch().saturating_sub(self.queued_at) < STARTUP_GRACE_SECONDS
    }

    fn failed(&self) -> bool {
        matches!(self.progress, JobProgress::Error { .. })
    }
}

fn seconds_since_epoch() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn lock_file(root: &Path) -> Result<File> {
    Ok(OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(root.join(JOB_LOCK))?)
}

fn try_lock(root: &Path) -> Result<Option<File>> {
    let file = lock_file(root)?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(error)) => Err(error.into()),
    }
}

fn observation_lock(root: &Path) -> Result<Option<File>> {
    let file = match File::open(root.join(JOB_LOCK)) {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    match file.try_lock_shared() {
        Ok(()) => Ok(Some(file)),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(error)) => Err(error.into()),
    }
}

fn read_state(root: &Path) -> Result<Option<JobState>> {
    match File::open(root.join(JOB_STATE)) {
        Ok(file) => Ok(Some(serde_json::from_reader(BufReader::new(file))?)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn save_state(root: &Path, state: &JobState) -> Result<()> {
    let mut file = tempfile::NamedTempFile::new_in(root)?;
    serde_json::to_writer(&mut file, state)?;
    file.flush()?;
    file.persist(root.join(JOB_STATE))?;
    Ok(())
}

fn clear_state(root: &Path) -> Result<()> {
    match fs::remove_file(root.join(JOB_STATE)) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}

pub fn status(root: &Path) -> Result<SemanticStatus> {
    let job = match read_state(root)? {
        Some(state) if state.failed() || state.queued() => Some(state.progress),
        Some(state) => {
            let guard = observation_lock(root)?;
            if guard.is_some() || !root.join(JOB_LOCK).exists() {
                read_state(root)?.map(|current| {
                    if current.failed() || current.queued() {
                        current.progress
                    } else {
                        JobProgress::Error {
                            message: "Semantic indexing stopped. It will resume after reopening or updating the library.".to_owned(),
                        }
                    }
                })
            } else {
                Some(state.progress)
            }
        }
        None => None,
    };
    let available = cfg!(feature = "inference");
    let model = semantic::model(root);
    let mut status = SemanticStatus {
        enabled: available,
        available,
        model_installed: model.is_some(),
        ready: false,
        job,
        error: None,
    };
    if available && status.job.is_none() {
        let _lock = LibraryLock::read(root)?;
        let library = Library::open_read_only(root)?;
        if !has_material(&library)? {
            return Ok(status);
        }
        let search = search::status(&library, model.as_deref());
        status.ready = search.semantic_ready;
        status.error = search.semantic_reason;
    }
    Ok(status)
}

pub(crate) fn indexing(root: &Path) -> bool {
    active_job(root).is_some()
}

fn active_job(root: &Path) -> Option<JobProgress> {
    let state = read_state(root).ok().flatten()?;
    (!state.failed()
        && (state.queued()
            || (root.join(JOB_LOCK).exists()
                && observation_lock(root).is_ok_and(|file| file.is_none()))))
    .then_some(state.progress)
}

/// Schedule automatic catch-up after a lexical update or a writable client
/// opens an existing library. Never initiate model work from a read-only
/// connection. This function must be called without holding the library lock.
pub fn start(root: &Path) -> Result<()> {
    if !cfg!(feature = "inference") {
        return Ok(());
    }
    let root = root
        .canonicalize()
        .context("Open the semantic search library")?;
    if indexing(&root) {
        return Ok(());
    }
    {
        let _library = LibraryLock::read(&root)?;
        if !has_pending(&root)? {
            return Ok(());
        }
    }
    let Some(_lock) = try_lock(&root)? else {
        return Ok(());
    };
    if read_state(&root)?.is_some_and(|state| state.queued()) {
        return Ok(());
    }
    let mut state = new_state(&root, seconds_since_epoch())?;
    save_state(&root, &state)?;
    let child = Command::new(std::env::current_exe()?)
        .arg(WORKER)
        .arg(&root)
        .arg(&state.id)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    let mut child = match child {
        Ok(child) => child,
        Err(error) => {
            state.queued_at = 0;
            state.progress = JobProgress::Error {
                message: format!("Could not start semantic indexing: {error}"),
            };
            save_state(&root, &state)?;
            return Err(error.into());
        }
    };
    std::thread::spawn(move || {
        if child.wait().is_ok_and(|status| status.success()) {
            return;
        }
        if let Ok(Some(_lock)) = try_lock(&root)
            && let Ok(Some(mut current)) = read_state(&root)
            && current.id == state.id
            && !current.failed()
        {
            current.queued_at = 0;
            current.progress = JobProgress::Error {
                message: "Semantic indexing stopped. It will resume after reopening or updating the library.".to_owned(),
            };
            let _ = save_state(&root, &current);
        }
    });
    Ok(())
}

fn has_material(library: &Library) -> Result<bool> {
    Ok(library.status()?.searchable_sections > 0 || crate::projects::has_decisions(library)?)
}

fn has_pending(root: &Path) -> Result<bool> {
    let library = Library::open_read_only(root)?;
    if !has_material(&library)? {
        return Ok(false);
    }
    Ok(semantic::model(root).is_none_or(|model| !search::semantic_ready(root, &model)))
}

fn new_state(root: &Path, queued_at: u64) -> Result<JobState> {
    let name = tempfile::Builder::new()
        .prefix("search-")
        .tempfile_in(root)?;
    let id = name
        .path()
        .file_name()
        .context("Name the semantic indexing job")?
        .to_string_lossy()
        .into_owned();
    Ok(JobState {
        id,
        queued_at,
        progress: JobProgress::Preparing,
    })
}

#[derive(Clone, Copy)]
enum Refresh<'a> {
    Pending,
    Explicit {
        model: Option<&'a Path>,
        rebuild: bool,
    },
}

/// Explicit headless maintenance. Acquires the job lock before the library
/// lock, so it can safely replace the index or model without unlinking an
/// active worker's database. The caller must not hold any library lock.
pub fn refresh(root: &Path, model: Option<&Path>, rebuild: bool) -> Result<()> {
    let root = root.canonicalize()?;
    ensure!(
        root.join("library.sqlite").is_file(),
        "Initialize the library before indexing"
    );
    let lock = lock_file(&root)?;
    lock.lock()?;
    let state = new_state(&root, 0)?;
    run_job(&root, lock, state, Refresh::Explicit { model, rebuild })
}

/// Handle the private worker entry point before initializing Tauri or the MCP transport.
pub fn worker_if_requested() -> Option<Result<()>> {
    let mut args = std::env::args_os().skip(1);
    if args.next().as_deref() != Some(OsStr::new(WORKER)) {
        return None;
    }
    Some((|| {
        let root = args.next().context("Missing semantic search library")?;
        let id = args.next().context("Missing semantic indexing job")?;
        ensure!(
            args.next().is_none(),
            "Unexpected semantic indexing argument"
        );
        worker(Path::new(&root), &id.to_string_lossy())
    })())
}

fn worker(root: &Path, id: &str) -> Result<()> {
    let lock = lock_file(root)?;
    lock.lock()?;
    let Some(state) = read_state(root)? else {
        return Ok(());
    };
    if state.id != id || state.failed() {
        return Ok(());
    }
    run_job(root, lock, state, Refresh::Pending)
}

fn run_job(root: &Path, job_lock: File, mut state: JobState, refresh: Refresh<'_>) -> Result<()> {
    state.queued_at = 0;
    save_state(root, &state)?;
    match index(root, &mut state, refresh) {
        Ok(library_lock) => {
            clear_state(root)?;
            // Publish completion while the canonical snapshot used by the
            // final readiness check is still stable. A new writer cannot
            // finish before the job lock is released and lose its wake-up.
            drop(job_lock);
            drop(library_lock);
            Ok(())
        }
        Err(error) => {
            state.progress = JobProgress::Error {
                message: error.to_string(),
            };
            save_state(root, &state)?;
            Err(error)
        }
    }
}

fn index(root: &Path, state: &mut JobState, refresh: Refresh<'_>) -> Result<LibraryLock> {
    let inspect = || -> Result<_> {
        let _lock = LibraryLock::read(root)?;
        has_material(&Library::open_read_only(root)?)
    };
    let requested = match refresh {
        Refresh::Pending => None,
        Refresh::Explicit { model, .. } => model,
    };
    if !root.join("derived/search.sqlite").try_exists()?
        || matches!(refresh, Refresh::Explicit { .. })
    {
        let _lock = LibraryLock::write(root, false)?;
        let library = Library::open(root)?;
        if matches!(refresh, Refresh::Explicit { rebuild: true, .. }) {
            search::rebuild(&library, None)?;
        } else {
            search::index(&library, None)?;
        }
    }
    let model = match requested {
        Some(path) => path.to_owned(),
        None if cfg!(feature = "inference") && inspect()? => semantic::install(root)?,
        None => return LibraryLock::read(root),
    };
    let mut last_update = Instant::now();
    for _ in 0..4 {
        let result = search::embed_pending_at(root, &model, |event| {
            let next = match event {
                semantic::Progress::PreparingIndex => JobProgress::Preparing,
                semantic::Progress::Indexing {
                    completed, total, ..
                } => JobProgress::Indexing { completed, total },
            };
            let changed_phase =
                std::mem::discriminant(&state.progress) != std::mem::discriminant(&next);
            if changed_phase || last_update.elapsed() >= Duration::from_millis(250) {
                state.progress = next;
                let _ = save_state(root, state);
                last_update = Instant::now();
            }
        });
        // Embedding operates on content-addressed rows in the derived WAL
        // database, not on the original documents or on library.sqlite. Hold
        // the library lock only for the final consistency check: imports,
        // note edits and keyword search stay usable during inference.
        let library_lock = LibraryLock::read(root)?;
        match result {
            Ok(()) if search::semantic_ready(root, &model) => return Ok(library_lock),
            Ok(()) => {}
            Err(error) if search::sqlite_contention(error.as_ref()) => {}
            Err(error) => return Err(error),
        }
        drop(library_lock);
    }
    anyhow::bail!("The library changed while indexing. It will catch up when updated or reopened.")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{search::SearchMode, workspace::Workspace};

    #[test]
    fn background_worker_does_not_make_reads_or_writes_unavailable() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let workspace = Workspace::init(directory.path())?;
        let root = workspace.root();
        let source = root.join("Pane layout.txt");
        fs::write(&source, "The pane has a wider pointer target.")?;
        workspace.import_file(&source)?;
        let state = JobState {
            id: "test".into(),
            queued_at: 0,
            progress: JobProgress::Indexing {
                completed: 20,
                total: 40,
            },
        };
        save_state(root, &state)?;
        assert!(matches!(status(root)?.job, Some(JobProgress::Error { .. })));
        let job = try_lock(root)?.context("Reserve the test job")?;
        assert!(matches!(
            status(root)?.job,
            Some(JobProgress::Indexing { .. })
        ));
        let response = workspace.search("pane", 3)?;
        assert_eq!(response.effective_mode, SearchMode::Keyword);
        assert!(response.fallback_used);
        assert_eq!(response.results[0].title, "Pane layout");
        workspace.create_note("Saved while indexing")?;
        clear_state(root)?;
        drop(job);
        Ok(())
    }
}
