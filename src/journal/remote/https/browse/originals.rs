//! Look up one document, not a directory or a whole historical library.
//! The latest project must contain the requested version, and any earlier
//! copy must also have belonged to that same project at publication time.
use anyhow::{Context, Result, ensure};
use rusqlite::{OptionalExtension, params};

use super::{BrowseIssue, Journal, Projection, Snapshot, authorize};
use crate::library::{Library, digest};
use crate::portable::{VersionPreview, VersionStatus};
use crate::recall::{
    Request, Response,
    originals::{self, PAGE, Page, Proof, Version, WINDOW},
};

// Once a single large snapshot is started, finish validating it. Otherwise
// bound historical work per click as well as limiting the number of receipts.
const WINDOW_BYTES: i64 = 64 * 1024 * 1024;

struct Scope<'a> {
    project: &'a str,
    document: &'a str,
    latest: &'a Projection,
    head: &'a Snapshot,
}

impl Scope<'_> {
    fn current_version(&self, source: &Projection) -> Result<Option<String>> {
        // Portable export turns inferred folder membership into explicit
        // membership. Never follow a former device's paths during a check.
        let lib = Library::open_read_only(source.stage.path())?;
        Ok(lib.db.query_row(
            "SELECT d.current_version FROM documents d JOIN project_documents p ON p.document_id=d.id
             WHERE p.project_id=?1 AND d.id=?2",
            params![self.project, self.document], |r| r.get(0),
        ).optional()?)
    }

    fn version(&self, detail: &VersionPreview, current: &str) -> Result<Version> {
        Ok(Version {
            version_id: detail.version_id.clone(),
            current: current == detail.version_id,
            content_sha256: detail.content_sha256.clone(),
            status: detail.status,
            proof: proof(detail, self.head)?,
            availability: None,
        })
    }

    fn selected(&self, version_id: &str, current: &str) -> Result<Version> {
        let detail = self
            .latest
            .versions
            .iter()
            .find(|v| v.document_id == self.document && v.version_id == version_id)
            .ok_or(BrowseIssue::Citation)?;
        self.version(detail, current)
    }

    // One bounded, disposable metadata projection at a time. Decoding
    // consumes and verifies all blobs without writing attachment files.
    fn verify_copy(
        &self,
        journal: &Journal,
        snapshot: &Snapshot,
        version: &Version,
    ) -> Result<Option<Proof>> {
        let base = self
            .latest
            .stage
            .path()
            .parent()
            .context("Missing proof cache")?;
        let source = Projection::verify(base, journal, snapshot)?;
        if self.current_version(&source)?.is_none() {
            return Ok(None);
        }
        let Some(detail) = source.versions.iter().find(|row| {
            row.document_id == self.document
                && row.version_id == version.version_id
                && row.content_sha256 == version.content_sha256
        }) else {
            return Ok(None);
        };
        proof(detail, snapshot)
    }

    // A continuation guards against accidental scope changes, not against
    // access: both membership gates and device authorization run every time.
    fn cursor(&self, version: &str, sequence: i64) -> Result<String> {
        let hash = digest(&serde_json::to_vec(&(
            &self.head.sha256,
            self.project,
            self.document,
            version,
            sequence,
        ))?);
        Ok(format!("{sequence}.{hash}"))
    }

    fn locate(
        &self,
        journal: &Journal,
        token: &str,
        page: &mut Page,
        cursor: Option<&str>,
    ) -> Result<()> {
        let version = &mut page.versions[0];
        let mut sequence = if let Some(value) = cursor {
            let at = value
                .split_once('.')
                .and_then(|(n, _)| n.parse::<i64>().ok())
                .ok_or(BrowseIssue::Stale)?;
            ensure!(
                (1..self.head.sequence).contains(&at)
                    && self.cursor(&version.version_id, at)? == value,
                BrowseIssue::Stale
            );
            page.checked_snapshots = 0;
            at
        } else {
            self.head.sequence - 1
        };
        if version.proof.is_some() || version.content_sha256.is_none() {
            ensure!(cursor.is_none(), BrowseIssue::Stale);
            return Ok(());
        }
        let mut historical_bytes = 0;
        while sequence > 0 && page.checked_snapshots < WINDOW {
            let snapshot = journal.db.query_row(
                "SELECT seq,sha256,bytes,created_at_ms,device_id FROM library_snapshots WHERE seq=?1",
                [sequence], Snapshot::from_row)?;
            snapshot.validate()?;
            if historical_bytes > 0 && historical_bytes + snapshot.bytes > WINDOW_BYTES {
                break;
            }
            authorize(&journal.db, token)?;
            version.proof = self.verify_copy(journal, &snapshot, version)?;
            page.checked_snapshots += 1;
            if version.proof.is_some() {
                return Ok(());
            }
            historical_bytes += snapshot.bytes;
            sequence -= 1;
        }
        if sequence > 0 {
            page.next_cursor = Some(self.cursor(&version.version_id, sequence)?);
        }
        Ok(())
    }
}

