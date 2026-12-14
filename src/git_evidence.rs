use std::fs;
use std::io::{ErrorKind, Read};
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;

use anyhow::{Context, Result, ensure};
use rmcp::schemars::{self, JsonSchema};
use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::library::Library;
use crate::projects::{Project, load_project};
use crate::workspace::Workspace;

const VERSION: u32 = 8;
const PREFIX: &str = "knowledge://git/";
const MAX_FILE_BYTES: usize = 4 * 1024 * 1024;
const MAX_EXCERPT_BYTES: usize = 24 * 1024;
const MAX_LINES: u32 = 200;

pub(crate) const SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS project_git_repositories (
        id TEXT PRIMARY KEY NOT NULL DEFAULT (lower(hex(randomblob(16)))),
        project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
        path TEXT NOT NULL,
        access_root TEXT,
        UNIQUE (project_id, path),
        UNIQUE (project_id, id)
    );
    CREATE TABLE IF NOT EXISTS project_git_evidence (
        id TEXT PRIMARY KEY NOT NULL DEFAULT (lower(hex(randomblob(16)))),
        project_id TEXT NOT NULL,
        repository_id TEXT NOT NULL,
        revision TEXT NOT NULL,
        subject TEXT NOT NULL,
        path TEXT,
        line_start INTEGER,
        line_end INTEGER,
        FOREIGN KEY (project_id, repository_id) REFERENCES project_git_repositories(project_id, id) ON DELETE CASCADE
    );
    CREATE INDEX IF NOT EXISTS project_git_evidence_repository ON project_git_evidence(project_id, repository_id);
";

#[derive(Debug, Serialize)]
pub struct GitRepository {
    pub id: String,
    pub path: String,
    pub working_directory: bool,
    #[serde(skip)]
    access_root: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GitPin {
    pub repository_id: String,
    /// A revision in the linked repository. Defaults to HEAD.
    pub revision: Option<String>,
    /// Repository-relative file path. Omit for a commit citation.
    pub path: Option<String>,
    pub line_start: Option<u32>,
    pub line_end: Option<u32>,
}

#[derive(Debug, Serialize)]
pub struct GitEvidence {
    pub reference: String,
    pub repository_id: String,
    pub revision: String,
    pub subject: String,
    pub path: Option<String>,
    pub line_start: Option<u32>,
    pub line_end: Option<u32>,
}

#[derive(Debug, Serialize)]
pub struct GitExcerpt {
    #[serde(flatten)]
    pub evidence: GitEvidence,
    pub text: Option<String>,
}

impl Workspace {
    pub fn list_git_repositories(&self, project_id: &str) -> Result<Vec<GitRepository>> {
        self.list_git_repositories_scoped(project_id, None)
    }

    pub(crate) fn list_git_repositories_scoped(
        &self,
        project_id: &str,
        allowed_root: Option<&Path>,
    ) -> Result<Vec<GitRepository>> {
        let (repositories, directories) = self.read(|library| {
            if library.schema_version()? < VERSION {
                return Ok((Vec::new(), Vec::new()));
            }
            let directories = load_project(library, project_id)?.working_folders;
            let mut query = library.db.prepare(
                "SELECT id, path, access_root FROM project_git_repositories WHERE project_id=?1
                 ORDER BY path LIMIT 100",
            )?;
            let repositories = query
                .query_map([project_id], repository_row)?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok((repositories, directories))
        })?;
        let mut by_path: std::collections::BTreeMap<_, _> = repositories
            .into_iter()
            .map(|repo| (repo.path.clone(), repo))
            .collect();
        let mut repositories = Vec::new();
        for directory in directories {
            if allowed_root.is_none_or(|root| Path::new(&directory).starts_with(root))
                && let Some(repository) = working_directory_repository(project_id, directory)
            {
                let mut existing = by_path.remove(&repository.path).unwrap_or(repository);
                existing.working_directory = true;
                repositories.push(existing);
            }
        }
        repositories.extend(by_path.into_values().take(100 - repositories.len()));
        Ok(repositories)
    }

