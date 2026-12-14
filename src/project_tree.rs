use std::fs::File;
use std::io::Read;
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result, ensure};
use serde::Serialize;

use crate::library::{Document, supports_file};
use crate::projects::load_project;
use crate::search;
use crate::workspace::Workspace;

const MAX_PROJECT_PREVIEW_BYTES: usize = 512 * 1024;
const NON_TEXT_PREVIEW: &str =
    "This file cannot be shown as UTF-8 text. Open it in an external viewer.";

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
enum EntryKind {
    Directory,
    File,
    Other,
}

#[derive(Serialize)]
pub struct ProjectDirectoryEntry {
    name: String,
    path: String,
    kind: EntryKind,
    supported: bool,
}

#[derive(Serialize)]
pub struct ProjectFilePreview {
    pub text: String,
    pub truncated: bool,
}

impl Workspace {
    pub fn list_project_directory(
        &self,
        project_id: &str,
        directory: Option<&str>,
        allowed_root: Option<&Path>,
    ) -> Result<Vec<ProjectDirectoryEntry>> {
        self.list_project_directory_at(project_id, None, directory, allowed_root)
    }

    pub fn list_project_directory_at(
        &self,
        project_id: &str,
        folder: Option<&str>,
        directory: Option<&str>,
        allowed_root: Option<&Path>,
    ) -> Result<Vec<ProjectDirectoryEntry>> {
        self.with_working_folder(project_id, folder, allowed_root, |root| {
            list(root, Path::new(directory.unwrap_or_default()))
        })
    }

    pub fn project_working_folder_path(
        &self,
        project_id: &str,
        folder: Option<&str>,
        allowed_root: Option<&Path>,
    ) -> Result<PathBuf> {
        self.with_working_folder(project_id, folder, allowed_root, |root| Ok(root.to_owned()))
    }

    fn with_working_folder<T>(
        &self,
        project_id: &str,
        folder: Option<&str>,
        allowed_root: Option<&Path>,
        run: impl FnOnce(&Path) -> Result<T>,
    ) -> Result<T> {
        self.read(|library| {
            let project = load_project(library, project_id)?;
            let root = working_directory(project.select_working_folder(folder)?, allowed_root)?;
            // Hold the library's shared lock from scope check through the read.
            run(&root)
        })
    }

    pub fn read_project_file(
        &self,
        project_id: &str,
        path: &str,
        allowed_root: Option<&Path>,
    ) -> Result<ProjectFilePreview> {
        self.read_project_file_at(project_id, None, path, allowed_root)
    }

    pub fn read_project_file_at(
        &self,
        project_id: &str,
        folder: Option<&str>,
        path: &str,
        allowed_root: Option<&Path>,
    ) -> Result<ProjectFilePreview> {
        self.scoped_project_file(project_id, folder, path, allowed_root)
            .map(|(_, file)| file)
    }

    pub(crate) fn scoped_project_file(
        &self,
        project_id: &str,
        folder: Option<&str>,
        path: &str,
        allowed_root: Option<&Path>,
    ) -> Result<(PathBuf, ProjectFilePreview)> {
        self.with_working_folder(project_id, folder, allowed_root, |root| {
            Ok((root.to_owned(), preview(root, Path::new(path))?))
        })
    }

    pub fn register_project_file(
        &self,
        project_id: &str,
        path: &str,
        collection: Option<&str>,
        allowed_root: Option<&Path>,
    ) -> Result<Document> {
        self.register_project_file_at(project_id, None, path, collection, allowed_root)
    }

    pub fn register_project_file_at(
        &self,
        project_id: &str,
        folder: Option<&str>,
        path: &str,
        collection: Option<&str>,
        allowed_root: Option<&Path>,
    ) -> Result<Document> {
        let (document, registered) = self.write_locked(|library| {
            let project = load_project(library, project_id)?;
            let root = working_directory(project.select_working_folder(folder)?, allowed_root)?;
            let location = resolve(&root, Path::new(path))?;
            ensure!(
                location.is_file() && supports_file(&location),
                "Choose a supported project file"
            );
            if let Some(name) = collection {
                ensure!(
                    library
                        .collections()?
                        .iter()
                        .any(|existing| existing == name),
                    "The selected collection no longer exists"
                );
            }
            let (document, registered) = match library.registered_document_at(&location)? {
                Some(document) => (document, false),
                None => (library.register_file(&location, Some(&root))?, true),
            };
            library.db.execute(
                "INSERT OR IGNORE INTO project_documents(project_id, document_id) VALUES (?1, ?2)",
                rusqlite::params![project_id, document.id],
            )?;
            let document = match collection {
                Some(name) if !document.collections.iter().any(|existing| existing == name) => {
                    library.add_to_collection(&document.id, name)?;
                    library.document(&document.id)?
                }
                _ => document,
            };
            if registered {
                search::index(library, None).context(
                    "Library change saved. Run the CLI index command to retry indexing.",
                )?;
            }
            Ok((document, registered))
        })?;
        if registered {
            self.schedule_semantic_index();
        }
        Ok(document)
    }
}

