//! Resolve the two ends of a reporting period and the selected knowledge
//! horizon under the same authorization as ordinary remote evidence reads.
//! Do not answer a historical question from an author's private timestamps.
use std::collections::BTreeMap;

use anyhow::{Context, Result, ensure};
use rusqlite::{OptionalExtension, params};

use super::{Journal, Projection, Snapshot, authorize};
use crate::library::Library;
use crate::recall::{
    Request, Response,
    review::{self, Frames},
};

fn before(journal: &Journal, head: &Snapshot, cut: Option<i64>) -> Result<Option<Snapshot>> {
    let Some(cut) = cut else {
        return Ok(Some(head.clone()));
    };
    if cut == 0 {
        return Ok(None);
    }
    // Stop at the first exclusion rather than reaching across a backwards
    // wall-clock jump and including a publication from the future.
    let item = journal
        .db
        .query_row(
            "SELECT seq,sha256,bytes,created_at_ms,device_id FROM library_snapshots
           WHERE seq<=?1 AND seq<coalesce((SELECT min(seq) FROM library_snapshots
             WHERE created_at_ms>=?2 AND seq<=?1),?1+1)
           ORDER BY seq DESC LIMIT 1",
            params![head.sequence, cut],
            Snapshot::from_row,
        )
        .optional()?;
    if let Some(snapshot) = &item {
        snapshot.validate()?;
        ensure!(
            snapshot.created_at_ms < cut,
            "Inconsistent publication times"
        );
    }
    Ok(item)
}

pub(super) fn execute(
    journal: &Journal,
    token: &str,
    head: Option<&Snapshot>,
    root: Option<&Projection>,
    request: &Request,
) -> Result<Response> {
    let Request::Review {
        since_ms,
        until_ms,
        known_before_ms,
        ..
    } = request
    else {
        anyhow::bail!("Expected a review");
    };
    let (Some(head), Some(root)) = (head, root) else {
        ensure!(
            head.is_none() && root.is_none(),
            "Missing workspace publication"
        );
        return review::build(
            request,
            Some(journal),
            None,
            Some(Frames {
                start: None,
                end: None,
                end_at: None,
                known: None,
            }),
        );
    };
    let base = root
        .stage
        .path()
        .parent()
        .context("Missing publication cache")?;
    let latest = Library::open_read_only(root.stage.path())?;
    let start = before(journal, head, Some(*since_ms))?;
    let end = before(journal, head, Some(*until_ms))?;
    let known = before(journal, head, *known_before_ms)?;
    // At most three prior projections; repeated boundaries share a decode.
    // These are verified temporary metadata, not client downloads.
    let mut copies = BTreeMap::new();
    let mut remaining = 256 * 1024 * 1024;
    for snap in [&start, &end, &known].into_iter().flatten() {
        if snap.sequence != head.sequence && !copies.contains_key(&snap.sequence) {
            authorize(&journal.db, token)?;
            remaining -= snap.bytes;
            ensure!(remaining >= 0, review::Issue::Limit);
            let copy = Projection::verify(base, journal, snap)?;
            let library = Library::open_read_only(copy.stage.path())?;
            copies.insert(snap.sequence, (library, copy));
        }
    }
    let resolve = |selected: &Option<Snapshot>| -> Result<Option<&Library>> {
        selected
            .as_ref()
            .map(|snap| {
                if snap.sequence == head.sequence {
                    Ok(&latest)
                } else {
                    copies
                        .get(&snap.sequence)
                        .map(|p| &p.0)
                        .context("Missing historical publication")
                }
            })
            .transpose()
    };
    let frames = Frames {
        start: resolve(&start)?,
        end: resolve(&end)?,
        end_at: end.as_ref().map(|s| s.created_at_ms),
        known: resolve(&known)?,
    };
    authorize(&journal.db, token)?;
    review::build(request, Some(journal), Some(&latest), Some(frames))
}
