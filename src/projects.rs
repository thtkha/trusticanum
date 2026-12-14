use std::collections::{BTreeSet, HashSet};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, ensure};
use rmcp::schemars::{self, JsonSchema};
use rusqlite::{Connection, OptionalExtension, Params, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::journal::{Journal, Route};
use crate::library::{Document, Library};
use crate::workspace::Workspace;

mod folders;
use folders::{additional_folder_column, additional_folders_initialized};

const PROJECT_SCHEMA_VERSION: u32 = 6;
pub(crate) const PROJECT_DIRECTORY_SCHEMA_VERSION: u32 = 9;
const MAX_RECORD_BYTES: usize = 24 * 1024;
const MAX_SESSION_BYTES: usize = 32 * 1024;

// Each record has a stable identity and immutable, independently searchable snapshots.
pub(crate) const SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS projects (
        id TEXT PRIMARY KEY NOT NULL DEFAULT (lower(hex(randomblob(16)))),
        title TEXT NOT NULL,
        brief TEXT NOT NULL
    );
    CREATE TABLE IF NOT EXISTS project_records (
        id TEXT PRIMARY KEY NOT NULL DEFAULT (lower(hex(randomblob(16)))),
        project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
        kind TEXT NOT NULL CHECK (kind IN ('decision', 'iteration')),
        current_version_id TEXT,
        UNIQUE (project_id, id)
    );
    CREATE INDEX IF NOT EXISTS project_records_current
        ON project_records(project_id, current_version_id);
    CREATE TABLE IF NOT EXISTS project_record_versions (
        seq INTEGER PRIMARY KEY,
        id TEXT UNIQUE NOT NULL,
        project_id TEXT NOT NULL,
        record_id TEXT NOT NULL,
        status TEXT NOT NULL CHECK (status IN ('proposed', 'accepted', 'superseded')),
        revision TEXT,
        supersedes TEXT,
        snapshot TEXT NOT NULL,
        FOREIGN KEY (project_id, record_id) REFERENCES project_records(project_id, id) ON DELETE CASCADE,
        FOREIGN KEY (project_id, supersedes) REFERENCES project_records(project_id, id)
    );
    CREATE INDEX IF NOT EXISTS project_record_versions_history
        ON project_record_versions(project_id, record_id, seq DESC);
    CREATE INDEX IF NOT EXISTS project_record_versions_revision
        ON project_record_versions(project_id, revision, seq DESC);
    CREATE INDEX IF NOT EXISTS project_record_versions_supersession
        ON project_record_versions(project_id, supersedes, status);
    CREATE TABLE IF NOT EXISTS project_record_refs (
        project_id TEXT NOT NULL,
        reference TEXT NOT NULL,
        seq INTEGER NOT NULL REFERENCES project_record_versions(seq) ON DELETE CASCADE,
        PRIMARY KEY (project_id, reference, seq)
    );
    CREATE INDEX IF NOT EXISTS project_record_refs_seq ON project_record_refs(seq);
    CREATE VIRTUAL TABLE IF NOT EXISTS project_record_text USING fts5(project_id, title, body);
    CREATE TRIGGER IF NOT EXISTS project_record_text_delete
        AFTER DELETE ON project_record_versions BEGIN
            DELETE FROM project_record_text WHERE rowid=OLD.seq;
        END;
    CREATE TABLE IF NOT EXISTS workspace_sessions (
        name TEXT PRIMARY KEY NOT NULL,
        session TEXT NOT NULL
    );
";

pub(crate) const DIRECTORY_SCHEMA: &str = "
    ALTER TABLE projects ADD COLUMN working_directory TEXT;
    CREATE TABLE project_documents (
        project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
        document_id TEXT NOT NULL REFERENCES documents(id) ON DELETE CASCADE,
        PRIMARY KEY (project_id, document_id)
    );
    CREATE INDEX project_documents_document ON project_documents(document_id);
";

// Optional, additive metadata. Older libraries remain readable without
// creating a table just to browse projects.
const ARCHIVE_SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS project_archives (
        project_id TEXT PRIMARY KEY NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
        archived_at_ms INTEGER NOT NULL
    );
";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Project {
    pub id: String,
    pub title: String,
    pub brief: String,
    #[serde(default)]
    pub working_directory: Option<String>,
    /// Ordered folder bindings on this device. The primary folder, if set, comes first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub working_folders: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archived_at_ms: Option<i64>,
}

/// Identity plus the exact working directory displayed for this consent.
#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectApproval {
    pub project_id: String,
    pub path: PathBuf,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum RecordKind {
    Decision,
    Iteration,
}

