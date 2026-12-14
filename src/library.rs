use std::collections::BTreeSet;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use rmcp::schemars::{self, JsonSchema};
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};
use scraper::{Html, Selector};
use serde::de::value::{Error as DeserializeError, StrDeserializer};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tempfile::NamedTempFile;

pub(crate) const SCHEMA_VERSION: u32 = crate::projects::PROJECT_DIRECTORY_SCHEMA_VERSION;
const MAX_NOTE_BYTES: usize = 2 * 1024 * 1024;
const MAX_PDF_BYTES: usize = 100 * 1024 * 1024;
const MAX_HIGHLIGHT_RECTS: usize = 256;
const MAX_HIGHLIGHT_QUOTE_BYTES: usize = 8 * 1024;
const MAX_PDF_NOTE_BYTES: usize = 16 * 1024;
const DEFAULT_HIGHLIGHT_COLOR: &str = "#ffcf3b";
const MAX_DRAWING_POINTS: usize = 1024;
const MAX_ERASE_MARKS: usize = 512;

const SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS documents (
        id TEXT PRIMARY KEY, source_key TEXT UNIQUE NOT NULL, title TEXT NOT NULL,
        kind TEXT NOT NULL, source TEXT NOT NULL, managed INTEGER NOT NULL,
        research TEXT, current_version TEXT
    );
    CREATE TABLE IF NOT EXISTS versions (
        id TEXT PRIMARY KEY, document_id TEXT NOT NULL REFERENCES documents(id) ON DELETE CASCADE,
        content_hash TEXT, attachment TEXT, extraction_error TEXT, source TEXT NOT NULL
    );
    CREATE TABLE IF NOT EXISTS sections (
        id TEXT PRIMARY KEY, version_id TEXT NOT NULL REFERENCES versions(id) ON DELETE CASCADE,
        position INTEGER NOT NULL, heading TEXT, page INTEGER, line_start INTEGER, line_end INTEGER,
        anchor TEXT, text TEXT NOT NULL
    );
    CREATE TABLE IF NOT EXISTS tags (
        document_id TEXT NOT NULL REFERENCES documents(id) ON DELETE CASCADE,
        name TEXT NOT NULL, PRIMARY KEY (document_id, name)
    );
    CREATE TABLE IF NOT EXISTS collections (name TEXT PRIMARY KEY);
    CREATE TABLE IF NOT EXISTS memberships (
        document_id TEXT NOT NULL REFERENCES documents(id) ON DELETE CASCADE,
        name TEXT NOT NULL REFERENCES collections(name), PRIMARY KEY (document_id, name)
    );
    CREATE INDEX IF NOT EXISTS versions_document ON versions(document_id);
    CREATE INDEX IF NOT EXISTS sections_version ON sections(version_id, position);
";

const PDF_HIGHLIGHT_SCHEMA: &str = "
    CREATE TABLE pdf_highlights (
        id TEXT PRIMARY KEY NOT NULL DEFAULT (lower(hex(randomblob(16)))),
        version_id TEXT NOT NULL REFERENCES versions(id) ON DELETE CASCADE,
        page INTEGER NOT NULL CHECK (page > 0),
        rects TEXT NOT NULL,
        quote TEXT NOT NULL,
        note TEXT
    );
    CREATE INDEX pdf_highlights_version_page ON pdf_highlights(version_id, page);
";

const PDF_DRAWING_SCHEMA: &str = "
    CREATE TABLE pdf_drawings (
        id TEXT PRIMARY KEY NOT NULL DEFAULT (lower(hex(randomblob(16)))),
        version_id TEXT NOT NULL REFERENCES versions(id) ON DELETE CASCADE,
        page INTEGER NOT NULL CHECK (page > 0),
        kind TEXT NOT NULL CHECK (kind IN ('pen', 'line', 'arrow', 'rectangle', 'ellipse', 'note')),
        points TEXT NOT NULL,
        color TEXT NOT NULL,
        width REAL NOT NULL CHECK (width BETWEEN 0.001 AND 0.04),
        note TEXT
    );
    CREATE INDEX pdf_drawings_version_page ON pdf_drawings(version_id, page);
