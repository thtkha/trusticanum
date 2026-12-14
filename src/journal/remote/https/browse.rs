//! Remote recall is a bounded read of the server journal and the latest
//! published library's verified metadata. No client path is accepted here.
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};

use super::super::sync::confirm;
use super::{Https, Journal, Protection, Snapshot, authorize};
use crate::journal::{
    Event, capture::Redactor, decode, ensure_workspace, has_table, insert, validate_id,
};
use crate::search::SearchMode;
use crate::{portable, recall};

mod originals;
mod review;

pub(super) const PATH: &str = "/v1/browse";
pub(super) const MAX_REQUEST: u64 = 16 * 1024;
const MAX_REPLY: u64 = 512 * 1024;
const CACHE_DIRECTORY: &str = ".browse-derived";
const PROJECTION: &str = "projection-";

/// Bounded, public diagnoses for an authorized browse request. Never send
/// raw backend errors, paths, query strings, or snippets in an error reply.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum BrowseIssue {
    Busy,
    Stale,
    Citation,
    HistoryGap,
    ReviewLimit,
    Semantic,
    Unavailable,
}

impl BrowseIssue {
    pub(super) fn status(self) -> &'static str {
        match self {
            Self::Busy => "503 Service Unavailable",
            Self::Stale => "409 Conflict",
            Self::Citation => "404 Not Found",
            Self::HistoryGap => "412 Precondition Failed",
            Self::ReviewLimit => "413 Content Too Large",
            Self::Semantic => "422 Unprocessable Content",
            Self::Unavailable => "500 Internal Server Error",
        }
    }

    pub(super) fn from_status(code: u16) -> Option<Self> {
        Some(match code {
            503 => Self::Busy,
            409 => Self::Stale,
            404 => Self::Citation,
            412 => Self::HistoryGap,
            413 => Self::ReviewLimit,
            422 => Self::Semantic,
            500 => Self::Unavailable,
            _ => return None,
        })
    }

    fn for_error(request: &recall::Request, error: anyhow::Error) -> Self {
        if let Some(issue) = error.downcast_ref::<Self>() {
            return *issue;
        }
        if error.is::<recall::TimelineChanged>() {
            return Self::Stale;
        }
        if let Some(issue) = error.downcast_ref::<recall::review::Issue>() {
            return match issue {
                recall::review::Issue::Limit => Self::ReviewLimit,
                recall::review::Issue::HistoryGap => Self::HistoryGap,
            };
        }
        // Never translate a database or decode failure into an absent source.
        if error.is::<recall::citations::UnavailableHere>() {
            return Self::Citation;
        }
        match request {
            recall::Request::Find {
                mode: SearchMode::Semantic,
                ..
            } => Self::Semantic,
            _ => Self::Unavailable,
        }
    }
}

impl std::fmt::Display for BrowseIssue {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.write_str(match self {
            Self::HistoryGap => return recall::review::Issue::HistoryGap.fmt(out),
            Self::ReviewLimit => return recall::review::Issue::Limit.fmt(out),
            Self::Busy => "The workspace is busy loading evidence. Retry shortly.",
            Self::Stale => "Workspace evidence changed. Refresh from the first page and try again.",
            Self::Citation => "This citation could not be opened in the selected scope or page. Refresh results and try again.",
            Self::Semantic => "The workspace could not complete semantic search. Try keyword search or retry later.",
            Self::Unavailable => "The workspace could not load evidence for this request. Refresh and retry, or ask the owner to check the published library.",
        })
    }
}

impl std::error::Error for BrowseIssue {}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Pin {
    workspace_id: String,
    server_id: String,
}

impl Pin {
    fn check(&self, journal: &Journal) -> Result<()> {
        ensure!(self.server_id == journal.device_id(), "Unexpected server");
        ensure_workspace(&journal.db, &self.workspace_id)
    }

