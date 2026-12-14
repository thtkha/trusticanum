use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::Serialize;

use crate::library::{Document, Library, Section, Version};
use crate::lock::LibraryLock;
use crate::search::{self, SearchMode, SearchResponse};
use crate::semantic_job;

pub use crate::library::{
    PdfBacklink, PdfDrawing, PdfDrawingInput, PdfDrawingKind, PdfEraseInput, PdfHighlight,
    PdfHighlightInput, PdfPoint, PdfRect,
};

#[derive(Debug, Serialize)]
pub struct DocumentDetails {
    pub document: Document,
    pub versions: Vec<Version>,
}

/// One local library. Each operation takes the same interprocess lock as the CLI.
#[derive(Clone, Debug)]
pub struct Workspace {
    root: PathBuf,
    automatic_semantic_index: bool,
}

impl Workspace {
    pub fn init(root: &Path) -> Result<Self> {
        let _lock = LibraryLock::write(root, true)?;
        let library = Library::init(root)?;
        search::index(&library, None)?;
        Ok(Self {
            root: library.root().to_path_buf(),
            automatic_semantic_index: false,
        })
    }

    pub fn open(root: &Path) -> Result<Self> {
        let _lock = LibraryLock::read(root)?;
        let library = Library::open_read_only(root)?;
        Ok(Self {
            root: library.root().to_path_buf(),
            automatic_semantic_index: false,
        })
    }

