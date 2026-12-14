//! Manual, offline evidence handoff. No device credentials, local paths, redaction
//! configuration or delivery state are transferred. This is not a remote receipt.
use std::io::{BufRead, BufReader, Read, Seek, Write};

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
    pub fn import(&mut self, mut reader: impl BufRead) -> Result<ImportReport> {
        let revision = active_revision(&self.db)?;
        let redactor = Redactor::load(&self.redact_env)?;
        let mut staged = tempfile::tempfile_in(&self.dir)?;
        let count = scan(&mut reader, &self.workspace_id, false, |event, line| {
            redactor.check_event(&event)?;
            staged.write_all(line)?;
            Ok(())
        })?;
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
        let mut report = ImportReport {
            inserted: 0,
            replayed: 0,
        };
        for _ in 0..count {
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
        Ok(report)
    }
}

// Validate the data-only stream for offline recovery independently of local
// consent/redaction. A manual import still performs its device-policy checks.
pub(super) fn scan(
    reader: &mut impl BufRead,
    workspace: &str,
    whole_workspace: bool,
    mut consume: impl FnMut(Event, &[u8]) -> Result<()>,
) -> Result<u64> {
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
        manifest.workspace_id == workspace,
        "archive workspace mismatch"
    );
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
                    event.header.workspace_id == workspace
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
                break;
            }
        }
    }
    Ok(count)
}
