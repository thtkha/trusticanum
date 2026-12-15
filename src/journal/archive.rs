//! Manual, offline evidence handoff. No device credentials, local paths, redaction
//! configuration or delivery state are transferred. This is not a remote receipt.
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Seek, Write};
use std::path::Path;

use anyhow::{Context, Result, ensure};
use rusqlite::{TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::capture::{Redactor, active_revision};
use super::{Event, Journal, MAX_STREAM_BYTES, decode, insert, validate_id};

// Two streams and a text payload can contain six-byte JSON escape sequences.
pub(super) const MAX_LINE: u64 = (18 * MAX_STREAM_BYTES + 64 * 1024) as u64;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    journal_version: u32,
    workspace_id: String,
    project_id: Option<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
enum Entry {
    Event(Box<Event>),
    End { events: u64, sha256: String },
}

#[derive(Serialize)]
pub struct ImportReport {
    pub inserted: u64,
    pub replayed: u64,
}

/// Integrity and scope of an offline archive, not proof of its provenance.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ArchiveReview {
    pub workspace_id: String,
    pub project_id: Option<String>,
    pub events: u64,
    pub sha256: String,
}

/// Check shape, evidence bounds, scope and checksum without recording any data.
pub fn verify_archive(mut reader: impl BufRead) -> Result<ArchiveReview> {
    scan_verified(&mut reader, None, false, |_, _| Ok(()))
}

/// Pin a regular file selected for import. Keep the handle instead of reopening
/// a path after review, and still reverify the bytes before committing.
pub fn review_archive_file(path: &Path) -> Result<(File, ArchiveReview)> {
    let mut file =
        crate::portable::open_regular(path).context("Open the selected history archive")?;
    let length = file.metadata()?.len();
    let review = verify_archive(BufReader::new((&mut file).take(length.saturating_add(1))))?;
    ensure!(
        file.stream_position()? == length && file.metadata()?.len() == length,
        "The archive size changed during verification. Choose the file again."
    );
    file.rewind()?;
    Ok((file, review))
}

fn line(reader: &mut impl BufRead, buffer: &mut Vec<u8>) -> Result<()> {
    buffer.clear();
    reader.take(MAX_LINE + 1).read_until(b'\n', buffer)?;
    ensure!(
        buffer.len() as u64 <= MAX_LINE && buffer.last() == Some(&b'\n'),
        "incomplete or oversized archive line"
    );
    Ok(())
}

fn write_line(writer: &mut impl Write, digest: &mut Sha256, value: &impl Serialize) -> Result<()> {
    let mut bytes = serde_json::to_vec(value)?;
    bytes.push(b'\n');
    digest.update(&bytes);
    writer.write_all(&bytes)?;
    Ok(())
}

impl Journal {
    pub fn export(&self, project: Option<&str>, writer: impl Write) -> Result<()> {
        let through: i64 =
            self.db
                .query_row("SELECT coalesce(max(seq),0) FROM events", [], |r| r.get(0))?;
        self.export_through(project, through, writer).map(|_| ())
    }

    /// The caller can pin this bound together with other append-only state.
    /// Never hold a SQLite read transaction while writing to offsite storage.
    pub(super) fn export_through(
        &self,
        project: Option<&str>,
        through: i64,
        mut writer: impl Write,
    ) -> Result<u64> {
        super::ensure_workspace(&self.db, &self.workspace_id)?;
        if let Some(id) = project {
            validate_id(id)?;
        }
        let manifest = Manifest {
            journal_version: 2,
            workspace_id: self.workspace_id.clone(),
            project_id: project.map(str::to_owned),
        };
        let mut digest = Sha256::new();
        write_line(&mut writer, &mut digest, &manifest)?;
        let mut stmt = self.db.prepare(
            "SELECT e.seq, e.event_id, e.project_id, e.header, e.evidence_hash, b.body
             FROM events e LEFT JOIN evidence b ON e.project_id=b.project_id AND e.evidence_hash=b.hash
             WHERE (?1 IS NULL OR e.project_id=?1) AND e.seq>?2 AND e.seq<=?3
             ORDER BY e.seq LIMIT 1"
        )?;
        let mut after = 0i64;
        let mut events = 0;
        loop {
            let event = {
                let mut rows = stmt.query(params![project, after, through])?;
                let Some(row) = rows.next()? else {
                    break;
                };
                after = row.get(0)?;
                decode(row)?
            };
            ensure!(
                event.header.workspace_id == self.workspace_id,
                "journal workspace mismatch"
            );
            write_line(&mut writer, &mut digest, &Entry::Event(Box::new(event)))?;
            events += 1;
        }
        let end = Entry::End {
            events,
            sha256: format!("{:x}", digest.finalize()),
        };
        serde_json::to_writer(&mut writer, &end)?;
        writer.write_all(b"\n")?;
        writer.flush()?;
        Ok(events)
    }

