//! Verified, append-only restore points for a dedicated server. Logical rows
//! and checksummed objects, never a live database or device configuration.
use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::{
    Event, Journal, archive, arrivals, capture, ensure_workspace, has_setup, has_table,
    insert_event, validate_id,
};
use crate::library::digest;

mod accounts;
mod files;
mod received;
mod scheduler;
mod shared;

pub use scheduler::Scheduler;

use files::{Dir, assert_destination, directory, independent, stage_name};

const LEGACY_FORMAT: u32 = 1;
const ARRIVAL_FORMAT: u32 = 2;
const FORMAT: u32 = 3;
const ACCOUNT_FORMAT: u32 = 4;
const ROOT_MARKER: &str = ".trusticanum-backup-id";
const LOCK: &str = "server-backup.lock";
const MANIFEST: &str = "manifest.json";
const EVENTS: &str = "events.jsonl";
const OBJECTS: &str = "libraries";
const MAX_MANIFEST: u64 = 2 * 1024 * 1024;
const MAX_ARCHIVE: u64 = 1024 * 1024 * 1024 * 1024;
pub(crate) const MAX_LIBRARY: u64 = 512 * 1024 * 1024;
pub(crate) const MAX_LIBRARIES: usize = 4096;

/// The verifier did not finish. Do not mark the last good point corrupt
/// merely because the local, disposable verification database could not run.
#[derive(Debug)]
pub(super) struct VerificationUnavailable;
impl std::fmt::Display for VerificationUnavailable {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.write_str(
            "Verification needs writable private scratch space. Check TMPDIR and free disk space.",
        )
    }
}

struct BackupLock(std::fs::File);

impl BackupLock {
    fn claim(state: &Dir) -> Result<Self> {
        let file = state.lock_file(LOCK)?;
        file.try_lock()
            .context("Another server backup is running")?;
        Ok(Self(file))
    }
}

impl Drop for BackupLock {
    fn drop(&mut self) {
        // Closing just our descriptor can leave the lock held by a child
        // spawned on a different thread until that child reaches exec.
        let _ = self.0.unlock();
    }
}

pub(crate) const LIBRARY_SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS library_snapshots(
        seq INTEGER PRIMARY KEY,
        sha256 TEXT UNIQUE NOT NULL,
        bytes INTEGER NOT NULL,
        created_at_ms INTEGER NOT NULL,
        device_id TEXT NOT NULL
    );
";

const SETTINGS: &str = "
    CREATE TABLE IF NOT EXISTS backup_destinations(
        path TEXT PRIMARY KEY NOT NULL,
        store_id TEXT NOT NULL
    );
    CREATE TABLE IF NOT EXISTS backup_status(
        singleton INTEGER PRIMARY KEY CHECK(singleton=1),
        path TEXT NOT NULL REFERENCES backup_destinations(path),
        point TEXT NOT NULL
    );
    CREATE TABLE IF NOT EXISTS team_backup_status (
        singleton INTEGER PRIMARY KEY CHECK(singleton=1),
        point_id TEXT NOT NULL,
        through_sequence INTEGER NOT NULL CHECK(through_sequence>=0)
    );
    CREATE TABLE IF NOT EXISTS account_backup_status (
        singleton INTEGER PRIMARY KEY CHECK(singleton=1),
        point_id TEXT NOT NULL,
        through_sequence INTEGER NOT NULL CHECK(through_sequence>=0)
    );
    CREATE TABLE IF NOT EXISTS backup_problem(
        singleton INTEGER PRIMARY KEY CHECK(singleton=1),
        attempted_at_ms INTEGER NOT NULL
    );
    CREATE TABLE IF NOT EXISTS backup_unavailable(
        singleton INTEGER PRIMARY KEY CHECK(singleton=1),
        point_id TEXT NOT NULL
    );
";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Point {
    pub workspace_id: String,
    pub server_id: String,
    pub created_at_ms: i64,
    pub through_sequence: i64,
    pub library_sequence: i64,
    pub events: u64,
    pub snapshots: u64,
    /// Full hexadecimal SHA-256 of manifest.json. Also the directory name.
    pub id: String,
}

/// Operator-local coverage of a point after its payloads have been verified.
/// This is deliberately separate from the Point sent to paired devices.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct VerifiedPoint {
    pub point: Point,
    pub format_version: u32,
    pub known_arrivals: u64,
    pub unknown_arrivals: u64,
    pub includes_team_history: bool,
    /// None means this older backup format did not include shared history.
    pub team_versions: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub personal_versions: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account_audit_events: Option<u64>,
}

/// A diagnostic is separate from the last successful, independently verified
/// point. No operator paths, connection secrets or raw error text are stored.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackupProblem {
    pub attempted_at_ms: i64,
    pub message: String,
}

/// Operator-local coverage. Legacy paired clients never receive counts or
/// activity indicators for projects shared on the independent team plane.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct TeamCoverage {
    pub team_versions: i64,
    pub protected_team_versions: i64,
    pub personal_versions: i64,
    pub protected_personal_versions: i64,
}

/// Server-side aggregate counts only. No account IDs, paths, or contents are
/// exposed. Missing coverage cannot be confused with a verified zero.
#[derive(Serialize)]
pub(super) struct BackupCoverage {
    owner_events: CoveredPrefix,
    library_snapshots: CoveredPrefix,
    notebook_versions: CoveredPrefix,
    audit_entries: CoveredPrefix,
}

#[derive(Serialize)]
struct CoveredPrefix {
    total: u64,
    covered: Option<u64>,
}

impl CoveredPrefix {
    fn new(total: i64, covered: Option<u64>) -> Result<Self> {
        let total = u64::try_from(total)?;
        ensure!(
            covered.is_none_or(|value| value <= total),
            "Restore point coverage exceeds the server's timeline"
        );
        Ok(Self { total, covered })
    }
}