    /// Local hint only: compare a user-selected checkout with already-linked
    /// directories. Never scan disk or disclose a configured Git remote.
    pub fn suggest_projects_for_folder(&self, path: &Path) -> Result<Vec<Project>> {
        let candidate = path.canonicalize().context("Open the selected directory")?;
        ensure!(candidate.is_dir(), "Choose a project directory");
        let projects = self
            .list_projects()?
            .into_iter()
            .filter(|project| project.archived_at_ms.is_none())
            .collect::<Vec<_>>();
        let direct = projects
            .iter()
            .filter(|project| {
                project
                    .working_folders
                    .iter()
                    .any(|folder| Path::new(folder) == candidate)
            })
            .cloned()
            .collect::<Vec<_>>();
        if !direct.is_empty() {
            return Ok(direct);
        }
        let Some(origin) = local_origin(&candidate) else {
            return Ok(Vec::new());
        };
        Ok(projects
            .into_iter()
            .filter(|project| {
                project.working_folders.iter().any(|folder| {
                    let known = Path::new(folder);
                    known.canonicalize().is_ok_and(|path| path == known)
                        && local_origin(known).as_ref() == Some(&origin)
                })
            })
            .collect())
    }

    pub fn link_git_repository(
        &self,
        project_id: &str,
        path: &Path,
        allowed_root: Option<&Path>,
    ) -> Result<GitRepository> {
        ensure!(
            path.is_absolute(),
            "Enter an absolute path to the Git repository"
        );
        let selected = path.canonicalize().context("Open the selected directory")?;
        ensure!(selected.is_dir(), "Select a Git repository directory");
        if let Some(allowed_root) = allowed_root {
            ensure!(
                selected.starts_with(allowed_root),
                "Select a directory inside the configured import root"
            );
        }
        let root = repository_root(&selected)?;
        if let Some(allowed_root) = allowed_root {
            ensure!(
                root.starts_with(allowed_root),
                "The Git repository must be inside the configured import root"
            );
            check_object_scope(&root, allowed_root)?;
        }
        let root = root.to_str().context("Git repository path must be UTF-8")?;
        let scope = allowed_root
            .map(|path| path.to_str().context("The import root must be UTF-8"))
            .transpose()?;
        self.write_locked(|library| {
            library
                .db
                .query_row(
                    "INSERT INTO project_git_repositories(project_id, path, access_root) VALUES (?1, ?2, ?3)
                 ON CONFLICT(project_id, path) DO UPDATE SET path=excluded.path RETURNING id, path, access_root",
                    params![project_id, root, scope],
                    repository_row,
                )
                .context("Link the repository to the selected project")
        })
    }