impl RecordKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Decision => "decision",
            Self::Iteration => "iteration",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum RecordStatus {
    #[default]
    Proposed,
    Accepted,
    Superseded,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RecordCapture {
    #[default]
    Unspecified,
    AtTheTime,
    ReportedLater,
    Inferred,
    RationaleUnknown,
}

impl RecordStatus {
    fn as_str(self) -> &'static str {
        match self {
            Self::Proposed => "proposed",
            Self::Accepted => "accepted",
            Self::Superseded => "superseded",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RecordInput {
    pub record_id: Option<String>,
    pub expected_version_id: Option<String>,
    pub title: String,
    pub summary: String,
    #[serde(default)]
    pub rationale: String,
    #[serde(default)]
    pub alternatives: Vec<String>,
    #[serde(default)]
    pub references: Vec<String>,
    #[serde(default)]
    pub verification: Vec<String>,
    #[serde(default)]
    pub open_work: Vec<String>,
    pub revision: Option<String>,
    #[serde(default)]
    pub status: RecordStatus,
    pub supersedes: Option<String>,
    pub capture: Option<RecordCapture>,
    pub occurred_on: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ProjectRecord {
    pub id: String,
    pub project_id: String,
    pub version_id: String,
    pub kind: RecordKind,
    pub actor: String,
    pub created_at: String,
    pub title: String,
    pub summary: String,
    pub rationale: String,
    pub alternatives: Vec<String>,
    pub references: Vec<String>,
    pub verification: Vec<String>,
    pub open_work: Vec<String>,
    pub revision: Option<String>,
    pub status: RecordStatus,
    pub supersedes: Option<String>,
    #[serde(default)]
    pub capture: RecordCapture,
    #[serde(default)]
    pub occurred_on: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ProjectContext {
    pub project: Project,
    pub records: Vec<ProjectRecord>,
    pub missing: bool,
}

impl Workspace {
    /// Reuse a desktop project's identity when the CLI or picker approves its
    /// folder. Creating or opening a project alone never grants recording.
    pub fn approve_project_folders(
        &self,
        journal: &mut Journal,
        folders: &[PathBuf],
    ) -> Result<Vec<Route>> {
        self.write_locked(|library| {
            let current = journal.status()?.routes;
            let tx = library.db.transaction()?;
            let folder_query = format!(
                "SELECT id, {} FROM projects WHERE working_directory=?1 {} LIMIT 2",
                archive_column(&tx)?,
                if additional_folders_initialized(&tx)? {
                    "OR id IN (SELECT project_id FROM project_local_folders WHERE path=?1)"
                } else {
                    ""
                }
            );
            let mut approvals = Vec::new();
            for path in folders {
                let directory = validate_working_directory(path, None)?;
                ensure!(path == Path::new(&directory), "Project folder changed since preview");
                ensure!(
                    path.parent().is_some() && !path.starts_with(self.root()) && !self.root().starts_with(path)
                        && !journal.directory().starts_with(path) && !path.starts_with(journal.directory()),
                    "Choose a project folder separate from Trusticanum storage"
                );
                let mut stmt = tx.prepare(&folder_query)?;
                let mut projects = stmt.query_map([&directory], |row| Ok((row.get::<_, String>(0)?, row.get::<_, Option<i64>>(1)?)))?;
                let existing = projects.next().transpose()?;
                ensure!(projects.next().is_none(), "This folder belongs to several projects. Select one in Settings.");
                let id = if let Some((id, archived_at)) = existing {
                    ensure!(archived_at.is_none(), "Restore the archived project before approving this folder");
                    id
                } else {
                    folders::check_additional_overlap(&tx, &directory, None)?;
                    let name = path.file_name().and_then(|s| s.to_str()).context("Choose a named project folder")?;
                    let title = validate_text(name, "Project title", 200, true)?;
                    tx.query_row(
                        "INSERT INTO projects(title,brief,working_directory) VALUES(?1,'',?2) RETURNING id",
                        params![title, directory],
                        |r| r.get(0),
                    )?
                };
                // Existing low-level project names are evidence identifiers.
                // Retain them, even if a newer library uses a generated ID.
                let id = current.iter().find(|r| r.path == *path)
                    .and_then(|r| r.project_id.clone()).unwrap_or(id);
                approvals.push(Route {path: path.clone(), project_id: Some(id)});
            }
            journal.commit_approvals(&approvals, || Ok(tx.commit()?))?;
            Ok(approvals)
        })
    }

    /// Bind consent to the same folder the user saw, not a path supplied by
    /// a WebView or a concurrently changed project.
    pub fn approve_project(&self, journal: &mut Journal, id: &str, expected: &Path) -> Result<()> {
        self.approve_projects(
            journal,
            &[ProjectApproval {
                project_id: id.to_owned(),
                path: expected.to_owned(),
            }],
        )
    }

    /// Validate every reviewed (id, folder) under one library lock. A stale
    /// selection or a single conflicting route leaves all permissions intact.
    pub fn approve_projects(
        &self,
        journal: &mut Journal,
        selection: &[ProjectApproval],
    ) -> Result<()> {
        ensure!(!selection.is_empty(), "Select at least one project");
        self.read(|library| {
            let mut routes = Vec::with_capacity(selection.len());
            for item in selection {
                let project = load_project(library, &item.project_id)?;
                ensure!(
                    project.archived_at_ms.is_none(),
                    "Restore the archived project before enabling capture"
                );
                let path = item.path.clone();
                ensure!(
                    project
                        .working_folders
                        .iter()
                        .any(|folder| Path::new(folder) == path),
                    "The project folder changed. Review it before enabling capture."
                );
                ensure!(
                    !self.root().starts_with(&path) && !path.starts_with(self.root()),
                    "Choose a project folder separate from the document library"
                );
                routes.push(Route {
                    path,
                    project_id: Some(project.id),
                });
            }
            journal.approve_folders(&routes)
        })
    }

    pub fn list_projects(&self) -> Result<Vec<Project>> {
        self.read(|library| {
            let version = library.schema_version()?;
            if version < PROJECT_SCHEMA_VERSION {
                return Ok(Vec::new());
            }
            let columns = project_columns(&library.db, version)?;
            let mut statement = library.db.prepare(&format!(
                "SELECT {columns} FROM projects ORDER BY title COLLATE NOCASE, id"
            ))?;
            let rows = statement.query_map([], read_project)?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
    }

    pub fn create_project(&self, title: &str, brief: &str) -> Result<Project> {
        self.create_project_with_directory(title, brief, None, None)
    }

    pub fn create_project_with_directory(
        &self,
        title: &str,
        brief: &str,
        directory: Option<&Path>,
        allowed_root: Option<&Path>,
    ) -> Result<Project> {
        let title = validate_text(title, "Project title", 200, true)?;
        let brief = validate_text(brief, "Project brief", 8 * 1024, false)?;
        let directory = directory
            .map(|path| validate_working_directory(path, allowed_root))
            .transpose()?;
        self.write_locked(|library| {
            if let Some(directory) = &directory {
                folders::separate_from_storage(Path::new(directory), library, None)?;
                folders::check_additional_overlap(&library.db, directory, None)?;
            }
            Ok(library.db.query_row(
                "INSERT INTO projects(title, brief, working_directory) VALUES (?1, ?2, ?3)
                 RETURNING id, title, brief, working_directory, NULL, '[]'",
                params![title, brief, directory],
                read_project,
            )?)
        })
    }

    pub fn get_project(&self, project_id: &str) -> Result<Project> {
        self.read(|library| load_project(library, project_id))
    }

    /// Archive without removing any project references, evidence, or files.
    /// Only the exact reviewed project route is retired on this device.
    pub fn set_project_archived_on_device(
        &self,
        project_id: &str,
        archived: bool,
        expected_folder: Option<&str>,
        activity: Option<&Path>,
    ) -> Result<Project> {
        let expected = expected_folder
            .into_iter()
            .map(str::to_owned)
            .collect::<Vec<_>>();
        self.set_project_archived_folders_on_device(project_id, archived, &expected, activity)
    }

    /// Review the whole ordered folder set before changing archive status.
    pub fn set_project_archived_folders_on_device(
        &self,
        project_id: &str,
        archived: bool,
        expected_folders: &[String],
        activity: Option<&Path>,
    ) -> Result<Project> {
        self.write_locked(|library| {
            let mut project = load_project(library, project_id)?;
            ensure!(
                project.working_folders == expected_folders,
                "The project folder set changed. Review it before changing the archive status."
            );
            if !archived && project.archived_at_ms.is_none() {
                return Ok(project);
            }
            let tx = library.db.transaction()?;
            if archived {
                tx.execute_batch(ARCHIVE_SCHEMA)?;
                let now: i64 = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis().try_into()?;
                tx.execute(
                    "INSERT INTO project_archives(project_id, archived_at_ms) VALUES(?1, ?2)
                     ON CONFLICT(project_id) DO NOTHING",
                    params![project_id, now],
                )?;
                project.archived_at_ms = Some(tx.query_row(
                    "SELECT archived_at_ms FROM project_archives WHERE project_id=?1",
                    [project_id],
                    |row| row.get(0),
                )?);
                // The two SQLite files cannot share a transaction. Fail safe:
                // the archive marker is not committed until retirement succeeds.
                // All workspace approvals hold this same library lock.
                if let Some(dir) = activity {
                    Journal::retire_projects(dir, &project.working_folders, project_id)
                        .context("Could not check the project's recording permission; project not archived")?;
                }
            } else {
                tx.execute("DELETE FROM project_archives WHERE project_id=?1", [project_id])?;
                project.archived_at_ms = None;
            }
            tx.commit().context("Could not save the archive status. Check the project's recording permission before retrying.")?;
            Ok(project)
        })
    }

    pub fn remove_project(&self, project_id: &str) -> Result<()> {
        self.remove_project_on_device(project_id, None)
    }

    pub fn remove_project_on_device(
        &self,
        project_id: &str,
        activity: Option<&Path>,
    ) -> Result<()> {
        self.write_locked(|library| {
            let project = load_project(library, project_id)?;
            if let Some(dir) = activity {
                Journal::retire_projects(dir, &project.working_folders, project_id)?;
            }
            let deleted = library
                .db
                .execute("DELETE FROM projects WHERE id=?1", [project_id])?;
            ensure!(deleted == 1, "Project not found");
            Ok(())
        })
    }

    pub fn set_project_directory(
        &self,
        project_id: &str,
        directory: Option<&Path>,
        allowed_root: Option<&Path>,
    ) -> Result<Project> {
        self.set_project_directory_on_device(project_id, directory, allowed_root, None)
    }

    pub fn set_project_directory_on_device(
        &self,
        project_id: &str,
        directory: Option<&Path>,
        allowed_root: Option<&Path>,
        activity: Option<&Path>,
    ) -> Result<Project> {
        let directory = directory
            .map(|path| validate_working_directory(path, allowed_root))
            .transpose()?;
        self.write_locked(|library| {
            let project = load_project(library, project_id)?;
            if let Some(new) = &directory {
                ensure!(
                    validate_working_directory(Path::new(new), allowed_root)? == *new,
                    "The reviewed working folder changed. Review it again."
                );
                folders::validate_primary_folder(library, &project, new, activity)?;
            }
            let tx = library.db.transaction()?;
            tx.execute(
                "UPDATE projects SET working_directory=?2 WHERE id=?1",
                params![project_id, directory],
            )?;
            if let Some(new) = &directory
                && additional_folders_initialized(&tx)?
            {
                // Promoting a folder already in the project is not a new grant.
                tx.execute(
                    "DELETE FROM project_local_folders WHERE project_id=?1 AND path=?2",
                    params![project_id, new],
                )?;
            }
            if let (Some(dir), Some(old)) = (activity, project.working_directory)
                && Some(&old) != directory.as_ref()
            {
                Journal::retire_project(dir, Path::new(&old), project_id).context(
                    "Could not check the old project's recording permission; project not changed",
                )?;
            }
            tx.commit()?;
            load_project(library, project_id)
        })
    }

    pub fn list_project_documents(&self, project_id: &str) -> Result<Vec<Document>> {
        self.read(|library| {
            select_project_documents(library, project_id)?
                .iter()
                .map(|id| library.document(id))
                .collect()
        })
    }

    pub fn set_project_document(
        &self,
        project_id: &str,
        document_id: &str,
        attached: bool,
    ) -> Result<()> {
        self.write_locked(|library| {
            load_project(library, project_id)?;
            library.document(document_id)?;
            let sql = if attached {
                "INSERT INTO project_documents (project_id, document_id) VALUES (?1, ?2)
                 ON CONFLICT(project_id, document_id) DO NOTHING"
            } else {
                "DELETE FROM project_documents WHERE project_id=?1 AND document_id=?2"
            };
            library.db.execute(sql, params![project_id, document_id])?;
            Ok(())
        })
    }

    pub fn list_project_records(
        &self,
        project_id: &str,
        offset: usize,
        limit: usize,
    ) -> Result<Vec<ProjectRecord>> {
        validate_limit(limit, 100)?;
        let offset =
            i64::try_from(offset).context("Project record offset exceeds the supported range")?;
        self.read(|library| {
            load_project(library, project_id)?;
            let sql = format!(
                "SELECT v.snapshot, {EFFECTIVELY_SUPERSEDED} {CURRENT_FROM}
                 WHERE v.project_id=?1 ORDER BY v.seq DESC LIMIT ?2 OFFSET ?3"
            );
            select_records(&library.db, &sql, params![project_id, limit as i64, offset])
        })
    }

    pub fn get_project_record(
        &self,
        project_id: &str,
        record_id: &str,
        version_id: Option<&str>,
    ) -> Result<ProjectRecord> {
        self.read(|library| {
            load_project(library, project_id)?;
            load_record(&library.db, project_id, record_id, version_id)
        })
    }

    pub fn list_project_record_versions(
        &self,
        project_id: &str,
        record_id: &str,
    ) -> Result<Vec<ProjectRecord>> {
        self.read(|library| {
            load_project(library, project_id)?;
            require_record(&library.db, project_id, record_id)?;
            select_records(
                &library.db,
                "SELECT snapshot, 0 FROM project_record_versions
                 WHERE project_id=?1 AND record_id=?2 ORDER BY seq DESC",
                params![project_id, record_id],
            )
        })
    }

    pub fn record_project(
        &self,
        project_id: &str,
        kind: RecordKind,
        input: RecordInput,
        actor: &str,
    ) -> Result<ProjectRecord> {
        let record =
            self.write_locked(|library| save_record(library, project_id, kind, input, actor))?;
        if record.kind == RecordKind::Decision {
            self.schedule_semantic_index();
        }
        Ok(record)
    }

    pub fn get_project_context(
        &self,
        project_id: &str,
        query: &str,
        revision: Option<&str>,
        limit: usize,
    ) -> Result<ProjectContext> {
        let query = validate_text(query, "Context query", 2_048, false)?;
        let revision = revision
            .map(|revision| validate_text(revision, "Revision", 512, true))
            .transpose()?;
        validate_limit(limit, 20)?;

        self.read(|library| {
            let project = load_project(library, project_id)?;
            let mut records =
                find_context_records(&library.db, project_id, query, revision, limit)?;
            include_related_decisions(&library.db, project_id, revision, limit, &mut records)?;
            if records.iter().all(|record| {
                record.kind != RecordKind::Decision
                    || (record.rationale.trim().is_empty()
                        && record.capture != RecordCapture::RationaleUnknown)
            }) && let Some(matches) =
                semantic_decisions(library, project_id, query, revision, limit)
            {
                for record in matches.into_iter().rev() {
                    records.retain(|existing| existing.id != record.id);
                    records.insert(0, record);
                }
                records.truncate(limit);
            }
            let missing = (!query.is_empty() || revision.is_some())
                && records.iter().all(|record| {
                    record.kind != RecordKind::Decision || record.rationale.trim().is_empty()
                });
            Ok(ProjectContext {
                project,
                records,
                missing,
            })
        })
    }

    pub fn get_session(&self, name: &str) -> Result<Option<Value>> {
        let name = validate_text(name, "Workspace session name", 128, true)?;
        self.read(|library| {
            if library.schema_version()? < PROJECT_SCHEMA_VERSION {
                return Ok(None);
            }
            let json: Option<String> = library
                .db
                .query_row(
                    "SELECT session FROM workspace_sessions WHERE name=?1",
                    [name],
                    |row| row.get(0),
                )
                .optional()?;
            Ok(json.as_deref().map(serde_json::from_str).transpose()?)
        })
    }

    pub fn save_session(&self, name: &str, session: Value) -> Result<()> {
        let name = validate_text(name, "Workspace session name", 128, true)?;
        ensure!(
            session.is_object(),
            "The workspace session must be an object"
        );
        let json = serde_json::to_string(&session)?;
        ensure!(
            json.len() <= MAX_SESSION_BYTES,
            "The workspace session exceeds the size limit"
        );
        self.write_locked(|library| {
            library.db.execute(
                "INSERT INTO workspace_sessions(name, session) VALUES (?1, ?2)
                 ON CONFLICT(name) DO UPDATE SET session=excluded.session",
                params![name, json],
            )?;
            Ok(())
        })
    }
}

// Decision embeddings are generated at question time; the bundled model must
// still be prepared when the workspace has no document sections to index.
pub(crate) fn has_decisions(library: &Library) -> Result<bool> {
    Ok(library.schema_version()? >= PROJECT_SCHEMA_VERSION
        && library.db.query_row(
            "SELECT EXISTS(SELECT 1 FROM project_records WHERE kind='decision')",
            [],
            |row| row.get(0),
        )?)
}

fn semantic_decisions(
    library: &Library,
    project_id: &str,
    query: &str,
    revision: Option<&str>,
    limit: usize,
) -> Option<Vec<ProjectRecord>> {
    // Keep references and short keyword searches on the exact/lexical path.
    if query.split_whitespace().count() < 3 || query.contains(['/', '\\', '"', '`']) {
        return None;
    }
    let model = crate::semantic::model(library.root())?;
    let sql = format!(
        "SELECT v.snapshot, (?2 IS NULL AND {EFFECTIVELY_SUPERSEDED}) AS superseded
         {CONTEXT_FROM} WHERE {CONTEXT_SCOPE} AND r.kind='decision'
         ORDER BY {CONTEXT_ORDER}, v.seq DESC LIMIT 32"
    );
    let candidates: Vec<_> = select_records(&library.db, &sql, params![project_id, revision])
        .ok()?
        .into_iter()
        .filter(|record| !record.rationale.trim().is_empty())
        .collect();
    if candidates.is_empty() {
        return None;
    }
    let engine =
        crate::search::semantic_engine(&library.root().join("derived"), Some(&model)).ok()?;
    let embedder = engine.embedder().ok()?;
    let model_uri = Some(embedder.model_id());
    let texts: Vec<_> = std::iter::once(meme::llm::format_query_for_embedding(query, model_uri))
        .chain(candidates.iter().map(|record| {
            let body = format!("{}\n{}", record.summary, record.rationale);
            meme::llm::format_doc_for_embedding(&body, Some(&record.title), model_uri)
        }))
        .collect();
    let inputs: Vec<_> = texts.iter().map(String::as_str).collect();
    let embeddings = embedder.embed(&inputs).ok()?;
    let (needle, vectors) = embeddings.split_first()?;
    let mut ranked: Vec<_> = candidates
        .into_iter()
        .zip(vectors)
        .filter_map(|(record, vector)| {
            let similarity = cosine(needle, vector);
            // A semantic retrieval result still needs evidence of a match.
            (similarity >= 0.62).then_some((similarity, record))
        })
        .collect();
    ranked.sort_by(|(left, _), (right, _)| right.total_cmp(left));
    Some(
        ranked
            .into_iter()
            .take(limit)
            .map(|(_, record)| record)
            .collect(),
    )
}

fn cosine(left: &[f32], right: &[f32]) -> f32 {
    let dot: f32 = left.iter().zip(right).map(|(a, b)| a * b).sum();
    let left_norm: f32 = left.iter().map(|value| value * value).sum();
    let right_norm: f32 = right.iter().map(|value| value * value).sum();
    dot / (left_norm * right_norm).sqrt()
}

const CURRENT_FROM: &str = "FROM project_records r
    JOIN project_record_versions v ON v.id=r.current_version_id";
const CONTEXT_FROM: &str = "FROM project_record_versions v JOIN project_records r
    ON r.id=v.record_id AND r.project_id=v.project_id";
// Authority comes from saved editions, not the latest draft. In particular,
// abandoning a proposed replacement never retires its predecessor.
pub(crate) const EFFECTIVELY_SUPERSEDED: &str = "r.kind='decision' AND (
    EXISTS (SELECT 1 FROM project_record_versions newer
        JOIN project_records successor ON successor.id=newer.record_id
            AND successor.project_id=newer.project_id AND successor.kind='decision'
        WHERE newer.project_id=v.project_id AND newer.supersedes=v.record_id
          AND newer.status='accepted')
    OR EXISTS (SELECT 1 FROM project_record_versions retired
        WHERE retired.project_id=v.project_id AND retired.record_id=v.record_id
          AND retired.status='superseded')
)";
const CONTEXT_SCOPE: &str = "v.project_id=?1 AND (
    (?2 IS NULL AND r.current_version_id=v.id)
    OR (?2 IS NOT NULL AND v.seq=(
        SELECT MAX(scoped.seq) FROM project_record_versions scoped
        WHERE scoped.project_id=v.project_id AND scoped.record_id=v.record_id
        AND (scoped.revision=?2 OR EXISTS (
            SELECT 1 FROM project_record_refs revision_ref
            WHERE revision_ref.project_id=?1 AND revision_ref.reference=?2 AND revision_ref.seq=scoped.seq
        ))
    ))
)";
const CONTEXT_ORDER: &str =
    "CASE WHEN r.kind='decision' AND v.status='accepted' AND NOT superseded THEN 0
    WHEN v.status='proposed' THEN 2
    WHEN v.status='superseded' OR superseded THEN 3 ELSE 1 END";

fn find_context_records(
    db: &Connection,
    project_id: &str,
    query: &str,
    revision: Option<&str>,
    limit: usize,
) -> Result<Vec<ProjectRecord>> {
    let limit = limit as i64;
    let select = format!(
        "SELECT v.snapshot, (?2 IS NULL AND {EFFECTIVELY_SUPERSEDED}) AS superseded {CONTEXT_FROM}"
    );
    if query.is_empty() {
        let sql =
            format!("{select} WHERE {CONTEXT_SCOPE} ORDER BY {CONTEXT_ORDER}, v.seq DESC LIMIT ?3");
        return select_records(db, &sql, params![project_id, revision, limit]);
    }

    let sql = format!(
        "{select} WHERE {CONTEXT_SCOPE} AND v.seq IN (
            SELECT seq FROM project_record_refs WHERE project_id=?1 AND reference=?3
            UNION SELECT seq FROM project_record_versions WHERE project_id=?1 AND revision=?3
            UNION SELECT seq FROM project_record_versions WHERE project_id=?1 AND record_id=?3
            UNION SELECT seq FROM project_record_versions WHERE project_id=?1 AND id=?3
        ) ORDER BY {CONTEXT_ORDER}, v.seq DESC LIMIT ?4"
    );
    let exact = select_records(db, &sql, params![project_id, revision, query, limit])?;
    if !exact.is_empty() {
        return Ok(exact);
    }

    let mut terms = BTreeSet::new();
    let words = query.split(|c: char| !c.is_alphanumeric());
    for term in words
        .filter(|term| !term.is_empty())
        .filter(|term| !query_stop_word(&term.to_ascii_lowercase()))
    {
        terms.insert(format!("\"{term}\""));
        if terms.len() == 24 {
            break;
        }
    }
    if terms.is_empty() {
        return Ok(Vec::new());
    }
    let terms = terms.into_iter().collect::<Vec<_>>().join(" OR ");
    let expression = format!("project_id : \"{project_id}\" AND {{title body}} : ({terms})");
    let sql = format!(
        "{select} JOIN project_record_text ON project_record_text.rowid=v.seq
         WHERE {CONTEXT_SCOPE} AND project_record_text MATCH ?3
         ORDER BY bm25(project_record_text, 0.0, 3.0, 1.0), {CONTEXT_ORDER}, v.seq DESC LIMIT ?4"
    );
    select_records(db, &sql, params![project_id, revision, expression, limit])
}

fn query_stop_word(word: &str) -> bool {
    matches!(
        word,
        "a" | "an"
            | "and"
            | "are"
            | "did"
            | "do"
            | "does"
            | "for"
            | "how"
            | "is"
            | "it"
            | "of"
            | "or"
            | "the"
            | "this"
            | "to"
            | "was"
            | "what"
            | "why"
            | "with"
    )
}

fn include_related_decisions(
    db: &Connection,
    project_id: &str,
    revision: Option<&str>,
    limit: usize,
    records: &mut Vec<ProjectRecord>,
) -> Result<()> {
    let references: BTreeSet<_> = records
        .iter()
        .filter(|record| record.kind == RecordKind::Iteration)
        .flat_map(|record| &record.references)
        .filter(|reference| {
            reference.len() == 32 && reference.bytes().all(|c| c.is_ascii_hexdigit())
        })
        .cloned()
        .collect();
    for reference in references {
        if records.len() >= limit {
            break;
        }
        let sql = format!(
            "SELECT v.snapshot, (?2 IS NULL AND {EFFECTIVELY_SUPERSEDED})
             {CONTEXT_FROM} WHERE {CONTEXT_SCOPE} AND r.id=?3 AND r.kind='decision'
             ORDER BY v.seq DESC LIMIT 1"
        );
        if let Some(record) =
            select_records(db, &sql, params![project_id, revision, reference])?.pop()
            && !records
                .iter()
                .any(|existing| existing.version_id == record.version_id)
        {
            records.push(record);
        }
    }
    Ok(())
}

fn read_project(row: &rusqlite::Row<'_>) -> rusqlite::Result<Project> {
    let working_directory: Option<String> = row.get(3)?;
    let mut working_folders = working_directory.iter().cloned().collect::<Vec<_>>();
    working_folders.extend(
        serde_json::from_str::<Vec<String>>(&row.get::<_, String>(5)?).map_err(|error| {
            rusqlite::Error::FromSqlConversionFailure(
                5,
                rusqlite::types::Type::Text,
                Box::new(error),
            )
        })?,
    );
    Ok(Project {
        id: row.get(0)?,
        title: row.get(1)?,
        brief: row.get(2)?,
        working_directory,
        working_folders,
        archived_at_ms: row.get(4)?,
    })
}

fn archive_column(db: &Connection) -> Result<&'static str> {
    let has_archive: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='project_archives')",
        [],
        |row| row.get(0),
    )?;
    Ok(if has_archive {
        "(SELECT archived_at_ms FROM project_archives WHERE project_id=projects.id)"
    } else {
        "NULL"
    })
}

fn project_columns(db: &Connection, version: u32) -> Result<String> {
    let folder = if version >= PROJECT_DIRECTORY_SCHEMA_VERSION {
        "working_directory"
    } else {
        "NULL"
    };
    Ok(format!(
        "id, title, brief, {folder}, {}, {}",
        archive_column(db)?,
        additional_folder_column(db)?,
    ))
}

pub(crate) fn load_project(library: &Library, project_id: &str) -> Result<Project> {
    let version = library.schema_version()?;
    ensure!(
        version >= PROJECT_SCHEMA_VERSION,
        "Run init to upgrade the library for project records"
    );
    let columns = project_columns(&library.db, version)?;
    library
        .db
        .query_row(
            &format!("SELECT {columns} FROM projects WHERE id=?1"),
            [project_id],
            read_project,
        )
        .optional()?
        .context("Project not found")
}

pub(crate) fn project_document_ids(library: &Library, project_id: &str) -> Result<HashSet<String>> {
    Ok(select_project_documents(library, project_id)?
        .into_iter()
        .collect())
}

fn select_project_documents(library: &Library, project_id: &str) -> Result<Vec<String>> {
    let project = load_project(library, project_id)?;
    if library.schema_version()? < PROJECT_DIRECTORY_SCHEMA_VERSION {
        return Ok(Vec::new());
    }
    let folders = project.working_folders;
    let mut statement = library.db.prepare(
        "SELECT d.id, v.attachment, p.document_id IS NOT NULL
         FROM documents d JOIN versions v ON v.id=d.current_version
         LEFT JOIN project_documents p ON p.project_id=?1 AND p.document_id=d.id
         WHERE p.document_id IS NOT NULL OR (?2 AND NOT d.managed AND v.attachment IS NOT NULL)
         ORDER BY d.title, d.id",
    )?;
    let rows = statement.query_map(params![project_id, !folders.is_empty()], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, Option<String>>(1)?,
            row.get::<_, bool>(2)?,
        ))
    })?;
    let mut members = Vec::new();
    for row in rows {
        let (id, path, attached) = row?;
        if attached
            || path.as_deref().is_some_and(|path| {
                folders
                    .iter()
                    .any(|folder| Path::new(path).starts_with(folder))
            })
        {
            members.push(id);
        }
    }
    Ok(members)
}

