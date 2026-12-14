//! An author checks a handoff without sending private draft IDs or titles.
//! Request only project inventory (or, on older servers, keys returned by
//! the workspace). Never publish, sync, restore, cache content or enable capture.
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};
use serde::Serialize;

use super::{Journal, capture::now_ms, validate_id};
use crate::library::{Library, digest};
use crate::lock::LibraryLock;
use crate::projects::{ProjectRecord, RecordKind, load_project};
use crate::recall::{Category, ProjectSummary, Request, Response};

#[cfg(test)]
mod tests;

const PAGE: usize = 20;
const MAX_VERSIONS: usize = 20_000;

#[derive(Debug, Serialize)]
pub struct Report {
    pub project_id: String,
    pub project_title: String,
    pub workspace_id: String,
    pub checked_at_ms: i64,
    pub published_at_ms: Option<i64>,
    pub workspace_project: bool,
    pub receive_only: bool,
    pub activity: Activity,
    pub records: Records,
    pub backup: Backup,
}

#[derive(Debug, Serialize)]
pub struct Activity {
    pub pending: usize,
    pub local_only: usize,
    pub confirmed: usize,
    pub workspace_events: usize,
    pub receipts_ahead: bool,
}

#[derive(Debug, Serialize)]
pub struct Backup {
    pub publication: Coverage,
    pub activity: Coverage,
    pub last_attempt_failed: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Coverage {
    Unpublished,
    NoReceipts,
    None,
    Behind,
    Covered,
}

fn coverage(required: i64, point: Option<i64>, empty: Coverage) -> Coverage {
    if required == 0 {
        return empty;
    }
    match point {
        None => Coverage::None,
        Some(prefix) if prefix < required => Coverage::Behind,
        Some(_) => Coverage::Covered,
    }
}

#[derive(Debug, Default, Serialize)]
pub struct Records {
    pub local: usize,
    pub workspace: usize,
    pub matching: usize,
    pub local_only: usize,
    pub local_ahead: usize,
    pub workspace_only: usize,
    pub workspace_ahead: usize,
    pub diverged: usize,
    pub differences: Vec<Difference>,
    pub next_offset: Option<usize>,
}

#[derive(Debug, Serialize)]
pub struct Difference {
    pub record_id: String,
    pub title: String,
    pub kind: RecordKind,
    pub local_key: Option<String>,
    pub workspace_key: Option<String>,
    pub local_sha256: Option<String>,
    pub workspace_sha256: Option<String>,
    pub state: DifferenceState,
}

#[derive(Debug, Clone, Copy, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DifferenceState {
    LocalOnly,
    LocalAhead,
    WorkspaceOnly,
    WorkspaceAhead,
    Diverged,
}

#[derive(PartialEq, Eq)]
struct Head {
    version: String,
    kind: RecordKind,
    title: String,
    hash: String,
}

#[derive(Eq, PartialEq)]
struct Version {
    owner: String,
    hash: String,
    // Both inventories visit newest saved first. Compare positions only
    // inside one inventory; clocks from different devices are unrelated.
    position: usize,
}

#[derive(Default, Eq, PartialEq)]
struct Index {
    // Scope ancestry by stable record ID. A later date or a larger total
    // cannot tell which side has a correction and which one has a fork.
    heads: BTreeMap<String, Head>,
    versions: BTreeMap<String, Version>,
}

impl Index {
    fn insert(&mut self, project: &str, record: ProjectRecord, current: bool) -> Result<()> {
        ensure!(
            record.project_id == project,
            "Record outside selected project"
        );
        let hash = digest(&serde_json::to_vec(&record)?);
        self.add(
            record.id,
            Head {
                version: record.version_id,
                title: record.title.chars().take(180).collect(),
                kind: record.kind,
                hash,
            },
            current,
        )
    }

