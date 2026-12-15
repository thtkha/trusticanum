//! Portable owner-reviewed snapshots: canonical rows and selected originals,
//! not a clone of a local cache or any client filesystem permissions.

mod tables;
mod wire;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{self, File};
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use tempfile::{NamedTempFile, TempDir};

use crate::library::{Format, Library, SCHEMA_VERSION};
use crate::lock::LibraryLock;

use wire::{MAGIC, MAX_BLOB, MAX_BYTES, MAX_MANIFEST, MAX_OBJECTS, Wire, copy_hash};

pub const FORMAT_VERSION: u32 = 1;
pub(crate) const MAX_ORIGINAL_BYTES: u64 = MAX_BLOB;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Policy {
    /// Explicit approval of the versions whose original bytes are still available
    /// for each linked document ID. Metadata and extracted text always travel.
    #[serde(default)]
    pub originals: Vec<String>,
    /// Preserve pinned Git lines and verified commit references, not repositories.
    #[serde(default)]
    pub git_excerpts: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Preview {
    pub format_version: u32,
    /// Full file SHA-256, including the format checksum. Not part of the digest input.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub content_sha256: String,
    pub source_schema: u32,
    pub documents: usize,
    pub versions: usize,
    pub projects: usize,
    pub project_titles: BTreeMap<String, String>,
    pub records: usize,
    pub originals_preserved: usize,
    pub reference_only: usize,
    pub originals_unavailable: usize,
    pub git_excerpts_preserved: usize,
    pub git_excerpts_unavailable: usize,
    pub versions_detail: Vec<VersionPreview>,
    pub git_detail: Vec<GitPreview>,
}

/// Paths for an owner's local review only. The encoder writes Preview, never
/// this envelope, so reviewing similarly named sources grants no path access.
#[derive(Debug, Serialize)]
pub struct LocalReview {
    #[serde(flatten)]
    pub preview: Preview,
    pub linked_paths: BTreeMap<String, Vec<String>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VersionStatus {
    OriginalPreserved,
    ReferenceOnly,
    OriginalUnavailable,
    MetadataOnly,
}

impl VersionStatus {
    fn offline_label(self) -> Option<&'static str> {
        match self {
            Self::ReferenceOnly => Some("reference_only"),
            Self::OriginalUnavailable => Some("original_unavailable"),
            _ => None,
        }
    }

    fn from_label(label: &str) -> Result<Self> {
        Ok(match label {
            "reference_only" => Self::ReferenceOnly,
            "original_unavailable" => Self::OriginalUnavailable,
            _ => bail!("Unknown unavailable original status"),
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VersionPreview {
    pub document_id: String,
    pub version_id: String,
    pub title: String,
    pub source: String,
    pub managed: bool,
    pub status: VersionStatus,
    pub content_sha256: Option<String>,
    pub bytes: Option<u64>,
    pub format: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GitStatus {
    ReferenceOnly,
    ExcerptPreserved,
    ExcerptUnavailable,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GitPreview {
    pub project_id: String,
    pub reference: String,
    pub status: GitStatus,
    pub revision: String,
    pub subject: String,
    pub path: Option<String>,
    pub line_start: Option<u32>,
    pub line_end: Option<u32>,
}

#[derive(Default)]
struct MetadataPlan {
    linked_paths: BTreeMap<String, Vec<String>>,
    attachments: HashMap<String, Option<String>>,
    copied_documents: HashSet<String>,
    blobs: BTreeMap<String, u64>,
    excerpts: BTreeMap<String, Option<String>>,
}

impl MetadataPlan {
    fn add_version(&mut self, version: &VersionPreview) -> Result<()> {
        ensure!(
            is_hex(&version.document_id, 64) && is_hex(&version.version_id, 64),
            "Invalid portable version identity"
        );
        let suffix = version.format.as_deref();
        let hash = version.content_sha256.as_deref();
        ensure!(
            hash.is_none_or(|h| is_hex(h, 64))
                && suffix.is_none_or(|s| matches!(s, "md" | "txt" | "pdf" | "html"))
                && suffix.is_some() == hash.is_some(),
            "Invalid original format or checksum"
        );
        let attachment = match version.status {
            VersionStatus::OriginalPreserved => {
                let key = format!(
                    "{}.{}",
                    hash.context("Missing original checksum")?,
                    suffix.context("Missing original format")?
                );
                let size = version.bytes.context("Missing original length")?;
                ensure!(size <= MAX_BLOB, "Original exceeds the size limit");
                if let Some(previous) = self.blobs.insert(key.clone(), size) {
                    ensure!(previous == size, "Conflicting lengths for an original");
                }
                self.copied_documents.insert(version.document_id.clone());
                Some(format!("originals/{key}"))
            }
            VersionStatus::ReferenceOnly | VersionStatus::OriginalUnavailable => {
                ensure!(
                    suffix.is_some() && version.bytes.is_none(),
                    "A reference-only version cannot claim saved bytes"
                );
                None
            }
            VersionStatus::MetadataOnly => {
                ensure!(
                    suffix.is_none() && version.bytes.is_none(),
                    "Metadata-only version declares original bytes"
                );
                None
            }
        };
        ensure!(
            self.attachments
                .insert(version.version_id.clone(), attachment)
                .is_none(),
            "Duplicate version identity in portable manifest"
        );
        Ok(())
    }
}

/// Render the exact prospective snapshot to a sink instead of creating an export.
/// The review digest changes with policy, recorded data, or availability of bytes.
pub fn preview(root: &Path, policy: &Policy) -> Result<Preview> {
    Ok(review(root, policy)?.preview)
}

pub fn review(root: &Path, policy: &Policy) -> Result<LocalReview> {
    encode(root, policy, io::sink())
}

/// Publish a private file without overwriting an existing file or editing the library.
pub fn export(root: &Path, policy: &Policy, output: &Path) -> Result<Preview> {
    export_inner(root, policy, output, None)
}

/// Save an earlier reviewed projection only if the generated bytes still match.
pub fn export_reviewed(
    root: &Path,
    policy: &Policy,
    output: &Path,
    digest: &str,
) -> Result<Preview> {
    export_inner(root, policy, output, Some(digest))
}

fn export_inner(
    root: &Path,
    policy: &Policy,
    output: &Path,
    expected: Option<&str>,
) -> Result<Preview> {
    let output = new_destination(output)?;
    ensure!(
        !output.starts_with(root.canonicalize()?),
        "Keep the snapshot outside the source library"
    );
    let parent = output.parent().context("Missing export parent")?;
    let mut stage = NamedTempFile::new_in(parent)?;
    let preview = encode(root, policy, BufWriter::new(stage.as_file_mut()))?.preview;
    ensure!(
        expected.is_none_or(|digest| digest == preview.content_sha256),
        "The library or copy policy changed since preview. No snapshot was saved. Review the current library again."
    );
    stage.as_file().sync_all()?;
    stage
        .persist_noclobber(&output)
        .context("Publish snapshot without overwriting")?;
    sync_directory(parent)?;
    Ok(preview)
}

/// Validate content, identities, foreign keys and references without publishing a library.
pub fn verify(input: &Path) -> Result<Preview> {
    let stage = private_stage(None)?;
    let mut library = Library::init(stage.path())?;
    decode(input, &mut library, false)
}

/// Build a metadata-only projection for a dedicated server's live recall.
/// The caller owns a fresh private staging directory and only exposes the
/// projection after the complete portable stream matches its pinned receipt.
pub(crate) fn browse_copy(input: File, root: &Path, expected: &str) -> Result<Vec<VersionPreview>> {
    let _lock = LibraryLock::write(root, true)?;
    let mut library = Library::init(root)?;
    let preview = decode_open(input, &mut library, false)?;
    ensure!(
        preview.content_sha256 == expected,
        "Browse projection does not match the stored library receipt"
    );
    Ok(preview.versions_detail)
}

/// A warm projection records what was verified earlier. Before reporting
/// original availability, recheck the complete stored file, not just its size.
pub(crate) fn check_browse_bytes(input: File, expected: &str) -> Result<()> {
    let (bytes, hash) = copy_hash(input, io::sink(), MAX_BYTES + 1)?;
    ensure!(
        bytes <= MAX_BYTES && hash == expected,
        "Stored publication changed"
    );
    Ok(())
}

/// Restore to a new directory only. No restored reference grants permission
/// to open a local path. Derived indexes are rebuilt from canonical rows.
pub fn restore(input: &Path, destination: &Path) -> Result<Preview> {
    restore_inner(input, destination, None)
}

/// Install exactly the verified copy, even if the selected source filename is
/// replaced between review and restore. Reject mismatches before publishing.
pub fn restore_reviewed(input: &Path, destination: &Path, digest: &str) -> Result<Preview> {
    restore_inner(input, destination, Some(digest))
}

fn restore_inner(input: &Path, destination: &Path, expected: Option<&str>) -> Result<Preview> {
    let destination = new_destination(destination)?;
    let parent = destination.parent().context("Missing library parent")?;
    let stage = private_stage(Some(parent))?;
    let preview;
    {
        let _lock = LibraryLock::write(stage.path(), true)?;
        let mut library = Library::init(stage.path())?;
        preview = decode(input, &mut library, true)?;
        ensure!(
            expected.is_none_or(|digest| digest == preview.content_sha256),
            "The snapshot file changed after verification. No library was restored. Verify the file again."
        );
        crate::search::index(&library, None)?;
    }
    sync_directory(&stage.path().join("originals"))?;
    sync_directory(stage.path())?;
    install_directory(stage.path(), &destination)?;
    let _moved = stage.keep();
    sync_directory(parent)?;
    Ok(preview)
}

fn encode(root: &Path, policy: &Policy, output: impl Write) -> Result<LocalReview> {
    let _lock = LibraryLock::read(root)?;
    let library = Library::open_read_only(root)?;
    library.db.execute_batch("BEGIN")?;
    let schema = library.schema_version()?;
    // Stage exact hash-checked originals before writing the manifest. That way
    // a source changed during review cannot be read a second time during export.
    let originals = private_stage(None)?;
    let (mut preview, plan) = projection(&library, policy, schema, originals.path())?;
    let mut wire = Wire::new(output);
    wire.write_all(MAGIC)?;
    wire.put(&preview, MAX_MANIFEST)?;
    tables::write(&mut wire, &library, schema, &preview, &plan)?;
    for (name, size) in &plan.blobs {
        let copied = io::copy(
            &mut File::open(originals.path().join(name))?.take(*size),
            &mut wire,
        )?;
        ensure!(
            copied == *size,
            "Portable original staged with wrong length"
        );
    }
    preview.content_sha256 = wire.finish_write()?;
    Ok(LocalReview {
        preview,
        linked_paths: plan.linked_paths,
    })
}

fn projection(
    library: &Library,
    policy: &Policy,
    schema: u32,
    staging: &Path,
) -> Result<(Preview, MetadataPlan)> {
    let db = &library.db;
    let git_excerpts = policy.git_excerpts;
    let policy = policy
        .originals
        .iter()
        .map(String::as_str)
        .collect::<HashSet<_>>();
    ensure!(policy.len() <= MAX_OBJECTS, "Too many selected originals");
    for id in &policy {
        ensure!(is_hex(id, 64), "Expected a linked document ID, not a path");
    }
    let project_titles = tables::projects(db, schema)?;
    let mut preview = Preview {
        format_version: FORMAT_VERSION,
        source_schema: schema,
        documents: count(db, "documents")?,
        projects: project_titles.len(),
        project_titles,
        records: if schema >= 6 {
            count(db, "project_records")?
        } else {
            0
        },
        ..Preview::default()
    };
    let mut plan = MetadataPlan::default();
    let mut projected = HashSet::new();
    let mut total_bytes = 0;
    let mut stmt = db.prepare(
        "SELECT v.document_id,v.id,d.title,v.source,d.managed,v.content_hash,v.attachment
         FROM versions v JOIN documents d ON v.document_id=d.id ORDER BY d.id,v.rowid",
    )?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        ensure!(
            preview.versions_detail.len() < MAX_OBJECTS,
            "Too many document versions"
        );
        let mut detail = VersionPreview {
            document_id: row.get(0)?,
            version_id: row.get(1)?,
            title: row.get(2)?,
            source: row.get(3)?,
            managed: row.get(4)?,
            status: VersionStatus::MetadataOnly,
            content_sha256: row.get(5)?,
            bytes: None,
            format: None,
        };
        let approved = policy.contains(detail.document_id.as_str());
        if approved {
            projected.insert(detail.document_id.clone());
        }
        let attachment: Option<String> = row.get(6)?;
        if let Some(attachment) = attachment {
            let path = Path::new(&attachment);
            if !detail.managed {
                let paths = plan
                    .linked_paths
                    .entry(detail.document_id.clone())
                    .or_default();
                if !paths.contains(&attachment) {
                    paths.push(attachment.clone());
                }
            }
            let format = Format::detect(path)?.extension();
            let hash = detail
                .content_sha256
                .as_deref()
                .filter(|s| is_hex(s, 64))
                .context("Invalid original digest")?;
            detail.format = Some(format.to_owned());
            detail.status = if !detail.managed && !approved {
                // Checking presence is not consent to read the file. Only a
                // selected original is opened, hashed and compared to this version.
                if path.is_absolute()
                    && path.symlink_metadata().is_ok_and(|m| m.is_file())
                    && path.canonicalize().is_ok_and(|p| p == path)
                {
                    VersionStatus::ReferenceOnly
                } else {
                    VersionStatus::OriginalUnavailable
                }
            } else {
                let name = format!("{hash}.{format}");
                let source = if detail.managed {
                    ensure!(
                        attachment == format!("originals/{name}"),
                        "Invalid managed attachment"
                    );
                    library.root().join(path)
                } else {
                    ensure!(
                        path.is_absolute(),
                        "Linked version has an invalid source path"
                    );
                    path.to_path_buf()
                };
                match stage_original(
                    &source,
                    &name,
                    hash,
                    staging,
                    plan.blobs.contains_key(&name),
                )? {
                    Some(size) => {
                        if !plan.blobs.contains_key(&name) {
                            total_bytes += size;
                            ensure!(
                                total_bytes <= MAX_BYTES,
                                "Selected originals exceed the 512 MiB snapshot limit"
                            );
                        }
                        detail.bytes = Some(size);
                        VersionStatus::OriginalPreserved
                    }
                    None => VersionStatus::OriginalUnavailable,
                }
            };
        } else if let Some((format, status)) = offline_original(db, &detail.version_id)? {
            detail.format = Some(format);
            detail.status = status;
        }
        plan.add_version(&detail)?;
        match detail.status {
            VersionStatus::OriginalPreserved => preview.originals_preserved += 1,
            VersionStatus::ReferenceOnly => preview.reference_only += 1,
            VersionStatus::OriginalUnavailable => preview.originals_unavailable += 1,
            VersionStatus::MetadataOnly => {}
        }
        preview.versions_detail.push(detail);
    }
    ensure!(
        projected.len() == policy.len(),
        "A selected document no longer exists"
    );
    preview.versions = preview.versions_detail.len();
    project_git(library, git_excerpts, schema, &mut preview, &mut plan)?;
    Ok((preview, plan))
}

fn project_git(
    library: &Library,
    preserve: bool,
    schema: u32,
    preview: &mut Preview,
    plan: &mut MetadataPlan,
) -> Result<()> {
    if schema < 7 {
        return Ok(());
    }
    let mut stmt = library
        .db
        .prepare("SELECT id, project_id, revision, subject, path, line_start, line_end FROM project_git_evidence ORDER BY id")?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        ensure!(
            preview.git_detail.len() < MAX_OBJECTS,
            "Too many pinned Git references"
        );
        let id: String = row.get(0)?;
        let project_id: String = row.get(1)?;
        let reference = format!("knowledge://git/{id}");
        let mut status = GitStatus::ReferenceOnly;
        if preserve {
            match crate::git_evidence::portable_excerpt(library, &project_id, &reference) {
                Ok(excerpt) => {
                    plan.excerpts.insert(id, excerpt);
                    preview.git_excerpts_preserved += 1;
                    status = GitStatus::ExcerptPreserved;
                }
                Err(_) => {
                    preview.git_excerpts_unavailable += 1;
                    status = GitStatus::ExcerptUnavailable;
                }
            }
        }
        preview.git_detail.push(GitPreview {
            project_id,
            reference,
            status,
            revision: row.get(2)?,
            subject: row.get(3)?,
            path: row.get(4)?,
            line_start: row.get(5)?,
            line_end: row.get(6)?,
        });
    }
    Ok(())
}

fn stage_original(
    source: &Path,
    name: &str,
    hash: &str,
    stage: &Path,
    exists: bool,
) -> Result<Option<u64>> {
    let file = match open_regular(source) {
        Ok(file) => file,
        Err(_) => return Ok(None),
    };
    let size = file.metadata()?.len();
    if size > MAX_BLOB {
        return Ok(None);
    }
    let mut staged = if exists {
        None
    } else {
        Some(NamedTempFile::new_in(stage)?)
    };
    let mut sink = io::sink();
    let output: &mut dyn Write = match &mut staged {
        Some(file) => file.as_file_mut(),
        None => &mut sink,
    };
    let (copied, actual) = copy_hash(file, output, MAX_BLOB + 1)?;
    if copied != size || actual != hash {
        // A changed/missing historical revision is not replaced with latest bytes.
        return Ok(None);
    }
    if let Some(file) = staged {
        file.persist_noclobber(stage.join(name))
            .context("Stage the verified original")?;
    }
    Ok(Some(size))
}

fn decode(input: &Path, library: &mut Library, write_originals: bool) -> Result<Preview> {
    let file = open_regular(&std::path::absolute(input)?)?;
    decode_open(file, library, write_originals)
}

fn decode_open(file: File, library: &mut Library, write_originals: bool) -> Result<Preview> {
    ensure!(
        file.metadata()?.len() <= MAX_BYTES,
        "Portable snapshot exceeds 512 MiB"
    );
    let mut wire = Wire::new(BufReader::new(file));
    let mut magic = [0; MAGIC.len()];
    wire.read_exact(&mut magic)?;
    ensure!(
        magic == MAGIC,
        "Not a supported Trusticanum library snapshot"
    );
    let mut preview: Preview = wire
        .get(MAX_MANIFEST)?
        .context("Missing portable manifest")?;
    let plan = validate_manifest(&preview)?;
    let originals = library.root().join("originals");
    let tx = library.db.transaction()?;
    tx.execute_batch(tables::EXTRA_SCHEMA)?;
    tables::read(&mut wire, &tx, &plan)?;
    validate_metadata(&tx, &preview)?;
    for (name, size) in &plan.blobs {
        let mut sink = io::sink();
        let mut staged = if write_originals {
            Some(NamedTempFile::new_in(&originals)?)
        } else {
            None
        };
        let output: &mut dyn Write = match &mut staged {
            Some(file) => file.as_file_mut(),
            None => &mut sink,
        };
        let (copied, digest) = copy_hash(&mut wire, output, *size)?;
        ensure!(
            copied == *size && name.split_once('.').is_some_and(|(hash, _)| hash == digest),
            "Portable original checksum mismatch"
        );
        if let Some(file) = staged {
            file.as_file().sync_all()?;
            file.persist_noclobber(originals.join(name))
                .context("Restore a retained original")?;
        }
    }
    preview.content_sha256 = wire.finish_read()?;
    tables::rebuild_records(&tx)?;
    tx.commit()?;
    Ok(preview)
}

fn validate_manifest(doc: &Preview) -> Result<MetadataPlan> {
    ensure!(
        doc.format_version == FORMAT_VERSION
            && doc.content_sha256.is_empty()
            && (2..=SCHEMA_VERSION).contains(&doc.source_schema),
        "Unsupported portable library format"
    );
    ensure!(
        doc.versions == doc.versions_detail.len()
            && doc.versions <= MAX_OBJECTS
            && doc.documents <= doc.versions
            && doc.projects == doc.project_titles.len()
            && doc.projects <= MAX_OBJECTS
            && doc.git_detail.len() <= MAX_OBJECTS,
        "Invalid portable manifest counts"
    );
    let mut plan = MetadataPlan::default();
    for version in &doc.versions_detail {
        plan.add_version(version)?;
    }
    for (status, count) in [
        (VersionStatus::OriginalPreserved, doc.originals_preserved),
        (VersionStatus::ReferenceOnly, doc.reference_only),
        (
            VersionStatus::OriginalUnavailable,
            doc.originals_unavailable,
        ),
    ] {
        ensure!(
            doc.versions_detail
                .iter()
                .filter(|v| v.status == status)
                .count()
                == count,
            "Portable original counts do not match the manifest"
        );
    }
    ensure!(
        doc.git_detail
            .iter()
            .filter(|g| g.status == GitStatus::ExcerptPreserved)
            .count()
            == doc.git_excerpts_preserved
            && doc
                .git_detail
                .iter()
                .filter(|g| g.status == GitStatus::ExcerptUnavailable)
                .count()
                == doc.git_excerpts_unavailable,
        "Portable Git counts do not match the manifest"
    );
    ensure!(
        plan.blobs.values().sum::<u64>() <= MAX_BYTES,
        "Portable originals exceed the size limit"
    );
    Ok(plan)
}

fn validate_metadata(db: &Connection, preview: &Preview) -> Result<()> {
    ensure!(
        count(db, "documents")? == preview.documents
            && count(db, "versions")? == preview.versions
            && count(db, "project_records")? == preview.records
            && tables::projects(db, SCHEMA_VERSION)? == preview.project_titles
            && count(db, "project_git_evidence")? == preview.git_detail.len()
            && count(db, "portable_git_excerpts")? == preview.git_excerpts_preserved,
        "Portable metadata does not match the manifest"
    );
    ensure!(
        db.query_row(
            "SELECT NOT EXISTS(SELECT 1 FROM documents d LEFT JOIN versions v ON v.document_id=d.id AND v.id=d.current_version WHERE v.id IS NULL)
                 AND NOT EXISTS(SELECT 1 FROM project_records r LEFT JOIN project_record_versions v ON v.record_id=r.id AND v.project_id=r.project_id AND v.id=r.current_version_id WHERE v.id IS NULL)
                 AND NOT EXISTS(SELECT 1 FROM versions v JOIN documents d ON v.document_id=d.id WHERE v.attachment IS NOT NULL AND d.managed!=1)",
            [], |r| r.get::<_, bool>(0),
        )?,
        "Invalid current record, version or managed path"
    );
    let mut version_query = db.prepare(
        "SELECT v.document_id,d.title,v.source,v.content_hash
         FROM versions v JOIN documents d ON v.document_id=d.id WHERE v.id=?1",
    )?;
    let mut offline = db.prepare(
        "INSERT INTO portable_unavailable_originals(version_id,format,status) VALUES (?1,?2,?3)",
    )?;
    for version in &preview.versions_detail {
        let matches = version_query.query_row([&version.version_id], |r| {
            Ok(r.get_ref(0)?.as_str()? == version.document_id
                && r.get_ref(1)?.as_str()? == version.title
                && r.get_ref(2)?.as_str()? == version.source
                && r.get::<_, Option<String>>(3)? == version.content_sha256)
        })?;
        ensure!(matches, "Portable version metadata differs from manifest");
        if let Some(status) = version.status.offline_label() {
            offline.execute(params![version.version_id, version.format, status])?;
        }
    }
    let mut git = db.prepare(
        "SELECT g.project_id,g.path,x.id,x.excerpt,g.revision,g.subject,g.line_start,g.line_end
         FROM project_git_evidence g LEFT JOIN portable_git_excerpts x ON g.id=x.id WHERE g.id=?1",
    )?;
    let mut seen_git = HashSet::new();
    for pin in &preview.git_detail {
        let id = pin
            .reference
            .strip_prefix("knowledge://git/")
            .filter(|s| is_hex(s, 32))
            .context("Invalid portable Git reference")?;
        ensure!(seen_git.insert(id), "Duplicate Git reference");
        let matches = git.query_row([id], |r| {
            let path: Option<String> = r.get(1)?;
            let excerpt_id: Option<String> = r.get(2)?;
            let excerpt: Option<String> = r.get(3)?;
            Ok(r.get_ref(0)?.as_str()? == pin.project_id
                && path == pin.path
                && r.get_ref(4)?.as_str()? == pin.revision
                && r.get_ref(5)?.as_str()? == pin.subject
                && r.get::<_, Option<u32>>(6)? == pin.line_start
                && r.get::<_, Option<u32>>(7)? == pin.line_end
                && match pin.status {
                    GitStatus::ExcerptPreserved => {
                        excerpt_id.is_some() && path.is_some() == excerpt.is_some()
                    }
                    _ => excerpt_id.is_none(),
                })
        })?;
        ensure!(matches, "Portable Git metadata differs from manifest");
    }
    let mut check = db.prepare("PRAGMA foreign_key_check")?;
    ensure!(
        check.query([])?.next()?.is_none(),
        "Unresolved reference in portable library"
    );
    Ok(())
}

pub(crate) fn has_table(db: &Connection, table: &str) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name=?1 AND type='table')",
        [table],
        |r| r.get(0),
    )?)
}

fn offline_original(db: &Connection, version: &str) -> Result<Option<(String, VersionStatus)>> {
    if !has_table(db, "portable_unavailable_originals")? {
        return Ok(None);
    }
    let data: Option<(String, String)> = db
        .query_row(
            "SELECT format,status FROM portable_unavailable_originals WHERE version_id=?1",
            [version],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    data.map(|(format, label)| Ok((format, VersionStatus::from_label(&label)?)))
        .transpose()
}

pub(crate) fn offline_format(db: &Connection, version: &str) -> Result<Option<String>> {
    Ok(offline_original(db, version)?.map(|(format, _)| format))
}

pub(crate) fn git_excerpt(db: &Connection, reference: &str) -> Result<Option<Option<String>>> {
    if !has_table(db, "portable_git_excerpts")? {
        return Ok(None);
    }
    let id = reference
        .strip_prefix("knowledge://git/")
        .context("Invalid Git reference")?;
    Ok(db
        .query_row(
            "SELECT excerpt FROM portable_git_excerpts WHERE id=?1",
            [id],
            |r| r.get(0),
        )
        .optional()?)
}

fn is_hex(value: &str, len: usize) -> bool {
    value.len() == len
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn count(db: &Connection, table: &str) -> Result<usize> {
    // All callers pass fixed application table names, never a request field.
    let count: i64 = db.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0))?;
    Ok(usize::try_from(count)?)
}

fn private_stage(parent: Option<&Path>) -> Result<TempDir> {
    let mut builder = tempfile::Builder::new();
    builder.prefix(".trusticanum-portable-");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(fs::Permissions::from_mode(0o700));
    }
    Ok(match parent {
        Some(path) => builder.tempdir_in(path)?,
        None => builder.tempdir()?,
    })
}

