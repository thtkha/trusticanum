use std::collections::{BTreeMap, HashMap};

use anyhow::{Context, Result, bail, ensure};
use rusqlite::types::{Value, ValueRef};
use rusqlite::{Connection, params_from_iter};
use serde::{Deserialize, Serialize};

use super::wire::{MAX_ROW, MAX_ROWS, Wire};
use super::{MetadataPlan, has_table, is_hex};

pub(super) const EXTRA_SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS portable_unavailable_originals (
        version_id TEXT PRIMARY KEY NOT NULL REFERENCES versions(id) ON DELETE CASCADE,
        format TEXT NOT NULL CHECK (format IN ('md','txt','html','pdf')),
        status TEXT NOT NULL CHECK (status IN ('reference_only','original_unavailable'))
    );
    CREATE TABLE IF NOT EXISTS portable_git_excerpts (
        id TEXT PRIMARY KEY NOT NULL REFERENCES project_git_evidence(id) ON DELETE CASCADE,
        excerpt TEXT
    );
    CREATE TABLE IF NOT EXISTS project_archives (
        project_id TEXT PRIMARY KEY NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
        archived_at_ms INTEGER NOT NULL
    );
";

#[derive(Deserialize, Serialize)]
#[serde(untagged)]
enum Cell {
    Null,
    Integer(i64),
    Real(f64),
    Text(String),
}

impl Cell {
    fn text(&self) -> Result<&str> {
        match self {
            Self::Text(value) => Ok(value),
            _ => bail!("Expected portable text field"),
        }
    }

    fn from_sql(value: ValueRef<'_>) -> Result<Self> {
        Ok(match value {
            ValueRef::Null => Self::Null,
            ValueRef::Integer(i) => Self::Integer(i),
            ValueRef::Real(r) if r.is_finite() => Self::Real(r),
            ValueRef::Text(s) => Self::Text(std::str::from_utf8(s)?.to_owned()),
            _ => bail!("Unsupported value in portable library"),
        })
    }

    fn sql(self) -> Value {
        match self {
            Self::Null => Value::Null,
            Self::Integer(i) => Value::Integer(i),
            Self::Real(r) => Value::Real(r),
            Self::Text(s) => Value::Text(s),
        }
    }
}

struct Table {
    name: &'static str,
    columns: &'static str,
    types: &'static [u8],
    minimum: u32,
    alternate: Option<(u32, &'static str)>,
}

impl Table {
    const fn new(
        name: &'static str,
        columns: &'static str,
        types: &'static [u8],
        minimum: u32,
    ) -> Self {
        Self {
            name,
            columns,
            types,
            minimum,
            alternate: None,
        }
    }

    const fn legacy(mut self, added: u32, columns: &'static str) -> Self {
        self.alternate = Some((added, columns));
        self
    }

