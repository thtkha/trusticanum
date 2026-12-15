//! Shared history is recovered from canonical scoped versions, never a copy
//! of the issuer database. No credentials, invites or sessions travel here.
use std::io::{BufRead, BufReader, BufWriter, Read, Write};

use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};

use super::{Dir, Journal, MAX_ARCHIVE, Manifest, Measured, Object, State, has_table, lower_hex};
use crate::journal::team::{Entry, restore_entry, setup_team_history};

pub(super) const FILE: &str = "team-history.jsonl";
const MAX_LINE: u64 = 256 * 1024;

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Version {
    seq: i64,
    operation_id: String,
    request_hash: String,
    entry: Entry,
}

pub(super) fn latest(db: &Connection) -> Result<i64> {
    if !has_table(db, "team_entries")? {
        return Ok(0);
    }
    Ok(
        db.query_row("SELECT coalesce(max(seq),0) FROM team_entries", [], |row| {
            row.get(0)
        })?,
    )
}

fn check_owner(entry: &Entry, state: &State) -> Result<()> {
    ensure!(
        entry.project_id == entry.author.project_id
            && entry.author.workspace_id == state.workspace_id
            && entry.author.server_id == state.server_id,
        "Shared history belongs to a different project or server"
    );
    Ok(())
}

pub(super) fn validate(object: &Object, through: i64) -> Result<()> {
    ensure!(
        (0..i64::MAX).contains(&through)
            && lower_hex(&object.sha256, 64)
            && object.bytes <= MAX_ARCHIVE
            && object.bytes <= (through as u64).saturating_mul(MAX_LINE)
            && ((through == 0) == (object.bytes == 0))
            && object.bytes >= through as u64,
        "Invalid shared history checksum, sequence or size"
    );
    Ok(())
}

pub(super) fn stage(journal: &Journal, staged: &Dir, state: &State) -> Result<Object> {
    let through = state
        .team_through_sequence
        .context("Shared history bound is missing")?;
    let mut writer = Measured::new(BufWriter::new(staged.create(FILE)?), MAX_ARCHIVE);
    if through > 0 {
        let mut stmt = journal.db.prepare(
            "SELECT seq,operation_id,request_hash,entry,project_id,version_key,grant_id
               FROM team_entries WHERE seq>?1 AND seq<=?2 ORDER BY seq LIMIT 1",
        )?;
        let mut after = 0i64;
        while after < through {
            let item = {
                let mut rows = stmt.query(params![after, through])?;
                let row = rows
                    .next()?
                    .context("A saved shared history entry is missing")?;
                let raw = row.get_ref(3)?.as_str()?;
                ensure!(
                    raw.len() as u64 <= MAX_LINE,
                    "Shared history entry is too large"
                );
                let entry: Entry =
                    serde_json::from_str(raw).context("Invalid stored shared entry")?;
                check_owner(&entry, state)?;
                ensure!(
                    entry.project_id == row.get_ref(4)?.as_str()?
                        && entry.key == row.get_ref(5)?.as_str()?
                        && entry.author.grant_id == row.get_ref(6)?.as_str()?,
                    "Invalid stored shared scope"
                );
                Version {
                    seq: row.get(0)?,
                    operation_id: row.get(1)?,
                    request_hash: row.get(2)?,
                    entry,
                }
            };
            // Release the statement (and its read lock) before offsite I/O.
            ensure!(
                after.checked_add(1) == Some(item.seq),
                "Shared history is incomplete"
            );
            after = item.seq;
            let data = serde_json::to_vec(&item)?;
            ensure!(
                (data.len() as u64) < MAX_LINE,
                "Shared history entry is too large"
            );
            writer.write_all(&data)?;
            writer.write_all(b"\n")?;
        }
    }
    writer.flush()?;
    writer.inner.get_ref().sync_all()?;
    Ok(writer.object())
}