    pub fn pin_git_evidence(
        &self,
        project_id: &str,
        input: GitPin,
        allowed_root: Option<&Path>,
    ) -> Result<GitEvidence> {
        let (repository, discovered) = self.read(|library| {
            let saved = find_repository(&library.db, project_id, &input.repository_id)?;
            let directories = if saved.is_none() && library.schema_version()? >= VERSION {
                load_project(library, project_id)?.working_folders
            } else {
                Vec::new()
            };
            Ok((saved, directories))
        })?;
        let automatic = repository.is_none();
        let mut repository = repository
            .or_else(|| {
                discovered
                    .into_iter()
                    .filter(|directory| {
                        allowed_root.is_none_or(|root| Path::new(directory).starts_with(root))
                    })
                    .filter_map(|directory| working_directory_repository(project_id, directory))
                    .find(|candidate| candidate.id == input.repository_id)
            })
            .context("The Git repository is not linked to this project")?;
        if automatic {
            repository.access_root = allowed_root
                .map(|path| {
                    path.to_str()
                        .context("The import root must be UTF-8")
                        .map(str::to_owned)
                })
                .transpose()?;
        }
        let root = Path::new(&repository.path);
        verify_repository(&repository, allowed_root)?;
        let rev = input.revision.as_deref().map(str::trim).unwrap_or("HEAD");
        ensure!(
            !rev.is_empty() && rev.len() <= 256 && !rev.chars().any(char::is_control),
            "Enter a valid Git revision"
        );
        let expression = format!("{rev}^{{commit}}");
        let revision = git(
            root,
            &["rev-parse", "--verify", "--end-of-options", &expression],
            512,
        )
        .context("Resolve the Git revision to a commit")?;
        let revision = revision.trim();
        ensure!(
            [40, 64].contains(&revision.len())
                && revision.bytes().all(|byte| byte.is_ascii_hexdigit()),
            "Git returned an invalid commit ID"
        );
        let subject = git(
            root,
            &[
                "log",
                "-1",
                "--no-show-signature",
                "--format=%s",
                revision,
                "--",
            ],
            4_096,
        )
        .context("Read the pinned commit subject")?;
        let path = input.path.as_deref().filter(|path| !path.is_empty());
        let (start, end) = if let Some(path) = path {
            let source = read_source(root, revision, path)?;
            let start = input.line_start.unwrap_or(1);
            let end = match (input.line_start, input.line_end) {
                (_, Some(end)) => end,
                (Some(start), None) => start,
                (None, None) => (source.lines().count() as u32).clamp(1, MAX_LINES),
            };
            excerpt(&source, start, end)?;
            (Some(start), Some(end))
        } else {
            ensure!(
                input.line_start.is_none() && input.line_end.is_none(),
                "Enter a file path for a Git line range"
            );
            (None, None)
        };
        self.write_locked(|library| {
            if automatic {
                ensure!(
                    load_project(library, project_id)?.working_folders.contains(&repository.path),
                    "The project's working directory changed. Select the repository again."
                );
            }
            let transaction = library.db.transaction()?;
            let repository_id = if automatic {
                let saved = transaction.query_row(
                    "INSERT INTO project_git_repositories(id, project_id, path, access_root) VALUES (?1, ?2, ?3, ?4)
                     ON CONFLICT(project_id, path) DO UPDATE SET path=excluded.path RETURNING id, path, access_root",
                    params![repository.id, project_id, repository.path, repository.access_root],
                    repository_row,
                )?;
                if saved.access_root != repository.access_root {
                    verify_repository(&saved, allowed_root)?;
                }
                saved.id
            } else {
                repository.id
            };
            let arguments = params![project_id, repository_id, revision, path, start, end];
            let existing = transaction.query_row(
                "SELECT id, repository_id, revision, subject, path, line_start, line_end
                 FROM project_git_evidence WHERE project_id=?1 AND repository_id=?2 AND revision=?3
                 AND path IS ?4 AND line_start IS ?5 AND line_end IS ?6 LIMIT 1",
                arguments, evidence_row,
            ).optional()?;
            let evidence = if let Some(evidence) = existing {
                evidence
            } else {
                transaction.query_row(
                    "INSERT INTO project_git_evidence(project_id, repository_id, revision, path, line_start, line_end, subject)
                     VALUES (?1,?2,?3,?4,?5,?6,?7) RETURNING id,repository_id,revision,subject,path,line_start,line_end",
                    params![project_id, repository_id, revision, path, start, end, subject.trim()], evidence_row,
                )?
            };
            transaction.commit()?;
            Ok(evidence)
        })
    }