    fn add(&mut self, id: String, item: Head, current: bool) -> Result<()> {
        ensure!(
            valid_id(&id)
                && valid_id(&item.version)
                && item.hash.len() == 64
                && item.hash.bytes().all(|c| c.is_ascii_hexdigit())
                && self.versions.len() < MAX_VERSIONS,
            "Invalid or oversized project history; handoff not verified"
        );
        ensure!(
            self.versions
                .insert(
                    item.version.clone(),
                    Version {
                        owner: id.clone(),
                        hash: item.hash.clone(),
                        position: self.versions.len(),
                    }
                )
                .is_none(),
            "Duplicate record version during handoff"
        );
        if current {
            ensure!(
                self.heads.insert(id, item).is_none(),
                "Multiple current versions"
            );
        }
        Ok(())
    }

    fn follows(&self, id: &str, current: &Head, prior: &Head) -> bool {
        self.versions.get(&prior.version).is_some_and(|version| {
            version.owner == id
                && version.hash == prior.hash
                && current.kind == prior.kind
                && version.position > self.versions[&current.version].position
        })
    }

    fn compare(&self, remote: &Index, offset: usize) -> Result<Records> {
        let mut result = Records {
            local: self.heads.len(),
            workspace: remote.heads.len(),
            ..Records::default()
        };
        let ids: BTreeSet<_> = self.heads.keys().chain(remote.heads.keys()).collect();
        let mut differences = 0;
        for id in ids {
            let local = self.heads.get(id);
            let other = remote.heads.get(id);
            let state = match (local, other) {
                (Some(a), Some(b))
                    if a.version == b.version && a.hash == b.hash && a.kind == b.kind =>
                {
                    result.matching += 1;
                    continue;
                }
                (Some(a), Some(b))
                    if self.follows(id, a, b) && !remote.versions.contains_key(&a.version) =>
                {
                    DifferenceState::LocalAhead
                }
                (Some(a), Some(b))
                    if remote.follows(id, b, a) && !self.versions.contains_key(&b.version) =>
                {
                    DifferenceState::WorkspaceAhead
                }
                (Some(_), Some(_)) => DifferenceState::Diverged,
                (Some(_), None) => DifferenceState::LocalOnly,
                (None, Some(_)) => DifferenceState::WorkspaceOnly,
                (None, None) => unreachable!(),
            };
            match state {
                DifferenceState::LocalOnly => result.local_only += 1,
                DifferenceState::LocalAhead => result.local_ahead += 1,
                DifferenceState::WorkspaceOnly => result.workspace_only += 1,
                DifferenceState::WorkspaceAhead => result.workspace_ahead += 1,
                DifferenceState::Diverged => result.diverged += 1,
            }
            if differences >= offset && result.differences.len() < PAGE {
                let info = local
                    .or(other)
                    .expect("record is present on at least one side");
                let key = |head: &Head| format!("record:{}", head.version);
                result.differences.push(Difference {
                    record_id: id.clone(),
                    title: info.title.clone(),
                    kind: info.kind,
                    local_key: local.map(key),
                    workspace_key: other.map(key),
                    local_sha256: local.map(|h| h.hash.clone()),
                    workspace_sha256: other.map(|h| h.hash.clone()),
                    state,
                });
            }
            differences += 1;
        }
        ensure!(
            offset <= differences,
            "Handoff changed. Start again at offset 0."
        );
        let end = offset + result.differences.len();
        result.next_offset = (end < differences).then_some(end);
        Ok(result)
    }
}

fn valid_id(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|c| c.is_ascii_hexdigit())
}

fn local_index(root: &Path, project: &str) -> Result<(String, Index)> {
    let _lock = LibraryLock::read(root)?;
    let lib = Library::open_read_only(root)?;
    let title = load_project(&lib, project)?.title;
    let mut index = Index::default();
    let mut query = lib.db.prepare(
        "SELECT v.snapshot, v.id, v.record_id, r.current_version_id
         FROM project_records r JOIN project_record_versions v
           ON v.project_id=r.project_id AND v.record_id=r.id
         WHERE r.project_id=?1 ORDER BY v.seq DESC",
    )?;
    let mut rows = query.query([project])?;
    while let Some(row) = rows.next()? {
        let record: ProjectRecord = serde_json::from_str(row.get_ref(0)?.as_str()?)?;
        ensure!(
            record.version_id == row.get_ref(1)?.as_str()?
                && record.id == row.get_ref(2)?.as_str()?,
            "Invalid local record identity"
        );
        let current = record.version_id == row.get_ref(3)?.as_str()?;
        index.insert(project, record, current)?;
    }
    let count: u32 = lib.db.query_row(
        "SELECT count(*) FROM project_records WHERE project_id=?1",
        [project],
        |row| row.get(0),
    )?;
    ensure!(
        index.heads.len() == count as usize,
        "Missing current local version"
    );
    Ok((title, index))
}