fn validate_working_directory(path: &Path, allowed_root: Option<&Path>) -> Result<String> {
    ensure!(
        path.is_absolute(),
        "Enter an absolute project directory path"
    );
    let resolved = if let Some(root) = allowed_root {
        let scope_error = "Choose a project directory inside the configured import root";
        let root = root
            .canonicalize()
            .context("Open the configured import root")?;
        let resolved = path
            .canonicalize()
            .map_err(|_| anyhow::anyhow!(scope_error))?;
        ensure!(resolved.starts_with(root) && resolved.is_dir(), scope_error);
        resolved
    } else {
        let resolved = path.canonicalize().context("Open the project directory")?;
        ensure!(resolved.is_dir(), "Choose a project directory");
        resolved
    };
    Ok(resolved
        .to_str()
        .context("Project directory path must be UTF-8")?
        .to_owned())
}

fn require_record(db: &Connection, project_id: &str, record_id: &str) -> Result<()> {
    let exists: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM project_records WHERE project_id=?1 AND id=?2)",
        params![project_id, record_id],
        |row| row.get(0),
    )?;
    ensure!(exists, "Project record not found");
    Ok(())
}

fn load_record(
    db: &Connection,
    project_id: &str,
    record_id: &str,
    version: Option<&str>,
) -> Result<ProjectRecord> {
    let mut records = match version {
        Some(version) => select_records(
            db,
            "SELECT snapshot, 0 FROM project_record_versions
             WHERE project_id=?1 AND record_id=?2 AND id=?3",
            params![project_id, record_id, version],
        )?,
        None => select_records(
            db,
            &format!(
                "SELECT v.snapshot, {EFFECTIVELY_SUPERSEDED} {CURRENT_FROM}
                 WHERE r.project_id=?1 AND r.id=?2"
            ),
            params![project_id, record_id],
        )?,
    };
    records.pop().context("Project record or version not found")
}