fn new_destination(path: &Path) -> Result<PathBuf> {
    let absolute = std::path::absolute(path)?;
    let name = absolute
        .file_name()
        .context("Choose a new file or directory name")?;
    let parent = absolute
        .parent()
        .context("Choose a path with a parent")?
        .canonicalize()?;
    let path = parent.join(name);
    match path.symlink_metadata() {
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(path),
        Err(err) => Err(err.into()),
        Ok(_) => bail!("Destination already exists; choose a new path"),
    }
}

#[cfg(unix)]
pub(crate) fn open_regular(path: &Path) -> Result<File> {
    use rustix::fs::{Mode, OFlags, open, openat};

    // Walk from a dirfd and never follow a symlink at any component. The
    // final nonblocking open cannot be held indefinitely by a substituted FIFO.
    ensure!(path.is_absolute(), "Expected an absolute local path");
    let mut dir = open(
        "/",
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
    )?;
    let mut components = path.components().peekable();
    ensure!(
        matches!(components.next(), Some(Component::RootDir)),
        "Invalid local path"
    );
    while let Some(component) = components.next() {
        let Component::Normal(name) = component else {
            bail!("Invalid path component")
        };
        let final_component = components.peek().is_none();
        let flags = OFlags::RDONLY
            | OFlags::NOFOLLOW
            | OFlags::CLOEXEC
            | if final_component {
                OFlags::NONBLOCK
            } else {
                OFlags::DIRECTORY
            };
        let next = openat(&dir, name, flags, Mode::empty())?;
        if final_component {
            let file = File::from(next);
            ensure!(file.metadata()?.is_file(), "Expected a regular local file");
            return Ok(file);
        }
        dir = next;
    }
    bail!("Expected a regular local file")
}