";

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ResearchMetadata {
    pub identifier: String,
    pub title: String,
    pub authors: Vec<String>,
    pub published: Option<String>,
    pub source_url: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Document {
    pub id: String,
    pub title: String,
    pub kind: String,
    pub source: String,
    pub version_id: String,
    pub managed: bool,
    pub attachment: Option<String>,
    #[serde(default)]
    pub source_path: Option<String>,
    pub tags: Vec<String>,
    pub collections: Vec<String>,
    pub research: Option<ResearchMetadata>,
    pub extraction_error: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Version {
    pub id: String,
    pub document_id: String,
    pub content_hash: Option<String>,
    pub source: String,
    pub attachment: Option<String>,
    /// The restored version has an archival reference but no original bytes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retained_format: Option<String>,
    pub extraction_error: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Section {
    pub id: String,
    pub document_id: String,
    pub version_id: String,
    pub source: String,
    pub heading: Option<String>,
    pub page: Option<u32>,
    pub line_start: Option<usize>,
    pub line_end: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub anchor: Option<String>,
    pub text: String,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct PdfBacklink {
    pub note_id: String,
    pub note_title: String,
    pub note_version_id: String,
    pub version_id: String,
    pub page: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct PdfRect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl PdfRect {
    fn is_valid(&self) -> bool {
        self.x.is_finite()
            && self.y.is_finite()
            && self.width.is_finite()
            && self.height.is_finite()
            && self.x >= 0.0
            && self.y >= 0.0
            && self.x < 1.0
            && self.y < 1.0
            && self.width > 0.0
            && self.height > 0.0
            && self.x + self.width <= 1.0
            && self.y + self.height <= 1.0
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PdfHighlight {
    pub id: String,
    pub document_id: String,
    pub version_id: String,
    pub page: u32,
    pub rects: Vec<PdfRect>,
    pub quote: String,
    pub note: Option<String>,
    pub color: String,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct PdfHighlightInput {
    pub page: u32,
    pub quote: String,
    pub rects: Vec<PdfRect>,
    pub note: Option<String>,
    pub color: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct PdfPoint {
    pub x: f64,
    pub y: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum PdfDrawingKind {
    Pen,
    Line,
    Arrow,
    Rectangle,
    Ellipse,
    Note,
}

impl PdfDrawingKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Pen => "pen",
            Self::Line => "line",
            Self::Arrow => "arrow",
            Self::Rectangle => "rectangle",
            Self::Ellipse => "ellipse",
            Self::Note => "note",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct PdfDrawingInput {
    pub kind: PdfDrawingKind,
    pub page: u32,
    pub points: Vec<PdfPoint>,
    pub color: String,
    pub width: f64,
    pub note: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PdfDrawing {
    pub id: String,
    pub document_id: String,
    pub version_id: String,
    #[serde(flatten)]
    pub input: PdfDrawingInput,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PdfEraseInput {
    pub highlight_ids: Vec<String>,
    pub drawing_ids: Vec<String>,
}

#[derive(Debug, Serialize)]
pub struct LibraryStatus {
    pub documents: usize,
    pub versions: usize,
    pub searchable_sections: usize,
    pub metadata_only: usize,
    pub extraction_errors: usize,
}

pub struct Library {
    root: PathBuf,
    pub(crate) db: Connection,
}

impl Library {
    pub fn init(root: &Path) -> Result<Self> {
        fs::create_dir_all(root)?;
        let root = root.canonicalize()?;
        let mut db = Connection::open(root.join("library.sqlite"))?;
        configure(&db)?;
        migrate(&mut db, true)?;
        fs::create_dir_all(root.join("originals"))?;
        Ok(Self { root, db })
    }

    pub fn open(root: &Path) -> Result<Self> {
        let mut library = Self::connect(root, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        migrate(&mut library.db, false)?;
        Ok(library)
    }

    pub fn open_read_only(root: &Path) -> Result<Self> {
        let library = Self::connect(root, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        let version = library.schema_version()?;
        ensure!(
            matches!(version, 2..=SCHEMA_VERSION),
            "unsupported library schema {version}, run init to upgrade the library"
        );
        Ok(library)
    }

    pub(crate) fn open_read_only_current(root: &Path) -> Result<Option<Self>> {
        let library = Self::connect(root, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        match library.schema_version()? {
            SCHEMA_VERSION => Ok(Some(library)),
            1..SCHEMA_VERSION => Ok(None),
            version => bail!("unsupported library schema {version}"),
        }
    }

    fn connect(root: &Path, flags: OpenFlags) -> Result<Self> {
        let root = root
            .canonicalize()
            .context("library directory does not exist")?;
        let db = Connection::open_with_flags(root.join("library.sqlite"), flags)
            .context("open library.sqlite (initialize the library first)")?;
        configure(&db)?;
        Ok(Self { root, db })
    }

    pub(crate) fn schema_version(&self) -> Result<u32> {
        Ok(self
            .db
            .query_row("PRAGMA user_version", [], |row| row.get(0))?)
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn import_file(&mut self, path: &Path, linked: bool) -> Result<Document> {
        let path = path.canonicalize()?;
        self.import_file_at(&path, linked, None)
    }

    pub(crate) fn register_file(&mut self, path: &Path, root: Option<&Path>) -> Result<Document> {
        let path = registration_path(path, root)?;
        self.import_file_at(&path, true, None)
    }

    pub(crate) fn registered_document_at(&self, path: &Path) -> Result<Option<Document>> {
        let source_key = file_source_key(path, true)?;
        let id = self
            .db
            .query_row(
                "SELECT id FROM documents WHERE source_key=?1",
                [&source_key],
                |row| row.get::<_, String>(0),
            )
            .optional()?;
        id.map(|id| self.document(&id)).transpose()
    }

    pub(crate) fn refresh_registered_file(
        &mut self,
        id: &str,
        root: Option<&Path>,
    ) -> Result<Document> {
        let current = self.document(id)?;
        let source = current
            .source_path
            .context("The document is a managed copy")?;
        let path = registration_path(Path::new(&source), root)?;
        ensure!(
            path == Path::new(&source),
            "The registered location was redirected. Relink the document to confirm its location."
        );
        self.import_file_at(&path, true, Some(id))
    }

    pub(crate) fn relink_registered_file(
        &mut self,
        id: &str,
        path: &Path,
        root: Option<&Path>,
    ) -> Result<Document> {
        let current = self.document(id)?;
        let source = current
            .source_path
            .context("The document is a managed copy")?;
        if let Some(root) = root {
            ensure!(
                Path::new(&source).starts_with(root),
                "The registered file is outside the configured import root"
            );
        }
        let path = registration_path(path, root)?;
        ensure!(
            Format::detect(&path)?.name() == current.kind,
            "Relink to a file of the same format"
        );
        self.import_file_at(&path, true, Some(id))
    }

    fn import_file_at(
        &mut self,
        path: &Path,
        linked: bool,
        identity: Option<&str>,
    ) -> Result<Document> {
        let file_name = path
            .file_name()
            .and_then(|name| name.to_str())
            .context("the source filename must be UTF-8")?;
        let title = path
            .file_stem()
            .and_then(|name| name.to_str())
            .unwrap_or(file_name);
        let source_key = file_source_key(path, linked)?;
        self.import_with_identity(
            Import {
                source_key: &source_key,
                title,
                source: file_name,
                supplied: Some(ImportContent::File(path)),
                managed: !linked,
                metadata: None,
            },
            identity,
        )
    }

    pub fn import_research(
        &mut self,
        mut metadata: ResearchMetadata,
        attachment: Option<&Path>,
    ) -> Result<Document> {
        metadata.identifier = metadata.identifier.trim().to_ascii_lowercase();
        ensure!(
            !metadata.identifier.is_empty() && !metadata.title.trim().is_empty(),
            "a paper requires an identifier and a title"
        );
        let source_key = format!("research:{}", metadata.identifier);
        self.import(Import {
            source_key: &source_key,
            title: &metadata.title,
            source: &metadata.source_url,
            supplied: attachment.map(ImportContent::File),
            managed: true,
            metadata: Some(&metadata),
        })
    }

    pub(crate) fn create_note(&mut self, title: &str) -> Result<Document> {
        let title = title.trim();
        ensure!(
            !title.is_empty() && title.len() <= 240 && !title.chars().any(char::is_control),
            "Note title must be between 1 and 240 bytes and contain no control characters"
        );
        let nonce = self.note_nonce()?;
        self.import(Import {
            source_key: &format!("note:{nonce}"),
            title,
            source: &format!("{title}.md"),
            supplied: Some(ImportContent::Note {
                text: "",
                nonce: &nonce,
            }),
            managed: true,
            metadata: None,
        })
    }

    pub(crate) fn save_note(
        &mut self,
        document_id: &str,
        expected_version_id: &str,
        text: &str,
    ) -> Result<Document> {
        ensure!(
            text.len() <= MAX_NOTE_BYTES,
            "Markdown exceeds the 2 MiB limit"
        );
        let document = self.document(document_id)?;
        ensure!(
            document.managed && document.kind == "markdown",
            "Only managed Markdown documents can be edited"
        );
        ensure!(
            document.version_id == expected_version_id,
            "The note has changed since it was opened. Reopen its current version before saving."
        );
        if self.read_note(document_id, expected_version_id)? == text {
            return Ok(document);
        }
        let source_key: String = self.db.query_row(
            "SELECT source_key FROM documents WHERE id=?1",
            [document_id],
            |row| row.get(0),
        )?;
        let nonce = self.note_nonce()?;
        self.import(Import {
            source_key: &source_key,
            title: &document.title,
            source: &document.source,
            supplied: Some(ImportContent::Note {
                text,
                nonce: &nonce,
            }),
            managed: true,
            metadata: None,
        })
    }

    fn note_nonce(&self) -> Result<String> {
        Ok(self
            .db
            .query_row("SELECT lower(hex(randomblob(16)))", [], |row| row.get(0))?)
    }

    pub(crate) fn read_note(&self, document_id: &str, version_id: &str) -> Result<String> {
        String::from_utf8(self.read_original(
            document_id,
            version_id,
            Format::Markdown,
            MAX_NOTE_BYTES,
        )?)
        .context("Markdown is not valid UTF-8")
    }

    pub(crate) fn read_pdf(&self, document_id: &str, version_id: &str) -> Result<Vec<u8>> {
        self.read_original(document_id, version_id, Format::Pdf, MAX_PDF_BYTES)
    }

    pub(crate) fn list_pdf_highlights(
        &self,
        document_id: &str,
        version_id: &str,
    ) -> Result<Vec<PdfHighlight>> {
        let schema_version = self.schema_version()?;
        ensure!(
            schema_version >= 3,
            "Run init to upgrade the library for PDF highlights"
        );
        self.require_pdf_version(document_id, version_id)?;
        let color = if schema_version == 3 { "?2" } else { "color" };
        let mut statement = self.db.prepare(&format!(
            "SELECT id, page, rects, quote, note, {color} FROM pdf_highlights
             WHERE version_id=?1 ORDER BY page, rowid"
        ))?;
        let mut rows = if schema_version == 3 {
            statement.query([version_id, DEFAULT_HIGHLIGHT_COLOR])?
        } else {
            statement.query([version_id])?
        };
        let mut highlights = Vec::new();
        while let Some(row) = rows.next()? {
            let rects: String = row.get(2)?;
            highlights.push(PdfHighlight {
                id: row.get(0)?,
                document_id: document_id.to_owned(),
                version_id: version_id.to_owned(),
                page: row.get(1)?,
                rects: serde_json::from_str(&rects).context("Invalid stored PDF highlight")?,
                quote: row.get(3)?,
                note: row.get(4)?,
                color: row.get(5)?,
            });
        }
        Ok(highlights)
    }

    pub(crate) fn create_pdf_highlight(
        &self,
        document_id: &str,
        version_id: &str,
        input: PdfHighlightInput,
    ) -> Result<PdfHighlight> {
        let PdfHighlightInput {
            page,
            quote,
            rects,
            note,
            color,
        } = input;
        ensure!(page > 0, "PDF page numbers start at 1");
        let quote = quote.trim();
        ensure!(
            !quote.is_empty() && quote.len() <= MAX_HIGHLIGHT_QUOTE_BYTES,
            "Select text between 1 and {MAX_HIGHLIGHT_QUOTE_BYTES} bytes"
        );
        ensure!(
            !rects.is_empty() && rects.len() <= MAX_HIGHLIGHT_RECTS,
            "Select between 1 and {MAX_HIGHLIGHT_RECTS} text rectangles"
        );
        ensure!(
            rects.iter().all(PdfRect::is_valid),
            "Highlight rectangles must be inside the PDF page"
        );
        let color = normalize_pdf_color(&color)?;
        let note = normalize_pdf_note(note.as_deref())?;
        self.verify_pdf_page(document_id, version_id, page)?;

        let id = self.db.query_row(
            "INSERT INTO pdf_highlights (version_id,page,rects,quote,note,color)
             VALUES (?1,?2,?3,?4,?5,?6) RETURNING id",
            params![
                version_id,
                page,
                serde_json::to_string(&rects)?,
                quote,
                note,
                color
            ],
            |row| row.get(0),
        )?;
        Ok(PdfHighlight {
            id,
            document_id: document_id.to_owned(),
            version_id: version_id.to_owned(),
            page,
            rects,
            quote: quote.to_owned(),
            note: note.map(str::to_owned),
            color,
        })
    }

    pub(crate) fn update_pdf_highlight_note(
        &self,
        document_id: &str,
        version_id: &str,
        highlight_id: &str,
        note: Option<&str>,
    ) -> Result<()> {
        self.require_pdf_version(document_id, version_id)?;
        let note = normalize_pdf_note(note)?;
        let updated = self.db.execute(
            "UPDATE pdf_highlights SET note=?3 WHERE version_id=?1 AND id=?2",
            params![version_id, highlight_id, note],
        )?;
        ensure!(
            updated == 1,
            "PDF highlight not found in the requested version"
        );
        Ok(())
    }

    pub(crate) fn remove_pdf_highlight(
        &self,
        document_id: &str,
        version_id: &str,
        highlight_id: &str,
    ) -> Result<()> {
        self.require_pdf_version(document_id, version_id)?;
        let removed = self.db.execute(
            "DELETE FROM pdf_highlights WHERE version_id=?1 AND id=?2",
            [version_id, highlight_id],
        )?;
        ensure!(
            removed == 1,
            "PDF highlight not found in the requested version"
        );
        Ok(())
    }

    pub(crate) fn list_pdf_drawings(
        &self,
        document_id: &str,
        version_id: &str,
    ) -> Result<Vec<PdfDrawing>> {
        self.require_pdf_version(document_id, version_id)?;
        if self.schema_version()? < 5 {
            return Ok(Vec::new());
        }
        let mut statement = self.db.prepare(
            "SELECT id, page, kind, points, color, width, note FROM pdf_drawings
             WHERE version_id=?1 ORDER BY page, rowid",
        )?;
        let mut rows = statement.query([version_id])?;
        let mut drawings = Vec::new();
        while let Some(row) = rows.next()? {
            let kind: String = row.get(2)?;
            let points: String = row.get(3)?;
            drawings.push(PdfDrawing {
                id: row.get(0)?,
                document_id: document_id.to_owned(),
                version_id: version_id.to_owned(),
                input: PdfDrawingInput {
                    kind: PdfDrawingKind::deserialize(StrDeserializer::<DeserializeError>::new(
                        &kind,
                    ))
                    .context("Invalid stored PDF drawing kind")?,
                    page: row.get(1)?,
                    points: serde_json::from_str(&points).context("Invalid stored PDF drawing")?,
                    color: row.get(4)?,
                    width: row.get(5)?,
                    note: row.get(6)?,
                },
            });
        }
        Ok(drawings)
    }

    pub(crate) fn create_pdf_drawing(
        &self,
        document_id: &str,
        version_id: &str,
        mut input: PdfDrawingInput,
    ) -> Result<PdfDrawing> {
        let valid_point_count = match input.kind {
            PdfDrawingKind::Pen => (1..=MAX_DRAWING_POINTS).contains(&input.points.len()),
            PdfDrawingKind::Note => input.points.len() == 1,
            _ => input.points.len() == 2,
        };
        ensure!(
            valid_point_count,
            "Invalid point count for this PDF drawing"
        );
        ensure!(
            input
                .points
                .iter()
                .all(|point| (0.0..=1.0).contains(&point.x) && (0.0..=1.0).contains(&point.y)),
            "Drawing points must be inside the PDF page"
        );
        ensure!(
            (0.001..=0.04).contains(&input.width),
            "Drawing width must be between 0.001 and 0.04 of the PDF page"
        );
        input.color = normalize_pdf_color(&input.color)?;
        input.note = normalize_pdf_note(input.note.as_deref())?.map(str::to_owned);
        ensure!(
            input.kind != PdfDrawingKind::Note || input.note.is_some(),
            "A page note requires text"
        );
        ensure!(
            input.kind == PdfDrawingKind::Note || input.note.is_none(),
            "Drawing notes require the page note tool"
        );
        self.verify_pdf_page(document_id, version_id, input.page)?;

        let id = self.db.query_row(
            "INSERT INTO pdf_drawings (version_id,page,kind,points,color,width,note)
             VALUES (?1,?2,?3,?4,?5,?6,?7) RETURNING id",
            params![
                version_id,
                input.page,
                input.kind.as_str(),
                serde_json::to_string(&input.points)?,
                input.color,
                input.width,
                input.note,
            ],
            |row| row.get(0),
        )?;
        Ok(PdfDrawing {
            id,
            document_id: document_id.to_owned(),
            version_id: version_id.to_owned(),
            input,
        })
    }

    pub(crate) fn erase_pdf_marks(
        &mut self,
        document_id: &str,
        version_id: &str,
        input: PdfEraseInput,
    ) -> Result<()> {
        ensure!(
            input
                .highlight_ids
                .len()
                .saturating_add(input.drawing_ids.len())
                <= MAX_ERASE_MARKS,
            "Erase up to {MAX_ERASE_MARKS} annotations at a time"
        );
        self.require_pdf_version(document_id, version_id)?;
        let transaction = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        {
            let mut erase_highlight =
                transaction.prepare("DELETE FROM pdf_highlights WHERE version_id=?1 AND id=?2")?;
            for id in input.highlight_ids {
                erase_highlight.execute(params![version_id, id])?;
            }
            let mut erase_drawing =
                transaction.prepare("DELETE FROM pdf_drawings WHERE version_id=?1 AND id=?2")?;
            for id in input.drawing_ids {
                erase_drawing.execute(params![version_id, id])?;
            }
        }
        transaction.commit()?;
        Ok(())
    }

    pub(crate) fn verify_pdf_page(
        &self,
        document_id: &str,
        version_id: &str,
        page: u32,
    ) -> Result<()> {
        ensure!(page > 0, "PDF page numbers start at 1");
        let pdf = lopdf::Document::load_mem(&self.read_pdf(document_id, version_id)?)
            .context("Could not verify the PDF page")?;
        ensure!(
            pdf.page_iter().nth((page - 1) as usize).is_some(),
            "PDF page {page} does not exist"
        );
        Ok(())
    }

    fn require_pdf_version(&self, document_id: &str, version_id: &str) -> Result<()> {
        ensure!(
            matches!(
                self.attachment_format(document_id, version_id)?,
                Format::Pdf
            ),
            "This version is not a PDF document"
        );
        Ok(())
    }

    fn attachment_format(&self, document_id: &str, version_id: &str) -> Result<Format> {
        let attachment: Option<String> = self
            .db
            .query_row(
                "SELECT attachment FROM versions WHERE document_id=?1 AND id=?2",
                [document_id, version_id],
                |row| row.get(0),
            )
            .optional()?
            .context("The requested document version does not exist")?;
        match attachment {
            Some(path) => Format::detect(Path::new(&path)),
            None => crate::portable::offline_format(&self.db, version_id)?
                .and_then(|extension| Format::from_path(Path::new(&format!("source.{extension}"))))
                .context("This version has no original attachment"),
        }
    }

    fn read_original(
        &self,
        document_id: &str,
        version_id: &str,
        format: Format,
        max_bytes: usize,
    ) -> Result<Vec<u8>> {
        let (managed, attachment, hash): (bool, Option<String>, Option<String>) = self
            .db
            .query_row(
                "SELECT d.managed, v.attachment, v.content_hash
             FROM versions v JOIN documents d ON d.id=v.document_id
             WHERE v.document_id=?1 AND v.id=?2",
                [document_id, version_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?
            .context("The requested document version does not exist")?;
        let attachment = match attachment {
            Some(path) => path,
            None if crate::portable::offline_format(&self.db, version_id)?.is_some() => {
                bail!(
                    "This restored version has no preserved original. Its indexed text and annotations may still be available."
                );
            }
            None => bail!("This version has no original attachment"),
        };
        let hash = hash
            .filter(|hash| is_id(hash))
            .context("Missing or invalid attachment checksum")?;
        let path = PathBuf::from(&attachment);
        ensure!(
            Format::detect(&path)?.name() == format.name(),
            "This version is not a {} document",
            format.name(),
        );
        let path = if managed {
            ensure!(
                attachment == format!("originals/{hash}.{}", format.extension()),
                "Invalid managed attachment path"
            );
            let path = self
                .root
                .join(path)
                .canonicalize()
                .context("Managed original is unavailable")?;
            ensure!(
                path.starts_with(self.root.join("originals")),
                "Managed attachment leaves the library"
            );
            path
        } else {
            ensure!(path.is_absolute(), "Invalid linked attachment path");
            path
        };
        let metadata = path
            .metadata()
            .context("Original attachment is unavailable")?;
        ensure!(
            metadata.is_file(),
            "Original attachment is not a local file"
        );
        ensure!(
            metadata.len() <= max_bytes as u64,
            "Original attachment exceeds the reading limit"
        );
        let mut bytes = Vec::new();
        fs::File::open(&path)?
            .take(max_bytes as u64 + 1)
            .read_to_end(&mut bytes)?;
        ensure!(
            bytes.len() <= max_bytes,
            "Original attachment exceeds the reading limit"
        );
        ensure!(
            digest(&bytes) == hash,
            "Original attachment differs from the requested version"
        );
        Ok(bytes)
    }

    fn import(&mut self, import: Import<'_>) -> Result<Document> {
        self.import_with_identity(import, None)
    }

    fn import_with_identity(
        &mut self,
        import: Import<'_>,
        identity: Option<&str>,
    ) -> Result<Document> {
        let registered_id: Option<String> = self
            .db
            .query_row(
                "SELECT id FROM documents WHERE source_key=?1",
                [import.source_key],
                |row| row.get(0),
            )
            .optional()?;
        let id = match (identity, registered_id) {
            (Some(id), existing) => {
                ensure!(
                    existing.as_deref().is_none_or(|other| other == id),
                    "This location is already registered to another document"
                );
                id.to_owned()
            }
            (None, Some(id)) => id,
            (None, None) => {
                let id = digest(import.source_key.as_bytes());
                let taken: bool = self.db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM documents WHERE id=?1)",
                    [&id],
                    |row| row.get(0),
                )?;
                if taken {
                    // A relinked document may retain the ID originally derived from this path.
                    self.db
                        .query_row("SELECT lower(hex(randomblob(32)))", [], |row| row.get(0))?
                } else {
                    id
                }
            }
        };
        let serialized = import.metadata.map(serde_json::to_string).transpose()?;
        let mut note_nonce = None;
        let (kind, content_hash, attachment, normalized) = match import.supplied {
            Some(content) => {
                let (kind, bytes, original_path) = match content {
                    ImportContent::File(path) => (
                        Format::detect(path)?,
                        std::borrow::Cow::Owned(
                            fs::read(path).with_context(|| format!("read {}", path.display()))?,
                        ),
                        Some(path),
                    ),
                    ImportContent::Note { text, nonce } => {
                        note_nonce = Some(nonce);
                        (
                            Format::Markdown,
                            std::borrow::Cow::Borrowed(text.as_bytes()),
                            None,
                        )
                    }
                };
                let hash = digest(&bytes);
                let attachment = if import.managed {
                    let relative = format!("originals/{hash}.{}", kind.extension());
                    let original = self.root.join(&relative);
                    if !original.exists() {
                        write_atomic(&original, &bytes)?;
                    }
                    relative
                } else {
                    original_path
                        .context("Linked content requires a source path")?
                        .to_str()
                        .context("the source path must be UTF-8")?
                        .to_owned()
                };
                let normalized = if note_nonce.is_some() && bytes.is_empty() {
                    Normalized::default()
                } else {
                    kind.normalize(&bytes)
                };
                (kind.name(), Some(hash), Some(attachment), normalized)
            }
            None => ("research", None, None, Normalized::default()),
        };

        // Include the format because the same bytes can produce different sections.
        let mut version_key = format!(
            "{id}:{kind}:{}",
            content_hash.as_deref().unwrap_or("metadata")
        );
        if let Some(nonce) = note_nonce {
            version_key.push(':');
            version_key.push_str(nonce);
        }
        let version = digest(version_key.as_bytes());
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "INSERT INTO documents (id,source_key,title,kind,source,managed,research,current_version)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8)
             ON CONFLICT(id) DO UPDATE SET source_key=excluded.source_key,
               title=excluded.title, source=excluded.source,
               research=excluded.research,
               kind=CASE WHEN ?9 OR documents.current_version IS NULL THEN excluded.kind ELSE documents.kind END,
               current_version=CASE WHEN ?9 OR documents.current_version IS NULL
                                   THEN excluded.current_version ELSE documents.current_version END",
            params![id, import.source_key, import.title, if import.metadata.is_some() { "research" } else { kind },
                import.source, import.managed, serialized, version, attachment.is_some()],
        )?;
        let current: String = tx.query_row(
            "SELECT current_version FROM documents WHERE id=?1",
            [&id],
            |row| row.get(0),
        )?;
        if current == version {
            let inserted = tx.execute(
                "INSERT OR IGNORE INTO versions (id,document_id,content_hash,attachment,extraction_error,source)
                 VALUES (?1,?2,?3,?4,?5,?6)",
                params![version, id, content_hash, attachment, normalized.warning, import.source],
            )?;
            if !import.managed && inserted == 0 {
                // This version ID comes from the same document, format, and checksum.
                tx.execute(
                    "UPDATE versions SET attachment=?1 WHERE id=?2 AND attachment IS NOT ?1",
                    params![attachment, version],
                )?;
            }
            if attachment.is_none() && inserted == 0 {
                // Metadata-only records track the latest provider metadata.
                tx.execute(
                    "UPDATE versions SET source=?1 WHERE id=?2 AND attachment IS NULL",
                    params![import.source, version],
                )?;
            }
            if inserted > 0 {
                let mut stmt = tx.prepare(
                    "INSERT INTO sections (id,version_id,position,heading,page,line_start,line_end,anchor,text)
                     VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)",
                )?;
                for (i, section) in normalized.sections.iter().enumerate() {
                    let section_id = digest(format!("{version}:{i}").as_bytes());
                    stmt.execute(params![
                        section_id,
                        version,
                        i64::try_from(i)?,
                        section.heading,
                        section.page,
                        section.line_start.map(i64::try_from).transpose()?,
                        section.line_end.map(i64::try_from).transpose()?,
                        section.anchor,
                        section.text
                    ])?;
                }
            }
        }
        tx.commit()?;
        self.document(&id)
    }

    pub fn list(&self) -> Result<Vec<Document>> {
        let ids = names(&self.db, "SELECT id FROM documents ORDER BY title,id", [])?;
        ids.iter().map(|id| self.document(id)).collect()
    }

    pub fn document(&self, id: &str) -> Result<Document> {
        let (mut document, research): (Document, Option<String>) = self
            .db
            .query_row(
                "SELECT d.id,d.title,d.kind,CASE WHEN d.managed THEN v.source ELSE d.source END,
                    v.id,d.managed,v.attachment,d.research,v.extraction_error
             FROM documents d JOIN versions v ON v.id=d.current_version WHERE d.id=?1",
                [id],
                |r| {
                    let managed: bool = r.get(5)?;
                    let attachment: Option<String> = r.get(6)?;
                    Ok((
                        Document {
                            id: r.get(0)?,
                            title: r.get(1)?,
                            kind: r.get(2)?,
                            source: r.get(3)?,
                            version_id: r.get(4)?,
                            managed,
                            source_path: if managed { None } else { attachment.clone() },
                            attachment,
                            tags: Vec::new(),
                            collections: Vec::new(),
                            research: None,
                            extraction_error: r.get(8)?,
                        },
                        r.get(7)?,
                    ))
                },
            )
            .optional()?
            .with_context(|| format!("document {id} not found"))?;
        document.research = research
            .map(|metadata| serde_json::from_str(&metadata))
            .transpose()?;
        document.tags = names(
            &self.db,
            "SELECT name FROM tags WHERE document_id=?1 ORDER BY name",
            [id],
        )?;
        document.collections = names(
            &self.db,
            "SELECT name FROM memberships WHERE document_id=?1 ORDER BY name",
            [id],
        )?;
        Ok(document)
    }

    pub fn versions(&self, id: &str) -> Result<Vec<Version>> {
        self.document(id)?;
        let sql = if crate::portable::has_table(&self.db, "portable_unavailable_originals")? {
            "SELECT v.id,v.document_id,v.content_hash,v.attachment,v.extraction_error,v.source,
                    CASE WHEN v.attachment IS NULL THEN p.format END
             FROM versions v LEFT JOIN portable_unavailable_originals p ON p.version_id=v.id
             WHERE v.document_id=?1 ORDER BY v.rowid DESC"
        } else {
            "SELECT id,document_id,content_hash,attachment,extraction_error,source,NULL
             FROM versions WHERE document_id=?1 ORDER BY rowid DESC"
        };
        let mut statement = self.db.prepare(sql)?;
        let rows = statement.query_map([id], |r| {
            Ok(Version {
                id: r.get(0)?,
                document_id: r.get(1)?,
                content_hash: r.get(2)?,
                attachment: r.get(3)?,
                extraction_error: r.get(4)?,
                source: r.get(5)?,
                retained_format: r.get(6)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn section(&self, document_id: &str, section_id: &str) -> Result<Section> {
        let sql = format!("{SECTION_SELECT} WHERE v.document_id=?1 AND s.id=?2");
        self.db
            .query_row(&sql, [document_id, section_id], read_section)
            .optional()?
            .with_context(|| format!("section {section_id} not found"))
    }

    pub fn sections(&self, document_id: &str) -> Result<Vec<Section>> {
        let document = self.document(document_id)?;
        self.version_sections(&document.version_id)
    }

    pub(crate) fn read_preview(&self, document_id: &str, version_id: &str) -> Result<Vec<Section>> {
        // A portable reference retains extracted sections, not a local
        // attachment. Check ownership before serving even those sections.
        let format = self.attachment_format(document_id, version_id)?;
        ensure!(
            matches!(format, Format::Text | Format::Html)
                || crate::portable::offline_format(&self.db, version_id)?.is_some(),
            "Normalized previews are available for text, HTML and restored versions without originals"
        );
        self.version_sections(version_id)
    }

    fn version_sections(&self, version_id: &str) -> Result<Vec<Section>> {
        let sql = format!("{SECTION_SELECT} WHERE v.id=?1 ORDER BY s.position");
        let mut statement = self.db.prepare(&sql)?;
        let rows = statement.query_map([version_id], read_section)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn add_tag(&self, id: &str, name: &str) -> Result<()> {
        let name = organization_name(name)?;
        self.db
            .execute("INSERT OR IGNORE INTO tags VALUES (?1,?2)", [id, name])?;
        Ok(())
    }

    pub fn add_to_collection(&self, id: &str, name: &str) -> Result<()> {
        let name = organization_name(name)?;
        let transaction = self.db.unchecked_transaction()?;
        transaction.execute("INSERT OR IGNORE INTO collections VALUES (?1)", [name])?;
        transaction.execute(
            "INSERT OR IGNORE INTO memberships VALUES (?1,?2)",
            [id, name],
        )?;
        transaction.commit()?;
        Ok(())
    }

    pub fn collections(&self) -> Result<Vec<String>> {
        names(&self.db, "SELECT name FROM collections ORDER BY name", [])
    }

    pub(crate) fn create_collection(&self, name: &str) -> Result<()> {
        let name = organization_name(name)?;
        self.db
            .execute("INSERT OR IGNORE INTO collections VALUES (?1)", [name])?;
        Ok(())
    }

    pub(crate) fn pdf_backlinks(&self, document_id: &str) -> Result<Vec<PdfBacklink>> {
        let versions_sql = if crate::portable::has_table(
            &self.db,
            "portable_unavailable_originals",
        )? {
            "SELECT v.id FROM versions v LEFT JOIN portable_unavailable_originals p ON p.version_id=v.id
             WHERE v.document_id=?1 AND (substr(lower(v.attachment), -4)='.pdf' OR p.format='pdf')"
        } else {
            "SELECT id FROM versions WHERE document_id=?1 AND substr(lower(attachment), -4)='.pdf'"
        };
        let versions: BTreeSet<_> = names(&self.db, versions_sql, [document_id])?
            .into_iter()
            .collect();
        if versions.is_empty() {
            return Ok(Vec::new());
        }

        let target = format!("knowledge://pdf/{document_id}/");
        let mut statement = self.db.prepare(
            "SELECT d.id,d.title,d.current_version,s.text FROM documents d
             JOIN sections s ON s.version_id=d.current_version
             WHERE d.kind='markdown' AND instr(lower(s.text), ?1)>0
             ORDER BY d.title,d.id,s.position",
        )?;
        let mut rows = statement.query([&target])?;
        let mut results = Vec::new();
        let mut seen = BTreeSet::new();
        while let Some(row) = rows.next()? {
            let note_id = row.get_ref(0)?.as_str()?;
            let note_title = row.get_ref(1)?.as_str()?;
            let note_version_id = row.get_ref(2)?.as_str()?;
            let text = row.get_ref(3)?.as_str()?;
            for citation in crate::citations::note_citations(text) {
                if citation.document_id == document_id
                    && versions.contains(&citation.version_id)
                    && seen.insert((
                        note_id.to_owned(),
                        citation.version_id.clone(),
                        citation.page,
                    ))
                {
                    results.push(PdfBacklink {
                        note_id: note_id.to_owned(),
                        note_title: note_title.to_owned(),
                        note_version_id: note_version_id.to_owned(),
                        version_id: citation.version_id,
                        page: citation.page,
                    });
                }
            }
        }
        Ok(results)
    }

    pub fn remove(&mut self, id: &str) -> Result<()> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let attachments = names(
            &tx,
            "SELECT DISTINCT v.attachment FROM versions v JOIN documents d ON d.id=v.document_id
             WHERE d.id=?1 AND d.managed AND v.attachment IS NOT NULL",
            [id],
        )?;
        let deleted = tx.execute("DELETE FROM documents WHERE id=?1", [id])?;
        ensure!(deleted == 1, "document {id} not found");
        let mut orphaned = Vec::new();
        for attachment in attachments {
            let Some(name) = attachment.strip_prefix("originals/") else {
                continue;
            };
            let valid = name.split_once('.').is_some_and(|(hash, extension)| {
                is_id(hash) && matches!(extension, "md" | "txt" | "pdf" | "html")
            });
            let other_reference = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM versions WHERE attachment=?1)",
                [&attachment],
                |r| r.get::<_, bool>(0),
            )?;
            if valid && !other_reference {
                orphaned.push(attachment);
            }
        }
        tx.commit()?;
        // The caller holds the exclusive library lock across metadata and file changes.
        for attachment in orphaned {
            let path = self.root.join(attachment);
            if let Err(error) = fs::remove_file(&path)
                && error.kind() != std::io::ErrorKind::NotFound
            {
                return Err(error).with_context(|| {
                    format!(
                        "document removed, but could not delete original {}",
                        path.display()
                    )
                });
            }
        }
        Ok(())
    }

    pub fn status(&self) -> Result<LibraryStatus> {
        Ok(self.db.query_row(
            "SELECT COUNT(*), (SELECT COUNT(*) FROM versions),
               (SELECT COUNT(*) FROM sections s JOIN documents d ON d.current_version=s.version_id),
               COUNT(*) FILTER (WHERE v.attachment IS NULL),
               COUNT(*) FILTER (WHERE v.extraction_error IS NOT NULL)
             FROM documents d JOIN versions v ON v.id=d.current_version",
            [],
            |r| {
                Ok(LibraryStatus {
                    documents: r
                        .get::<_, i64>(0)?
                        .try_into()
                        .map_err(|_| rusqlite::Error::IntegralValueOutOfRange(0, i64::MAX))?,
                    versions: r
                        .get::<_, i64>(1)?
                        .try_into()
                        .map_err(|_| rusqlite::Error::IntegralValueOutOfRange(1, i64::MAX))?,
                    searchable_sections: r
                        .get::<_, i64>(2)?
                        .try_into()
                        .map_err(|_| rusqlite::Error::IntegralValueOutOfRange(2, i64::MAX))?,
                    metadata_only: r
                        .get::<_, i64>(3)?
                        .try_into()
                        .map_err(|_| rusqlite::Error::IntegralValueOutOfRange(3, i64::MAX))?,
                    extraction_errors: r
                        .get::<_, i64>(4)?
                        .try_into()
                        .map_err(|_| rusqlite::Error::IntegralValueOutOfRange(4, i64::MAX))?,
                })
            },
        )?)
    }

    pub fn project(&self, dir: &Path) -> Result<()> {
        fs::create_dir_all(dir)?;
        let sql =
            format!("{SECTION_SELECT} JOIN documents d ON d.current_version=v.id ORDER BY s.id");
        let mut statement = self.db.prepare(&sql)?;
        let mut live = std::collections::BTreeSet::new();
        for section in statement.query_map([], read_section)? {
            let section = section?;
            ensure!(is_id(&section.id), "Invalid section ID");
            let file = format!("{}.md", section.id);
            let path = dir.join(&file);
            let bytes = section.text.as_bytes();
            match fs::read(&path) {
                Ok(previous) if previous == bytes => {}
                Ok(_) => write_atomic(&path, bytes)?,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    write_atomic(&path, bytes)?
                }
                Err(error) => return Err(error.into()),
            }
            live.insert(file);
        }
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let name = entry.file_name();
            if let Some(name) = name.to_str()
                && name.strip_suffix(".md").is_some_and(is_id)
                && !live.contains(name)
            {
                fs::remove_file(entry.path())?;
            }
        }
        Ok(())
    }

    pub fn projected_section(&self, path: &str) -> Result<Option<Section>> {
        let Some(id) = path
            .rsplit(['/', '\\'])
            .next()
            .and_then(|name| name.strip_suffix(".md"))
        else {
            return Ok(None);
        };
        if !is_id(id) {
            return Ok(None);
        }
        let sql =
            format!("{SECTION_SELECT} JOIN documents d ON d.current_version=v.id WHERE s.id=?1");
        Ok(self.db.query_row(&sql, [id], read_section).optional()?)
    }
}

const SECTION_SELECT: &str =
    "SELECT s.id,v.document_id,v.id,s.heading,s.page,s.line_start,s.line_end,s.anchor,s.text,v.source
     FROM sections s JOIN versions v ON v.id=s.version_id";

fn read_section(row: &rusqlite::Row<'_>) -> rusqlite::Result<Section> {
    Ok(Section {
        id: row.get(0)?,
        document_id: row.get(1)?,
        version_id: row.get(2)?,
        heading: row.get(3)?,
        page: row.get(4)?,
        line_start: row
            .get::<_, Option<i64>>(5)?
            .map(usize::try_from)
            .transpose()
            .map_err(|_| rusqlite::Error::IntegralValueOutOfRange(5, i64::MAX))?,
        line_end: row
            .get::<_, Option<i64>>(6)?
            .map(usize::try_from)
            .transpose()
            .map_err(|_| rusqlite::Error::IntegralValueOutOfRange(6, i64::MAX))?,
        anchor: row.get(7)?,
        text: row.get(8)?,
        source: row.get(9)?,
    })
}

fn normalize_pdf_color(color: &str) -> Result<String> {
    ensure!(
        color.len() == 7
            && color
                .strip_prefix('#')
                .is_some_and(|hex| hex.bytes().all(|byte| byte.is_ascii_hexdigit())),
        "Annotation color must be a six-digit hex color"
    );
    Ok(color.to_ascii_lowercase())
}

fn normalize_pdf_note(note: Option<&str>) -> Result<Option<&str>> {
    let note = note.map(str::trim).filter(|note| !note.is_empty());
    ensure!(
        note.is_none_or(|note| note.len() <= MAX_PDF_NOTE_BYTES),
        "Annotation notes are limited to {MAX_PDF_NOTE_BYTES} bytes"
    );
    Ok(note)
}

fn migrate(db: &mut Connection, create: bool) -> Result<()> {
    let version: u32 = db.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    if version == SCHEMA_VERSION {
        return Ok(());
    }
    let transaction = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let version: u32 = transaction.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    match version {
        0 if create => transaction.execute_batch(SCHEMA)?,
        1 => transaction.execute_batch(
            "ALTER TABLE versions ADD COLUMN source TEXT NOT NULL DEFAULT '';
             UPDATE versions SET source=(SELECT source FROM documents WHERE id=versions.document_id);",
        )?,
        2..=SCHEMA_VERSION => {}
        _ => bail!("unsupported library schema {version}"),
    }
    if version < 3 {
        transaction.execute_batch(PDF_HIGHLIGHT_SCHEMA)?;
    }
    if version < 4 {
        transaction.execute_batch(&format!(
            "ALTER TABLE pdf_highlights ADD COLUMN color TEXT NOT NULL DEFAULT '{DEFAULT_HIGHLIGHT_COLOR}';"
        ))?;
    }
    if version < 5 {
        transaction.execute_batch(PDF_DRAWING_SCHEMA)?;
    }
    if version < 6 {
        transaction.execute_batch(crate::projects::SCHEMA)?;
    }
    if version < 7 {
        transaction.execute_batch(crate::git_evidence::SCHEMA)?;
    }
    if version == 7 {
        transaction
            .execute_batch("ALTER TABLE project_git_repositories ADD COLUMN access_root TEXT;")?;
    }
    if version < crate::projects::PROJECT_DIRECTORY_SCHEMA_VERSION {
        transaction.execute_batch(crate::projects::DIRECTORY_SCHEMA)?;
    }
    transaction.pragma_update(None, "user_version", SCHEMA_VERSION)?;
    transaction.commit()?;
    Ok(())
}

fn configure(db: &Connection) -> Result<()> {
    db.busy_timeout(Duration::from_secs(5))?;
    db.pragma_update(None, "foreign_keys", true)?;
    Ok(())
}

fn names(db: &Connection, sql: &str, params: impl rusqlite::Params) -> Result<Vec<String>> {
    let mut statement = db.prepare(sql)?;
    let rows = statement.query_map(params, |r| r.get(0))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

fn organization_name(name: &str) -> Result<&str> {
    let name = name.trim();
    ensure!(
        !name.is_empty() && name.len() <= 200,
        "name must be between 1 and 200 bytes"
    );
    Ok(name)
}

pub(crate) fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn is_id(id: &str) -> bool {
    id.len() == 64 && id.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn update_markdown_fence(line: &str, fence: &mut Option<(u8, usize)>) -> bool {
    let trimmed = line.trim_start();
    if line.len() - trimmed.len() > 3 {
        return false;
    }
    let Some(marker @ (b'`' | b'~')) = trimmed.as_bytes().first().copied() else {
        return false;
    };
    let length = trimmed.bytes().take_while(|byte| *byte == marker).count();
    if length < 3 {
        return false;
    }
    match *fence {
        None => *fence = Some((marker, length)),
        Some((open, count))
            if open == marker && length >= count && trimmed[length..].trim().is_empty() =>
        {
            *fence = None;
        }
        Some(_) => {}
    }
    true
}

fn file_source_key(path: &Path, linked: bool) -> Result<String> {
    Ok(format!(
        "{}:{}",
        if linked { "linked" } else { "managed" },
        path.to_str().context("the source path must be UTF-8")?
    ))
}

fn registration_path(path: &Path, root: Option<&Path>) -> Result<PathBuf> {
    if let Some(root) = root {
        let scope_error = "Registration requires a regular file inside the configured import root";
        let candidate = root.join(path);
        ensure!(candidate.starts_with(root), scope_error);
        let resolved = candidate
            .canonicalize()
            .map_err(|_| anyhow::anyhow!(scope_error))?;
        ensure!(
            resolved.starts_with(root) && resolved.is_file(),
            scope_error
        );
        return Ok(resolved);
    }
    ensure!(path.is_absolute(), "Enter an absolute path to the document");
    let resolved = path
        .canonicalize()
        .with_context(|| format!("Open registered file {}", path.display()))?;
    ensure!(resolved.is_file(), "Choose individual files to register");
    Ok(resolved)
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let parent = path.parent().context("path requires a parent directory")?;
    let mut file = NamedTempFile::new_in(parent)?;
    file.write_all(bytes)?;
    file.as_file().sync_all()?;
    file.persist(path)
        .with_context(|| format!("save {}", path.display()))?;
    Ok(())
}

struct Import<'a> {
    source_key: &'a str,
    title: &'a str,
    source: &'a str,
    supplied: Option<ImportContent<'a>>,
    managed: bool,
    metadata: Option<&'a ResearchMetadata>,
}

enum ImportContent<'a> {
    File(&'a Path),
    Note { text: &'a str, nonce: &'a str },
}

#[derive(Clone, Copy)]
pub(crate) enum Format {
    Markdown,
    Text,
    Pdf,
    Html,
}

pub(crate) fn supports_file(path: &Path) -> bool {
    Format::from_path(path).is_some()
}

impl Format {
    pub(crate) fn detect(path: &Path) -> Result<Self> {
        Self::from_path(path)
            .with_context(|| format!("unsupported document format for {}", path.display()))
    }

    fn from_path(path: &Path) -> Option<Self> {
        match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
            "md" | "markdown" => Some(Self::Markdown),
            "txt" | "text" => Some(Self::Text),
            "pdf" => Some(Self::Pdf),
            "html" | "htm" => Some(Self::Html),
            _ => None,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Markdown => "markdown",
            Self::Text => "text",
            Self::Pdf => "pdf",
            Self::Html => "html",
        }
    }

    pub(crate) fn extension(self) -> &'static str {
        match self {
            Self::Markdown => "md",
            Self::Text => "txt",
            Self::Pdf => "pdf",
            Self::Html => "html",
        }
    }

    fn normalize(self, bytes: &[u8]) -> Normalized {
        if matches!(self, Self::Pdf) {
            return normalize_pdf(bytes);
        }
        let Ok(text) = std::str::from_utf8(bytes) else {
            return Normalized {
                sections: Vec::new(),
                warning: Some("document is not UTF-8".into()),
            };
        };
        let sections = match self {
            Self::Markdown => normalize_lines(text.trim_start_matches('\u{feff}'), true),
            Self::Text => normalize_lines(text.trim_start_matches('\u{feff}'), false),
            Self::Html => normalize_html(text),
            Self::Pdf => unreachable!(),
        };
        let warning = sections
            .is_empty()
            .then(|| "document contains no searchable text".to_owned());
        Normalized { sections, warning }
    }
}

#[derive(Default)]
struct Normalized {
    sections: Vec<ExtractedSection>,
    warning: Option<String>,
}

#[derive(Default)]
struct ExtractedSection {
    heading: Option<String>,
    page: Option<u32>,
    line_start: Option<usize>,
    line_end: Option<usize>,
    anchor: Option<String>,
    text: String,
}

fn normalize_lines(text: &str, markdown: bool) -> Vec<ExtractedSection> {
    let lines: Vec<_> = text.lines().collect();
    let mut sections = Vec::new();
    let mut start = 0;
    let mut heading = None;
    let mut fence: Option<(u8, usize)> = None;
    for (index, line) in lines.iter().enumerate() {
        if markdown && update_markdown_fence(line, &mut fence) {
            continue;
        }
        let trimmed = line.trim_start();
        let marker = trimmed.as_bytes().first().copied();
        if markdown && line.len() - trimmed.len() <= 3 && fence.is_none() && marker == Some(b'#') {
            let hashes = trimmed.bytes().take_while(|byte| *byte == b'#').count();
            if hashes <= 6 && trimmed[hashes..].starts_with([' ', '\t']) {
                push_lines(&mut sections, &lines, start, index, heading.take());
                start = index;
                heading = Some(
                    trimmed[hashes..]
                        .trim()
                        .trim_end_matches('#')
                        .trim_end()
                        .to_owned(),
                );
            }
        }
        if !markdown && index - start >= 80 {
            push_lines(&mut sections, &lines, start, index, None);
            start = index;
        }
    }
    push_lines(&mut sections, &lines, start, lines.len(), heading);
    sections
}

fn push_lines(
    sections: &mut Vec<ExtractedSection>,
    lines: &[&str],
    start: usize,
    end: usize,
    heading: Option<String>,
) {
    if lines[start..end].iter().any(|line| !line.trim().is_empty()) {
        sections.push(ExtractedSection {
            heading,
            line_start: Some(start + 1),
            line_end: Some(end),
            text: lines[start..end].join("\n"),
            ..Default::default()
        });
    }
}

fn normalize_pdf(bytes: &[u8]) -> Normalized {
    let document = match lopdf::Document::load_mem(bytes) {
        Ok(document) => document,
        Err(error) => {
            return Normalized {
                sections: Vec::new(),
                warning: Some(format!("PDF could not be opened: {error}")),
            };
        }
    };
    let mut normalized = Normalized::default();
    let mut failed = Vec::new();
    for page in document.get_pages().keys().copied() {
        match document.extract_text(&[page]) {
            Ok(text) if !text.trim().is_empty() => {
                normalized.sections.push(ExtractedSection {
                    page: Some(page),
                    text,
                    ..Default::default()
                });
            }
            _ => failed.push(page),
        }
    }
    if !failed.is_empty() {
        let pages = failed
            .iter()
            .take(10)
            .map(u32::to_string)
            .collect::<Vec<_>>()
            .join(", ");
        normalized.warning = Some(format!(
            "no extractable text on {} PDF page(s), including {pages}",
            failed.len()
        ));
    } else if normalized.sections.is_empty() {
        normalized.warning = Some("PDF contains no pages with extractable text".into());
    }
    normalized
}

fn normalize_html(text: &str) -> Vec<ExtractedSection> {
    let html = Html::parse_document(text);
    let preferred = Selector::parse("main, article").expect("static HTML selector");
    let body = Selector::parse("body").expect("static HTML selector");
    let skips = [
        "script", "style", "noscript", "nav", "footer", "svg", "template",
    ];
    let mut sections = Vec::new();
    let mut current = ExtractedSection::default();
    let Some(root) = html
        .select(&preferred)
        .next()
        .or_else(|| html.select(&body).next())
    else {
        return sections;
    };
    for node in root.descendants() {
        if node.ancestors().any(|ancestor| {
            ancestor
                .value()
                .as_element()
                .is_some_and(|element| skips.contains(&element.name()))
        }) {
            continue;
        }
        if let Some(element) = scraper::ElementRef::wrap(node) {
            let tag = element.value().name();
            if matches!(tag, "h1" | "h2" | "h3" | "h4" | "h5" | "h6") {
                if !current.text.trim().is_empty() {
                    sections.push(std::mem::take(&mut current));
                }
                current.heading = Some(
                    element
                        .text()
                        .collect::<Vec<_>>()
                        .join("")
                        .trim()
                        .to_owned(),
                );
                current.anchor = element.value().id().map(str::to_owned);
            }
            if matches!(
                tag,
                "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "p" | "br" | "li" | "tr" | "pre" | "div"
            ) {
                current.text.push('\n');
            }
        } else if let Some(value) = node.value().as_text() {
            current.text.push_str(value);
        }
    }
    if !current.text.trim().is_empty() {
        sections.push(current);
    }
    sections
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reimport_preserves_versions_and_discards_stale_projection() -> Result<()> {
        let working = tempfile::tempdir()?;
        let root = working.path().join("library");
        let markdown = working.path().join("runbook.md");
        let projection = root.join("derived/projection");
        let mut library = Library::init(&root)?;
        fs::write(&markdown, "Intro\n\n## Restore\nUse the full backup.\n")?;

        let first = library.import_file(&markdown, false)?;
        assert_eq!(
            library.import_file(&markdown, false)?.version_id,
            first.version_id
        );
        assert_eq!(library.versions(&first.id)?.len(), 1);
        let sections = library.sections(&first.id)?;
        let restore = &sections[1];
        assert_eq!(restore.heading.as_deref(), Some("Restore"));
        assert_eq!((restore.line_start, restore.line_end), (Some(3), Some(4)));
        library.project(&projection)?;
        let old_file = format!("{}.md", restore.id);
        assert!(projection.join(&old_file).is_file());

        fs::write(&markdown, "## Restore\nUse the incremental backup.\n")?;
        let second = library.import_file(&markdown, false)?;
        assert_eq!(first.id, second.id);
        assert_ne!(first.version_id, second.version_id);
        assert_eq!(library.versions(&first.id)?.len(), 2);
        assert!(library.projected_section(&old_file)?.is_none());
        assert_eq!(library.section(&first.id, &restore.id)?.text, restore.text);
        library.project(&projection)?;
        assert!(!projection.join(old_file).exists());
        assert_eq!(fs::read_dir(&projection)?.count(), 1);
        assert!(root.join(first.attachment.unwrap()).is_file());

        fs::write(&markdown, "Intro\n\n## Restore\nUse the full backup.\n")?;
        assert_eq!(
            library.import_file(&markdown, false)?.version_id,
            first.version_id
        );
        assert_eq!(library.versions(&first.id)?.len(), 2);

        let copy = working.path().join("copy.md");
        fs::copy(&markdown, &copy)?;
        let shared = library.import_file(&copy, false)?;
        let original = root.join(shared.attachment.as_ref().unwrap());
        library.remove(&second.id)?;
        assert!(original.is_file());
        assert!(!root.join(second.attachment.unwrap()).exists());
        library.project(&projection)?;
        assert_eq!(fs::read_dir(&projection)?.count(), 2);

        library.remove(&shared.id)?;
        assert!(!original.exists());
        library.project(&projection)?;
        assert_eq!(fs::read_dir(&projection)?.count(), 0);
        Ok(())
    }

    #[test]
    fn html_anchor_survives_and_metadata_refresh_keeps_attachment() -> Result<()> {
        let working = tempfile::tempdir()?;
        let root = working.path().join("library");
        let html = working.path().join("paper.html");
        fs::write(
            &html,
            r#"<main><h1 id="paper">Paper</h1><p>Results <i>matter</i>.</p><script>hidden</script></main>"#,
        )?;
        let mut library = Library::init(&root)?;
        let mut metadata = ResearchMetadata {
            identifier: "doi:10.0000/example".to_owned(),
            title: "Paper".to_owned(),
            authors: Vec::new(),
            published: None,
            source_url: "https://example.com/paper".to_owned(),
        };

        let first = library.import_research(metadata.clone(), None)?;
        assert_eq!(library.status()?.metadata_only, 1);
        let with_original = library.import_research(metadata.clone(), Some(&html))?;
        assert_eq!(first.id, with_original.id);
        let sections = library.sections(&first.id)?;
        assert_eq!(sections[0].anchor.as_deref(), Some("paper"));
        assert!(sections[0].text.contains("Results matter."));
        assert!(!sections[0].text.contains("hidden"));

        metadata.title = "Updated title".to_owned();
        metadata.source_url = "https://example.com/paper-v2".to_owned();
        let refreshed = library.import_research(metadata.clone(), None)?;
        assert_eq!(refreshed.title, "Updated title");
        assert_eq!(refreshed.version_id, with_original.version_id);
        assert_eq!(refreshed.attachment, with_original.attachment);
        assert_eq!(refreshed.source, "https://example.com/paper");
        assert_eq!(
            refreshed.research.unwrap().source_url,
            "https://example.com/paper-v2"
        );
        assert_eq!(library.status()?.metadata_only, 0);

        let new_html = working.path().join("paper-v2.html");
        fs::write(&new_html, "<main><p>New results.</p></main>")?;
        let updated = library.import_research(metadata.clone(), Some(&new_html))?;
        assert_eq!(updated.source, "https://example.com/paper-v2");
        assert_ne!(updated.version_id, with_original.version_id);
        let previous = library.section(&first.id, &sections[0].id)?;
        let versions = Library::open_read_only(&root)?.versions(&first.id)?;
        let original = versions
            .iter()
            .find(|version| version.id == previous.version_id)
            .unwrap();
        assert_eq!(original.source, "https://example.com/paper");
        assert_eq!(previous.source, original.source);
        assert_eq!(original.attachment, with_original.attachment);
        assert_eq!(versions.len(), 3);

        metadata.source_url = "https://example.com/paper".to_owned();
        let rollback = library.import_research(metadata, Some(&html))?;
        assert_eq!(rollback.version_id, with_original.version_id);
        assert_eq!(rollback.source, with_original.source);
        Ok(())
    }

    #[test]
    fn version_one_libraries_migrate_without_changing_ids() -> Result<()> {
        let working = tempfile::tempdir()?;
        let root = working.path().join("library");
        let markdown = working.path().join("notes.md");
        fs::write(&markdown, "Versioned notes")?;
        let mut library = Library::init(&root)?;
        let imported = library.import_file(&markdown, false)?;
        library.db.execute_batch(
            "DROP TABLE pdf_drawings;
             DROP TABLE pdf_highlights;
             DROP TABLE project_documents;
             ALTER TABLE projects DROP COLUMN working_directory;
             ALTER TABLE versions DROP COLUMN source;
             PRAGMA user_version=1;",
        )?;
        drop(library);

        assert!(Library::open_read_only(&root).is_err());
        let migrated = Library::open(&root)?;
        let version = &migrated.versions(&imported.id)?[0];
        assert_eq!(version.id, imported.version_id);
        assert_eq!(version.source, "notes.md");
        assert_eq!(
            Library::open_read_only(&root)?
                .document(&imported.id)?
                .source,
            "notes.md"
        );
        Ok(())
    }
}