fn select_records(db: &Connection, sql: &str, args: impl Params) -> Result<Vec<ProjectRecord>> {
    let mut statement = db.prepare(sql)?;
    let mut rows = statement.query(args)?;
    let mut records = Vec::new();
    while let Some(row) = rows.next()? {
        let snapshot: String = row.get(0)?;
        let mut record: ProjectRecord =
            serde_json::from_str(&snapshot).context("Read project record snapshot")?;
        if row.get::<_, bool>(1)? {
            record.status = RecordStatus::Superseded;
        }
        records.push(record);
    }
    Ok(records)
}

fn save_record(
    library: &mut Library,
    project_id: &str,
    kind: RecordKind,
    mut input: RecordInput,
    actor: &str,
) -> Result<ProjectRecord> {
    load_project(library, project_id)?;
    let actor = validate_text(actor, "Actor", 128, true)?.to_owned();
    let transaction = library.db.transaction()?;

    let id = if let Some(id) = &input.record_id {
        let current = load_record(&transaction, project_id, id, None)?;
        ensure!(
            current.kind == kind,
            "The project record kind cannot change"
        );
        ensure!(
            input.expected_version_id.as_deref() == Some(current.version_id.as_str()),
            "Project record changed. Reload the current version before saving."
        );
        ensure!(
            kind != RecordKind::Decision
                || current.status != RecordStatus::Superseded
                || input.status != RecordStatus::Accepted,
            "A retired decision cannot be reactivated. Publish a new decision instead."
        );
        ensure!(
            input.supersedes.is_none()
                || current.supersedes.is_none()
                || current.supersedes == input.supersedes,
            "Keep the original supersession link when revising a record"
        );
        if input.supersedes.is_none() {
            input.supersedes = current.supersedes;
        }
        if input.capture.is_none() {
            input.capture = Some(current.capture);
        }
        if input.occurred_on.is_none() {
            input.occurred_on = current.occurred_on;
        }
        id.clone()
    } else {
        ensure!(
            input.expected_version_id.is_none(),
            "Specify a record ID to revise a project record"
        );
        transaction.query_row(
            "INSERT INTO project_records(project_id, kind) VALUES (?1, ?2) RETURNING id",
            params![project_id, kind.as_str()],
            |row| row.get(0),
        )?
    };

    let input = validate_input(kind, input)?;
    if let Some(date) = &input.occurred_on {
        let valid: bool = transaction.query_row(
            "SELECT coalesce(date(?1, '+0 days')=?1, 0)",
            [date],
            |row| row.get(0),
        )?;
        ensure!(valid, "Enter a valid date in YYYY-MM-DD format");
    }

    if let Some(supersedes) = input.supersedes.as_deref() {
        ensure!(supersedes != id, "A decision cannot supersede itself");
        let target = load_record(&transaction, project_id, supersedes, None)?;
        ensure!(
            kind == RecordKind::Decision && target.kind == RecordKind::Decision,
            "A decision can supersede only another decision in its project"
        );
        ensure!(
            !reaches_predecessor(&transaction, project_id, supersedes, &id)?,
            "Decision supersession would create a cycle"
        );
    }

    let (version_id, created_at) = transaction.query_row(
        "SELECT lower(hex(randomblob(16))), strftime('%Y-%m-%dT%H:%M:%fZ','now')",
        [],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    let record = ProjectRecord {
        id,
        project_id: project_id.to_owned(),
        version_id,
        kind,
        actor,
        created_at,
        title: input.title,
        summary: input.summary,
        rationale: input.rationale,
        alternatives: input.alternatives,
        references: input.references,
        verification: input.verification,
        open_work: input.open_work,
        revision: input.revision,
        status: input.status,
        supersedes: input.supersedes,
        capture: input.capture.unwrap_or_default(),
        occurred_on: input.occurred_on,
    };
    let snapshot = serde_json::to_string(&record)?;
    ensure!(
        snapshot.len() <= MAX_RECORD_BYTES,
        "The project record exceeds the size limit"
    );
    let seq: i64 = transaction.query_row(
        "INSERT INTO project_record_versions(id, project_id, record_id, status, revision, supersedes, snapshot)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7) RETURNING seq",
        params![
            record.version_id,
            project_id,
            record.id,
            record.status.as_str(),
            record.revision,
            record.supersedes,
            snapshot,
        ],
        |row| row.get(0),
    )?;
    index_snapshot(&transaction, &record, seq)?;
    transaction.execute(
        "UPDATE project_records SET current_version_id=?1 WHERE id=?2",
        params![record.version_id, record.id],
    )?;
    transaction.commit()?;
    Ok(record)
}

fn reaches_predecessor(
    transaction: &Connection,
    project_id: &str,
    start: &str,
    destination: &str,
) -> Result<bool> {
    Ok(transaction.query_row(
        "WITH RECURSIVE predecessors(id) AS (
            VALUES (?2)
            UNION
            SELECT v.supersedes FROM predecessors p
            JOIN project_records r ON r.id=p.id AND r.project_id=?1
            JOIN project_record_versions v ON v.id=r.current_version_id
            WHERE v.supersedes IS NOT NULL
        ) SELECT EXISTS (SELECT 1 FROM predecessors WHERE id=?3)",
        params![project_id, start, destination],
        |row| row.get(0),
    )?)
}