    pub fn open_git_evidence(&self, project_id: &str, reference: &str) -> Result<GitExcerpt> {
        let (evidence, repository, saved) = self.read(|library| {
            let evidence = load_reference(&library.db, project_id, reference)?
                .context("The Git evidence does not belong to this project")?;
            let repository = load_repository(&library.db, project_id, &evidence.repository_id)?;
            let saved = crate::portable::git_excerpt(&library.db, reference)?;
            Ok((evidence, repository, saved))
        })?;
        let text = match saved {
            Some(text) => text,
            None => read_pinned_text(&repository, &evidence, None)?,
        };
        Ok(GitExcerpt { evidence, text })
    }
}

/// Portable export reads only the pinned excerpt, not the repository. Refuse
/// external object stores even if the original local link had no import scope.
pub(crate) fn portable_excerpt(
    library: &Library,
    project_id: &str,
    reference: &str,
) -> Result<Option<String>> {
    let evidence = load_reference(&library.db, project_id, reference)?
        .context("The Git evidence does not belong to this project")?;
    if let Some(saved) = crate::portable::git_excerpt(&library.db, reference)? {
        return Ok(saved);
    }
    let repository = load_repository(&library.db, project_id, &evidence.repository_id)?;
    let root = Path::new(&repository.path);
    ensure!(
        root.is_absolute() && root.canonicalize()? == root,
        "Pinned Git repository does not have a canonical local directory"
    );
    read_pinned_text(&repository, &evidence, Some(root))
}

fn read_pinned_text(
    repository: &GitRepository,
    evidence: &GitEvidence,
    boundary: Option<&Path>,
) -> Result<Option<String>> {
    let root = Path::new(&repository.path);
    ensure!(
        root.is_absolute(),
        "This Git citation was restored without its original excerpt"
    );
    verify_repository(repository, boundary)?;
    if let Some(path) = evidence.path.as_deref() {
        let source = read_source(root, &evidence.revision, path)?;
        Ok(Some(excerpt(
            &source,
            evidence.line_start.unwrap_or(1),
            evidence.line_end.unwrap_or(1),
        )?))
    } else {
        git(
            root,
            &[
                "cat-file",
                "-e",
                &format!("{}^{{commit}}", evidence.revision),
            ],
            4_096,
        )
        .context("The pinned commit is unavailable")?;
        Ok(None)
    }
}

pub(crate) fn load_reference(
    db: &Connection,
    project_id: &str,
    reference: &str,
) -> Result<Option<GitEvidence>> {
    let Some(id) = reference.strip_prefix(PREFIX) else {
        return Ok(None);
    };
    ensure!(
        id.len() == 32 && id.bytes().all(|byte| byte.is_ascii_hexdigit()),
        "Invalid Git evidence reference"
    );
    let evidence = db
        .query_row(
            "SELECT id, repository_id, revision, subject, path, line_start, line_end
         FROM project_git_evidence WHERE project_id=?1 AND id=?2",
            params![project_id, id],
            evidence_row,
        )
        .optional()?
        .context("The Git evidence does not belong to this project")?;
    Ok(Some(evidence))
}

fn load_repository(db: &Connection, project_id: &str, id: &str) -> Result<GitRepository> {
    find_repository(db, project_id, id)?.context("The Git repository is not linked to this project")
}

fn find_repository(db: &Connection, project_id: &str, id: &str) -> Result<Option<GitRepository>> {
    let sql = if db.pragma_query_value(None, "user_version", |r| r.get::<_, u32>(0))? == 7 {
        "SELECT id, path, NULL FROM project_git_repositories WHERE project_id=?1 AND id=?2"
    } else {
        "SELECT id, path, access_root FROM project_git_repositories WHERE project_id=?1 AND id=?2"
    };
    Ok(db
        .query_row(sql, params![project_id, id], repository_row)
        .optional()?)
}

fn working_directory_repository(project_id: &str, path: String) -> Option<GitRepository> {
    let root = Path::new(&path);
    if !root.join(".git").exists() || repository_root(root).ok()? != root {
        return None;
    }
    let mut digest = Sha256::new();
    digest.update(project_id);
    digest.update([0]);
    digest.update(&path);
    Some(GitRepository {
        id: format!("working-directory-{:x}", digest.finalize()),
        path,
        working_directory: true,
        access_root: None,
    })
}

fn local_origin(root: &Path) -> Option<String> {
    if !root.join(".git").exists() || repository_root(root).ok()? != root {
        return None;
    }
    let remote = git(
        root,
        &[
            "config",
            "--local",
            "--no-includes",
            "--get",
            "remote.origin.url",
        ],
        4_096,
    )
    .ok()?;
    let input = remote.trim();
    let (host, path) = if let Ok(url) = url::Url::parse(input)
        && matches!(url.scheme(), "https" | "http" | "ssh" | "git")
    {
        if url.query().is_some() || url.fragment().is_some() {
            return None;
        }
        let host = url.host_str()?.to_ascii_lowercase();
        let host = url
            .port()
            .map_or(host.clone(), |port| format!("{host}:{port}"));
        (host, url.path().trim_start_matches('/').to_owned())
    } else {
        // Git's scp-style syntax, e.g. git@example.com:org/repo.git.
        // Do not infer identity from local paths or credential helpers.
        let (address, path) = input.split_once(':')?;
        let (_, host) = address.rsplit_once('@')?;
        if host.is_empty()
            || !host
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'))
        {
            return None;
        }
        (
            host.to_ascii_lowercase(),
            path.trim_start_matches('/').to_owned(),
        )
    };
    let path = path.trim_end_matches('/');
    let path = path.strip_suffix(".git").unwrap_or(path);
    if path.is_empty()
        || path
            .chars()
            .any(|c| c.is_control() || matches!(c, '?' | '#'))
    {
        return None;
    }
    Some(format!("{host}/{path}"))
}

fn repository_row(row: &Row<'_>) -> rusqlite::Result<GitRepository> {
    Ok(GitRepository {
        id: row.get(0)?,
        path: row.get(1)?,
        working_directory: false,
        access_root: row.get(2)?,
    })
}

fn evidence_row(row: &Row<'_>) -> rusqlite::Result<GitEvidence> {
    let id: String = row.get(0)?;
    Ok(GitEvidence {
        reference: format!("{PREFIX}{id}"),
        repository_id: row.get(1)?,
        revision: row.get(2)?,
        subject: row.get(3)?,
        path: row.get(4)?,
        line_start: row.get(5)?,
        line_end: row.get(6)?,
    })
}

fn repository_root(path: &Path) -> Result<PathBuf> {
    let root = git(path, &["rev-parse", "--show-toplevel"], 8_192)
        .context("Find the existing Git working tree")?;
    Path::new(root.trim_end_matches(['\n', '\r']))
        .canonicalize()
        .context("Open the Git working tree")
}

fn verify_repository(repository: &GitRepository, caller_root: Option<&Path>) -> Result<()> {
    let root = Path::new(&repository.path);
    ensure!(
        root.is_absolute(),
        "This Git reference has no local repository"
    );
    let recorded_root = repository.access_root.as_deref().map(Path::new);
    for boundary in [recorded_root, caller_root].into_iter().flatten() {
        ensure!(
            root.starts_with(boundary),
            "The Git repository is outside its allowed directory"
        );
    }
    ensure!(
        repository_root(root)? == root,
        "The linked Git repository moved"
    );
    if let Some(recorded) = recorded_root {
        check_object_scope(root, recorded)?;
    }
    if let Some(caller) = caller_root.filter(|caller| Some(*caller) != recorded_root) {
        check_object_scope(root, caller)?;
    }
    Ok(())
}

fn check_object_scope(repository: &Path, boundary: &Path) -> Result<()> {
    let paths = git(
        repository,
        &[
            "rev-parse",
            "--path-format=absolute",
            "--absolute-git-dir",
            "--git-common-dir",
            "--git-path",
            "objects",
        ],
        24_576,
    )
    .context("Locate the repository's Git data")?;
    let mut locations = paths.lines();
    let mut inside = || -> Result<PathBuf> {
        let path = Path::new(
            locations
                .next()
                .context("Git did not report a storage path")?,
        )
        .canonicalize()?;
        ensure!(
            path.starts_with(boundary),
            "Git data must be inside the allowed directory"
        );
        Ok(path)
    };
    inside()?;
    inside()?;
    let objects = inside()?;
    ensure!(
        locations.next().is_none(),
        "Git reported an invalid storage path"
    );
    for file in ["alternates", "http-alternates"] {
        match fs::symlink_metadata(objects.join("info").join(file)) {
            Ok(_) => anyhow::bail!("A scoped repository must use its own Git object storage"),
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
    }
    // Git follows object store links itself. A scoped link only trusts data in
    // that store, so reject indirect layouts before reading any object.
    let mut directories = vec![objects];
    while let Some(directory) = directories.pop() {
        for entry in fs::read_dir(directory)? {
            let entry = entry?;
            let kind = entry.file_type()?;
            ensure!(
                !kind.is_symlink(),
                "Git object storage contains a symbolic link"
            );
            if kind.is_dir() {
                directories.push(entry.path());
            }
        }
    }
    Ok(())
}

fn read_source(root: &Path, revision: &str, path: &str) -> Result<String> {
    ensure!(
        !path.is_empty()
            && path.len() <= 1_024
            && !path.chars().any(char::is_control)
            && Path::new(path)
                .components()
                .all(|part| matches!(part, Component::Normal(_))),
        "Enter a repository-relative file path"
    );
    git(
        root,
        &["cat-file", "blob", &format!("{revision}:{path}")],
        MAX_FILE_BYTES,
    )
    .context("Read the file from the pinned Git commit")
}

fn excerpt(source: &str, start: u32, end: u32) -> Result<String> {
    ensure!(
        start > 0 && end >= start && end - start < MAX_LINES,
        "Select up to {MAX_LINES} lines"
    );
    let count = (end - start + 1) as usize;
    let lines: Vec<_> = source
        .split_inclusive('\n')
        .skip(start as usize - 1)
        .take(count)
        .collect();
    if source.is_empty() && start == 1 && end == 1 {
        return Ok(String::new());
    }
    ensure!(
        lines.len() == count,
        "The line range extends beyond the pinned file"
    );
    ensure!(
        lines.iter().map(|line| line.len()).sum::<usize>() <= MAX_EXCERPT_BYTES,
        "Select a smaller Git line range"
    );
    Ok(lines.concat())
}

fn git(root: &Path, args: &[&str], max: usize) -> Result<String> {
    let mut child = crate::host::command("git")?
        .args(["--no-pager", "-C"])
        .arg(root)
        .args(args)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_COMMON_DIR")
        .env_remove("GIT_OBJECT_DIRECTORY")
        .env_remove("GIT_ALTERNATE_OBJECT_DIRECTORIES")
        .env_remove("GIT_CONFIG_COUNT")
        .env_remove("GIT_CONFIG_PARAMETERS")
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .context("Start Git (install Git to use repository evidence)")?;
    let mut output = Vec::new();
    let result = child
        .stdout
        .take()
        .context("Open Git output")?
        .take(max as u64 + 1)
        .read_to_end(&mut output);
    if result.is_err() || output.len() > max {
        let _ = child.kill();
    }
    let status = child.wait()?;
    result?;
    ensure!(output.len() <= max, "Git output exceeds the size limit");
    ensure!(
        status.success(),
        "Git could not resolve the requested repository or object"
    );
    String::from_utf8(output).context("The pinned Git source must be UTF-8 text")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::projects::{RecordCapture, RecordInput, RecordKind, RecordStatus};
    use std::fs;

    #[test]
    fn scoped_repository_rejects_git_data_outside_the_import_root() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let allowed = directory.path().join("allowed");
        let repo = allowed.join("visible");
        fs::create_dir_all(&repo)?;
        let external = directory.path().join("external-git-data");
        git(
            &repo,
            &[
                "init",
                "-q",
                "--separate-git-dir",
                external.to_str().context("Test path")?,
            ],
            4_096,
        )?;
        let workspace = Workspace::init(&directory.path().join("library"))?;
        let project = workspace.create_project("Scoped project", "")?;
        let result = workspace.link_git_repository(&project.id, &repo, Some(&allowed));
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("Git data must be inside")
        );
        assert!(workspace.list_git_repositories(&project.id)?.is_empty());
        assert!(
            workspace
                .link_git_repository(&project.id, &repo, None)
                .is_ok()
        );
        let detected = workspace.create_project_with_directory(
            "Detected project",
            "",
            Some(&repo),
            Some(&allowed),
        )?;
        let mut repositories = workspace.list_git_repositories(&detected.id)?;
        assert_eq!(repositories.len(), 1);
        let repository = repositories.pop().context("Detected Git repository")?;
        let result = workspace.pin_git_evidence(
            &detected.id,
            GitPin {
                repository_id: repository.id,
                revision: None,
                path: None,
                line_start: None,
                line_end: None,
            },
            Some(&allowed),
        );
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("Git data must be inside")
        );
        workspace.set_project_directory(&detected.id, None, None)?;
        assert!(workspace.list_git_repositories(&detected.id)?.is_empty());
        Ok(())
    }

    #[test]
    fn working_directory_discovery_pins_without_a_manual_link() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let repository = directory.path().join("project files");
        let nested = repository.join("nested");
        fs::create_dir_all(&nested)?;
        git(&repository, &["init", "-q"], 4_096)?;
        git(
            &repository,
            &[
                "-c",
                "user.name=Tester",
                "-c",
                "user.email=test@example.invalid",
                "-c",
                "commit.gpgSign=false",
                "commit",
                "--allow-empty",
                "-qm",
                "Initial project",
            ],
            4_096,
        )?;
        let workspace = Workspace::init(&directory.path().join("library"))?;
        let project = workspace.create_project_with_directory(
            "Detected project",
            "",
            Some(&repository),
            None,
        )?;
        let other = workspace.create_project_with_directory(
            "Other project",
            "",
            Some(&repository),
            None,
        )?;
        let nested_project =
            workspace.create_project_with_directory("Nested project", "", Some(&nested), None)?;
        assert!(
            workspace
                .list_git_repositories(&nested_project.id)?
                .is_empty()
        );

        let mut candidates = workspace.list_git_repositories(&project.id)?;
        assert_eq!(candidates.len(), 1);
        let candidate = candidates.pop().context("Detected Git repository")?;
        assert!(candidate.working_directory);
        assert_eq!(candidate.path, repository.to_str().context("Test path")?);
        let pin = |revision: Option<String>| GitPin {
            repository_id: candidate.id.clone(),
            revision,
            path: None,
            line_start: None,
            line_end: None,
        };
        assert!(
            workspace
                .pin_git_evidence(&other.id, pin(None), None)
                .is_err()
        );
        assert!(
            workspace
                .pin_git_evidence(&project.id, pin(Some("missing-ref".into())), None)
                .is_err()
        );
        workspace.read(|library| {
            let count: u32 = library.db.query_row(
                "SELECT count(*) FROM project_git_repositories",
                [],
                |row| row.get(0),
            )?;
            assert_eq!(count, 0);
            Ok(())
        })?;
        let evidence =
            workspace.pin_git_evidence(&project.id, pin(None), Some(directory.path()))?;
        assert_eq!(evidence.repository_id, candidate.id);
        assert_eq!(
            workspace
                .pin_git_evidence(&project.id, pin(None), None)?
                .reference,
            evidence.reference
        );
        let existing = workspace.link_git_repository(&other.id, &repository, None)?;
        let mut listed = workspace.list_git_repositories(&other.id)?;
        assert_eq!(listed.len(), 1);
        let listed = listed.pop().context("Previously linked Git repository")?;
        assert!(listed.working_directory);
        assert_eq!(listed.id, existing.id);

        workspace.set_project_directory(&project.id, Some(&nested), None)?;
        let mut listed = workspace.list_git_repositories(&project.id)?;
        assert_eq!(listed.len(), 1);
        assert!(
            !listed
                .pop()
                .context("Previously pinned Git repository")?
                .working_directory
        );
        assert_eq!(
            workspace
                .open_git_evidence(&project.id, &evidence.reference)?
                .evidence
                .revision,
            evidence.revision
        );
        Ok(())
    }

    #[test]
    fn pinned_source_and_capture_history_are_available_without_a_current_worktree_match()
    -> Result<()> {
        let directory = tempfile::tempdir()?;
        let repository = directory.path().join("project files");
        fs::create_dir(&repository)?;
        git(&repository, &["init", "-q"], 4_096)?;
        fs::write(
            repository.join("example.txt"),
            "first line\npinned rationale lines\nlast line\n",
        )?;
        git(&repository, &["add", "--", "example.txt"], 4_096)?;
        git(
            &repository,
            &[
                "-c",
                "user.name=Tester",
                "-c",
                "user.email=test@example.invalid",
                "-c",
                "commit.gpgSign=false",
                "commit",
                "-qm",
                "Initial project",
            ],
            4_096,
        )?;

        let workspace = Workspace::init(&directory.path().join("library"))?;
        let project = workspace.create_project("Existing project", "")?;
        let unrelated = workspace.create_project("Document-only project", "")?;
        assert!(workspace.list_git_repositories(&unrelated.id)?.is_empty());
        let repo =
            workspace.link_git_repository(&project.id, &repository, Some(directory.path()))?;
        let evidence = workspace.pin_git_evidence(
            &project.id,
            GitPin {
                repository_id: repo.id,
                revision: None,
                path: Some("example.txt".into()),
                line_start: Some(2),
                line_end: Some(2),
            },
            Some(directory.path()),
        )?;
        let record = workspace.record_project(
            &project.id,
            RecordKind::Decision,
            RecordInput {
                title: "Retain the original layout".into(),
                summary: "Kept the one-pixel divider".into(),
                rationale: "The wider hit target avoids changing the visible divider.".into(),
                references: vec![evidence.reference.clone()],
                status: RecordStatus::Accepted,
                capture: Some(RecordCapture::ReportedLater),
                occurred_on: Some("2026-02-20".into()),
                ..RecordInput::default()
            },
            "Developer",
        )?;
        fs::write(repository.join("example.txt"), "working-tree edit\n")?;
        let excerpt = workspace.open_git_evidence(&project.id, &evidence.reference)?;
        assert_eq!(excerpt.text.as_deref(), Some("pinned rationale lines\n"));
        let context = workspace.get_project_context(
            &project.id,
            "example.txt",
            Some(&evidence.revision),
            5,
        )?;
        assert_eq!(context.records, vec![record]);
        assert_eq!(context.records[0].capture, RecordCapture::ReportedLater);
        assert!(
            workspace
                .open_git_evidence(&unrelated.id, &evidence.reference)
                .is_err()
        );

        let unknown = workspace.record_project(
            &unrelated.id,
            RecordKind::Decision,
            RecordInput {
                title: "Keep the exported report".into(),
                summary: "Shipped the report".into(),
                status: RecordStatus::Accepted,
                capture: Some(RecordCapture::RationaleUnknown),
                ..RecordInput::default()
            },
            "Archivist",
        )?;
        assert!(unknown.rationale.is_empty());
        assert!(
            workspace
                .get_project_context(&unrelated.id, "exported report", None, 5)?
                .missing
        );
        Ok(())
    }
}