#[cfg(not(unix))]
pub(crate) fn open_regular(path: &Path) -> Result<File> {
    ensure!(
        path.is_absolute() && path.canonicalize()? == path,
        "Expected an exact local path"
    );
    let file = File::open(path)?;
    ensure!(file.metadata()?.is_file(), "Expected a regular local file");
    Ok(file)
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn install_directory(stage: &Path, dest: &Path) -> Result<()> {
    use rustix::fs::{CWD, RenameFlags, renameat_with};
    renameat_with(CWD, stage, CWD, dest, RenameFlags::NOREPLACE)
        .context("Publish restored library without replacing another directory")
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn install_directory(_stage: &Path, _dest: &Path) -> Result<()> {
    bail!("Atomic library restore is not yet supported on this platform")
}

#[cfg(unix)]
fn sync_directory(path: &Path) -> Result<()> {
    File::open(path)?
        .sync_all()
        .context("Sync the portable library directory")
}

#[cfg(not(unix))]
fn sync_directory(_path: &Path) -> Result<()> {
    Ok(())
}

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod tests {
    use super::*;
    use crate::workspace::Workspace;

    #[test]
    fn reviewed_export_and_restore_only_publish_the_selected_bytes_without_replacement()
    -> Result<()> {
        let temporary = tempfile::tempdir()?;
        let source = temporary.path().join("source");
        let destination = temporary.path().join("snapshot.tc");
        let recovered = temporary.path().join("recovered");
        let policy = Policy::default();
        let library = Workspace::init(&source)?;
        let previous = preview(&source, &policy)?;
        library.create_note("A change made after the preview")?;
        assert!(export_reviewed(&source, &policy, &destination, &previous.content_sha256).is_err());
        assert!(!destination.exists());
        let reviewed = preview(&source, &policy)?;
        let exported = export_reviewed(&source, &policy, &destination, &reviewed.content_sha256)?;
        assert_eq!(exported, reviewed);
        let bytes = std::fs::read(&destination)?;
        assert_eq!(verify(&destination)?, reviewed);
        assert!(export_reviewed(&source, &policy, &destination, &reviewed.content_sha256).is_err());
        assert_eq!(std::fs::read(&destination)?, bytes);
        assert!(restore_reviewed(&destination, &recovered, &previous.content_sha256).is_err());
        assert!(!recovered.exists());
        let restored = restore_reviewed(&destination, &recovered, &reviewed.content_sha256)?;
        assert_eq!(restored, reviewed);
        assert!(restore_reviewed(&destination, &recovered, &reviewed.content_sha256).is_err());
        assert!(recovered.join("library.sqlite").is_file());
        assert!(source.join("library.sqlite").is_file());
        Ok(())
    }
}