fn proof(detail: &VersionPreview, snapshot: &Snapshot) -> Result<Option<Proof>> {
    if detail.status != VersionStatus::OriginalPreserved {
        return Ok(None);
    }
    Ok(Some(Proof {
        key: format!(
            "original:{}:{}:{}",
            detail.document_id, detail.version_id, snapshot.sha256
        ),
        snapshot_sha256: snapshot.sha256.clone(),
        created_at_ms: snapshot.created_at_ms,
        bytes: detail.bytes.context("Missing original length")?,
    }))
}

pub(super) fn execute(
    journal: &Journal,
    token: &str,
    snapshot: Option<&Snapshot>,
    projection: Option<&Projection>,
    request: &Request,
) -> Result<Response> {
    let head = snapshot.ok_or(BrowseIssue::Citation)?;
    let latest = projection.ok_or(BrowseIssue::Citation)?;
    let project = request.project().ok_or(BrowseIssue::Citation)?;
    // The full digest pins every manifest row, membership and original to
    // the already validated projection, even if the file changed on disk.
    let archive = journal.stored_library(&head.sha256, head.bytes.try_into()?)?;
    crate::portable::check_browse_bytes(archive, &head.sha256)?;
    match request {
        Request::Originals {
            document_id,
            version_id,
            head_sha256,
            offset,
            cursor,
            ..
        } => {
            ensure!(
                head_sha256.as_ref().is_none_or(|sha| sha == &head.sha256),
                BrowseIssue::Stale
            );
            let scope = Scope {
                project,
                document: document_id,
                latest,
                head,
            };
            let current = scope
                .current_version(latest)?
                .ok_or(BrowseIssue::Citation)?;
            let mut page = Page {
                project_id: project.to_owned(),
                document_id: document_id.clone(),
                head_sha256: head.sha256.clone(),
                versions: Vec::new(),
                checked_snapshots: 1,
                next_offset: None,
                next_cursor: None,
            };
            if let Some(version) = version_id {
                page.versions.push(scope.selected(version, &current)?);
                scope.locate(journal, token, &mut page, cursor.as_deref())?;
            } else {
                let mut versions: Vec<_> = latest
                    .versions
                    .iter()
                    .rev()
                    .filter(|v| &v.document_id == document_id)
                    .collect();
                versions.sort_by_key(|v| v.version_id != current);
                ensure!(*offset <= versions.len(), BrowseIssue::Citation);
                let end = (*offset + PAGE).min(versions.len());
                for version in &versions[*offset..end] {
                    page.versions.push(scope.version(version, &current)?);
                }
                page.next_offset = (end < versions.len()).then_some(end);
            }
            Ok(Response::Originals { page })
        }
        Request::Read { key, .. } => {
            let (document, version_id, sha) =
                originals::parse_key(key).ok_or(BrowseIssue::Citation)?;
            let scope = Scope {
                project,
                document,
                latest,
                head,
            };
            let current = scope
                .current_version(latest)?
                .ok_or(BrowseIssue::Citation)?;
            let version = scope.selected(version_id, &current)?;
            let pinned = journal.db.query_row(
                "SELECT seq,sha256,bytes,created_at_ms,device_id FROM library_snapshots WHERE sha256=?1 AND seq<=?2",
                params![sha,head.sequence],Snapshot::from_row
            ).optional()?.ok_or(BrowseIssue::Citation)?;
            pinned.validate()?;
            let proof = if pinned == *head {
                version.proof.as_ref().ok_or(BrowseIssue::Citation)?
            } else {
                &scope
                    .verify_copy(journal, &pinned, &version)?
                    .ok_or(BrowseIssue::Citation)?
            };
            ensure!(proof.key == *key, BrowseIssue::Citation);
            Ok(originals::evidence(project, document, &version, proof))
        }
        _ => anyhow::bail!("Expected an original lookup"),
    }
}