pub(crate) fn index_snapshot(db: &Connection, record: &ProjectRecord, seq: i64) -> Result<()> {
    let mut references = db.prepare(
        "INSERT OR IGNORE INTO project_record_refs(project_id, reference, seq) VALUES (?1, ?2, ?3)",
    )?;
    for reference in &record.references {
        references.execute(params![record.project_id, reference, seq])?;
        if let Some(git) = crate::git_evidence::load_reference(db, &record.project_id, reference)? {
            references.execute(params![record.project_id, git.revision, seq])?;
            if let Some(path) = git.path {
                references.execute(params![record.project_id, path, seq])?;
            }
        }
    }
    let body = [
        record.summary.as_str(),
        record.rationale.as_str(),
        record.revision.as_deref().unwrap_or_default(),
        record.occurred_on.as_deref().unwrap_or_default(),
    ]
    .into_iter()
    .chain(
        record
            .alternatives
            .iter()
            .chain(&record.references)
            .chain(&record.verification)
            .chain(&record.open_work)
            .map(String::as_str),
    )
    .collect::<Vec<_>>()
    .join("\n");
    db.execute(
        "INSERT INTO project_record_text(rowid, project_id, title, body) VALUES (?1, ?2, ?3, ?4)",
        params![seq, record.project_id, record.title, body],
    )?;
    Ok(())
}

