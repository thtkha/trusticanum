//! Sparse backup sidecar: each 16-byte row is (event sequence, first seen
//! in Unix milliseconds), represented as two big-endian signed integers.
//! The manifest binds both files. Ordinary evidence exports omit this data.
use std::io::{BufReader, BufWriter, Read, Write};

use anyhow::{Context, Result, ensure};
use rusqlite::params;

use super::{Dir, Journal, MAX_ARCHIVE, Manifest, Measured, Object, lower_hex};

pub(super) const FILE: &str = "event-arrivals.bin";
const WIDTH: usize = 16;

fn limit(through: i64) -> u64 {
    (through as u64)
        .saturating_mul(WIDTH as u64)
        .min(MAX_ARCHIVE)
}

pub(super) fn validate(object: &Object, through: i64) -> Result<()> {
    ensure!(
        lower_hex(&object.sha256, 64)
            && object.bytes.is_multiple_of(WIDTH as u64)
            && object.bytes <= limit(through),
        "Invalid event arrival sidecar checksum or size"
    );
    Ok(())
}

pub(super) fn stage(journal: &Journal, staged: &Dir, through: i64) -> Result<Object> {
    let mut writer = Measured::new(BufWriter::new(staged.create(FILE)?), limit(through));
    let mut stmt = journal.db.prepare(
        "SELECT seq,received_at_ms FROM event_arrivals
         WHERE seq>?1 AND seq<=?2 ORDER BY seq LIMIT 512",
    )?;
    let mut after = 0i64;
    loop {
        // Release the statement (and its SQLite read lock) before doing any
        // offsite I/O. Both event and arrival are immutable within the prefix.
        let rows = stmt
            .query_map(params![after, through], |row| {
                Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        if rows.is_empty() {
            break;
        }
        for (seq, ms) in rows {
            ensure!(seq > after && ms >= 0, "Invalid stored event arrival");
            writer.write_all(&seq.to_be_bytes())?;
            writer.write_all(&ms.to_be_bytes())?;
            after = seq;
        }
    }
    writer.flush()?;
    writer.inner.get_ref().sync_all()?;
    Ok(writer.object())
}

pub(super) fn check(
    source: &Dir,
    manifest: &Manifest,
    mut consume: impl FnMut(i64, i64) -> Result<()>,
) -> Result<()> {
    let Some(object) = &manifest.arrivals else {
        return Ok(());
    };
    let file = source.read(FILE).context("Open event arrival sidecar")?;
    ensure!(
        file.metadata()?.len() == object.bytes,
        "Event arrival sidecar size mismatch"
    );
    let mut reader = BufReader::new(Measured::new(file, object.bytes));
    let mut previous = 0;
    let mut bytes = [0; WIDTH];
    for _ in 0..object.bytes / WIDTH as u64 {
        reader.read_exact(&mut bytes)?;
        let seq = i64::from_be_bytes(bytes[..8].try_into()?);
        let ms = i64::from_be_bytes(bytes[8..].try_into()?);
        ensure!(
            seq > previous && seq <= manifest.state.through_sequence && ms >= 0,
            "Invalid event arrival sequence or timestamp"
        );
        consume(seq, ms)?;
        previous = seq;
    }
    ensure!(
        reader.read(&mut bytes)? == 0 && reader.into_inner().object() == *object,
        "Event arrival sidecar checksum mismatch"
    );
    Ok(())
}