/// Verify shared rows in their original order. When restoring, the target
/// transaction itself is scratch space until every backup payload is checked.
/// Standalone verification uses temporary disk-backed SQLite, not memory
/// proportional to archive size.
pub(super) fn verify(
    source: &Dir,
    manifest: &Manifest,
    target: Option<&Connection>,
) -> Result<u64> {
    let Some(object) = &manifest.team else {
        return Ok(0);
    };
    let through = manifest
        .state
        .team_through_sequence
        .context("Missing shared history bound")?;
    if let Some(target) = target {
        setup_team_history(target)?;
        return verify_with(source, manifest, object, through, target);
    }
    if through == 0 && manifest.accounts.is_none() {
        // Check the required zero-byte object even on a personal workspace.
        verify_file(source, object, &mut |_| Ok(()))?;
        return Ok(0);
    }
    use super::VerificationUnavailable;
    let mut scratch = tempfile::Builder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        scratch.permissions(std::fs::Permissions::from_mode(0o700));
    }
    let stage = scratch
        .prefix("trusticanum-verify-")
        .tempdir()
        .context(VerificationUnavailable)?;
    let mut database = Connection::open(stage.path().join("team-verification.sqlite"))
        .context(VerificationUnavailable)?;
    let tx = database
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .context(VerificationUnavailable)?;
    setup_team_history(&tx).context(VerificationUnavailable)?;
    verify_with(source, manifest, object, through, &tx).map_err(|error| {
        use rusqlite::ErrorCode;
        // Only classify resource errors from the scratch SQLite database.
        // Payload I/O, digest, semantic and constraint failures still fail closed.
        if matches!(
            error
                .downcast_ref::<rusqlite::Error>()
                .and_then(|e| e.sqlite_error_code()),
            Some(
                ErrorCode::DiskFull
                    | ErrorCode::CannotOpen
                    | ErrorCode::OutOfMemory
                    | ErrorCode::SystemIoFailure
                    | ErrorCode::ReadOnly
            )
        ) {
            error.context(VerificationUnavailable)
        } else {
            error
        }
    })
}

fn verify_with(
    source: &Dir,
    manifest: &Manifest,
    object: &Object,
    through: i64,
    db: &Connection,
) -> Result<u64> {
    super::accounts::verify(source, manifest, db)?;
    let mut personal_versions = 0u64;
    let mut seen = 0i64;
    verify_file(source, object, &mut |line| {
        let row: Version = serde_json::from_slice(line).context("Invalid shared history row")?;
        ensure!(
            serde_json::to_vec(&row)? == line,
            "Shared history is not canonical"
        );
        ensure!(
            seen.checked_add(1) == Some(row.seq) && row.seq <= through,
            "Shared history contains a missing or out-of-order entry"
        );
        check_owner(&row.entry, &manifest.state)?;
        let project = &row.entry.project_id;
        if project.starts_with("private:") {
            let owner = if manifest.accounts.is_some() {
                db.query_row(
                    "SELECT id FROM account_users WHERE personal_id=?1",
                    [project],
                    |r| r.get::<_, String>(0),
                )
                .optional()?
            } else {
                None
            };
            if let Some(user) = owner {
                personal_versions += 1;
                let expected = crate::journal::accounts::account_grant_id(
                    &manifest.state.server_id,
                    project,
                    &user,
                )?;
                ensure!(
                    row.entry.author.grant_id == expected,
                    "Private notebook owner does not match the recorded author"
                );
            } else {
                // Older operator-issued grants only allowed slug labels.
                // Never reinterpret a private account record as a shared one.
                ensure!(
                    crate::journal::validate_id(&row.entry.author.member).is_ok(),
                    "Private notebook has no directory owner"
                );
            }
        }
        restore_entry(db, row.seq, &row.operation_id, &row.request_hash, row.entry)?;
        seen = row.seq;
        Ok(())
    })?;
    ensure!(
        seen == through,
        "Shared history does not cover its declared sequence"
    );
    Ok(personal_versions)
}

fn verify_file(
    source: &Dir,
    object: &Object,
    consume: &mut impl FnMut(&[u8]) -> Result<()>,
) -> Result<()> {
    let file = source.read(FILE).context("Open shared history sidecar")?;
    ensure!(
        file.metadata()?.len() == object.bytes,
        "Shared history size mismatch"
    );
    let mut reader = BufReader::new(Measured::new(file, object.bytes));
    let mut buffer = Vec::new();
    loop {
        buffer.clear();
        let size = (&mut reader)
            .take(MAX_LINE + 1)
            .read_until(b'\n', &mut buffer)?;
        if size == 0 {
            break;
        }
        let line = buffer
            .strip_suffix(b"\n")
            .context("Incomplete or oversized shared history row")?;
        ensure!(
            size as u64 <= MAX_LINE,
            "Shared history row exceeds its size limit"
        );
        consume(line)?;
    }
    ensure!(
        reader.into_inner().object() == *object,
        "Shared history checksum mismatch"
    );
    Ok(())
}