fn validate_input(kind: RecordKind, mut input: RecordInput) -> Result<RecordInput> {
    input.title = validate_text(&input.title, "Record title", 200, true)?.to_owned();
    input.summary = validate_text(&input.summary, "Record summary", 8 * 1024, true)?.to_owned();
    input.rationale = validate_text(
        &input.rationale,
        "Rationale",
        8 * 1024,
        kind == RecordKind::Decision
            && input.status == RecordStatus::Accepted
            && input.capture != Some(RecordCapture::RationaleUnknown),
    )?
    .to_owned();
    ensure!(
        input.capture != Some(RecordCapture::RationaleUnknown) || input.rationale.is_empty(),
        "Leave rationale blank when it is marked unknown"
    );
    input.occurred_on = input
        .occurred_on
        .as_deref()
        .map(str::trim)
        .filter(|date| !date.is_empty())
        .map(str::to_owned);
    input.revision = input
        .revision
        .as_deref()
        .map(|revision| validate_text(revision, "Revision", 512, true).map(str::to_owned))
        .transpose()?;
    for (field, entries) in [
        ("Alternatives", &mut input.alternatives),
        ("References", &mut input.references),
        ("Verification", &mut input.verification),
        ("Open work", &mut input.open_work),
    ] {
        ensure!(entries.len() <= 32, "{field} allows at most 32 entries");
        for entry in entries {
            *entry = validate_text(entry, field, 1_024, true)?.to_owned();
        }
    }
    Ok(input)
}