const BACKUP_PROBLEM: &str = "Backup attempt failed. Previous verified point unchanged. Check the destination and retained server files; run server backup for details.";

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Object {
    sha256: String,
    bytes: u64,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Snapshot {
    seq: i64,
    sha256: String,
    bytes: i64,
    created_at_ms: i64,
    device_id: String,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct State {
    workspace_id: String,
    server_id: String,
    created_at_ms: i64,
    paused: bool,
    redact_env: Vec<String>,
    through_sequence: i64,
    snapshots: Vec<Snapshot>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    team_through_sequence: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    account_audit_through: Option<i64>,
    // Captured within the snapshot transaction, never embedded in the manifest.
    #[serde(skip)]
    directory: Option<super::accounts::recovery::Snapshot>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    format: u32,
    // Two points may cover the same state and millisecond after damage to the
    // old one. Keep the real snapshot time and give each publication its own ID.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    publication_nonce: Option<String>,
    state: State,
    archive: Object,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    arrivals: Option<Object>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    team: Option<Object>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    accounts: Option<Object>,
}

fn lower_hex(value: &str, width: usize) -> bool {
    value.len() == width
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

impl Manifest {
    fn validate(&self) -> Result<()> {
        ensure!(
            matches!(
                (
                    self.format,
                    &self.arrivals,
                    self.state.team_through_sequence,
                    &self.team,
                    self.state.account_audit_through,
                    &self.accounts
                ),
                (LEGACY_FORMAT, None, None, None, None, None)
                    | (ARRIVAL_FORMAT, Some(_), None, None, None, None)
                    | (FORMAT, Some(_), Some(_), Some(_), None, None)
                    | (ACCOUNT_FORMAT, Some(_), Some(_), Some(_), Some(_), Some(_))
            ),
            "Unsupported or incomplete server backup format"
        );
        ensure!(
            self.publication_nonce
                .as_deref()
                .is_none_or(|id| lower_hex(id, 32)),
            "Invalid backup publication identity"
        );
        let s = &self.state;
        validate_id(&s.workspace_id)?;
        capture::validate_names(&s.redact_env)?;
        ensure!(
            lower_hex(&s.server_id, 32)
                && s.created_at_ms >= 0
                && (0..i64::MAX).contains(&s.through_sequence)
                && s.redact_env.windows(2).all(|p| p[0] < p[1]),
            "Invalid server backup identity or timeline"
        );
        ensure!(
            lower_hex(&self.archive.sha256, 64) && (1..=MAX_ARCHIVE).contains(&self.archive.bytes),
            "Invalid event archive checksum or size"
        );
        if let Some(arrivals) = &self.arrivals {
            received::validate(arrivals, s.through_sequence)?;
        }
        if let (Some(through), Some(team)) = (s.team_through_sequence, &self.team) {
            shared::validate(team, through)?;
        }
        if let (Some(through), Some(object)) = (s.account_audit_through, &self.accounts) {
            accounts::validate(object, through)?;
        }
        validate_snapshots(&s.snapshots)
    }

    fn point(&self, id: String) -> Point {
        let s = &self.state;
        Point {
            workspace_id: s.workspace_id.clone(),
            server_id: s.server_id.clone(),
            created_at_ms: s.created_at_ms,
            through_sequence: s.through_sequence,
            library_sequence: s.snapshots.last().map_or(0, |item| item.seq),
            events: s.through_sequence as u64,
            snapshots: s.snapshots.len() as u64,
            id,
        }
    }
}

fn validate_snapshots(items: &[Snapshot]) -> Result<()> {
    ensure!(items.len() <= MAX_LIBRARIES, "Too many library snapshots");
    let mut hashes = BTreeSet::new();
    for (index, item) in items.iter().enumerate() {
        ensure!(
            item.seq == index as i64 + 1
                && lower_hex(&item.sha256, 64)
                && hashes.insert(item.sha256.as_str())
                && (1..=MAX_LIBRARY as i64).contains(&item.bytes)
                && item.created_at_ms >= 0
                && lower_hex(&item.device_id, 32),
            "Invalid library snapshot identity, checksum or sequence"
        );
    }
    Ok(())
}

impl State {
    fn same_history(&self, prior: &Self) -> bool {
        self.workspace_id == prior.workspace_id
            && self.server_id == prior.server_id
            && self.paused == prior.paused
            && self.redact_env == prior.redact_env
            && self.through_sequence == prior.through_sequence
            && self.snapshots == prior.snapshots
            && self.team_through_sequence == prior.team_through_sequence
            && self.account_audit_through == prior.account_audit_through
    }
}

fn require_server(db: &Connection, workspace: &str) -> Result<()> {
    ensure_workspace(db, workspace)?;
    ensure!(
        !has_table(db, "team_client")?
            && (!has_table(db, "claude_settings")?
                || !db.query_row("SELECT enabled FROM claude_settings", [], |r| r
                    .get::<_, bool>(0))?)
            && db.query_row(
                "SELECT NOT (pending_workspace OR codex_enabled
                     OR EXISTS(SELECT 1 FROM remote)
                     OR EXISTS(SELECT 1 FROM routes))
             FROM activity_settings, device",
                [],
                |r| r.get::<_, bool>(0)
            )?,
        "Use an explicitly initialized, dedicated server journal with no client connection or capture permissions"
    );
    Ok(())
}

impl Journal {
    pub fn require_server(&self) -> Result<()> {
        ensure!(
            !self.legacy && has_setup(&self.db)?,
            "Initialize or upgrade the dedicated server state first"
        );
        require_server(&self.db, &self.workspace_id)
    }

    /// The last verified point made by this running server. This attests to
    /// what was checked at creation, not the current health of an offline disk.
    pub fn last_verified_backup(&self) -> Result<Option<Point>> {
        Ok(self.saved_backup()?.map(|(_, point)| point))
    }

    /// Do not advertise coverage from a recovery point which subsequently
    /// failed re-verification. Keep the prior receipt for operator diagnosis.
    pub fn backup_point(&self) -> Result<Option<Point>> {
        let last = self.last_verified_backup()?;
        if let Some(point) = &last
            && has_table(&self.db, "backup_unavailable")?
            && self.db.query_row(
                "SELECT EXISTS(SELECT 1 FROM backup_unavailable WHERE point_id=?1)",
                [&point.id],
                |r| r.get::<_, bool>(0),
            )?
        {
            return Ok(None);
        }
        Ok(last)
    }

    /// Reads only indexed prefixes and the retained point, inside the caller's
    /// read transaction. No backup I/O or scanning the journal history.
    pub(super) fn account_backup_coverage(&self, point: Option<&Point>) -> Result<BackupCoverage> {
        let db = &self.db;
        let (events, audit): (i64, i64) = db.query_row(
            "SELECT (SELECT coalesce(max(seq),0) FROM events),
                    (SELECT coalesce(max(seq),0) FROM account_audit)",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let snapshots = if has_table(db, "library_snapshots")? {
            db.query_row(
                "SELECT coalesce(max(seq),0) FROM library_snapshots",
                [],
                |r| r.get(0),
            )?
        } else {
            0
        };
        Ok(BackupCoverage {
            owner_events: CoveredPrefix::new(events, point.map(|p| p.events))?,
            library_snapshots: CoveredPrefix::new(snapshots, point.map(|p| p.snapshots))?,
            notebook_versions: CoveredPrefix::new(
                shared::latest(db)?,
                covered_sequence(db, "team_backup_status", point)?,
            )?,
            audit_entries: CoveredPrefix::new(
                audit,
                covered_sequence(db, "account_backup_status", point)?,
            )?,
        })
    }

    pub fn team_backup_coverage(&self) -> Result<TeamCoverage> {
        self.require_server()?;
        let tx = self.db.unchecked_transaction()?;
        let team_versions = shared::latest(&tx)?;
        let mut protected_team_versions = 0;
        if has_table(&tx, "team_backup_status")?
            && let Some(point) = self.backup_point()?
        {
            protected_team_versions = tx.query_row(
                "SELECT coalesce((SELECT through_sequence FROM team_backup_status
                 WHERE singleton=1 AND point_id=?1),0)",
                [&point.id],
                |row| row.get(0),
            )?;
        }
        ensure!(
            (0..=team_versions).contains(&protected_team_versions),
            "Shared history coverage exceeds the server's timeline"
        );
        // A project-like key is also used by legacy operators. Only the
        // directory determines which entries really belong to personal notebooks.
        let (personal_versions, protected_personal_versions): (i64, i64) =
            if has_table(&tx, "account_users")? {
                tx.query_row(
                    "SELECT count(*), coalesce(sum(e.seq<=?1),0)
                     FROM account_users u JOIN team_entries e ON e.project_id=u.personal_id",
                    [protected_team_versions],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )?
            } else {
                (0, 0)
            };
        tx.commit()?;
        Ok(TeamCoverage {
            team_versions: team_versions - personal_versions,
            protected_team_versions: protected_team_versions - protected_personal_versions,
            personal_versions,
            protected_personal_versions,
        })
    }

    pub fn backup_problem(&self) -> Result<Option<BackupProblem>> {
        if !has_table(&self.db, "backup_problem")? {
            return Ok(None);
        }
        self.require_server()?;
        let invalid = has_table(&self.db, "backup_unavailable")?
            && self
                .db
                .query_row("SELECT EXISTS(SELECT 1 FROM backup_unavailable)", [], |r| {
                    r.get::<_, bool>(0)
                })?;
        Ok(self
            .db
            .query_row(
                "SELECT attempted_at_ms FROM backup_problem WHERE singleton=1",
                [],
                |r| {
                    Ok(BackupProblem {
                        attempted_at_ms: r.get(0)?,
                        message: if invalid {
                            "The previous restore point can no longer be verified. No coverage is claimed. Check storage and create a fresh backup."
                        } else { BACKUP_PROBLEM }.to_owned(),
                    })
                },
            )
            .optional()?)
    }

    fn note_backup_failure(&mut self, attempted_at_ms: i64) -> Result<()> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        require_server(&tx, &self.workspace_id)?;
        tx.execute(
            "INSERT INTO backup_problem(singleton,attempted_at_ms) VALUES(1,?1)
             ON CONFLICT(singleton) DO UPDATE SET attempted_at_ms=excluded.attempted_at_ms",
            [attempted_at_ms],
        )?;
        tx.commit()?;
        Ok(())
    }

    fn saved_backup(&self) -> Result<Option<(String, Point)>> {
        if !has_table(&self.db, "backup_status")? {
            return Ok(None);
        }
        self.require_server()?;
        let stored: Option<(String, String)> = self
            .db
            .query_row(
                "SELECT path,point FROM backup_status WHERE singleton=1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        stored
            .map(|(root, raw)| {
                let point: Point = serde_json::from_str(&raw).context("Corrupt backup status")?;
                ensure!(
                    point.server_id == self.device_id
                        && point.workspace_id == self.workspace_id
                        && lower_hex(&point.id, 64),
                    "Backup status belongs to a different server"
                );
                Ok((root, point))
            })
            .transpose()
    }

    /// A remote caller can name a receipt, never select a directory. Only
    /// return the receipt if its server-side location matches the operator's
    /// preconfigured destination. Checking this metadata requires no mount I/O.
    pub(super) fn configured_receipt(&self, root: &Path) -> Result<Option<Point>> {
        let path: PathBuf = std::path::absolute(root)?.components().collect();
        Ok(self
            .saved_backup()?
            .and_then(|(prior, point)| (Path::new(&prior) == path).then_some(point)))
    }

    pub(super) fn recheck_backup(&mut self, root: &Path, expected: &str) -> Result<()> {
        self.require_server()?;
        let _lock = BackupLock::claim(&directory(&self.dir)?.1)?;
        let point = self
            .configured_receipt(root)?
            .filter(|p| p.id == expected)
            .context("Receipt has changed")?;
        let (path, destination) = directory(root)?;
        destination.require_private()?;
        let marker: String = self.db.query_row(
            "SELECT store_id FROM backup_destinations WHERE path=?1",
            [path.to_str().context("Backup root must be UTF-8")?],
            |r| r.get(0),
        )?;
        assert_destination(&path, &destination, &marker)?;
        let checked = destination.child(&point.id).and_then(|source| {
            let (manifest, actual) = read_manifest(&source, Some(&point.id))?;
            ensure!(actual == point, "Backup receipt changed");
            check_payloads(&source, &manifest)?;
            Ok(())
        });
        assert_destination(&path, &destination, &marker)?;
        if let Err(error) = &checked {
            if !error.is::<VerificationUnavailable>() {
                self.invalidate_backup(&point.id)?;
            }
            self.note_backup_failure(capture::now_ms()?)?;
        }
        checked
    }

    fn backup_state(&self) -> Result<State> {
        // Only the metadata snapshot holds a read lock. The selected event
        // prefix and library objects are immutable; slow copies hold no DB lock.
        let tx = self.db.unchecked_transaction()?;
        require_server(&tx, &self.workspace_id)?;
        let (paused, server_id): (bool, String) =
            tx.query_row("SELECT paused,device_id FROM device", [], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })?;
        ensure!(server_id == self.device_id, "Server identity changed");
        let through_sequence: i64 =
            tx.query_row("SELECT coalesce(max(seq),0) FROM events", [], |r| r.get(0))?;
        let snapshots = if has_table(&tx, "library_snapshots")? {
            let mut query = tx.prepare(
                "SELECT seq,sha256,bytes,created_at_ms,device_id
                 FROM library_snapshots ORDER BY seq LIMIT ?1",
            )?;
            query
                .query_map([MAX_LIBRARIES as i64 + 1], |r| {
                    Ok(Snapshot {
                        seq: r.get(0)?,
                        sha256: r.get(1)?,
                        bytes: r.get(2)?,
                        created_at_ms: r.get(3)?,
                        device_id: r.get(4)?,
                    })
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?
        } else {
            Vec::new()
        };
        let team_through_sequence = Some(shared::latest(&tx)?);
        let (directory, account_audit_through) = super::accounts::recovery::snapshot(&tx)?.unzip();
        tx.commit()?;
        validate_snapshots(&snapshots)?;
        Ok(State {
            workspace_id: self.workspace_id.clone(),
            server_id,
            created_at_ms: capture::now_ms()?,
            paused,
            redact_env: self.redact_env.clone(),
            through_sequence,
            snapshots,
            team_through_sequence,
            directory,
            account_audit_through,
        })
    }

    /// Write and verify an immutable point under a pre-existing, private,
    /// independent directory. Earlier points and success status are untouched
    /// if staging or verification fails.
    pub fn backup(&mut self, root: &Path) -> Result<Point> {
        self.require_server()?;
        let state_dir = directory(&self.dir)?.1;
        let _lock = BackupLock::claim(&state_dir)?;
        self.db.execute_batch(SETTINGS)?;
        let started = capture::now_ms()?;
        let outcome = self.backup_locked(root, &state_dir);
        if outcome.is_err() {
            // Best effort only if the active server database itself has
            // become unwritable. Never hide the original storage error.
            let _ = self.note_backup_failure(started);
        }
        outcome
    }

    fn backup_locked(&mut self, root: &Path, state_dir: &Dir) -> Result<Point> {
        let (root_path, destination) = directory(root)?;
        destination.require_private()?;
        independent(&root_path, &destination, &self.dir, state_dir)?;
        let root_key = root_path.to_str().context("Backup root must be UTF-8")?;
        let store_id = self.bind_backup_root(root_key, &destination)?;
        let state = self.backup_state()?;
        let team_through = state
            .team_through_sequence
            .context("Missing shared history bound")?;
        let audit_through = state.account_audit_through;
        let mut fallback = None;

        // A healthy point with matching coverage is still a no-op. The
        // destination's identity was checked above; corruption or removal of
        // an individual point is not grounds for blocking future backups.
        if let Some((old_root, previous)) = self.saved_backup()?
            && old_root == root_key
        {
            let prior = destination.child(&previous.id).and_then(|old| {
                let (prior, point) = read_manifest(&old, Some(&previous.id))?;
                ensure!(point == previous, "Backup receipt changed");
                if matches!(prior.format, FORMAT | ACCOUNT_FORMAT)
                    && state.same_history(&prior.state)
                {
                    check_payloads(&old, &prior)?;
                    return Ok(true);
                }
                // Don't read every old object on a healthy new backup. Only
                // rely on this older prefix if we can still verify it below.
                fallback = Some(point);
                Ok(false)
            });
            assert_destination(&root_path, &destination, &store_id)?;
            match prior {
                Ok(true) => {
                    let tx = self
                        .db
                        .transaction_with_behavior(TransactionBehavior::Immediate)?;
                    require_server(&tx, &self.workspace_id)?;
                    record_history_coverage(&tx, &previous.id, team_through, audit_through)?;
                    tx.execute_batch(
                        "DELETE FROM backup_problem; DELETE FROM backup_unavailable;",
                    )?;
                    tx.commit()?;
                    return Ok(previous);
                }
                Ok(false) => (),
                Err(error) if error.is::<VerificationUnavailable>() => return Err(error),
                Err(_) => {
                    // This is the expected volume, not merely an unmounted
                    // path. Invalidate the suspect receipt even if retry fails.
                    self.invalidate_backup(&previous.id)?;
                }
            }
        }

        assert_destination(&root_path, &destination, &store_id)?;
        let publication =
            self.stage_point(state_dir, &destination, state)
                .and_then(|(staging, point)| {
                    assert_destination(&root_path, &destination, &store_id)?;
                    destination.publish(stage_name(&staging)?, &point.id)?;
                    assert_destination(&root_path, &destination, &store_id)?;
                    Ok(point)
                });
        if publication.is_err()
            && let Some(previous) = fallback
        {
            let invalid = match verify(&root_path.join(&previous.id)) {
                Ok(point) => point != previous,
                Err(error) => !error.is::<VerificationUnavailable>(),
            };
            if invalid {
                assert_destination(&root_path, &destination, &store_id)?;
                self.invalidate_backup(&previous.id)?;
            }
        }
        let point = publication?;

        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        require_server(&tx, &self.workspace_id)?;
        tx.execute(
            "INSERT INTO backup_status (singleton,path,point) VALUES (1,?1,?2)
             ON CONFLICT(singleton) DO UPDATE SET path=excluded.path, point=excluded.point",
            params![root_key, serde_json::to_string(&point)?],
        )?;
        record_history_coverage(&tx, &point.id, team_through, audit_through)?;
        tx.execute("DELETE FROM backup_problem", [])?;
        tx.execute("DELETE FROM backup_unavailable", [])?;
        tx.commit()?;
        Ok(point)
    }

    fn invalidate_backup(&self, id: &str) -> Result<()> {
        self.db.execute(
            "INSERT OR REPLACE INTO backup_unavailable(singleton,point_id) VALUES(1,?1)",
            [id],
        )?;
        Ok(())
    }

    fn stage_point(
        &self,
        state_dir: &Dir,
        destination: &Dir,
        state: State,
    ) -> Result<(tempfile::TempDir, Point)> {
        let staging = destination.staging()?;
        let staged_name = stage_name(&staging)?;
        let staged = destination.child(staged_name)?;
        let mut writer = Measured::new(BufWriter::new(staged.create(EVENTS)?), MAX_ARCHIVE);
        let count = self.export_through(None, state.through_sequence, &mut writer)?;
        ensure!(
            i64::try_from(count)? == state.through_sequence,
            "Server event sequence is incomplete; do not make a misleading backup"
        );
        writer.inner.get_ref().sync_all()?;
        let manifest = Manifest {
            format: if state.account_audit_through.is_some() {
                ACCOUNT_FORMAT
            } else {
                FORMAT
            },
            accounts: accounts::stage(self, &staged, &state)?,
            publication_nonce: Some(self.db.query_row(
                "SELECT lower(hex(randomblob(16)))",
                [],
                |r| r.get(0),
            )?),
            arrivals: Some(received::stage(self, &staged, state.through_sequence)?),
            team: Some(shared::stage(self, &staged, &state)?),
            state,
            archive: writer.object(),
        };
        copy_libraries(state_dir, &staged, &manifest.state.snapshots)?;
        let bytes = serde_json::to_vec(&manifest)?;
        ensure!(
            (bytes.len() as u64) <= MAX_MANIFEST,
            "Backup manifest too large"
        );
        let mut file = staged.create(MANIFEST)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        drop(file);
        staged.sync()?;
        let (checked, point) = read_manifest(&staged, None)?;
        check_payloads(&staged, &checked)?;
        Ok((staging, point))
    }

    fn bind_backup_root(&self, root_key: &str, root: &Dir) -> Result<String> {
        let pinned: Option<String> = self
            .db
            .query_row(
                "SELECT store_id FROM backup_destinations WHERE path=?1",
                [root_key],
                |r| r.get(0),
            )
            .optional()?;
        let marker = match root.marker()? {
            Some(id) => id,
            None => {
                ensure!(
                    pinned.is_none(),
                    "Backup destination marker is missing; check that the independent storage is mounted"
                );
                let id: String =
                    self.db
                        .query_row("SELECT lower(hex(randomblob(16)))", [], |r| r.get(0))?;
                let mut file = tempfile::NamedTempFile::new_in(root.fd_path())?;
                file.write_all(id.as_bytes())?;
                file.as_file().sync_all()?;
                if let Err(error) = file.persist_noclobber(root.fd_path().join(ROOT_MARKER))
                    && error.error.kind() != io::ErrorKind::AlreadyExists
                {
                    return Err(error.error).context("Could not mark the backup destination");
                }
                root.sync()?;
                root.marker()?
                    .context("Backup destination marker disappeared")?
            }
        };
        ensure!(
            pinned.as_ref().is_none_or(|id| id == &marker),
            "Backup destination identity changed; check the independent mount"
        );
        self.db.execute(
            "INSERT OR IGNORE INTO backup_destinations (path,store_id) VALUES (?1,?2)",
            params![root_key, marker],
        )?;
        Ok(marker)
    }
}

fn covered_sequence(db: &Connection, table: &str, point: Option<&Point>) -> Result<Option<u64>> {
    let Some(point) = point else { return Ok(None) };
    if !has_table(db, table)? {
        return Ok(None);
    }
    let through: Option<i64> = db
        .query_row(
            &format!("SELECT through_sequence FROM {table} WHERE singleton=1 AND point_id=?1"),
            [&point.id],
            |r| r.get(0),
        )
        .optional()?;
    Ok(through.map(u64::try_from).transpose()?)
}

fn record_history_coverage(
    db: &Connection,
    point_id: &str,
    through_sequence: i64,
    audit: Option<i64>,
) -> Result<()> {
    db.execute(
        "INSERT INTO team_backup_status(singleton,point_id,through_sequence) VALUES(1,?1,?2)
         ON CONFLICT(singleton) DO UPDATE SET point_id=excluded.point_id,through_sequence=excluded.through_sequence",
        params![point_id, through_sequence],
    )?;
    if let Some(through) = audit {
        db.execute(
            "INSERT INTO account_backup_status(singleton,point_id,through_sequence) VALUES(1,?1,?2)
             ON CONFLICT(singleton) DO UPDATE SET point_id=excluded.point_id,through_sequence=excluded.through_sequence",
            params![point_id, through],
        )?;
    }
    Ok(())
}

/// Verify a trusted backup path without reading keys, storage settings or
/// redaction environment values. This checks integrity, not authenticity.
pub fn verify(point_dir: &Path) -> Result<Point> {
    Ok(verify_details(point_dir, None)?.point)
}

/// Verify this point, optionally pinning the independently retained SHA-256
/// receipt. Coverage comes from the same manifest and payloads that were checked.
pub fn verify_details(point_dir: &Path, expected: Option<&str>) -> Result<VerifiedPoint> {
    let (_, source, manifest, point) = load_point(point_dir, expected)?;
    let (known_arrivals, personal) = check_payloads(&source, &manifest)?;
    let team_versions = manifest
        .state
        .team_through_sequence
        .map(|seq| seq as u64 - personal);
    Ok(VerifiedPoint {
        format_version: manifest.format,
        known_arrivals,
        unknown_arrivals: point.events - known_arrivals,
        includes_team_history: team_versions.is_some(),
        team_versions,
        personal_versions: manifest.accounts.as_ref().map(|_| personal),
        account_audit_events: manifest.state.account_audit_through.map(|seq| seq as u64),
        point,
    })
}

/// Restore a new private server directory; never replace the live receiver.
/// Access must be granted again. The old server identity and receipt sequence
/// are restored, but the new server starts with *no* verified backup status.
pub fn restore(point_dir: &Path, target: &Path) -> Result<Point> {
    restore_checked(point_dir, target, None)
}

/// Restore from the already-open source whose manifest matched the expected
/// receipt. Do not separately verify and reopen the backup directory.
pub fn restore_checked(point_dir: &Path, target: &Path, expected: Option<&str>) -> Result<Point> {
    let (source_path, source, manifest, point) = load_point(point_dir, expected)?;
    let target = std::path::absolute(target)?;
    let name = target
        .file_name()
        .context("Choose a new server directory")?;
    let (parent, destination) = directory(target.parent().context("Expected a parent directory")?)?;
    ensure!(
        !parent.starts_with(&source_path) && !source_path.starts_with(&target),
        "Restore to a new directory outside the backup point"
    );
    destination.require_missing(name)?;
    let staging = destination.staging()?;
    let staged_name = stage_name(&staging)?;
    let staged = destination.child(staged_name)?;
    let state = &manifest.state;
    // SQLite's NOFOLLOW policy also rejects /proc FD aliases; it must open
    // the real path. Confirm it still refers to our already-open private
    // stage before writing any recovered evidence.
    let real_stage = staging.path().canonicalize()?;
    ensure!(
        real_stage.parent() == Some(parent.as_path()) && staged.same(&directory(&real_stage)?.1)?,
        "Restore staging directory changed"
    );
    let mut journal = Journal::init(&real_stage, &state.workspace_id, state.redact_env.clone())?;
    ensure!(
        staged.same(&directory(journal.directory())?.1)?,
        "Restore staging directory changed during initialization"
    );
    {
        let tx = journal
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        // This is restoring verified stored evidence, not importing new
        // observations. No environment secrets are required to restore the
        // exact committed bytes. The serving path still enforces the policy.
        check_events(&source, &manifest, |mut event| {
            ensure!(
                insert_event(&tx, &mut event, false)?.inserted,
                "Backup contains a repeated event"
            );
            Ok(())
        })?;
        received::check(&source, &manifest, |seq, ms| arrivals::save(&tx, seq, ms))?;
        shared::verify(&source, &manifest, Some(&tx))?;
        tx.execute(
            "UPDATE device SET device_id=?1,paused=?2 WHERE singleton=1",
            params![state.server_id, state.paused],
        )?;
        tx.execute_batch(LIBRARY_SCHEMA)?;
        for item in &state.snapshots {
            tx.execute(
                "INSERT INTO library_snapshots(seq,sha256,bytes,created_at_ms,device_id)
                 VALUES (?1,?2,?3,?4,?5)",
                params![
                    item.seq,
                    item.sha256,
                    item.bytes,
                    item.created_at_ms,
                    item.device_id
                ],
            )?;
        }
        tx.commit()?;
    }
    drop(journal);
    copy_libraries(&source, &staged, &state.snapshots)?;
    staged.sync()?;
    ensure!(
        destination.same(&directory(&parent)?.1)?,
        "Restore target parent changed; no server was published at the requested path"
    );
    destination.publish(staged_name, name)?;
    Ok(point)
}

fn load_point(point_dir: &Path, expected: Option<&str>) -> Result<(PathBuf, Dir, Manifest, Point)> {
    ensure!(
        expected.is_none_or(|id| lower_hex(id, 64)),
        "Expected backup receipt must be 64 lowercase hexadecimal characters"
    );
    let (path, source) = directory(point_dir)?;
    let (manifest, point) = read_manifest(&source, Some(point_name(&path)?))?;
    ensure!(
        expected.is_none_or(|id| point.id == id),
        "Backup manifest does not match the expected backup receipt"
    );
    Ok((path, source, manifest, point))
}

fn point_name(path: &Path) -> Result<&str> {
    path.file_name()
        .and_then(OsStr::to_str)
        .filter(|name| lower_hex(name, 64))
        .context("Use the original SHA-256 point directory")
}

fn read_manifest(source: &Dir, expected_id: Option<&str>) -> Result<(Manifest, Point)> {
    source.require_private()?;
    let mut data = Vec::new();
    source
        .read(MANIFEST)?
        .take(MAX_MANIFEST + 1)
        .read_to_end(&mut data)?;
    ensure!(
        (data.len() as u64) <= MAX_MANIFEST,
        "Backup manifest too large"
    );
    let id = digest(&data);
    ensure!(
        expected_id.is_none_or(|expected| expected == id),
        "Backup manifest checksum differs from its point ID; keep the directory name"
    );
    let manifest: Manifest = serde_json::from_slice(&data).context("Invalid backup manifest")?;
    manifest.validate()?;
    let point = manifest.point(id);
    Ok((manifest, point))
}

fn check_events(
    source: &Dir,
    manifest: &Manifest,
    mut consume: impl FnMut(Event) -> Result<()>,
) -> Result<()> {
    let file = source.read(EVENTS)?;
    ensure!(
        file.metadata()?.len() == manifest.archive.bytes,
        "Backup event archive size mismatch"
    );
    let mut reader = BufReader::new(Measured::new(file, manifest.archive.bytes));
    let count = archive::scan(
        &mut reader,
        &manifest.state.workspace_id,
        true,
        |event, _| consume(event),
    )?;
    ensure!(
        count == manifest.state.through_sequence as u64
            && reader.into_inner().object() == manifest.archive,
        "Backup event count or checksum mismatch"
    );
    Ok(())
}

fn check_payloads(source: &Dir, manifest: &Manifest) -> Result<(u64, u64)> {
    check_events(source, manifest, |_| Ok(()))?;
    let mut known_arrivals = 0;
    received::check(source, manifest, |_, _| {
        known_arrivals += 1;
        Ok(())
    })?;
    let personal_versions = shared::verify(source, manifest, None)?;
    if !manifest.state.snapshots.is_empty() {
        let objects = source.child(OBJECTS)?;
        for item in &manifest.state.snapshots {
            check_library(&objects, item, &mut io::sink())?;
        }
    }
    Ok((known_arrivals, personal_versions))
}

fn check_library(source: &Dir, item: &Snapshot, target: &mut impl Write) -> Result<()> {
    let path = format!("{}.tc", item.sha256);
    let file = source.read(&path).context("Open retained library object")?;
    let bytes = u64::try_from(item.bytes)?;
    ensure!(
        file.metadata()?.len() == bytes,
        "Library object size mismatch"
    );
    let mut reader = Measured::new(file, bytes);
    io::copy(&mut reader, target)?;
    let got = reader.object();
    ensure!(
        got.bytes == bytes && got.sha256 == item.sha256,
        "Library object checksum mismatch"
    );
    Ok(())
}

fn copy_libraries(source: &Dir, stage: &Dir, items: &[Snapshot]) -> Result<()> {
    if items.is_empty() {
        return Ok(());
    }
    let source = source.child(OBJECTS)?;
    let target = stage.mkdir(OBJECTS)?;
    for item in items {
        let mut file = target.create(&format!("{}.tc", item.sha256))?;
        check_library(&source, item, &mut file)?;
        file.sync_all()?;
    }
    target.sync()?;
    Ok(())
}

struct Measured<T> {
    inner: T,
    hash: Sha256,
    bytes: u64,
    limit: u64,
}

impl<T> Measured<T> {
    fn new(inner: T, limit: u64) -> Self {
        Self {
            inner,
            hash: Sha256::new(),
            bytes: 0,
            limit,
        }
    }

    fn object(self) -> Object {
        Object {
            sha256: format!("{:x}", self.hash.finalize()),
            bytes: self.bytes,
        }
    }

    fn measure(&mut self, data: &[u8]) -> io::Result<usize> {
        self.bytes += data.len() as u64;
        if self.bytes > self.limit {
            return Err(io::Error::other("Backup file exceeds its limit"));
        }
        self.hash.update(data);
        Ok(data.len())
    }
}

impl<T: Read> Read for Measured<T> {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        let max = (output.len() as u64).min(self.limit.saturating_sub(self.bytes) + 1);
        let got = self.inner.read(&mut output[..max as usize])?;
        self.measure(&output[..got])
    }
}

