//! Format 4 adds a bounded directory header and append-only audit records.
//! All data is read from the same directory descriptor and verified before
//! publishing a restore. The older three formats have no account sidecar.
use super::*;
use crate::journal::accounts::recovery::Snapshot as Directory;
use std::io::BufRead;

const FILE: &str = "account-directory.jsonl";
const MAX_DIRECTORY: u64 = 32 * 1024 * 1024;
const MAX_EVENT: u64 = 8192;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Event {
    seq: i64,
    at_ms: i64,
    actor: String,
    action: String,
    target: String,
}

pub(super) fn validate(object: &Object, through: i64) -> Result<()> {
    ensure!(
        (0..i64::MAX).contains(&through)
            && lower_hex(&object.sha256, 64)
            && object.bytes <= MAX_ARCHIVE
            && object.bytes > through as u64
            && object.bytes
                <= MAX_DIRECTORY.saturating_add((through as u64).saturating_mul(MAX_EVENT)),
        "Invalid directory coverage, size or checksum"
    );
    Ok(())
}

pub(super) fn stage(journal: &Journal, staged: &Dir, state: &State) -> Result<Option<Object>> {
    let Some(through) = state.account_audit_through else {
        return Ok(None);
    };
    let snapshot = state
        .directory
        .as_ref()
        .context("Missing account directory")?;
    let mut writer = Measured::new(BufWriter::new(staged.create(FILE)?), MAX_ARCHIVE);
    let bytes = serde_json::to_vec(snapshot)?;
    ensure!(
        (bytes.len() as u64) < MAX_DIRECTORY,
        "Account directory exceeds backup size limit"
    );
    writer.write_all(&bytes)?;
    writer.write_all(b"\n")?;
    let mut stmt = journal
        .db
        .prepare("SELECT seq,at_ms,actor,action,target FROM account_audit WHERE seq=?1")?;
    for seq in 1..=through {
        let item = stmt.query_row([seq], |r| {
            Ok(Event {
                seq: r.get(0)?,
                at_ms: r.get(1)?,
                actor: r.get(2)?,
                action: r.get(3)?,
                target: r.get(4)?,
            })
        })?;
        let bytes = serde_json::to_vec(&item)?;
        ensure!(
            (bytes.len() as u64) < MAX_EVENT,
            "Account audit event exceeds size limit"
        );
        writer.write_all(&bytes)?;
        writer.write_all(b"\n")?;
    }
    writer.flush()?;
    writer.inner.get_ref().sync_all()?;
    Ok(Some(writer.object()))
}

fn one<T: Serialize + serde::de::DeserializeOwned>(
    reader: &mut impl BufRead,
    limit: u64,
) -> Result<T> {
    let mut bytes = Vec::new();
    let size = reader.take(limit).read_until(b'\n', &mut bytes)?;
    ensure!(
        size > 1 && bytes.pop() == Some(b'\n'),
        "Missing, incomplete or oversized directory entry"
    );
    let value: T = serde_json::from_slice(&bytes).context("Malformed account directory")?;
    ensure!(
        serde_json::to_vec(&value)? == bytes,
        "Directory data is not canonical"
    );
    Ok(value)
}

pub(super) fn verify(source: &Dir, manifest: &Manifest, db: &Connection) -> Result<()> {
    let Some(object) = &manifest.accounts else {
        return Ok(());
    };
    let through = manifest
        .state
        .account_audit_through
        .context("Missing account audit bound")?;
    let file = source.read(FILE)?;
    ensure!(
        file.metadata()?.len() == object.bytes,
        "Account directory size mismatch"
    );
    let mut reader = BufReader::new(Measured::new(file, object.bytes));
    let directory: Directory = one(&mut reader, MAX_DIRECTORY)?;
    directory.validate()?;
    directory.restore(db)?;
    let mut stmt = db.prepare(
        "INSERT INTO account_audit(seq,at_ms,actor,action,target) VALUES(?1,?2,?3,?4,?5)",
    )?;
    for seq in 1..=through {
        let item: Event = one(&mut reader, MAX_EVENT)?;
        ensure!(
            item.seq == seq
                && item.at_ms >= 0
                && (matches!(item.actor.as_str(), "operator" | "service")
                    || lower_hex(&item.actor, 32))
                && !item.action.is_empty()
                && item
                    .action
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b == b'_')
                && item.target.len() <= 1024
                && !item.target.chars().any(char::is_control),
            "Invalid account audit event"
        );
        stmt.execute(params![
            seq,
            item.at_ms,
            item.actor,
            item.action,
            item.target
        ])?;
    }
    ensure!(
        reader.fill_buf()?.is_empty() && reader.into_inner().object() == *object,
        "Account directory checksum or length mismatch"
    );
    directory.review(db)
}