fn preview(root: &Path, path: &Path) -> Result<ProjectFilePreview> {
    let location = resolve(root, path)?;
    ensure!(
        location.is_file(),
        "Choose a regular file in the project folder"
    );
    let file = File::open(location).context("Open the project file")?;
    ensure!(
        file.metadata()?.is_file(),
        "Choose a regular file in the project folder"
    );
    let mut bytes = Vec::new();
    file.take(MAX_PROJECT_PREVIEW_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .context("Read the project file")?;
    let truncated = bytes.len() > MAX_PROJECT_PREVIEW_BYTES;
    bytes.truncate(MAX_PROJECT_PREVIEW_BYTES);
    let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes);
    let text = match std::str::from_utf8(bytes) {
        Ok(text) => text,
        Err(error) if truncated && error.error_len().is_none() => {
            std::str::from_utf8(&bytes[..error.valid_up_to()]).context(NON_TEXT_PREVIEW)?
        }
        Err(error) => return Err(error).context(NON_TEXT_PREVIEW),
    };
    ensure!(
        !text
            .chars()
            .any(|ch| ch.is_control() && !matches!(ch, '\t' | '\r' | '\n')),
        "{NON_TEXT_PREVIEW}"
    );
    Ok(ProjectFilePreview {
        text: text.to_owned(),
        truncated,
    })
}

fn list(root: &Path, directory: &Path) -> Result<Vec<ProjectDirectoryEntry>> {
    let location = resolve(root, directory)?;
    let mut entries = Vec::new();
    for entry in location.read_dir().context("Read the project folder")? {
        let entry = entry.context("Read a project folder entry")?;
        let name = entry.file_name();
        if is_git_metadata(&name.to_string_lossy()) {
            continue;
        }
        let relative = directory.join(&name);
        let file_type = entry.file_type().context("Read the project file type")?;
        let kind = if relative.to_str().is_none() {
            EntryKind::Other
        } else if file_type.is_dir() {
            EntryKind::Directory
        } else if file_type.is_file() {
            EntryKind::File
        } else {
            EntryKind::Other
        };
        entries.push(ProjectDirectoryEntry {
            name: name.to_string_lossy().into_owned(),
            path: relative.to_string_lossy().into_owned(),
            kind,
            supported: kind == EntryKind::File && supports_file(&relative),
        });
    }
    entries.sort_unstable_by(|a, b| a.kind.cmp(&b.kind).then_with(|| a.name.cmp(&b.name)));
    Ok(entries)
}

fn is_git_metadata(name: &str) -> bool {
    name.eq_ignore_ascii_case(".git")
}

fn working_directory(directory: &str, allowed_root: Option<&Path>) -> Result<PathBuf> {
    let directory = Path::new(directory);
    if let Some(allowed_root) = allowed_root {
        let allowed_root = allowed_root
            .canonicalize()
            .context("Open the configured import root")?;
        ensure!(
            directory.starts_with(allowed_root),
            "The linked project directory is outside the configured import root"
        );
    }
    let canonical = directory
        .canonicalize()
        .context("Open the linked project directory")?;
    ensure!(
        canonical == directory && canonical.is_dir(),
        "The linked project directory changed. Link the folder again to confirm its location."
    );
    Ok(canonical)
}

