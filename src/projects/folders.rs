//! Device-local working folders. Portable libraries keep project IDs and
//! registered document membership but never restore local filesystem bindings.
use std::path::Path;

use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, params};

use super::{Project, ProjectApproval, load_project, validate_working_directory};
use crate::{journal::Journal, library::Library, workspace::Workspace};

const MAX_FOLDERS: usize = 32;
const SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS project_local_folders (
        project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
        path TEXT NOT NULL UNIQUE,
        PRIMARY KEY(project_id, path)
    );
";

pub(super) fn additional_folders_initialized(db: &Connection) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='project_local_folders' AND type='table')",
        [],
        |r| r.get(0),
    )?)
}

pub(super) fn additional_folder_column(db: &Connection) -> Result<&'static str> {
    Ok(if additional_folders_initialized(db)? {
        "(SELECT json_group_array(path ORDER BY path) FROM project_local_folders WHERE project_id=projects.id)"
    } else {
        "'[]'"
    })
}

impl Project {
    /// Resolve a reviewed folder binding before performing a filesystem operation.
    pub(crate) fn select_working_folder(&self, expected: Option<&str>) -> Result<&str> {
        if let Some(expected) = expected {
            return self
                .working_folders
                .iter()
                .find(|folder| folder.as_str() == expected)
                .map(String::as_str)
                .context("The selected working folder is not linked to this project");
        }
        self.working_folders
            .first()
            .map(String::as_str)
            .context("This project has no linked working directory")
    }
}

pub(super) fn separate_from_storage(
    path: &Path,
    library: &Library,
    activity: Option<&Path>,
) -> Result<()> {
    let separate = |root: &Path| !root.starts_with(path) && !path.starts_with(root);
    ensure!(
        path.parent().is_some() && separate(library.root()) && activity.is_none_or(separate),
        "Choose a working folder separate from Trusticanum storage"
    );
    Ok(())
}

pub(super) fn validate_primary_folder(
    library: &Library,
    project: &Project,
    folder: &str,
    activity: Option<&Path>,
) -> Result<()> {
    separate_from_storage(Path::new(folder), library, activity)?;
    ensure!(
        project.working_directory.is_some()
            || project.working_folders.iter().any(|known| known == folder)
            || project.working_folders.len() < MAX_FOLDERS,
        "A project can link up to {MAX_FOLDERS} working folders"
    );
    check_additional_overlap(&library.db, folder, Some(&project.id))
}

pub(super) fn check_additional_overlap(
    db: &Connection,
    folder: &str,
    promote: Option<&str>,
) -> Result<()> {
    if additional_folders_initialized(db)? {
        let mut query = db.prepare("SELECT project_id,path FROM project_local_folders")?;
        let rows = query.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        for row in rows {
            let (project_id, other) = row?;
            if promote == Some(project_id.as_str()) && other == folder {
                continue;
            }
            ensure!(
                !overlaps(folder, &other),
                "This folder overlaps an additional linked working folder"
            );
        }
    }
    Ok(())
}

fn overlaps(a: &str, b: &str) -> bool {
    Path::new(a).starts_with(b) || Path::new(b).starts_with(a)
}

impl Workspace {
    /// Attach an existing, reviewed local path to a project. No path is
    /// registered for recording; the owner approves capture separately.
    pub fn add_project_folder(
        &self,
        project_id: &str,
        path: &Path,
        allowed_root: Option<&Path>,
        activity: Option<&Path>,
    ) -> Result<Project> {
        let canonical = validate_working_directory(path, allowed_root)?;
        ensure!(
            canonical.len() <= 4096,
            "Working folder path exceeds 4096 bytes"
        );
        ensure!(
            path == Path::new(&canonical),
            "The reviewed working folder changed. Select the canonical folder again."
        );
        self.write_locked(|library| {
            let project = load_project(library, project_id)?;
            ensure!(
                project.archived_at_ms.is_none(),
                "Restore the archived project before linking a folder"
            );
            if project.working_folders.contains(&canonical) {
                return Ok(project);
            }
            ensure!(
                project.working_folders.len() < MAX_FOLDERS,
                "A project can link up to {MAX_FOLDERS} working folders"
            );
            separate_from_storage(Path::new(&canonical), library, activity)?;
            ensure!(
                validate_working_directory(path, allowed_root)? == canonical,
                "The reviewed working folder changed. Review it again."
            );
            let tx = library.db.transaction()?;
            tx.execute_batch(SCHEMA)?;
            let mut query = tx.prepare(
                "SELECT working_directory FROM projects WHERE working_directory IS NOT NULL
                 UNION ALL SELECT path FROM project_local_folders",
            )?;
            let paths = query.query_map([], |r| r.get::<_, String>(0))?;
            for other in paths {
                ensure!(
                    !overlaps(&canonical, &other?),
                    "This folder overlaps an existing working folder. Choose a separate folder."
                );
            }
            drop(query);
            if project.working_folders.is_empty() {
                tx.execute(
                    "UPDATE projects SET working_directory=?2 WHERE id=?1",
                    params![project_id, canonical],
                )?;
            } else {
                tx.execute(
                    "INSERT INTO project_local_folders(project_id,path) VALUES(?1,?2)",
                    params![project_id, canonical],
                )?;
            }
            tx.commit()?;
            load_project(library, project_id)
        })
    }

    /// Remove only the reviewed device-local binding. The file tree, explicit
    /// document membership, project state and previously recorded events stay.
    pub fn remove_project_folder_on_device(
        &self,
        project_id: &str,
        expected: &str,
        allowed_root: Option<&Path>,
        activity: Option<&Path>,
    ) -> Result<Project> {
        self.write_locked(|library| {
            let project = load_project(library, project_id)?;
            let path = Path::new(project.select_working_folder(Some(expected))?);
            if let Some(root) = allowed_root {
                // An unavailable or moved folder can still be unlinked; do
                // not follow it or require that it still exist to revoke.
                ensure!(
                    path.starts_with(root.canonicalize()?),
                    "The selected folder is outside the configured import root"
                );
            }
            let tx = library.db.transaction()?;
            if project.working_directory.as_deref() == Some(expected) {
                tx.execute(
                    "UPDATE projects SET working_directory=NULL WHERE id=?1",
                    [project_id],
                )?;
            } else {
                tx.execute(
                    "DELETE FROM project_local_folders WHERE project_id=?1 AND path=?2",
                    params![project_id, expected],
                )?;
            }
            if let Some(dir) = activity {
                Journal::retire_project(dir, path, project_id)?;
            }
            tx.commit()?;
            load_project(library, project_id)
        })
    }

    /// Stop recording in exactly the reviewed project folders. Never remove a
    /// manually scoped approval belonging to another project or an exclusion.
    pub fn stop_project_recording(
        &self,
        journal: &mut Journal,
        project_id: &str,
        selection: &[ProjectApproval],
    ) -> Result<usize> {
        ensure!(!selection.is_empty(), "Review at least one folder");
        self.read(|library| {
            let project = load_project(library, project_id)?;
            let mut paths = Vec::new();
            for item in selection {
                ensure!(
                    item.project_id == project_id,
                    "Expected folders from one project"
                );
                let expected = item.path.to_str().context("Expected a UTF-8 folder path")?;
                paths.push(project.select_working_folder(Some(expected))?.to_owned());
            }
            journal.revoke_project_approvals(project_id, &paths)
        })
    }
}