fn validate_text<'a>(value: &'a str, field: &str, max: usize, required: bool) -> Result<&'a str> {
    let value = value.trim();
    ensure!(!required || !value.is_empty(), "{field} is required");
    ensure!(value.len() <= max, "{field} is limited to {max} bytes");
    ensure!(
        !value.contains('\0'),
        "{field} contains an invalid character"
    );
    Ok(value)
}

fn validate_limit(limit: usize, max: usize) -> Result<()> {
    ensure!(
        limit > 0 && limit <= max,
        "Limit must be between 1 and {max}"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::fs;

    fn decision(title: &str, change: &str, revision: &str) -> RecordInput {
        RecordInput {
            title: title.into(),
            summary: change.into(),
            rationale: "Keep the visible divider thin while making it easier to grab.".into(),
            alternatives: vec!["Thicken the visible line".into()],
            references: vec!["apps/frontend/src/style.css".into(), "PR-42".into()],
            verification: vec!["Resized the pane in the desktop smoke test".into()],
            revision: Some(revision.into()),
            status: RecordStatus::Accepted,
            ..RecordInput::default()
        }
    }

    #[test]
    fn captures_project_rationale_and_finds_current_and_historical_versions() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path().join("library");
        let workspace = Workspace::init(&root)?;
        let project = workspace.create_project("Workspace", "Local research tool")?;
        let unrelated = workspace.create_project("Other project", "")?;
        let original = workspace.record_project(
            &project.id,
            RecordKind::Decision,
            decision("Pane divider choice", "Widen the hit target", "commit-one"),
            "agent",
        )?;
        let reviewed = workspace.record_project(
            &project.id,
            RecordKind::Decision,
            RecordInput {
                record_id: Some(original.id.clone()),
                expected_version_id: Some(original.version_id.clone()),
                verification: vec!["Verified alongside a keyboard resize test".into()],
                ..decision("Pane divider choice", "Widen the hit target", "commit-two")
            },
            "developer",
        )?;
        assert_ne!(reviewed.version_id, original.version_id);
        assert!(
            workspace
                .record_project(
                    &project.id,
                    RecordKind::Decision,
                    RecordInput {
                        record_id: Some(original.id.clone()),
                        expected_version_id: Some(original.version_id.clone()),
                        ..decision("Stale edit", "Lose recorded evidence", "commit-three")
                    },
                    "agent",
                )
                .is_err()
        );
        let replacement = workspace.record_project(
            &project.id,
            RecordKind::Decision,
            RecordInput {
                supersedes: Some(original.id.clone()),
                ..decision(
                    "Revised pane divider",
                    "Use a wider invisible grip",
                    "commit-three",
                )
            },
            "developer",
        )?;
        workspace.record_project(
            &unrelated.id,
            RecordKind::Decision,
            decision(
                "Separate divider",
                "Retain isolated evidence",
                "commit-three",
            ),
            "agent",
        )?;
        workspace.record_project(
            &project.id,
            RecordKind::Iteration,
            RecordInput {
                title: "Verify pane changes".into(),
                summary: "Shipped the accessible resize target.".into(),
                references: vec![replacement.id.clone(), "issue-531".into()],
                verification: vec!["desktop smoke".into()],
                status: RecordStatus::Accepted,
                ..RecordInput::default()
            },
            "agent",
        )?;

        let reopened = Workspace::open(&root)?;
        assert_eq!(reopened.list_projects()?.len(), 2);
        let current =
            reopened.get_project_context(&project.id, "apps/frontend/src/style.css", None, 10)?;
        assert_eq!(current.records[0], replacement);
        assert_eq!(current.records[1].status, RecordStatus::Superseded);
        assert_eq!(current.records[1].version_id, reviewed.version_id);
        let history =
            reopened.get_project_context(&project.id, "pane divider", Some("commit-one"), 10)?;
        assert_eq!(history.records, vec![original.clone()]);
        assert_eq!(
            reopened.get_project_record(&project.id, &original.id, Some(&original.version_id))?,
            original
        );
        assert_eq!(
            reopened.list_project_record_versions(&project.id, &original.id)?,
            vec![reviewed.clone(), original.clone()]
        );
        let linked = reopened.get_project_context(&project.id, "issue-531", None, 10)?;
        assert!(!linked.missing);
        assert_eq!(linked.records.len(), 2);
        assert_eq!(linked.records[0].kind, RecordKind::Iteration);
        assert_eq!(linked.records[1], replacement);
        assert!(
            reopened
                .get_project_context(&project.id, "unknownkeyword", None, 10)?
                .missing
        );
        assert!(
            reopened
                .get_project_record(&unrelated.id, &reviewed.id, None)
                .is_err()
        );
        Ok(())
    }

    #[test]
    fn upgrades_legacy_library_preserving_documents_and_persists_named_sessions() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path().join("library");
        let workspace = Workspace::init(&root)?;
        let note = workspace.create_note("Original note")?;

        // Remove the v6 tables to reproduce the previous schema.
        Connection::open(root.join("library.sqlite"))?.execute_batch(
            "DROP TABLE project_documents;
             DROP TABLE project_record_refs;
             DROP TABLE project_record_versions;
             DROP TABLE project_record_text;
             DROP TABLE project_records;
             DROP TABLE projects;
             DROP TABLE workspace_sessions;
             PRAGMA user_version=5;",
        )?;
        let legacy = Workspace::open(&root)?;
        assert!(legacy.list_projects()?.is_empty());
        assert_eq!(legacy.get_session("desktop")?, None);
        assert_eq!(
            legacy.inspect(&note.id)?.document.version_id,
            note.version_id
        );

        let workspace = Workspace::open_or_upgrade(&root)?;
        assert_eq!(
            Library::open_read_only(&root)?.schema_version()?,
            crate::library::SCHEMA_VERSION
        );
        let first = json!({"page": 2, "theme": "dark"});
        workspace.save_session("desktop", first.clone())?;
        workspace.save_session("agent", json!({"page": 10}))?;
        assert!(workspace.save_session("desktop", json!(1)).is_err());
        assert!(
            workspace
                .save_session(
                    "desktop",
                    json!({"oversized": "a".repeat(MAX_SESSION_BYTES)})
                )
                .is_err()
        );
        let reopened = Workspace::open(&root)?;
        assert_eq!(reopened.get_session("desktop")?, Some(first));
        assert_eq!(reopened.get_session("agent")?, Some(json!({"page": 10})));
        assert_eq!(
            reopened.inspect(&note.id)?.document.version_id,
            note.version_id
        );
        Ok(())
    }

    #[test]
    fn project_documents_include_registered_paths_and_explicit_memberships() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let workspace = Workspace::init(&temp.path().join("library"))?;
        let project_path = temp.path().join("project");
        let adjacent_path = temp.path().join("project-old");
        fs::create_dir_all(project_path.join("docs"))?;
        fs::create_dir(&adjacent_path)?;
        let local = project_path.join("docs/readme.md");
        let external = adjacent_path.join("report.md");
        let invisible = project_path.join("unregistered.md");
        fs::write(&local, "Registered project documentation")?;
        fs::write(&external, "Registered report from an adjacent directory")?;
        fs::write(&invisible, "Present on disk only")?;
        let local_doc = workspace.register_file(&local, None)?;
        let external_doc = workspace.register_file(&external, None)?;

        assert!(
            workspace
                .create_project_with_directory("Invalid", "", Some(&local), None)
                .is_err()
        );
        assert!(
            workspace
                .create_project_with_directory(
                    "Out of scope",
                    "",
                    Some(&adjacent_path),
                    Some(&project_path)
                )
                .is_err()
        );
        assert!(workspace.list_projects()?.is_empty());
        let project = workspace.create_project_with_directory(
            "Working project",
            "",
            Some(&project_path.join("docs/..")),
            Some(temp.path()),
        )?;
        assert_eq!(
            project.working_directory.as_deref().map(Path::new),
            Some(project_path.canonicalize()?.as_path())
        );
        let other = workspace.create_project("Other project", "")?;
        let project_ids = || workspace.read(|library| project_document_ids(library, &project.id));
        assert_eq!(project_ids()?, HashSet::from([local_doc.id.clone()]));
        assert!(workspace.list_project_documents(&other.id)?.is_empty());

        workspace.set_project_document(&project.id, &external_doc.id, true)?;
        workspace.set_project_document(&project.id, &external_doc.id, true)?;
        assert_eq!(
            project_ids()?,
            HashSet::from([local_doc.id.clone(), external_doc.id.clone()])
        );
        assert_eq!(workspace.list_project_documents(&project.id)?.len(), 2);
        assert_eq!(
            Workspace::open(workspace.root())?.get_project(&project.id)?,
            project
        );

        let unlinked = workspace.set_project_directory(&project.id, None, None)?;
        assert_eq!(unlinked.working_directory, None);
        assert_eq!(project_ids()?, HashSet::from([external_doc.id.clone()]));
        workspace.set_project_document(&project.id, &external_doc.id, false)?;
        workspace.set_project_document(&project.id, &external_doc.id, false)?;
        assert!(project_ids()?.is_empty());
        assert_eq!(workspace.list()?.len(), 2);
        assert_eq!(
            fs::read_to_string(external)?,
            "Registered report from an adjacent directory"
        );
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn rejects_project_directory_symlinks_outside_the_import_root() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path().join("authorized");
        let other = temp.path().join("other");
        fs::create_dir(&root)?;
        fs::create_dir(&other)?;
        let redirected = root.join("redirected");
        std::os::unix::fs::symlink(&other, &redirected)?;
        let workspace = Workspace::init(&temp.path().join("library"))?;
        let project = workspace.create_project("New project", "")?;
        assert!(
            workspace
                .set_project_directory(&project.id, Some(&redirected), Some(&root))
                .is_err()
        );
        assert_eq!(workspace.get_project(&project.id)?.working_directory, None);
        Ok(())
    }

    #[test]
    fn version_eight_projects_open_read_only_and_keep_their_records_after_upgrade() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path().join("library");
        let workspace = Workspace::init(&root)?;
        let project = workspace.create_project("Earlier project", "Preserve my records")?;
        let record = workspace.record_project(
            &project.id,
            RecordKind::Decision,
            decision(
                "Keep document IDs",
                "Upgrade the existing library",
                "commit",
            ),
            "agent",
        )?;
        let database = Connection::open(root.join("library.sqlite"))?;
        database.execute_batch(
            "DROP TABLE project_documents;
             ALTER TABLE projects DROP COLUMN working_directory;
             PRAGMA user_version=8;",
        )?;

        let legacy = Workspace::open(&root)?;
        assert_eq!(legacy.list_projects()?, std::slice::from_ref(&project));
        assert!(legacy.list_project_documents(&project.id)?.is_empty());
        assert_eq!(
            legacy.list_project_records(&project.id, 0, 10)?,
            std::slice::from_ref(&record)
        );
        assert_eq!(
            database.pragma_query_value(None, "user_version", |row| row.get::<_, u32>(0))?,
            8
        );
        let upgraded = Workspace::open_or_upgrade(&root)?;
        assert_eq!(upgraded.get_project(&project.id)?, project);
        assert_eq!(upgraded.list_project_records(&project.id, 0, 10)?, [record]);
        assert!(
            upgraded
                .set_project_directory(&project.id, Some(temp.path()), None)
                .is_err()
        );
        let working = temp.path().join("working");
        fs::create_dir(&working)?;
        let linked = upgraded.set_project_directory(&project.id, Some(&working), None)?;
        assert!(linked.working_directory.is_some());
        Ok(())
    }
}