    fn matches(&self, expected: &Self) -> Result<()> {
        ensure!(
            self.workspace_id == expected.workspace_id && self.server_id == expected.server_id,
            "The reply does not match the paired workspace"
        );
        Ok(())
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RecallRequest<T> {
    pin: Pin,
    request: T,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RecallReply<T> {
    pin: Pin,
    library: Option<T>,
    result: recall::Response,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct CacheRequest {
    pin: Pin,
    project_id: String,
    after: i64,
    through: i64,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct CacheReply {
    pin: Pin,
    items: Vec<CacheItem>,
}

const CACHE_BATCH: usize = 32;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct CacheItem {
    sequence: i64,
    event: Event,
}

#[derive(Debug, Serialize)]
pub struct CacheReport {
    pub project_id: String,
    /// Number of this project's events that were checked against this prefix.
    pub verified: u64,
    /// Newly inserted here; already cached or confirmed events keep their IDs.
    pub recovered: u64,
    /// Fixed server high-water mark, not the device's ordinary pull cursor.
    pub through_sequence: i64,
}

#[derive(Default)]
pub(super) struct BrowseCache {
    state: Mutex<Option<CacheState>>,
    // Historical checks are bounded and serialized independently. A slow
    // archive should not block ordinary search and timeline requests.
    history: Mutex<()>,
}

struct Projection {
    sha256: String,
    stage: tempfile::TempDir,
    versions: Vec<portable::VersionPreview>,
}

struct CacheState {
    /// A single current projection. Never part of a backup or client transfer.
    projection: Option<Arc<Projection>>,
    base: PathBuf,
    _lock: File,
}

impl CacheState {
    fn open(journal: &Journal) -> Result<Self> {
        let base = journal.directory().join(CACHE_DIRECTORY);
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        match builder.create(&base) {
            Ok(()) => (),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => (),
            Err(error) => return Err(error.into()),
        }
        require_private(&base)?;
        let lock = cache_lock(&base.join("lock"))?;
        lock.try_lock().map_err(|error| match error {
            fs::TryLockError::WouldBlock => BrowseIssue::Busy,
            fs::TryLockError::Error(_) => BrowseIssue::Unavailable,
        })?;
        // A killed listener cannot run TempDir's destructor. Prune only our
        // own generation folders under the private cache, while holding the
        // same interprocess lock that protects live generations.
        for item in fs::read_dir(&base)? {
            let item = item?;
            if item.file_name().to_str().is_some_and(|name| {
                name.strip_prefix(PROJECTION).is_some_and(|suffix| {
                    suffix.len() == 6 && suffix.bytes().all(|b| b.is_ascii_alphanumeric())
                })
            }) {
                require_private(&item.path())?;
                fs::remove_dir_all(item.path()).context("Remove interrupted browse projection")?;
            }
        }
        Ok(Self {
            _lock: lock,
            base,
            projection: None,
        })
    }

    fn prepare(&mut self, journal: &Journal, snapshot: &Snapshot) -> Result<Arc<Projection>> {
        if self
            .projection
            .as_ref()
            .is_none_or(|item| item.sha256 != snapshot.sha256)
        {
            self.projection = Some(Arc::new(Projection::verify(&self.base, journal, snapshot)?));
        }
        self.projection.clone().context("Browse projection missing")
    }
}

impl Projection {
    fn verify(base: &Path, journal: &Journal, snapshot: &Snapshot) -> Result<Self> {
        let file = journal.stored_library(&snapshot.sha256, snapshot.bytes.try_into()?)?;
        let mut builder = tempfile::Builder::new();
        builder.prefix(PROJECTION).rand_bytes(6);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            builder.permissions(fs::Permissions::from_mode(0o700));
        }
        let stage = builder.tempdir_in(base)?;
        // Decode from the same no-follow file checked above. Rebuild only
        // once the complete stream SHA and all foreign keys are verified.
        let versions = portable::browse_copy(file, stage.path(), &snapshot.sha256)?;
        Ok(Self {
            sha256: snapshot.sha256.clone(),
            stage,
            versions,
        })
    }
}

fn require_private(path: &Path) -> Result<()> {
    let meta = path.symlink_metadata()?;
    ensure!(
        meta.is_dir(),
        "Expected a browse cache directory, not a symlink"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        ensure!(
            meta.permissions().mode() & 0o077 == 0,
            "Browse cache must be private"
        );
    }
    Ok(())
}

#[cfg(unix)]
fn cache_lock(path: &Path) -> Result<File> {
    use rustix::fs::{Mode, OFlags, open};
    use std::os::unix::fs::MetadataExt;
    let file = File::from(open(
        path,
        OFlags::CREATE | OFlags::RDWR | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK,
        Mode::from_bits_truncate(0o600),
    )?);
    let meta = file.metadata()?;
    ensure!(
        meta.is_file() && meta.nlink() == 1 && meta.mode() & 0o077 == 0,
        "Unsafe browse cache lock"
    );
    Ok(file)
}

#[cfg(not(unix))]
fn cache_lock(path: &Path) -> Result<File> {
    Ok(fs::OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(path)?)
}

fn latest_snapshot(db: &Connection) -> Result<Option<Snapshot>> {
    if !has_table(db, "library_snapshots")? {
        return Ok(None);
    }
    let newest: Option<Snapshot> = db.query_row(
        "SELECT seq,sha256,bytes,created_at_ms,device_id FROM library_snapshots ORDER BY seq DESC LIMIT 1",
        [],
        Snapshot::from_row,
    ).optional()?;
    if let Some(snapshot) = &newest {
        snapshot.validate()?;
    }
    Ok(newest)
}

impl Journal {
    /// Read content from the paired server only, with no fallback or local
    /// caching. The caller deliberately chooses online vs. offline search.
    pub fn remote_recall(&self, request: &recall::Request) -> Result<recall::Response> {
        if let recall::Request::CheckCitations { project, key } = request {
            request.validate()?;
            let server = self.connected_server()?;
            let (response, _, _) = self.inspect_publication(&server, |fetch| {
                recall::citations::check(project, key, true, &mut |q| {
                    fetch(q).map_err(|error| {
                        if error.downcast_ref::<BrowseIssue>() == Some(&BrowseIssue::Citation) {
                            recall::citations::UnavailableHere.into()
                        } else {
                            error
                        }
                    })
                })
            })?;
            return Ok(response);
        }
        if let recall::Request::Resume { project, cursor } = request {
            request.validate()?;
            let server = self.connected_server()?;
            let (response, _, _) = self.inspect_publication(&server, |fetch| {
                recall::resume::build(project, cursor.as_deref(), &server, fetch)
            })?;
            return Ok(response);
        }
        let (pin, host, peer) = self.browse_peer()?;
        let mut result = self.browse_page(request, &pin, &host, &peer)?.result;
        if let recall::Response::Originals { page } = &mut result {
            page.explain(request);
        }
        Ok(result)
    }

    fn browse_page(
        &self,
        request: &recall::Request,
        pin: &Pin,
        host: &str,
        peer: &Https,
    ) -> Result<RecallReply<Snapshot>> {
        request.validate()?;
        let reply: RecallReply<Snapshot> = peer.call_limited(
            PATH,
            &RecallRequest {
                pin: pin.clone(),
                request,
            },
            MAX_REPLY,
        )?;
        reply.pin.matches(pin)?;
        request.validate_response(&reply.result)?;
        if let recall::Response::Review { report } = &reply.result {
            ensure!(report.remote, "Expected a workspace review");
        }
        if let recall::Response::Originals { page } = &reply.result {
            ensure!(
                reply
                    .library
                    .as_ref()
                    .is_some_and(|snapshot| snapshot.sha256 == page.head_sha256),
                "Original inventory did not match the served publication"
            );
        }
        if let Some(library) = &reply.library {
            library.validate()?;
        }
        self.check_browse_peer(pin, host, peer)?;
        Ok(reply)
    }

    /// Keep a multi-page read on the same connection identity and publication.
    /// Unlike recovery_overview, this must also work on a read-only device DB.
    pub(crate) fn inspect_publication<T>(
        &self,
        server: &str,
        inspect: impl FnOnce(&mut dyn FnMut(&recall::Request) -> Result<recall::Response>) -> Result<T>,
    ) -> Result<(T, Option<Snapshot>, Protection)> {
        let (pin, host, peer) = self.browse_peer()?;
        ensure!(pin.server_id == server, "The paired server changed");
        let mut observed = None;
        let result = inspect(&mut |request| {
            let reply = self.browse_page(request, &pin, &host, &peer)?;
            // None (no library) is itself a head. Don't accept an initial
            // publication partway through what was an empty-library scan.
            ensure!(
                observed.get_or_insert_with(|| reply.library.clone()) == &reply.library,
                BrowseIssue::Stale
            );
            Ok(reply.result)
        })?;
        let head = observed.context("No publication was inspected")?;
        let report: Protection = peer.call("/v1/protection", &pin.server_id)?;
        report.check(&pin.workspace_id, &pin.server_id)?;
        ensure!(
            head.as_ref().map_or(0, |s| s.sequence) == report.library_sequence,
            BrowseIssue::Stale
        );
        self.check_browse_peer(&pin, &host, &peer)?;
        Ok((result, head, report))
    }

    fn browse_peer(&self) -> Result<(Pin, String, Https)> {
        ensure_workspace(&self.db, self.workspace_id())?;
        let server_id = self.connected_server()?;
        let host: String = self.db.query_row(
            "SELECT host FROM remote WHERE active=1 AND server_id=?1",
            [&server_id],
            |r| r.get(0),
        )?;
        let peer = Https::open(self, &host)?;
        Ok((
            Pin {
                workspace_id: self.workspace_id().to_owned(),
                server_id,
            },
            host,
            peer,
        ))
    }

    fn check_browse_peer(&self, pin: &Pin, host: &str, peer: &Https) -> Result<()> {
        check_browse_peer(&self.db, pin, host, &peer.token, self.device_id())
    }

    pub(super) fn server_recall(
        &self,
        token: &str,
        cache: &BrowseCache,
        input: RecallRequest<recall::Request>,
    ) -> Result<Vec<u8>> {
        input.pin.check(self)?;
        input.request.validate()?;
        let snapshot = {
            let tx = self.db.unchecked_transaction()?;
            authorize(&tx, token)?;
            let head = latest_snapshot(&tx).map_err(|_| BrowseIssue::Unavailable)?;
            tx.commit()?;
            head
        };
        let outcome = (|| {
            // Bound cold restores without tying up every sync connection.
            let mut state = cache.state.try_lock().map_err(|error| match error {
                std::sync::TryLockError::WouldBlock => BrowseIssue::Busy,
                std::sync::TryLockError::Poisoned(_) => BrowseIssue::Unavailable,
            })?;
            let root = if let Some(snapshot) = &snapshot {
                if state.is_none() {
                    *state = Some(CacheState::open(self).map_err(|error| {
                        error
                            .downcast::<BrowseIssue>()
                            .unwrap_or(BrowseIssue::Unavailable)
                    })?);
                }
                Some(
                    state
                        .as_mut()
                        .ok_or(BrowseIssue::Unavailable)?
                        .prepare(self, snapshot)
                        .map_err(|_| BrowseIssue::Unavailable)?,
                )
            } else {
                None
            };
            authorize(&self.db, token)?;
            let mut result = if matches!(input.request, recall::Request::Review { .. }) {
                let _guard = cache.history.try_lock().map_err(|_| BrowseIssue::Busy)?;
                drop(state);
                review::execute(
                    self,
                    token,
                    snapshot.as_ref(),
                    root.as_deref(),
                    &input.request,
                )
            } else if input.request.is_original_lookup() {
                let _guard = cache.history.try_lock().map_err(|_| BrowseIssue::Busy)?;
                drop(state);
                originals::execute(
                    self,
                    token,
                    snapshot.as_ref(),
                    root.as_deref(),
                    &input.request,
                )
            } else {
                recall::execute(self, root.as_ref().map(|p| p.stage.path()), &input.request)
            }
            .map_err(|error| BrowseIssue::for_error(&input.request, error))?;
            if let recall::Response::Matches {
                fallback_reason: Some(reason),
                ..
            } = &mut result
            {
                *reason = "Semantic ranking was unavailable; keyword results are shown.".into();
            }
            input
                .request
                .validate_response(&result)
                .map_err(|_| BrowseIssue::Unavailable)?;
            let bytes = serde_json::to_vec(&RecallReply {
                pin: input.pin,
                library: snapshot.as_ref(),
                result,
            })
            .map_err(|_| BrowseIssue::Unavailable)?;
            ensure!(bytes.len() as u64 <= MAX_REPLY, BrowseIssue::Unavailable);
            Ok(bytes)
        })();
        let tx = self.db.unchecked_transaction()?;
        // Even a sanitized diagnosis comes only after a fresh access check.
        // No result from a slow rebuild can outlive a revoked grant or head.
        authorize(&tx, token)?;
        ensure!(
            latest_snapshot(&tx).map_err(|_| BrowseIssue::Unavailable)? == snapshot,
            BrowseIssue::Stale
        );
        tx.commit()?;
        outcome
    }

    pub(super) fn server_cache(&self, token: &str, request: CacheRequest) -> Result<CacheReply> {
        let tx = self.db.unchecked_transaction()?;
        authorize(&tx, token)?;
        request.pin.check(self)?;
        validate_id(&request.project_id)?;
        let high_water: i64 =
            tx.query_row("SELECT coalesce(max(seq),0) FROM events", [], |r| r.get(0))?;
        ensure!(
            0 <= request.after && request.after <= request.through && request.through <= high_water,
            "Invalid project prefix"
        );
        // Avoid one TLS round trip per small event. Keep unusually large
        // results intact in a single-item reply rather than clipping evidence.
        let mut items = Vec::new();
        {
            let mut query = tx.prepare(
                "SELECT e.seq,e.event_id,e.project_id,e.header,e.evidence_hash,b.body
                 FROM events e LEFT JOIN evidence b ON e.project_id=b.project_id AND e.evidence_hash=b.hash
                 WHERE e.project_id=?1 AND e.seq>?2 AND e.seq<=?3 ORDER BY e.seq LIMIT ?4"
            )?;
            let mut rows = query.query(params![
                request.project_id,
                request.after,
                request.through,
                CACHE_BATCH as i64
            ])?;
            let mut size = 0;
            while let Some(row) = rows.next()? {
                size += row.get_ref(3)?.as_str()?.len() + row.get_ref(5)?.as_str()?.len();
                if !items.is_empty() && size > MAX_REPLY as usize {
                    break;
                }
                let event = decode(row)?;
                ensure!(
                    event.header.workspace_id == self.workspace_id(),
                    "Invalid workspace evidence"
                );
                items.push(CacheItem {
                    sequence: row.get(0)?,
                    event,
                });
            }
        }
        tx.commit()?;
        // A maximal event may take time to load and validate.
        authorize(&self.db, token)?;
        Ok(CacheReply {
            pin: request.pin,
            items,
        })
    }

    /// Save a single project's retained events for offline reading. A
    /// partially interrupted cache can be retried without changing any
    /// occurrence, re-publishing it, or skipping later full-sync receipts.
    pub fn cache_remote_project(&mut self, project: &str) -> Result<CacheReport> {
        let server = self.connected_server()?;
        self.cache_remote_project_pinned(project, &server, None)
    }

    /// Cache only from the selected receiver. Operator-pinned launchers can
    /// also require its original HTTPS origin across repeated tool calls.
    pub fn cache_remote_project_pinned(
        &mut self,
        project: &str,
        server: &str,
        origin: Option<&str>,
    ) -> Result<CacheReport> {
        validate_id(project)?;
        let (pin, host, mut peer) = self.browse_peer()?;
        ensure!(
            pin.server_id == server && origin.is_none_or(|expected| expected == host),
            "The selected workspace changed. Review the current connection."
        );
        self.check_browse_peer(&pin, &host, &peer)?;
        let handshake = self.hello(&mut peer, false)?;
        let device = self.device_id().to_owned();
        let through_sequence = handshake.high_water;
        let mut report = CacheReport {
            project_id: project.to_owned(),
            verified: 0,
            recovered: 0,
            through_sequence,
        };
        let redactor = Redactor::load(&self.redact_env)?;
        let mut after = 0;
        loop {
            self.check_browse_peer(&pin, &host, &peer)?;
            let reply: CacheReply = peer.call(
                "/v1/browse/cache",
                &CacheRequest {
                    pin: pin.clone(),
                    project_id: project.to_owned(),
                    after,
                    through: through_sequence,
                },
            )?;
            reply.pin.matches(&pin)?;
            if reply.items.is_empty() {
                break;
            }
            ensure!(
                reply.items.len() <= CACHE_BATCH,
                "Invalid project cache batch"
            );
            // The wire batch is not an all-or-nothing transaction. Preserve
            // an already verified prefix when a later row fails local policy.
            for CacheItem {
                sequence,
                mut event,
            } in reply.items
            {
                ensure!(
                    sequence > after
                        && sequence <= through_sequence
                        && event.header.project_id == project
                        && event.header.workspace_id == pin.workspace_id,
                    "Project cache reply was out of scope"
                );
                redactor
                    .check_event(&event)
                    .context("Local redaction policy blocked this evidence")?;
                let tx = self
                    .db
                    .transaction_with_behavior(TransactionBehavior::Immediate)?;
                check_browse_peer(&tx, &pin, &host, &peer.token, &device)?;
                let receipt = insert(&tx, &mut event, false)?;
                confirm(&tx, &receipt.event_id, sequence)?;
                tx.commit()?;
                after = sequence;
                report.verified += 1;
                report.recovered += u64::from(receipt.inserted);
            }
        }
        // Keep the published display name with an explicitly cached project,
        // not every remote title or path merely encountered during browsing.
        // A missing/unavailable publication must not block event recovery.
        self.check_browse_peer(&pin, &host, &peer)?;
        if report.verified > 0
            && let Ok(reply) = self.browse_page(
                &recall::Request::Projects {
                    project: Some(project.into()),
                    offset: 0,
                },
                &pin,
                &host,
                &peer,
            )
            && let recall::Response::Projects { projects, .. } = reply.result
            && let Some(display) = projects.first()
            && display.id == project
            && display.title != project
            && display.title.len() <= 256
            && redactor.check(&display.title).is_ok()
        {
            let tx = self
                .db
                .transaction_with_behavior(TransactionBehavior::Immediate)?;
            check_browse_peer(&tx, &pin, &host, &peer.token, &device)?;
            tx.execute_batch(
                "CREATE TABLE IF NOT EXISTS cached_project_labels (
                project TEXT PRIMARY KEY NOT NULL, title TEXT NOT NULL)",
            )?;
            tx.execute(
                "INSERT OR REPLACE INTO cached_project_labels(project,title) VALUES (?1,?2)",
                params![project, display.title],
            )?;
            tx.commit()?;
        }
        self.check_browse_peer(&pin, &host, &peer)?;
        let _ = self.refresh_pinned_protection(&peer, &pin.server_id);
        self.check_browse_peer(&pin, &host, &peer)?;
        Ok(report)
    }
}

fn check_browse_peer(
    db: &Connection,
    pin: &Pin,
    host: &str,
    token: &str,
    device: &str,
) -> Result<()> {
    ensure!(
        db.query_row(
            "SELECT EXISTS(SELECT 1 FROM remote JOIN https_client ON origin=host
             WHERE active=1 AND server_id=?1 AND host=?2 AND token=?3
             AND EXISTS (SELECT 1 FROM device WHERE singleton=1 AND device_id=?4 AND workspace_id=?5))",
            params![pin.server_id, host, token, device, pin.workspace_id],
            |r| r.get::<_, bool>(0),
        )?,
        "Connection changed while browsing"
    );
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::{DirBuilderExt, symlink};

    #[test]
    fn an_unreadable_store_is_not_a_missing_reference() {
        let request = recall::Request::Read {
            project: Some("example".into()),
            key: format!("event:{}", "a".repeat(64)),
            offset: 0,
        };
        assert_eq!(
            BrowseIssue::for_error(&request, recall::citations::UnavailableHere.into()),
            BrowseIssue::Citation
        );
        assert_eq!(
            BrowseIssue::for_error(&request, rusqlite::Error::InvalidQuery.into()),
            BrowseIssue::Unavailable
        );
        assert_eq!(
            BrowseIssue::for_error(&request, BrowseIssue::Stale.into()),
            BrowseIssue::Stale
        );
    }

    #[test]
    fn browse_statuses_do_not_decode_an_access_denial_as_a_retry() {
        for issue in [
            BrowseIssue::Busy,
            BrowseIssue::Stale,
            BrowseIssue::Citation,
            BrowseIssue::Semantic,
            BrowseIssue::Unavailable,
        ] {
            let code = issue.status()[..3].parse().unwrap();
            assert_eq!(BrowseIssue::from_status(code), Some(issue));
        }
        assert_eq!(BrowseIssue::from_status(403), None);
    }

    #[test]
    fn rebuild_cache_prunes_only_its_own_stale_generations_and_never_follows_a_symlink()
    -> Result<()> {
        let lab = tempfile::tempdir()?;
        let store = Journal::init(&lab.path().join("private-server"), "lab", vec![])?;
        let base = store.directory().join(CACHE_DIRECTORY);
        let mut builder = fs::DirBuilder::new();
        builder.mode(0o700).recursive(true);
        let interrupted = base.join("projection-abc123");
        let other_entry = base.join("retained");
        builder.create(&interrupted)?;
        builder.create(&other_entry)?;
        fs::write(interrupted.join("scratch"), b"incomplete")?;
        let state = CacheState::open(&store)?;
        assert!(!interrupted.exists());
        assert!(other_entry.is_dir());
        assert!(
            CacheState::open(&store).is_err(),
            "another listener owns the lock"
        );
        drop(state);

        let outside = lab.path().join("outside");
        builder.create(&outside)?;
        fs::write(outside.join("keep"), b"not ours")?;
        symlink(&outside, &interrupted)?;
        assert!(CacheState::open(&store).is_err());
        assert_eq!(fs::read(outside.join("keep"))?, b"not ours");
        Ok(())
    }
}