type Fetch<'a> = dyn FnMut(&Request) -> Result<Response> + 'a;

// 0.9.1 has no inventory stamps. The citation links, not save order or
// human-readable labels, identify the head of an imported history.
pub(crate) fn read_record(
    fetch: &mut Fetch<'_>,
    project: &str,
    key: &str,
) -> Result<(ProjectRecord, Option<String>)> {
    let mut text = String::new();
    let mut offset = 0;
    let mut latest = None;
    loop {
        let Response::Evidence {
            text: part,
            next_offset,
            related,
            ..
        } = fetch(&Request::Read {
            project: Some(project.to_owned()),
            key: key.to_owned(),
            offset,
        })?
        else {
            anyhow::bail!("Expected a record citation");
        };
        let mut links = related
            .into_iter()
            .filter(|l| l.relation == "latest version");
        let marker = links.next().map(|l| l.key);
        ensure!(links.next().is_none(), "Ambiguous current version");
        if offset == 0 {
            latest = marker;
        } else {
            ensure!(latest == marker, "Record changed while reading");
        }
        text.push_str(&part);
        ensure!(text.len() <= 64 * 1024, "Oversized record citation");
        let Some(next) = next_offset else { break };
        offset = next;
    }
    let record: ProjectRecord =
        serde_json::from_str(&text).context("Unreadable workspace record")?;
    ensure!(
        key.strip_prefix("record:") == Some(&record.version_id),
        "Mismatched citation"
    );
    Ok((record, latest))
}

fn remote_index(fetch: &mut Fetch<'_>, project: &str) -> Result<(Option<ProjectSummary>, Index)> {
    let Response::Projects { mut projects, .. } = fetch(&Request::Projects {
        project: Some(project.to_owned()),
        offset: 0,
    })?
    else {
        anyhow::bail!("Expected project catalog");
    };
    ensure!(projects.len() <= 1, "Ambiguous workspace project");
    let summary = projects.pop();
    let mut index = Index::default();
    let mut offset = 0;
    let mut legacy_heads = BTreeMap::new();
    let mut stamped = None;
    loop {
        let Response::Browse { items, next_offset } = fetch(&Request::Browse {
            project: project.to_owned(),
            category: Some(Category::Records),
            offset,
        })?
        else {
            anyhow::bail!("Expected a record inventory");
        };
        for hit in items {
            ensure!(
                hit.key.starts_with("record:")
                    && hit.version_id.as_deref() == hit.key.strip_prefix("record:"),
                "Unexpected non-record in handoff"
            );
            let present = hit.record_stamp.is_some();
            ensure!(
                *stamped.get_or_insert(present) == present,
                "Incomplete record metadata"
            );
            if let Some(stamp) = hit.record_stamp {
                let kind = match hit.kind.as_str() {
                    "decision" => RecordKind::Decision,
                    "iteration" => RecordKind::Iteration,
                    _ => anyhow::bail!("Invalid record kind"),
                };
                index.add(
                    stamp.record_id,
                    Head {
                        version: hit.version_id.context("Missing record version")?,
                        title: hit.title.chars().take(180).collect(),
                        kind,
                        hash: stamp.sha256,
                    },
                    stamp.current,
                )?;
            } else {
                let (record, latest) = read_record(fetch, project, &hit.key)?;
                let current = latest.is_none();
                let selected = latest.unwrap_or(hit.key);
                let head = legacy_heads
                    .entry(record.id.clone())
                    .or_insert_with(|| selected.clone());
                ensure!(*head == selected, "Inconsistent record history");
                index.insert(project, record, current)?;
            }
        }
        let Some(next) = next_offset else { break };
        offset = next;
    }
    ensure!(
        summary.as_ref().map_or(0, |p| p.records) == index.heads.len()
            && index
                .versions
                .values()
                .all(|v| index.heads.contains_key(&v.owner)),
        "Incomplete workspace inventory. Retry the handoff."
    );
    Ok((summary, index))
}