    /// Validate and stage approved events in a private, anonymous file before
    /// taking a writer lock. Never block capture while waiting on stdin. All
    /// inserts then share a transaction; a conflicting replay commits nothing.
    pub fn import(&mut self, reader: impl BufRead) -> Result<ImportReport> {
        self.import_inner(reader, None, false)
    }

    /// Append exactly the reviewed data. Never forward manually imported events
    /// to a connected receiver or replace an earlier event.
    pub fn import_reviewed(
        &mut self,
        reader: impl BufRead,
        review: &ArchiveReview,
    ) -> Result<ImportReport> {
        self.import_inner(reader, Some(review), false)
    }

    /// A desktop that has never been linked, explicitly named, configured or
    /// recorded on can take the name from a verified offline copy.
    pub fn can_restore_new_history(&self) -> Result<bool> {
        super::ensure_workspace(&self.db, &self.workspace_id)?;
        fresh_restore_target(&self.db)
    }

    pub fn restore_new_history(
        &mut self,
        reader: impl BufRead,
        review: &ArchiveReview,
    ) -> Result<ImportReport> {
        ensure!(
            review.events > 0,
            "An empty archive cannot name a new History"
        );
        ensure!(
            self.can_restore_new_history()?,
            "Restore requires an unused local History"
        );
        self.import_inner(reader, Some(review), true)
    }

    fn import_inner(
        &mut self,
        mut reader: impl BufRead,
        expected: Option<&ArchiveReview>,
        restore_new: bool,
    ) -> Result<ImportReport> {
        let revision = active_revision(&self.db)?;
        let redactor = Redactor::load(&self.redact_env)?;
        let mut staged = tempfile::tempfile_in(&self.dir)?;
        let target = if restore_new {
            &expected
                .context("Verify the archive before restoring")?
                .workspace_id
        } else {
            &self.workspace_id
        };
        let review = scan_verified(&mut reader, Some(target), false, |event, line| {
            redactor.check_event(&event)?;
            staged.write_all(line)?;
            Ok(())
        })?;
        ensure!(
            expected.is_none_or(|expected| expected == &review),
            "The archive changed since verification. Nothing was imported."
        );
        staged.rewind()?;
        let mut staged = BufReader::new(staged);
        let mut buffer = Vec::new();
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        super::ensure_workspace(&tx, &self.workspace_id)?;
        ensure!(
            active_revision(&tx)? == revision,
            "capture policy changed during import; nothing imported"
        );
        if restore_new {
            ensure!(
                fresh_restore_target(&tx)?,
                "Local History changed after review. Nothing was restored."
            );
            super::bind_workspace(&tx, &review.workspace_id)?;
        }
        let mut report = ImportReport {
            inserted: 0,
            replayed: 0,
        };
        for _ in 0..review.events {
            line(&mut staged, &mut buffer)?;
            let Entry::Event(mut event) = serde_json::from_slice(&buffer)? else {
                anyhow::bail!("unexpected staged entry");
            };
            if insert(&tx, &mut event, false)?.inserted {
                report.inserted += 1;
            } else {
                report.replayed += 1;
            }
        }
        tx.commit()?;
        if restore_new {
            self.workspace_id = review.workspace_id;
        }
        Ok(report)
    }
}

fn fresh_restore_target(db: &rusqlite::Connection) -> Result<bool> {
    Ok(super::has_setup(db)?
        && super::may_adopt_workspace(db)?
        && db.query_row(
            "SELECT paused=0 AND policy_revision=0 AND NOT EXISTS(SELECT 1 FROM routes) FROM device",
            [],
            |r| r.get(0),
        )?
        && (!super::has_table(db, "https_pending")?
            || db.query_row("SELECT NOT EXISTS(SELECT 1 FROM https_pending)", [], |r| r.get(0))?))
}