impl<T: Write> Write for Measured<T> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if data.len() as u64 > self.limit.saturating_sub(self.bytes) {
            return Err(io::Error::other("Backup file exceeds its limit"));
        }
        let wrote = self.inner.write(data)?;
        self.measure(&data[..wrote])
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::journal::insert;
    use crate::journal::{Evidence, Origin};

    #[test]
    fn finished_backup_releases_lock_even_with_an_inherited_descriptor() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let (_, state) = directory(tmp.path())?;
        let active = BackupLock::claim(&state)?;
        // A subprocess can inherit the same open-file description until
        // exec closes it. A duplicate lets us test that interval deterministically.
        let inherited = active.0.try_clone()?;
        assert!(BackupLock::claim(&state).is_err());
        drop(active);
        let successor = BackupLock::claim(&state)?;
        drop(inherited);
        assert!(BackupLock::claim(&state).is_err());
        drop(successor);
        BackupLock::claim(&state)?;
        Ok(())
    }

    #[test]
    fn backup_prefix_releases_database_before_io_and_excludes_late_writes() -> Result<()> {
        // Inject a writer at the first archive I/O. It uses a *different*
        // SQLite connection, and could not commit if the backup still held
        // open the metadata transaction.
        struct WhileExporting<F> {
            bytes: Vec<u8>,
            append: Option<F>,
        }
        impl<F: FnOnce() -> Result<()>> Write for WhileExporting<F> {
            fn write(&mut self, data: &[u8]) -> io::Result<usize> {
                if let Some(append) = self.append.take() {
                    append().map_err(|error| io::Error::other(error.to_string()))?;
                }
                self.bytes.write(data)
            }

            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }

        let lab = tempfile::tempdir()?;
        let root = lab.path().join("dedicated");
        let primary = Journal::init(&root, "recovery", Vec::new())?;
        let mut writer = Journal::open(&root)?;
        writer.db.busy_timeout(std::time::Duration::from_secs(1))?;
        writer.prepare_server()?;
        use crate::journal::team::{Action, Channel, Content, MemberKind, Request, Role};
        let invite = writer.team_invite(
            "compiler",
            "fixture-editor",
            MemberKind::Person,
            Role::Editor,
            Channel::Device,
            "fixture-device",
            60,
        )?;
        let editor = writer.team_claim(&invite.code, Channel::Device, &invite.offer)?;
        let share = |store: &mut Journal, title: &str| -> Result<()> {
            let _ = store.team_request(
                &editor.token,
                Channel::Device,
                Request {
                    grant: editor.grant.clone(),
                    action: Action::Write {
                        operation_id: title.replace(' ', "-"),
                        base: None,
                        resolves: None,
                        content: Box::new(Content::Iteration {
                            title: title.into(),
                            summary: "Verify pinned prefix".into(),
                            references: vec![],
                            open_work: vec![],
                            verification: vec![],
                        }),
                        reviewed: None,
                    },
                },
            )?;
            Ok(())
        };
        share(&mut writer, "shared prefix")?;
        let work = lab.path().join("working-folder");
        std::fs::create_dir(&work)?;

        // Make otherwise valid occurrences via the capture implementation.
        // Transfer these only as immutable evidence into the dedicated server.
        let mut capturer = Journal::init(&lab.path().join("capturer"), "recovery", Vec::new())?;
        capturer.link(&work, Some("compiler"))?;
        let mut evidence_for = |line: &str| -> Result<Event> {
            let capture = capturer.prepare(
                &work,
                Origin::Run,
                "shell".into(),
                None,
                &["cargo".into(), "test".into()],
            )?;
            let saved = capturer.finish(
                capture,
                Evidence {
                    exit_code: Some(23),
                    stderr: line.into(),
                    ..Evidence::default()
                },
            )?;
            capturer.get(None, &saved.event_id)
        };
        let mut first = evidence_for("first failed test")?;
        let first_id = first.header.event_id.clone();
        let mut late = evidence_for("late failed test")?;
        let late_id = late.header.event_id.clone();
        {
            let tx = writer
                .db
                .transaction_with_behavior(TransactionBehavior::Immediate)?;
            insert(&tx, &mut first, false)?;
            tx.commit()?;
        }
        let prior = primary.backup_state()?;
        assert_eq!(prior.through_sequence, 1);
        assert_eq!(prior.team_through_sequence, Some(1));
        assert!(prior.snapshots.is_empty());

        let mut archive = WhileExporting {
            bytes: Vec::new(),
            append: Some(|| -> Result<()> {
                let tx = writer
                    .db
                    .transaction_with_behavior(TransactionBehavior::Immediate)?;
                insert(&tx, &mut late, false)?;
                tx.execute_batch(LIBRARY_SCHEMA)?;
                tx.execute(
                    "INSERT INTO library_snapshots VALUES(1,?1,19,100,?2)",
                    params!["a".repeat(64), capturer.device_id()],
                )?;
                tx.commit()?;
                share(&mut writer, "late shared write")?;
                Ok(())
            }),
        };
        assert_eq!(
            primary.export_through(None, prior.through_sequence, &mut archive)?,
            1
        );
        assert!(archive.append.is_none(), "test must run the racing writer");
        let mut restored = Vec::new();
        archive::scan(
            &mut std::io::Cursor::new(archive.bytes),
            "recovery",
            true,
            |event, _| {
                restored.push(event.header.event_id.to_owned());
                Ok(())
            },
        )?;
        assert_eq!(restored, [first_id]);
        assert_eq!(primary.get(None, &late_id)?, late);
        let after = primary.backup_state()?;
        assert_eq!(after.through_sequence, 2);
        assert_eq!(after.team_through_sequence, Some(2));
        assert_eq!(after.snapshots[0].seq, 1);
        let (_, root) = directory(lab.path())?;
        let dest = root.mkdir("older-point")?;
        let (_, state_dir) = directory(primary.directory())?;
        let (staged, _) = primary.stage_point(&state_dir, &dest, prior)?;
        let stage = dest.child(stage_name(&staged)?)?;
        let (manifest, _) = read_manifest(&stage, None)?;
        let mut receipts = Vec::new();
        received::check(&stage, &manifest, |seq, _| {
            receipts.push(seq);
            Ok(())
        })?;
        assert_eq!(receipts, [1]);
        assert_eq!(manifest.state.team_through_sequence, Some(1));
        let mut shared_bytes = String::new();
        stage
            .read(shared::FILE)?
            .read_to_string(&mut shared_bytes)?;
        assert_eq!(shared_bytes.lines().count(), 1);
        assert!(shared_bytes.contains("shared prefix"));
        assert!(!shared_bytes.contains("late shared write"));
        Ok(())
    }

    #[test]
    fn backup_round_trips_sparse_arrivals_and_restores_v1_arrivals_as_unknown() -> Result<()> {
        let lab = tempfile::tempdir()?;
        let (_, root) = directory(lab.path())?;
        root.mkdir("backup")?;
        let backup_root = lab.path().join("backup");
        let mut server = Journal::init(&lab.path().join("server"), "receive", vec![])?;
        let mut author = Journal::init(&lab.path().join("author"), "receive", vec![])?;
        let folder = lab.path().join("work");
        std::fs::create_dir(&folder)?;
        author.link(&folder, Some("project"))?;
        for (observed, received) in [(21, Some(5000)), (33, None), (43, Some(4200))] {
            let capture = author.prepare(
                &folder,
                Origin::Run,
                "fixture".into(),
                None,
                &["verify".into()],
            )?;
            let receipt = author.finish(
                capture,
                Evidence {
                    exit_code: Some(5),
                    ..Evidence::default()
                },
            )?;
            let mut original = author.get(None, &receipt.event_id)?;
            original.header.observed_at_ms = observed;
            let tx = server
                .db
                .transaction_with_behavior(TransactionBehavior::Immediate)?;
            assert!(insert_event(&tx, &mut original, false)?.inserted);
            if let Some(ms) = received {
                arrivals::save(&tx, tx.last_insert_rowid(), ms)?;
            }
            tx.commit()?;
        }
        let point = server.backup(&backup_root)?;
        assert_eq!(server.backup(&backup_root)?, point);
        let path = backup_root.join(&point.id);
        assert_eq!(verify(&path)?, point);
        assert_eq!(
            verify_details(&path, Some(&point.id))?,
            VerifiedPoint {
                point: point.clone(),
                format_version: FORMAT,
                known_arrivals: 2,
                unknown_arrivals: 1,
                includes_team_history: true,
                team_versions: Some(0),
                personal_versions: None,
                account_audit_events: None,
            }
        );

        let known_target = lab.path().join("v2-restored");
        assert_eq!(restore(&path, &known_target)?, point);
        let survey = |journal: &Journal| -> Result<Vec<(Event, Option<i64>)>> {
            let mut rows = Vec::new();
            journal.visit_review_events(Some("project"), 0, i64::MAX, |event, arrival| {
                rows.push((event, arrival));
                Ok(())
            })?;
            Ok(rows)
        };
        let actual = survey(&Journal::open_read_only(&known_target)?)?;
        let originals = survey(&server)?;
        assert_eq!(actual, originals);
        assert_eq!(
            actual
                .iter()
                .map(|(_, arrival)| *arrival)
                .collect::<Vec<_>>(),
            [Some(5000), None, Some(4200)],
            "insertion order is independent of wall-clock steps"
        );

        let (_, good) = directory(&path)?;
        let (mut manifest, _) = read_manifest(&good, Some(&point.id))?;
        let mut journal_bytes = Vec::new();
        good.read(EVENTS)?.read_to_end(&mut journal_bytes)?;
        let mut arrival_bytes = Vec::new();
        good.read(received::FILE)?.read_to_end(&mut arrival_bytes)?;
        let mut team_bytes = Vec::new();
        good.read(shared::FILE)?.read_to_end(&mut team_bytes)?;
        let write_point = |tag: &str, m: &Manifest, bytes: Option<&[u8]>| -> Result<_> {
            let body = serde_json::to_vec(m)?;
            let id = digest(&body);
            let dir = root.mkdir(tag)?.mkdir(&id)?;
            dir.create(MANIFEST)?.write_all(&body)?;
            dir.create(EVENTS)?.write_all(&journal_bytes)?;
            if let Some(bytes) = bytes {
                dir.create(received::FILE)?.write_all(bytes)?;
            }
            if m.team.is_some() {
                dir.create(shared::FILE)?.write_all(&team_bytes)?;
            }
            Ok(lab.path().join(tag).join(id))
        };

        let missing = write_point("missing", &manifest, None)?;
        assert!(verify(&missing).is_err());
        let refused = lab.path().join("refused");
        assert!(restore(&missing, &refused).is_err());
        assert!(!refused.exists());

        arrival_bytes[15] ^= 0x10;
        let wrong_checksum = write_point("corrupted", &manifest, Some(&arrival_bytes))?;
        assert!(verify(&wrong_checksum).is_err());
        assert!(verify_details(&wrong_checksum, Some(&point.id)).is_err());
        assert!(restore(&wrong_checksum, &refused).is_err());
        assert!(!refused.exists());

        // Even a checksummed payload must bind strictly increasing event
        // sequences within the backed-up prefix.
        arrival_bytes[16..24].copy_from_slice(&1i64.to_be_bytes());
        manifest.arrivals.as_mut().unwrap().sha256 = digest(&arrival_bytes);
        let duplicate = write_point("duplicate", &manifest, Some(&arrival_bytes))?;
        assert!(verify(&duplicate).is_err());
        assert!(restore(&duplicate, &refused).is_err());
        assert!(!refused.exists());

        manifest.format = ARRIVAL_FORMAT;
        manifest.state.team_through_sequence = None;
        manifest.team = None;
        // A genuine V2 point preserves arrival metadata even though it has no
        // sharing plane. Use the original untampered sidecar for this fixture.
        arrival_bytes.clear();
        good.read(received::FILE)?.read_to_end(&mut arrival_bytes)?;
        manifest.arrivals.as_mut().unwrap().sha256 = digest(&arrival_bytes);
        let v2 = write_point("v2-point", &manifest, Some(&arrival_bytes))?;
        let restored_v2 = lab.path().join("v2-legacy-restored");
        assert_eq!(restore(&v2, &restored_v2)?, verify(&v2)?);
        assert_eq!(survey(&Journal::open_read_only(&restored_v2)?)?, originals);
        assert_eq!(
            verify_details(&v2, None)?,
            VerifiedPoint {
                point: verify(&v2)?,
                format_version: ARRIVAL_FORMAT,
                known_arrivals: 2,
                unknown_arrivals: 1,
                includes_team_history: false,
                team_versions: None,
                personal_versions: None,
                account_audit_events: None,
            }
        );

        manifest.arrivals = None;
        let missing_descriptor = write_point("missing-descriptor", &manifest, None)?;
        assert!(verify(&missing_descriptor).is_err());
        manifest.format = LEGACY_FORMAT;
        let legacy = write_point("legacy-point", &manifest, None)?;
        let old = verify(&legacy)?;
        assert_eq!(
            verify_details(&legacy, Some(&old.id))?,
            VerifiedPoint {
                point: old.clone(),
                format_version: LEGACY_FORMAT,
                known_arrivals: 0,
                unknown_arrivals: 3,
                includes_team_history: false,
                team_versions: None,
                personal_versions: None,
                account_audit_events: None,
            }
        );
        let restored = lab.path().join("v1-restored");
        assert_eq!(restore(&legacy, &restored)?, old);
        let unknown = survey(&Journal::open_read_only(&restored)?)?;
        assert_eq!(
            unknown,
            originals
                .into_iter()
                .map(|(event, _)| (event, None))
                .collect::<Vec<_>>(),
        );
        Ok(())
    }
}