    pub fn open_or_upgrade(root: &Path) -> Result<Self> {
        {
            let _lock = LibraryLock::read(root)?;
            if let Some(library) = Library::open_read_only_current(root)? {
                return Ok(Self {
                    root: library.root().to_path_buf(),
                    automatic_semantic_index: false,
                });
            }
        }
        let upgrade_context = || {
            format!(
                "Upgrade the library in {} with write access",
                root.display()
            )
        };
        let _lock = LibraryLock::write(root, false).with_context(upgrade_context)?;
        let library = Library::open(root).with_context(upgrade_context)?;
        Ok(Self {
            root: library.root().to_path_buf(),
            automatic_semantic_index: false,
        })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Opt a write-capable client into scheduling catch-up after successful
    /// document or decision mutations. Read-only clients never spawn jobs.
    pub fn with_automatic_semantic_index(mut self) -> Self {
        self.automatic_semantic_index = cfg!(feature = "inference");
        self
    }

    pub fn list(&self) -> Result<Vec<Document>> {
        self.read(Library::list)
    }

    pub fn remove_document(&self, document_id: &str) -> Result<()> {
        self.write(|library| library.remove(document_id))
    }

    pub fn collections(&self) -> Result<Vec<String>> {
        self.read(Library::collections)
    }

    pub fn create_collection(&self, name: &str) -> Result<Vec<String>> {
        self.write_locked(|library| {
            library.create_collection(name)?;
            library.collections()
        })
    }

    pub fn add_to_collection(&self, document_id: &str, name: &str) -> Result<Document> {
        self.write_locked(|library| {
            library.add_to_collection(document_id, name)?;
            library.document(document_id)
        })
    }

    pub fn add_tag(&self, document_id: &str, name: &str) -> Result<Document> {
        self.write_locked(|library| {
            library.add_tag(document_id, name)?;
            library.document(document_id)
        })
    }

    pub fn pdf_backlinks(&self, document_id: &str) -> Result<Vec<PdfBacklink>> {
        self.read(|library| library.pdf_backlinks(document_id))
    }

    pub fn inspect(&self, id: &str) -> Result<DocumentDetails> {
        self.read(|library| {
            Ok(DocumentDetails {
                document: library.document(id)?,
                versions: library.versions(id)?,
            })
        })
    }

    pub fn import_file(&self, path: &Path) -> Result<Document> {
        self.write(|library| library.import_file(path, false))
    }

    pub fn register_file(&self, path: &Path, root: Option<&Path>) -> Result<Document> {
        self.write(|library| library.register_file(path, root))
    }

    pub fn refresh_registered_file(
        &self,
        document_id: &str,
        root: Option<&Path>,
    ) -> Result<Document> {
        self.write(|library| library.refresh_registered_file(document_id, root))
    }

    pub fn relink_registered_file(
        &self,
        document_id: &str,
        path: &Path,
        root: Option<&Path>,
    ) -> Result<Document> {
        self.write(|library| library.relink_registered_file(document_id, path, root))
    }

    pub fn import_paper(&self, identifier: &str) -> Result<Document> {
        // Resolve the provider and download outside the lock so other
        // clients can keep reading and writing the local library.
        let (metadata, pdf) = crate::research::resolve_with_pdf(identifier)?;
        self.write(|library| library.import_research(metadata, pdf.as_ref().map(|pdf| pdf.path())))
    }

    pub fn create_note(&self, title: &str) -> Result<Document> {
        self.write(|library| library.create_note(title))
    }

    pub fn save_note(
        &self,
        document_id: &str,
        expected_version_id: &str,
        content: &str,
    ) -> Result<Document> {
        self.write(|library| library.save_note(document_id, expected_version_id, content))
    }

    pub fn get_note(&self, document_id: &str, version_id: &str) -> Result<String> {
        self.read(|library| library.read_note(document_id, version_id))
    }

    pub fn read_pdf(&self, document_id: &str, version_id: &str) -> Result<Vec<u8>> {
        self.read(|library| library.read_pdf(document_id, version_id))
    }

    pub fn read_preview(&self, document_id: &str, version_id: &str) -> Result<Vec<Section>> {
        self.read(|library| library.read_preview(document_id, version_id))
    }

    pub fn list_pdf_highlights(
        &self,
        document_id: &str,
        version_id: &str,
    ) -> Result<Vec<PdfHighlight>> {
        self.read(|library| library.list_pdf_highlights(document_id, version_id))
    }

    pub fn create_pdf_highlight(
        &self,
        document_id: &str,
        version_id: &str,
        input: PdfHighlightInput,
    ) -> Result<PdfHighlight> {
        self.write_locked(|library| library.create_pdf_highlight(document_id, version_id, input))
    }

    pub fn update_pdf_highlight_note(
        &self,
        document_id: &str,
        version_id: &str,
        highlight_id: &str,
        note: Option<&str>,
    ) -> Result<()> {
        self.write_locked(|library| {
            library.update_pdf_highlight_note(document_id, version_id, highlight_id, note)
        })
    }

    pub fn remove_pdf_highlight(
        &self,
        document_id: &str,
        version_id: &str,
        highlight_id: &str,
    ) -> Result<()> {
        self.write_locked(|library| {
            library.remove_pdf_highlight(document_id, version_id, highlight_id)
        })
    }

    pub fn list_pdf_drawings(
        &self,
        document_id: &str,
        version_id: &str,
    ) -> Result<Vec<PdfDrawing>> {
        self.read(|library| library.list_pdf_drawings(document_id, version_id))
    }

    pub fn create_pdf_drawing(
        &self,
        document_id: &str,
        version_id: &str,
        input: PdfDrawingInput,
    ) -> Result<PdfDrawing> {
        self.write_locked(|library| library.create_pdf_drawing(document_id, version_id, input))
    }

    pub fn erase_pdf_marks(
        &self,
        document_id: &str,
        version_id: &str,
        input: PdfEraseInput,
    ) -> Result<()> {
        self.write_locked(|library| library.erase_pdf_marks(document_id, version_id, input))
    }

    pub fn section(&self, document_id: &str, section_id: &str) -> Result<Section> {
        self.read(|library| library.section(document_id, section_id))
    }

    pub fn search(&self, query: &str, limit: usize) -> Result<SearchResponse> {
        self.read(|library| {
            let mode = if cfg!(feature = "inference") || semantic_job::indexing(library.root()) {
                SearchMode::Hybrid
            } else {
                SearchMode::Keyword
            };
            search::search(library, mode, query, None, limit)
        })
    }

    pub fn search_project(
        &self,
        project_id: &str,
        query: &str,
        limit: usize,
    ) -> Result<SearchResponse> {
        self.read(|library| search::search_project(library, project_id, query, limit))
    }

    pub(crate) fn read<T>(&self, action: impl FnOnce(&Library) -> Result<T>) -> Result<T> {
        let _lock = LibraryLock::read(&self.root)?;
        action(&Library::open_read_only(&self.root)?)
    }

    pub(crate) fn write<T>(&self, action: impl FnOnce(&mut Library) -> Result<T>) -> Result<T> {
        let result = self.write_locked(|library| {
            let result = action(library)?;
            search::index(library, None)
                .context("Library change saved. Run the CLI index command to retry indexing.")?;
            Ok(result)
        })?;
        self.schedule_semantic_index();
        Ok(result)
    }

    pub(crate) fn schedule_semantic_index(&self) {
        if self.automatic_semantic_index {
            // Embeddings are derived. A failed worker must not be reported
            // as a failed canonical write or make the agent repeat that write.
            let _ = semantic_job::start(&self.root);
        }
    }

    pub(crate) fn write_locked<T>(
        &self,
        action: impl FnOnce(&mut Library) -> Result<T>,
    ) -> Result<T> {
        let _lock = match LibraryLock::try_write(&self.root)? {
            Some(lock) => lock,
            None => LibraryLock::write(&self.root, false)?,
        };
        action(&mut Library::open(&self.root)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::SCHEMA_VERSION;
    use lopdf::dictionary;

    fn write_pdf(path: &Path, version: &str) -> Result<()> {
        let mut pdf = lopdf::Document::with_version(version);
        let pages = pdf.new_object_id();
        let page = pdf.add_object(dictionary! { "Type" => "Page", "Parent" => pages });
        pdf.objects.insert(
            pages,
            dictionary! {
                "Type" => "Pages", "Kids" => vec![lopdf::Object::Reference(page)], "Count" => 1,
            }
            .into(),
        );
        let catalog = pdf.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages });
        pdf.trailer.set("Root", catalog);
        pdf.save(path)?;
        Ok(())
    }

    #[test]
    fn organizes_notes_and_resolves_current_backlinks_to_historical_pdf_versions() -> Result<()> {
        let temporary = tempfile::tempdir()?;
        let root = temporary.path().join("library");
        let pdf_path = temporary.path().join("paper.pdf");
        write_pdf(&pdf_path, "1.5")?;
        let old_pdf = std::fs::read(&pdf_path)?;

        let workspace = Workspace::init(&root)?;
        let paper = workspace.import_file(&pdf_path)?;
        let note = workspace.create_note("Paper notes")?;
        assert_eq!(workspace.create_collection(" Empty ")?, ["Empty"]);
        assert_eq!(
            workspace.create_collection("Fieldwork")?,
            ["Empty", "Fieldwork"]
        );
        assert!(workspace.create_collection("  ").is_err());
        assert_eq!(
            workspace
                .add_to_collection(&paper.id, "Fieldwork")?
                .collections,
            ["Fieldwork"]
        );
        assert_eq!(
            workspace
                .add_to_collection(&note.id, "Fieldwork")?
                .collections,
            ["Fieldwork"]
        );
        assert_eq!(
            workspace.add_tag(&note.id, " Evidence ")?.tags,
            ["Evidence"]
        );
        assert_eq!(workspace.add_tag(&note.id, "Evidence")?.tags, ["Evidence"]);

        let uri = format!("knowledge://pdf/{}/{}", paper.id, paper.version_id);
        let link = format!(r"[Source \[1\]]({uri}/1)");
        let content = format!(
            "{link} {link}\n\n[Too small]({uri}/0)\n\n[Trailing]({uri}/1/asdf)\n\n{uri}/4\n\n~~~md\n[Example]({uri}/5)\n~~~"
        );
        let saved = workspace.save_note(&note.id, &note.version_id, &content)?;

        write_pdf(&pdf_path, "1.6")?;
        let revised_paper = workspace.import_file(&pdf_path)?;
        assert_eq!(paper.id, revised_paper.id);
        assert_ne!(paper.version_id, revised_paper.version_id);
        drop(workspace);

        let workspace = Workspace::open(&root)?;
        assert_eq!(workspace.collections()?, ["Empty", "Fieldwork"]);
        assert_eq!(workspace.inspect(&note.id)?.document.tags, ["Evidence"]);
        assert_eq!(
            workspace.inspect(&note.id)?.document.collections,
            ["Fieldwork"]
        );
        assert_eq!(workspace.read_pdf(&paper.id, &paper.version_id)?, old_pdf);
        assert_eq!(
            workspace.pdf_backlinks(&paper.id)?,
            [PdfBacklink {
                note_id: note.id.clone(),
                note_title: note.title,
                note_version_id: saved.version_id.clone(),
                version_id: paper.version_id,
                page: 1,
            }]
        );
        workspace.save_note(&note.id, &saved.version_id, "New independent notes.")?;
        assert!(workspace.pdf_backlinks(&paper.id)?.is_empty());
        Ok(())
    }

    #[test]
    fn migrates_old_libraries_and_persists_highlights_for_the_selected_pdf_version() -> Result<()> {
        let temporary = tempfile::tempdir()?;
        let root = temporary.path().join("library");
        let pdf_path = temporary.path().join("paper.pdf");
        write_pdf(&pdf_path, "1.5")?;
        let workspace = Workspace::init(&root)?;
        let first = workspace.import_file(&pdf_path)?;
        drop(workspace);
        let connect = || rusqlite::Connection::open(root.join("library.sqlite"));
        connect()?.execute_batch(
            "DROP TABLE pdf_drawings;
             DROP TABLE pdf_highlights;
             DROP TABLE project_documents;
             ALTER TABLE projects DROP COLUMN working_directory;
             PRAGMA user_version=2;",
        )?;

        let legacy = Workspace::open(&root)?;
        assert_eq!(legacy.list()?[0].id, first.id);
        assert!(
            legacy
                .list_pdf_highlights(&first.id, &first.version_id)
                .unwrap_err()
                .to_string()
                .contains("upgrade the library")
        );
        let workspace = Workspace::open_or_upgrade(&root)?;
        assert_eq!(
            Workspace::open(&root)?
                .inspect(&first.id)?
                .document
                .version_id,
            first.version_id
        );
        write_pdf(&pdf_path, "1.6")?;
        let second = workspace.import_file(&pdf_path)?;
        assert_eq!(second.id, first.id);
        assert_ne!(second.version_id, first.version_id);

        let rects = [PdfRect {
            x: 0.1,
            y: 0.9,
            width: 0.25,
            height: 0.1,
        }];
        let input = |page, quote: &str, rects: &[PdfRect], note: Option<&str>, color: &str| {
            PdfHighlightInput {
                page,
                quote: quote.into(),
                rects: rects.to_vec(),
                note: note.map(str::to_owned),
                color: color.into(),
            }
        };
        let create = |page, quote, rects, note| {
            workspace.create_pdf_highlight(
                &first.id,
                &first.version_id,
                input(page, quote, rects, note, "#30Aa80"),
            )
        };
        assert!(create(0, "Excerpt", &rects, None).is_err());
        assert!(create(2, "Excerpt", &rects, None).is_err());
        assert!(create(1, "", &rects, None).is_err());
        assert!(create(1, "Excerpt", &[], None).is_err());
        let outside_page = [PdfRect {
            height: 0.2,
            ..rects[0]
        }];
        assert!(create(1, "Excerpt", &outside_page, None).is_err());
        let nan = [PdfRect {
            x: f64::NAN,
            ..rects[0]
        }];
        assert!(create(1, "Excerpt", &nan, None).is_err());
        let note = "x".repeat(16 * 1024 + 1);
        assert!(create(1, "Excerpt", &rects, Some(&note)).is_err());
        for color in ["red", "#12", "0000000", "#8AG6F2", "#aabbcc00"] {
            assert!(
                workspace
                    .create_pdf_highlight(
                        &first.id,
                        &first.version_id,
                        input(1, "Excerpt", &rects, None, color)
                    )
                    .is_err()
            );
        }
        assert!(
            workspace
                .list_pdf_highlights("another-document", &first.version_id)
                .is_err()
        );

        let saved = create(1, "  Excerpt  ", &rects, Some("My comment"))?;
        assert_eq!(saved.quote, "Excerpt");
        assert_eq!(saved.note.as_deref(), Some("My comment"));
        assert_eq!(saved.color, "#30aa80");
        drop(workspace);
        let workspace = Workspace::open(&root)?;
        assert!(
            workspace
                .list_pdf_highlights(&second.id, &second.version_id)?
                .is_empty()
        );
        assert!(
            workspace
                .remove_pdf_highlight(&second.id, &second.version_id, &saved.id)
                .is_err()
        );
        assert_eq!(
            workspace.list_pdf_highlights(&first.id, &first.version_id)?,
            std::slice::from_ref(&saved)
        );
        assert!(
            workspace
                .update_pdf_highlight_note(
                    &second.id,
                    &second.version_id,
                    &saved.id,
                    Some("Wrong version")
                )
                .is_err()
        );
        assert!(
            workspace
                .update_pdf_highlight_note(
                    "another-document",
                    &first.version_id,
                    &saved.id,
                    Some("Wrong document")
                )
                .is_err()
        );
        assert!(
            workspace
                .update_pdf_highlight_note(&first.id, &first.version_id, &saved.id, Some(&note))
                .is_err()
        );
        workspace.update_pdf_highlight_note(
            &first.id,
            &first.version_id,
            &saved.id,
            Some("  Edited  "),
        )?;
        let reloaded = Workspace::open(&root)?.list_pdf_highlights(&first.id, &first.version_id)?;
        assert_eq!(reloaded[0].note.as_deref(), Some("Edited"));
        assert_eq!(reloaded[0].color, saved.color);
        workspace.update_pdf_highlight_note(&first.id, &first.version_id, &saved.id, Some("  "))?;
        assert_eq!(
            workspace.list_pdf_highlights(&first.id, &first.version_id)?[0].note,
            None
        );
        workspace.remove_pdf_highlight(&first.id, &first.version_id, &saved.id)?;
        assert!(
            workspace
                .list_pdf_highlights(&first.id, &first.version_id)?
                .is_empty()
        );

        workspace.create_pdf_highlight(
            &first.id,
            &first.version_id,
            input(1, "Older page", &rects, None, "#ffcf3b"),
        )?;
        workspace.create_pdf_highlight(
            &second.id,
            &second.version_id,
            input(1, "Newer page", &rects, None, "#ab0404"),
        )?;
        workspace.write_locked(|library| library.remove(&first.id))?;
        let remaining: i64 =
            connect()?.query_row("SELECT count(*) FROM pdf_highlights", [], |row| row.get(0))?;
        assert_eq!(remaining, 0);
        Ok(())
    }

    #[test]
    fn existing_highlights_keep_their_ids_and_gain_the_original_color() -> Result<()> {
        let temporary = tempfile::tempdir()?;
        let root = temporary.path().join("library");
        let pdf_path = temporary.path().join("paper.pdf");
        write_pdf(&pdf_path, "1.5")?;
        let workspace = Workspace::init(&root)?;
        let paper = workspace.import_file(&pdf_path)?;
        let mut highlight = workspace.create_pdf_highlight(
            &paper.id,
            &paper.version_id,
            PdfHighlightInput {
                page: 1,
                quote: "Legacy selection".into(),
                rects: vec![PdfRect {
                    x: 0.1,
                    y: 0.2,
                    width: 0.3,
                    height: 0.4,
                }],
                note: Some("Kept after upgrading".into()),
                color: "#b2f6aa".into(),
            },
        )?;
        let db = rusqlite::Connection::open(root.join("library.sqlite"))?;
        db.execute_batch(
            "DROP TABLE pdf_drawings;
             ALTER TABLE pdf_highlights DROP COLUMN color;
             DROP TABLE project_documents;
             ALTER TABLE projects DROP COLUMN working_directory;
             PRAGMA user_version=3;",
        )?;
        highlight.color = "#ffcf3b".into();

        let legacy = Workspace::open(&root)?;
        assert_eq!(legacy.list()?[0].id, paper.id);
        assert_eq!(
            legacy.list_pdf_highlights(&paper.id, &paper.version_id)?,
            std::slice::from_ref(&highlight)
        );
        assert_eq!(
            db.pragma_query_value(None, "user_version", |row| row.get::<_, u32>(0))?,
            3
        );

        let migrated = Workspace::open_or_upgrade(&root)?;
        assert_eq!(
            db.pragma_query_value(None, "user_version", |row| row.get::<_, u32>(0))?,
            SCHEMA_VERSION
        );
        assert_eq!(
            migrated.list_pdf_highlights(&paper.id, &paper.version_id)?,
            vec![highlight]
        );
        Ok(())
    }

    #[test]
    fn pdf_drawings_survive_upgrade_and_erasing_marks_is_version_scoped_and_atomic() -> Result<()> {
        let temporary = tempfile::tempdir()?;
        let root = temporary.path().join("library");
        let pdf_path = temporary.path().join("paper.pdf");
        write_pdf(&pdf_path, "1.5")?;
        let workspace = Workspace::init(&root)?;
        let paper = workspace.import_file(&pdf_path)?;
        let highlight = workspace.create_pdf_highlight(
            &paper.id,
            &paper.version_id,
            PdfHighlightInput {
                page: 1,
                quote: "Legacy selection".into(),
                rects: vec![PdfRect {
                    x: 0.1,
                    y: 0.2,
                    width: 0.3,
                    height: 0.4,
                }],
                color: "#b2f6aa".into(),
                note: Some("Kept after upgrading".into()),
            },
        )?;
        let db = rusqlite::Connection::open(root.join("library.sqlite"))?;
        db.execute_batch(
            "DROP TABLE pdf_drawings;
             DROP TABLE project_documents;
             ALTER TABLE projects DROP COLUMN working_directory;
             PRAGMA user_version=4;",
        )?;
        let legacy = Workspace::open(&root)?;
        assert!(
            legacy
                .list_pdf_drawings(&paper.id, &paper.version_id)?
                .is_empty()
        );
        assert_eq!(
            legacy.list_pdf_highlights(&paper.id, &paper.version_id)?,
            std::slice::from_ref(&highlight)
        );
        let workspace = Workspace::open_or_upgrade(&root)?;
        assert_eq!(
            db.pragma_query_value(None, "user_version", |row| row.get::<_, u32>(0))?,
            SCHEMA_VERSION
        );
        assert_eq!(
            workspace.list_pdf_highlights(&paper.id, &paper.version_id)?,
            std::slice::from_ref(&highlight)
        );

        let location = PdfPoint { x: 0.0, y: 1.0 };
        let input = |kind| PdfDrawingInput {
            kind,
            page: 1,
            points: match kind {
                PdfDrawingKind::Note | PdfDrawingKind::Pen => vec![location],
                _ => vec![location, PdfPoint { x: 0.6, y: 0.2 }],
            },
            color: "#DDAA00".into(),
            width: 0.003,
            note: (kind == PdfDrawingKind::Note).then(|| "  Page note  ".into()),
        };
        let create = |drawing| workspace.create_pdf_drawing(&paper.id, &paper.version_id, drawing);
        for bad in [
            PdfDrawingInput {
                page: 2,
                ..input(PdfDrawingKind::Arrow)
            },
            PdfDrawingInput {
                width: 0.0,
                ..input(PdfDrawingKind::Pen)
            },
            PdfDrawingInput {
                color: "red".into(),
                ..input(PdfDrawingKind::Ellipse)
            },
            PdfDrawingInput {
                points: vec![location],
                ..input(PdfDrawingKind::Rectangle)
            },
            PdfDrawingInput {
                points: vec![PdfPoint {
                    x: f64::NAN,
                    ..location
                }],
                ..input(PdfDrawingKind::Pen)
            },
            PdfDrawingInput {
                points: vec![location; 1025],
                ..input(PdfDrawingKind::Pen)
            },
            PdfDrawingInput {
                note: Some("   ".into()),
                ..input(PdfDrawingKind::Note)
            },
        ] {
            assert!(create(bad).is_err());
        }
        let mut saved = Vec::new();
        for kind in [
            PdfDrawingKind::Pen,
            PdfDrawingKind::Line,
            PdfDrawingKind::Arrow,
            PdfDrawingKind::Rectangle,
            PdfDrawingKind::Ellipse,
            PdfDrawingKind::Note,
        ] {
            let mark = create(input(kind))?;
            assert_eq!(mark.input.color, "#ddaa00");
            let serialized = serde_json::to_value(&mark)?;
            assert_eq!(serialized["page"], 1);
            assert_eq!(serialized["kind"], serde_json::to_value(kind)?);
            assert_eq!(serde_json::from_value::<PdfDrawing>(serialized)?, mark);
            saved.push(mark);
        }
        assert_eq!(
            saved.last().unwrap().input.note.as_deref(),
            Some("Page note")
        );

        write_pdf(&pdf_path, "1.6")?;
        let updated_paper = workspace.import_file(&pdf_path)?;
        assert_ne!(paper.version_id, updated_paper.version_id);
        let erase = PdfEraseInput {
            highlight_ids: vec![highlight.id.clone()],
            drawing_ids: vec![saved[0].id.clone()],
        };
        let reopened = Workspace::open(&root)?;
        assert_eq!(
            reopened.list_pdf_drawings(&paper.id, &paper.version_id)?,
            saved
        );
        assert!(
            reopened
                .list_pdf_drawings(&paper.id, &updated_paper.version_id)?
                .is_empty()
        );
        assert!(
            reopened
                .erase_pdf_marks("another-document", &paper.version_id, erase.clone())
                .is_err()
        );
        reopened.erase_pdf_marks(&paper.id, &updated_paper.version_id, erase.clone())?;
        assert_eq!(
            reopened.list_pdf_drawings(&paper.id, &paper.version_id)?,
            saved
        );
        assert!(
            reopened
                .erase_pdf_marks(
                    &paper.id,
                    &paper.version_id,
                    PdfEraseInput {
                        drawing_ids: vec![saved[0].id.clone(); 513],
                        ..Default::default()
                    }
                )
                .is_err()
        );

        db.execute_batch(
            "CREATE TRIGGER reject_drawing_delete BEFORE DELETE ON pdf_drawings
             BEGIN SELECT RAISE(ABORT, 'delete failed'); END;",
        )?;
        assert!(
            reopened
                .erase_pdf_marks(&paper.id, &paper.version_id, erase.clone())
                .is_err()
        );
        assert_eq!(
            reopened.list_pdf_highlights(&paper.id, &paper.version_id)?,
            vec![highlight]
        );
        db.execute_batch("DROP TRIGGER reject_drawing_delete;")?;
        reopened.erase_pdf_marks(&paper.id, &paper.version_id, erase.clone())?;
        reopened.erase_pdf_marks(&paper.id, &paper.version_id, erase)?;
        assert!(
            reopened
                .list_pdf_highlights(&paper.id, &paper.version_id)?
                .is_empty()
        );
        assert_eq!(
            reopened.list_pdf_drawings(&paper.id, &paper.version_id)?,
            &saved[1..]
        );
        reopened.write_locked(|library| library.remove(&paper.id))?;
        assert_eq!(
            db.query_row("SELECT COUNT(*) FROM pdf_drawings", [], |row| row
                .get::<_, u32>(0))?,
            0
        );
        Ok(())
    }

    #[test]
    fn registered_files_keep_identity_and_revisions_when_relocated() -> Result<()> {
        let temporary = tempfile::tempdir()?;
        let root = temporary.path().join("library");
        let workspace = Workspace::init(&root)?;
        let original = temporary.path().join("overview.md");
        let moved_to = temporary.path().join("archive");
        std::fs::create_dir(&moved_to)?;
        let moved = moved_to.join("renamed.md");
        std::fs::write(&original, "A basalt countertop")?;
        let first = workspace.register_file(&original, None)?;
        assert_eq!(first.source_path.as_deref(), original.to_str());
        assert_eq!(std::fs::read_dir(root.join("originals"))?.count(), 0);
        assert_eq!(workspace.register_file(&original, None)?.id, first.id);
        workspace.add_to_collection(&first.id, "Field notes")?;
        let hit = workspace.search("basalt", 4)?.results.remove(0);
        assert_eq!(hit.version_id, first.version_id);
        std::fs::write(&original, "A quartz countertop")?;
        let second = workspace.refresh_registered_file(&first.id, None)?;
        assert_eq!(first.id, second.id);
        assert_ne!(first.version_id, second.version_id);
        assert!(workspace.get_note(&first.id, &first.version_id).is_err());
        assert_eq!(
            workspace.section(&first.id, &hit.section_id)?.text,
            "A basalt countertop"
        );
        std::fs::rename(&original, &moved)?;
        let relinked = workspace.relink_registered_file(&first.id, &moved, None)?;
        assert_eq!(relinked.version_id, second.version_id);
        assert_eq!(relinked.source_path.as_deref(), moved.to_str());
        assert_eq!(
            workspace.get_note(&first.id, &second.version_id)?,
            "A quartz countertop"
        );
        assert_eq!(relinked.collections, vec!["Field notes"]);
        std::fs::write(&original, "A separate project")?;
        let new_document = workspace.register_file(&original, None)?;
        assert_ne!(new_document.id, first.id);
        assert!(
            workspace
                .relink_registered_file(&first.id, &original, None)
                .is_err()
        );
        std::fs::write(&moved, "A basalt countertop")?;
        let reverted = workspace.register_file(&moved, None)?;
        assert_eq!(reverted.id, first.id);
        assert_eq!(reverted.version_id, first.version_id);
        assert_eq!(reverted.source_path.as_deref(), moved.to_str());
        assert_eq!(
            workspace.get_note(&reverted.id, &first.version_id)?,
            "A basalt countertop"
        );
        Ok(())
    }

    #[test]
    fn previews_renderable_text_from_the_requested_html_and_text_versions() -> Result<()> {
        let temporary = tempfile::tempdir()?;
        let workspace = Workspace::init(&temporary.path().join("library"))?;
        let page = temporary.path().join("source.html");
        std::fs::write(
            &page,
            "<h1 id='old'>Old title</h1><p>Old text</p><script>hiddenCode()</script>",
        )?;
        let old_page = workspace.import_file(&page)?;
        std::fs::write(&page, "<main><h1>New title</h1><p>New text</p></main>")?;
        let new_page = workspace.import_file(&page)?;
        assert_ne!(old_page.version_id, new_page.version_id);
        let old = workspace.read_preview(&old_page.id, &old_page.version_id)?;
        assert_eq!(old.len(), 1);
        assert_eq!(old[0].heading.as_deref(), Some("Old title"));
        assert_eq!(old[0].anchor.as_deref(), Some("old"));
        assert!(old[0].text.contains("Old text"));
        assert!(!old[0].text.contains("hiddenCode"));
        assert!(!old[0].text.contains("New text"));
        assert!(
            workspace.read_preview(&new_page.id, &new_page.version_id)?[0]
                .text
                .contains("New text")
        );

        let text = temporary.path().join("source.txt");
        std::fs::write(&text, "Line one\nLine two")?;
        let text = workspace.import_file(&text)?;
        let preview = workspace.read_preview(&text.id, &text.version_id)?;
        assert_eq!(preview[0].text, "Line one\nLine two");
        assert_eq!(preview[0].line_start, Some(1));
        assert!(
            workspace
                .read_preview(&text.id, &old_page.version_id)
                .is_err()
        );
        assert!(
            workspace
                .list_pdf_highlights(&text.id, &text.version_id)
                .is_err()
        );
        Ok(())
    }

    #[test]
    fn note_edits_remain_searchable_and_keep_previous_citations_after_reopen() -> Result<()> {
        let temporary = tempfile::tempdir()?;
        let root = temporary.path().join("library");
        let workspace = Workspace::init(&root)?;
        let note = workspace.create_note("Paper notes")?;
        let text = "# Claim\n\nThe experiment relies on cryogenic equipment.";
        let version = workspace.save_note(&note.id, &note.version_id, text)?;
        let first = workspace.search("cryogenic", 1)?.results.remove(0);
        assert_eq!(first.version_id, version.version_id);

        let next = workspace.save_note(
            &note.id,
            &version.version_id,
            "# Claim\n\nA telescope was used.",
        )?;
        assert!(
            workspace
                .save_note(&note.id, &version.version_id, "stale")
                .is_err()
        );
        assert_ne!(version.version_id, next.version_id);
        drop(workspace);

        let workspace = Workspace::open(&root)?;
        assert_eq!(workspace.list()?[0].version_id, next.version_id);
        assert!(workspace.search("cryogenic", 1)?.results.is_empty());
        assert_eq!(
            workspace.search("telescope", 1)?.results[0].version_id,
            next.version_id
        );
        let cited = workspace.section(&note.id, &first.section_id)?;
        assert_eq!(cited.version_id, version.version_id);
        assert_eq!(workspace.get_note(&note.id, &version.version_id)?, text);
        assert!(
            workspace
                .get_note("other-document", &version.version_id)
                .is_err()
        );
        let current = workspace.save_note(&note.id, &next.version_id, text)?;
        assert_ne!(current.version_id, version.version_id);
        Ok(())
    }

    #[test]
    fn reads_only_the_exact_registered_original_and_does_not_edit_linked_content() -> Result<()> {
        let temporary = tempfile::tempdir()?;
        let root = temporary.path().join("library");
        let source = temporary.path().join("source.md");
        std::fs::write(&source, "# Source\n\nOriginal text")?;
        let workspace = Workspace::init(&root)?;
        let managed = workspace.import_file(&source)?;
        let linked = {
            let _lock = LibraryLock::write(&root, false)?;
            Library::open(&root)?.import_file(&source, true)?
        };
        assert!(
            workspace
                .read_pdf(&managed.id, &managed.version_id)
                .is_err()
        );
        assert!(
            workspace
                .save_note(&linked.id, &linked.version_id, "New text")
                .is_err()
        );
        std::fs::write(&source, "Replaced text")?;
        assert_eq!(
            workspace.get_note(&managed.id, &managed.version_id)?,
            "# Source\n\nOriginal text"
        );
        assert!(workspace.get_note(&linked.id, &linked.version_id).is_err());
        Ok(())
    }

    #[test]
    fn two_workspace_handles_cannot_overwrite_the_same_version() -> Result<()> {
        let temporary = tempfile::tempdir()?;
        let first = Workspace::init(temporary.path())?;
        let second = Workspace::open(temporary.path())?;
        let note = first.create_note("Concurrent edits")?;
        let start = std::sync::Barrier::new(2);
        let edit = |workspace: &Workspace, body: &str| {
            start.wait();
            workspace.save_note(&note.id, &note.version_id, body)
        };
        std::thread::scope(|scope| {
            let left = scope.spawn(|| edit(&first, "Mercury"));
            let right = scope.spawn(|| edit(&second, "Saturn"));
            let left = left.join().unwrap();
            let right = right.join().unwrap();
            assert_ne!(left.is_ok(), right.is_ok());
        });
        assert_eq!(first.inspect(&note.id)?.versions.len(), 2);
        Ok(())
    }
}