// Validate the data-only stream for offline recovery independently of local
// consent/redaction. A manual import still performs its device-policy checks.
pub(super) fn scan(
    reader: &mut impl BufRead,
    workspace: &str,
    whole_workspace: bool,
    consume: impl FnMut(Event, &[u8]) -> Result<()>,
) -> Result<u64> {
    Ok(scan_verified(reader, Some(workspace), whole_workspace, consume)?.events)
}

fn scan_verified(
    reader: &mut impl BufRead,
    workspace: Option<&str>,
    whole_workspace: bool,
    mut consume: impl FnMut(Event, &[u8]) -> Result<()>,
) -> Result<ArchiveReview> {
    let mut buffer = Vec::new();
    let mut digest = Sha256::new();
    line(reader, &mut buffer)?;
    let manifest: Manifest = serde_json::from_slice(&buffer)
        .ok()
        .context("invalid journal manifest")?;
    ensure!(
        matches!(manifest.journal_version, 1 | 2),
        "unsupported journal archive version"
    );
    ensure!(
        workspace.is_none_or(|expected| expected == manifest.workspace_id),
        "archive workspace mismatch"
    );
    validate_id(&manifest.workspace_id)?;
    ensure!(
        !whole_workspace || manifest.project_id.is_none(),
        "expected a full workspace archive"
    );
    if let Some(project) = &manifest.project_id {
        validate_id(project)?;
    }
    digest.update(&buffer);
    let mut count = 0u64;
    loop {
        line(reader, &mut buffer)?;
        let entry: Entry = serde_json::from_slice(&buffer)
            .ok()
            .context("invalid journal archive entry")?;
        match entry {
            Entry::Event(event) => {
                ensure!(
                    event.header.workspace_id == manifest.workspace_id
                        && manifest
                            .project_id
                            .as_ref()
                            .is_none_or(|id| id == &event.header.project_id),
                    "event outside archive scope"
                );
                event.header.validate()?;
                event.evidence.validate(&event.header)?;
                consume(*event, &buffer)?;
                count += 1;
                digest.update(&buffer);
            }
            Entry::End { events, sha256 } => {
                ensure!(
                    events == count && sha256 == format!("{:x}", digest.finalize()),
                    "archive count or checksum mismatch"
                );
                ensure!(
                    reader.fill_buf()?.is_empty(),
                    "unexpected bytes after archive"
                );
                return Ok(ArchiveReview {
                    workspace_id: manifest.workspace_id,
                    project_id: manifest.project_id,
                    events,
                    sha256,
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::journal::{Evidence, Origin};

    fn recorded(journal: &mut Journal, folder: &Path) -> Result<()> {
        let capture = journal.prepare(
            folder,
            Origin::Run,
            "fixture".into(),
            None,
            &["fixture".into()],
        )?;
        journal.finish(
            capture,
            Evidence {
                exit_code: Some(0),
                ..Default::default()
            },
        )?;
        Ok(())
    }

    #[test]
    fn archive_review_pins_scope_and_bytes_then_appends_idempotently_without_delivery() -> Result<()>
    {
        let temp = tempfile::tempdir()?;
        let work = temp.path().join("project");
        std::fs::create_dir(&work)?;
        let mut writer = Journal::init(&temp.path().join("writer"), "product", vec![])?;
        writer.link(&work, Some("project"))?;
        recorded(&mut writer, &work)?;
        let mut original = Vec::new();
        writer.export(Some("project"), &mut original)?;
        let review = verify_archive(original.as_slice())?;
        assert_eq!(review.workspace_id, "product");
        assert_eq!(review.project_id.as_deref(), Some("project"));
        assert_eq!(review.events, 1);
        let mut changed = Vec::new();
        writer.export(None, &mut changed)?;
        assert_ne!(verify_archive(changed.as_slice())?.sha256, review.sha256);
        let mut foreign = Journal::init(&temp.path().join("foreign"), "other", vec![])?;
        assert!(
            foreign
                .import_reviewed(original.as_slice(), &review)
                .is_err()
        );
        assert_eq!(foreign.status()?.events, 0);
        let mut receiver = Journal::init(&temp.path().join("receiver"), "product", vec![])?;
        assert!(
            receiver
                .import_reviewed(changed.as_slice(), &review)
                .is_err()
        );
        assert_eq!(receiver.status()?.events, 0);
        receiver.pause(true)?;
        assert!(
            receiver
                .import_reviewed(original.as_slice(), &review)
                .is_err()
        );
        receiver.pause(false)?;
        let imported = receiver.import_reviewed(original.as_slice(), &review)?;
        assert_eq!((imported.inserted, imported.replayed), (1, 0));
        let imported = receiver.import_reviewed(original.as_slice(), &review)?;
        assert_eq!((imported.inserted, imported.replayed), (0, 1));
        let status = receiver.status()?;
        assert_eq!(status.events, 1);
        assert!(status.routes.is_empty());
        assert_eq!(status.sync.pending, 0);
        assert_eq!(status.sync.confirmed, 0);
        Ok(())
    }

    #[test]
    fn a_fresh_unpaired_history_can_restore_a_different_workspace_without_its_old_device()
    -> Result<()> {
        let temp = tempfile::tempdir()?;
        let work = temp.path().join("project");
        std::fs::create_dir(&work)?;
        let mut writer = Journal::init(&temp.path().join("writer"), "engineering", vec![])?;
        writer.link(&work, Some("project"))?;
        recorded(&mut writer, &work)?;
        let mut bytes = Vec::new();
        writer.export(None, &mut bytes)?;
        let review = verify_archive(bytes.as_slice())?;
        let fresh_dir = temp.path().join("fresh");
        let mut fresh = Journal::open_or_setup(&fresh_dir)?;
        let device = fresh.device_id().to_owned();
        assert!(fresh.can_restore_new_history()?);
        assert!(fresh.import_reviewed(bytes.as_slice(), &review).is_err());
        assert_eq!(fresh.workspace_id(), "personal");
        let mut configured = Journal::open_or_setup(&temp.path().join("configured"))?;
        configured.link(&work, Some("different"))?;
        configured.unlink(&work)?;
        assert!(!configured.can_restore_new_history()?);
        assert!(
            configured
                .restore_new_history(bytes.as_slice(), &review)
                .is_err()
        );
        let mut empty = Vec::new();
        writer.export(Some("missing"), &mut empty)?;
        let empty_review = verify_archive(empty.as_slice())?;
        assert!(
            fresh
                .restore_new_history(empty.as_slice(), &empty_review)
                .is_err()
        );
        assert_eq!(fresh.workspace_id(), "personal");
        let restored = fresh.restore_new_history(bytes.as_slice(), &review)?;
        assert_eq!((restored.inserted, restored.replayed), (1, 0));
        assert_eq!(fresh.workspace_id(), "engineering");
        let reopened = Journal::open_read_only(&fresh_dir)?;
        assert_eq!(reopened.device_id(), device);
        assert_ne!(reopened.device_id(), writer.device_id());
        assert_eq!(reopened.workspace_id(), "engineering");
        assert!(!reopened.can_restore_new_history()?);
        assert!(!reopened.automatic_sync()?);
        let status = reopened.status()?;
        assert_eq!(status.events, 1);
        assert_eq!(status.sync.pending, 0);
        assert!(status.routes.is_empty());
        let mut restored_archive = Vec::new();
        reopened.export(None, &mut restored_archive)?;
        assert_eq!(restored_archive, bytes);
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn archive_picker_rejects_symlinks_and_tampered_or_incomplete_copies() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let journal = Journal::init(&temp.path().join("journal"), "product", vec![])?;
        let original = temp.path().join("original.jsonl");
        let mut bytes = Vec::new();
        journal.export(None, &mut bytes)?;
        std::fs::write(&original, &bytes)?;
        let (_, review) = review_archive_file(&original)?;
        assert_eq!(review.events, 0);
        let alias = temp.path().join("alias.jsonl");
        std::os::unix::fs::symlink(&original, &alias)?;
        assert!(review_archive_file(&alias).is_err());
        let wrong = temp.path().join("wrong.jsonl");
        let length = bytes.len();
        bytes[length - 5] ^= 1;
        std::fs::write(&wrong, &bytes)?;
        assert!(review_archive_file(&wrong).is_err());
        std::fs::write(&wrong, &bytes[..length - 30])?;
        assert!(review_archive_file(&wrong).is_err());
        Ok(())
    }
}