fn resolve(root: &Path, relative: &Path) -> Result<PathBuf> {
    let mut location = root.to_path_buf();
    for part in relative.components() {
        let Component::Normal(name) = part else {
            anyhow::bail!("Choose a path inside the linked project directory");
        };
        ensure!(
            name.to_str().is_some_and(|name| !is_git_metadata(name)),
            "Choose a path inside the linked project directory"
        );
        location.push(name);
        let metadata = location
            .symlink_metadata()
            .context("Open the selected project path")?;
        ensure!(
            !metadata.file_type().is_symlink(),
            "Symbolic links cannot be opened in the project tree"
        );
    }
    let canonical = location
        .canonicalize()
        .context("Open the selected project path")?;
    ensure!(
        canonical.starts_with(root) && canonical == location,
        "Choose a path inside the linked project directory"
    );
    Ok(canonical)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    #[test]
    fn project_file_preview_reads_text_without_registering_it() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let project_path = directory.path().join("project");
        fs::create_dir(&project_path)?;
        let source = b"\xef\xbb\xbf#!/bin/sh\n\tprintf hello\n";
        fs::write(project_path.join("tool.sh"), source)?;
        fs::write(project_path.join("data.bin"), [0, 1, 2])?;
        fs::write(project_path.join("legacy.txt"), [0xff])?;

        // Put a multibyte character across the byte limit.
        let mut large = vec![b'x'; MAX_PROJECT_PREVIEW_BYTES - 1];
        large.extend_from_slice("é\n".as_bytes());
        fs::write(project_path.join("large.cfg"), large)?;

        let workspace = Workspace::init(&directory.path().join("library"))?;
        let project =
            workspace.create_project_with_directory("Project", "", Some(&project_path), None)?;
        let scope = Some(directory.path());

        let preview = workspace.read_project_file(&project.id, "tool.sh", scope)?;
        assert_eq!(preview.text, "#!/bin/sh\n\tprintf hello\n");
        assert!(!preview.truncated);
        assert_eq!(fs::read(project_path.join("tool.sh"))?, source);

        let preview = workspace.read_project_file(&project.id, "large.cfg", scope)?;
        assert!(preview.truncated);
        assert_eq!(preview.text.len(), MAX_PROJECT_PREVIEW_BYTES - 1);
        assert!(preview.text.bytes().all(|byte| byte == b'x'));

        for path in ["data.bin", "legacy.txt"] {
            let result = workspace.read_project_file(&project.id, path, scope);
            assert!(matches!(result, Err(error) if error.to_string() == NON_TEXT_PREVIEW));
        }
        assert!(workspace.list()?.is_empty());
        Ok(())
    }

    #[test]
    fn project_tree_is_shallow_and_registers_selected_supported_files() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let project_path = directory.path().join("project");
        fs::create_dir_all(project_path.join("notes"))?;
        fs::create_dir(project_path.join(".git"))?;
        fs::write(
            project_path.join("notes/guide.MD"),
            "# Guide\n\nProject quartz.",
        )?;
        fs::write(project_path.join("tool.rs"), "fn main() {}")?;

        let workspace = Workspace::init(&directory.path().join("library"))?;
        let project =
            workspace.create_project_with_directory("Project", "", Some(&project_path), None)?;
        let scope = Some(directory.path());
        let entries = workspace.list_project_directory(&project.id, None, scope)?;
        assert_eq!(
            entries
                .iter()
                .map(|entry| entry.name.as_str())
                .collect::<Vec<_>>(),
            ["notes", "tool.rs"]
        );
        assert!(entries[0].kind == EntryKind::Directory);
        assert!(!entries[1].supported);
        let entries = workspace.list_project_directory(&project.id, Some("notes"), scope)?;
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].name, "guide.MD");
        assert!(entries[0].supported);
        assert!(workspace.list()?.is_empty());

        let path = entries[0].path.as_str();
        assert!(
            workspace
                .register_project_file(&project.id, "tool.rs", None, scope)
                .is_err()
        );
        assert!(
            workspace
                .register_project_file(&project.id, path, Some("missing"), scope)
                .is_err()
        );
        assert!(workspace.list()?.is_empty());
        workspace.create_collection("Research")?;
        let document =
            workspace.register_project_file(&project.id, path, Some("Research"), scope)?;
        assert_eq!(document.collections, ["Research"]);
        assert!(!document.managed);
        assert_eq!(
            workspace.list_project_documents(&project.id)?[0].id,
            document.id
        );
        assert_eq!(
            workspace.search_project(&project.id, "quartz", 5)?.results[0].document_id,
            document.id
        );
        assert_eq!(
            workspace
                .register_project_file(&project.id, path, None, scope)?
                .version_id,
            document.version_id
        );
        assert_eq!(workspace.list()?.len(), 1);
        assert_eq!(
            fs::read_to_string(project_path.join(path))?,
            "# Guide\n\nProject quartz."
        );
        Ok(())
    }

    #[test]
    fn project_tree_rejects_paths_outside_the_linked_directory() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let project_path = directory.path().join("project");
        fs::create_dir_all(project_path.join(".git"))?;
        fs::write(directory.path().join("outside.md"), "Restricted")?;
        let workspace = Workspace::init(&directory.path().join("library"))?;
        let project =
            workspace.create_project_with_directory("Project", "", Some(&project_path), None)?;
        assert!(
            workspace
                .list_project_directory(&project.id, Some(".."), None)
                .is_err()
        );
        assert!(
            workspace
                .list_project_directory(&project.id, Some(".git"), None)
                .is_err()
        );
        assert!(
            workspace
                .list_project_directory(&project.id, None, Some(workspace.root()))
                .is_err()
        );
        assert!(
            workspace
                .read_project_file(&project.id, "../outside.md", None)
                .is_err()
        );
        assert!(workspace.read_project_file(&project.id, "", None).is_err());
        assert!(
            workspace
                .register_project_file(&project.id, "../outside.md", None, None)
                .is_err()
        );
        assert!(
            workspace
                .register_project_file(
                    &project.id,
                    directory.path().join("outside.md").to_str().unwrap(),
                    None,
                    None
                )
                .is_err()
        );
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(directory.path(), project_path.join("redirect"))?;
            let entries = workspace.list_project_directory(&project.id, None, None)?;
            assert_eq!(entries[0].name, "redirect");
            assert!(entries[0].kind == EntryKind::Other && !entries[0].supported);
            assert!(
                workspace
                    .list_project_directory(&project.id, Some("redirect"), None)
                    .is_err()
            );
            assert!(
                workspace
                    .register_project_file(&project.id, "redirect/outside.md", None, None)
                    .is_err()
            );
            assert!(
                workspace
                    .read_project_file(&project.id, "redirect/outside.md", None)
                    .is_err()
            );
        }
        assert!(workspace.list()?.is_empty());
        Ok(())
    }
}