    fn validate(&self, row: &[Cell]) -> Result<()> {
        ensure!(
            row.len() == self.types.len(),
            "Unexpected {} row shape",
            self.name
        );
        for (c, t) in row.iter().zip(self.types) {
            let valid = match (c, t) {
                (Cell::Text(_), b't' | b's') => true,
                (Cell::Integer(_), b'i' | b'n' | b'r') => true,
                (Cell::Real(f), b'r') => f.is_finite(),
                (Cell::Null, b's' | b'n') => true,
                _ => false,
            };
            ensure!(valid, "Unexpected {} field type", self.name);
        }
        let id = |index: usize, len: usize| -> Result<()> {
            ensure!(
                is_hex(row[index].text()?, len),
                "Invalid {} identifier",
                self.name
            );
            Ok(())
        };
        // Use the reader's numeric ranges before issuing a successful verify
        // receipt; a well-checksummed archive must also be indexable.
        if self.name == "sections" {
            if let Cell::Integer(page) = row[4] {
                u32::try_from(page).context("Invalid section page")?;
            }
            for value in &row[5..=6] {
                if let Cell::Integer(line) = value {
                    usize::try_from(*line).context("Invalid section line")?;
                }
            }
        } else if matches!(self.name, "pdf_highlights" | "pdf_drawings")
            && let Cell::Integer(page) = row[2]
        {
            ensure!(
                u32::try_from(page).is_ok_and(|p| p > 0),
                "Invalid PDF annotation page"
            );
        }
        match self.name {
            // Section IDs become names of derived index files, not paths.
            "documents" | "versions" | "sections" => id(0, 64)?,
            "projects" | "project_git_evidence" | "project_record_versions" => {
                id(usize::from(self.name == "project_record_versions"), 32)?;
            }
            "pdf_highlights" | "pdf_drawings" | "project_records" => id(0, 32)?,
            "project_git_repositories" => {
                let key = row[0].text()?;
                ensure!(
                    is_hex(key, 32)
                        || key
                            .strip_prefix("working-directory-")
                            .is_some_and(|s| is_hex(s, 64)),
                    "Invalid repository identifier"
                );
                ensure!(
                    row[2].text()? == format!("offline:{key}"),
                    "A portable Git repository cannot include a local path"
                );
            }
            _ => {}
        }
        if self.name == "documents" {
            let key = row[1].text()?;
            ensure!(
                key == format!("portable:{}", row[0].text()?)
                    || key.strip_prefix("note:").is_some_and(|s| is_hex(s, 32))
                    || key.strip_prefix("research:").is_some_and(|s| !s.is_empty()),
                "A portable document cannot contain a local source binding"
            );
            ensure!(
                matches!(row[5], Cell::Integer(0 | 1)),
                "Invalid managed flag"
            );
            ensure!(
                matches!(
                    row[3].text()?,
                    "markdown" | "text" | "pdf" | "html" | "research"
                ),
                "Invalid document kind"
            );
            if let Cell::Text(metadata) = &row[6] {
                serde_json::from_str::<crate::library::ResearchMetadata>(metadata)
                    .context("Invalid research metadata")?;
            }
        }
        if self.name == "pdf_highlights" {
            serde_json::from_str::<Vec<crate::library::PdfRect>>(row[3].text()?)
                .context("Invalid highlight rectangles")?;
        } else if self.name == "pdf_drawings" {
            serde_json::from_str::<Vec<crate::library::PdfPoint>>(row[4].text()?)
                .context("Invalid drawing points")?;
        }
        Ok(())
    }
}

const TABLES: &[Table] = &[
    Table::new(
        "documents",
        "id,source_key,title,kind,source,managed,research,current_version",
        b"tttttist",
        2,
    ),
    Table::new(
        "versions",
        "id,document_id,content_hash,attachment,extraction_error,source",
        b"ttssst",
        2,
    ),
    Table::new(
        "sections",
        "id,version_id,position,heading,page,line_start,line_end,anchor,text",
        b"ttisnnnst",
        2,
    ),
    Table::new("tags", "document_id,name", b"tt", 2),
    Table::new("collections", "name", b"t", 2),
    Table::new("memberships", "document_id,name", b"tt", 2),
    Table::new(
        "pdf_highlights",
        "id,version_id,page,rects,quote,note,color",
        b"ttittst",
        3,
    )
    .legacy(4, "id,version_id,page,rects,quote,note,'#ffcf3b'"),
    Table::new(
        "pdf_drawings",
        "id,version_id,page,kind,points,color,width,note",
        b"ttitttrs",
        5,
    ),
    // Never ship the working directory, repository roots, UI sessions or FTS tables.
    Table::new("projects", "id,title,brief", b"ttt", 6),
    Table::new(
        "project_records",
        "id,project_id,kind,current_version_id",
        b"tttt",
        6,
    ),
    Table::new(
        "project_record_versions",
        "seq,id,project_id,record_id,status,revision,supersedes,snapshot",
        b"ittttsst",
        6,
    ),
    Table::new("project_documents", "project_id,document_id", b"tt", 9),
    Table::new("project_git_repositories", "id,project_id,path", b"ttt", 7)
        .legacy(u32::MAX, "id,project_id,'offline:' || id"),
    Table::new(
        "project_git_evidence",
        "id,project_id,repository_id,revision,subject,path,line_start,line_end",
        b"tttttsnn",
        7,
    ),
    // Exists only in newer source libraries.
    Table::new("project_archives", "project_id,archived_at_ms", b"ti", 0),
    Table::new("portable_git_excerpts", "id,excerpt", b"ts", 0),
];

pub(super) fn write<T: std::io::Write>(
    wire: &mut Wire<T>,
    library: &crate::library::Library,
    schema: u32,
    preview: &super::Preview,
    plan: &MetadataPlan,
) -> Result<()> {
    let db = &library.db;
    let mut total = 0;
    for table in TABLES {
        if table.name == "portable_git_excerpts" {
            for (id, excerpt) in &plan.excerpts {
                total += 1;
                ensure!(total <= MAX_ROWS, "Too many rows in portable library");
                wire.put(
                    &[Cell::from(id.as_str()), Cell::from(excerpt.as_deref())],
                    MAX_ROW,
                )?;
            }
        } else if table.name == "project_documents" {
            // Preserve memberships inferred from the source working directory
            // as explicit relationships, not a local path grant.
            for project_id in preview.project_titles.keys() {
                let mut documents: Vec<_> =
                    crate::projects::project_document_ids(library, project_id)?
                        .into_iter()
                        .collect();
                documents.sort();
                for document in documents {
                    total += 1;
                    ensure!(total <= MAX_ROWS, "Too many rows in portable library");
                    wire.put(&[project_id, &document], MAX_ROW)?;
                }
            }
        } else if schema >= table.minimum && (table.minimum > 0 || has_table(db, table.name)?) {
            let columns = match table.alternate {
                Some((since, columns)) if schema < since => columns,
                _ => table.columns,
            };
            // Rowid order preserves document version ordering and annotation z-order.
            let mut query = db.prepare(&format!(
                "SELECT {columns} FROM {} ORDER BY rowid",
                table.name
            ))?;
            let mut rows = query.query([])?;
            while let Some(row) = rows.next()? {
                total += 1;
                ensure!(total <= MAX_ROWS, "Too many rows in portable library");
                let mut values = (0..table.types.len())
                    .map(|column| Cell::from_sql(row.get_ref(column)?))
                    .collect::<Result<Vec<_>>>()?;
                match table.name {
                    "versions" => {
                        let attachment = plan
                            .attachments
                            .get(values[0].text()?)
                            .context("Missing version projection")?;
                        values[3] = attachment.as_deref().into();
                    }
                    "documents" => {
                        let id = values[0].text()?;
                        let key = values[1].text()?;
                        let copied = plan.copied_documents.contains(id);
                        if key.starts_with("linked:") || key.starts_with("managed:") {
                            values[1] = Cell::Text(format!("portable:{id}"));
                        }
                        if copied {
                            values[5] = Cell::Integer(1);
                        }
                    }
                    _ => {}
                }
                table.validate(&values)?;
                wire.put(&values, MAX_ROW)?;
            }
        }
        wire.end_rows()?;
    }
    Ok(())
}

impl From<Option<&str>> for Cell {
    fn from(value: Option<&str>) -> Self {
        value.map_or(Self::Null, |v| Self::Text(v.to_owned()))
    }
}

impl From<&str> for Cell {
    fn from(value: &str) -> Self {
        Self::Text(value.to_owned())
    }
}

pub(super) fn read<T: std::io::Read>(
    wire: &mut Wire<T>,
    db: &Connection,
    plan: &MetadataPlan,
) -> Result<()> {
    let mut total = 0;
    let mut attachments = plan
        .attachments
        .iter()
        .map(|(k, v)| (k.as_str(), v))
        .collect::<HashMap<_, _>>();
    for table in TABLES {
        let variables = vec!["?"; table.types.len()].join(",");
        let mut insert = db.prepare(&format!(
            "INSERT INTO {} ({}) VALUES ({variables})",
            table.name, table.columns
        ))?;
        while let Some(row) = wire.get::<Vec<Cell>>(MAX_ROW)? {
            total += 1;
            ensure!(total <= MAX_ROWS, "Too many rows in portable library");
            table.validate(&row)?;
            if table.name == "versions" {
                let expected = attachments
                    .remove(row[0].text()?)
                    .context("Unexpected version")?;
                let actual = match &row[3] {
                    Cell::Null => None,
                    Cell::Text(value) => Some(value),
                    _ => unreachable!("checked above"),
                };
                ensure!(
                    actual == expected.as_ref(),
                    "Version attachment differs from manifest"
                );
            }
            if table.name == "portable_git_excerpts" {
                // Commit-only pins are preserved as NULL without claiming any file bytes.
                ensure!(
                    matches!(&row[1], Cell::Null) || row[1].text()?.len() <= 24 * 1024,
                    "Git excerpt exceeds limit"
                );
            }
            insert
                .execute(params_from_iter(row.into_iter().map(Cell::sql)))
                .with_context(|| format!("Invalid {} row", table.name))?;
        }
    }
    ensure!(
        attachments.is_empty(),
        "Missing versions in portable library"
    );
    Ok(())
}

pub(super) fn rebuild_records(db: &Connection) -> Result<()> {
    use crate::projects::{ProjectRecord, RecordKind, RecordStatus, index_snapshot};
    let mut rows = db.prepare(
        "SELECT v.seq,v.id,v.project_id,v.record_id,v.status,v.revision,v.supersedes,v.snapshot,r.kind,
                strftime('%Y-%m-%dT%H:%M:%fZ',json_extract(v.snapshot,'$.created_at'),'+0 days')
         FROM project_record_versions v JOIN project_records r ON v.record_id=r.id AND v.project_id=r.project_id
         ORDER BY v.seq",
    )?;
    let mut rows = rows.query([])?;
    while let Some(row) = rows.next()? {
        let seq: i64 = row.get(0)?;
        let record: ProjectRecord = serde_json::from_str(row.get_ref(7)?.as_str()?)?;
        let kind = match record.kind {
            RecordKind::Decision => "decision",
            RecordKind::Iteration => "iteration",
        };
        let status = match record.status {
            RecordStatus::Accepted => "accepted",
            RecordStatus::Proposed => "proposed",
            RecordStatus::Superseded => "superseded",
        };
        ensure!(
            seq > 0
                && row.get_ref(1)?.as_str()? == record.version_id
                && row.get_ref(2)?.as_str()? == record.project_id
                && row.get_ref(3)?.as_str()? == record.id
                && row.get_ref(4)?.as_str()? == status
                && row.get::<_, Option<String>>(5)? == record.revision
                && row.get::<_, Option<String>>(6)? == record.supersedes
                && row.get_ref(8)?.as_str()? == kind,
            "Decision snapshot does not match its saved identity"
        );
        // Canonical record clocks are written by SQLite in UTC with
        // millisecond precision. Round-trip to reject impossible dates too.
        ensure!(
            row.get::<_, Option<String>>(9)?.as_deref() == Some(record.created_at.as_str())
                && record.created_at.as_str() >= "1970-01-01T00:00:00.000Z",
            "Invalid record creation timestamp"
        );
        index_snapshot(db, &record, seq)?;
    }
    Ok(())
}

pub(super) fn projects(db: &Connection, schema: u32) -> Result<BTreeMap<String, String>> {
    if schema < 6 {
        return Ok(BTreeMap::new());
    }
    let mut stmt = db.prepare("SELECT id,title FROM projects ORDER BY id")?;
    let mut rows = stmt.query([])?;
    let mut titles = BTreeMap::new();
    while let Some(row) = rows.next()? {
        ensure!(
            titles.len() < super::wire::MAX_OBJECTS,
            "Too many projects in portable library"
        );
        titles.insert(row.get(0)?, row.get(1)?);
    }
    Ok(titles)
}