/// Read a version only if its canonical contents are the ones compared.
/// A library restore can otherwise reuse the same IDs for different bytes.
pub fn open_version(
    journal: &Journal,
    library: &Path,
    project: &str,
    id: &str,
    key: &str,
    expected: &str,
    server: Option<&str>,
) -> Result<ProjectRecord> {
    validate_id(project)?;
    let version = key
        .strip_prefix("record:")
        .context("Expected a record citation")?;
    ensure!(valid_id(version) && valid_id(id), "Invalid record identity");
    let record = if let Some(server) = server {
        let ((record, _), _, _) =
            journal.inspect_publication(server, |fetch| read_record(fetch, project, key))?;
        record
    } else {
        crate::workspace::Workspace::open(library)?.get_project_record(
            project,
            id,
            Some(version),
        )?
    };
    ensure!(
        record.id == id
            && record.version_id == version
            && record.project_id == project
            && digest(&serde_json::to_vec(&record)?) == expected,
        "The saved version differs from the one compared. Check the handoff again."
    );
    Ok(record)
}

/// Compare selected project records against one reviewed HTTPS publication.
/// No user input is sent to search. Only keys returned by the remote reader
/// are reopened. Receipts and backups are separate from version equality.
pub fn check(
    journal: &Journal,
    library: &Path,
    project: &str,
    server: &str,
    offset: usize,
) -> Result<Report> {
    validate_id(project)?;
    let local = local_index(library, project)?;
    // Sample receipts first. The sync worker may confirm more events while
    // we read the remote catalog, not evidence that the server fell behind.
    let (local_only, pending, confirmed, latest): (u32, u32, u32, i64) = journal.db.query_row(
        "SELECT count(*) FILTER(WHERE d.event_id IS NULL),
                count(*) FILTER(WHERE d.event_id IS NOT NULL AND d.confirmed_ms IS NULL),
                count(d.confirmed_ms), coalesce(max(d.server_sequence),0)
         FROM events e LEFT JOIN deliveries d ON e.event_id=d.event_id
         WHERE e.project_id=?1",
        [project],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
    )?;
    // No library lock is held during the network round trip.
    let start = Instant::now();
    let ((summary, remote), snapshot, proof) = journal.inspect_publication(server, |fetch| {
        remote_index(
            &mut |req| {
                ensure!(
                    start.elapsed() < Duration::from_secs(90),
                    "Handoff timed out. No comparison was made."
                );
                fetch(req)
            },
            project,
        )
    })?;
    ensure!(
        local == local_index(library, project)?,
        "Local records changed. Check the handoff again."
    );
    let (project_title, local) = local;
    let receive_only = journal.db.query_row(
        "SELECT receive_only FROM remote WHERE active=1 AND server_id=?1",
        [server],
        |row| row.get(0),
    )?;
    let confirmed = confirmed as usize;
    let workspace_events = summary.as_ref().map_or(0, |p| p.events);
    let point = proof.backup.as_ref();
    Ok(Report {
        project_id: project.to_owned(),
        project_title,
        workspace_id: proof.workspace_id,
        checked_at_ms: now_ms()?,
        published_at_ms: snapshot.map(|s| s.created_at_ms),
        workspace_project: summary.is_some(),
        receive_only,
        activity: Activity {
            pending: pending as usize,
            local_only: local_only as usize,
            confirmed,
            workspace_events,
            receipts_ahead: latest > proof.through_sequence || confirmed > workspace_events,
        },
        records: local.compare(&remote, offset)?,
        backup: Backup {
            publication: coverage(
                proof.library_sequence,
                point.map(|p| p.library_sequence),
                Coverage::Unpublished,
            ),
            activity: coverage(
                latest,
                point.map(|p| p.through_sequence),
                Coverage::NoReceipts,
            ),
            last_attempt_failed: proof.backup_problem.is_some(),
        },
    })
}
