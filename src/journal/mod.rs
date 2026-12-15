//! Headless command history. This is separate from the document library: recording
//! a result must not need a checkout, a desktop lock, an index or a model.
pub mod accounts;
pub mod activity;
mod archive;
mod arrivals;
mod assistant;
pub mod backup;
mod capture;
mod claude;
mod codex;
mod deletion;
mod event;
pub mod handoff;
pub mod historical;
pub mod integration;
mod recall_rows;
mod remote;
pub mod team;

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OpenFlags, TransactionBehavior, params};
use serde::Serialize;

pub use archive::{ArchiveReview, ImportReport, review_archive_file, verify_archive};
pub use capture::{Capture, ExclusionReview, Origin, Route};
pub use codex::CodexObservation;
pub use deletion::DeletionReview;
pub(crate) use event::validate_id;
pub use event::{
    Event, Evidence, Header, Kind, MAX_STREAM_BYTES, Page, Receipt, Source, StreamState, Summary,
    validate_argv,
};
pub use remote::{ConnectMode, DeviceGrant, SyncReport, SyncStatus, https};

use crate::library::digest;

const SCHEMA: &str = "
    CREATE TABLE device (
        singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
        workspace_id TEXT NOT NULL,
        device_id TEXT NOT NULL DEFAULT (lower(hex(randomblob(16)))),
        redact_env TEXT NOT NULL,
        paused INTEGER NOT NULL DEFAULT 0,
        policy_revision INTEGER NOT NULL DEFAULT 0
    );
    CREATE TABLE routes (
        path TEXT PRIMARY KEY NOT NULL,
        project_id TEXT
    );
    CREATE TABLE evidence (
        project_id TEXT NOT NULL,
        hash TEXT NOT NULL,
        body TEXT NOT NULL,
        PRIMARY KEY(project_id, hash)
    );
    CREATE TABLE events (
        seq INTEGER PRIMARY KEY,
        event_id TEXT NOT NULL UNIQUE,
        project_id TEXT NOT NULL,
        header TEXT NOT NULL,
        evidence_hash TEXT NOT NULL,
        FOREIGN KEY(project_id, evidence_hash) REFERENCES evidence(project_id, hash)
    );
    CREATE INDEX project_timeline ON events(project_id, seq DESC);
    PRAGMA user_version = 1;
";

const SCHEMA_V2: &str = "
    ALTER TABLE device ADD COLUMN codex_enabled INTEGER NOT NULL DEFAULT 0;
    ALTER TABLE device ADD COLUMN capture_gaps INTEGER NOT NULL DEFAULT 0;
    ALTER TABLE device ADD COLUMN last_gap_ms INTEGER;
    CREATE TABLE codex_sessions (
        binding TEXT PRIMARY KEY NOT NULL,
        project_id TEXT NOT NULL,
        blocked INTEGER NOT NULL DEFAULT 0
    );
    CREATE TABLE codex_turns (
        binding TEXT PRIMARY KEY NOT NULL,
        project_id TEXT NOT NULL,
        revision INTEGER NOT NULL,
        blocked INTEGER NOT NULL DEFAULT 0
    );
    CREATE TABLE grants (
        device_id TEXT PRIMARY KEY NOT NULL,
        read_only INTEGER NOT NULL,
        granted_at_ms INTEGER NOT NULL
    );
    CREATE TABLE remote (
        singleton INTEGER PRIMARY KEY CHECK(singleton=1),
        host TEXT NOT NULL,
        server_id TEXT NOT NULL,
        receive_only INTEGER NOT NULL,
        active INTEGER NOT NULL DEFAULT 1,
        pull_cursor INTEGER NOT NULL DEFAULT 0,
        pull_event_id TEXT,
        last_synced_at_ms INTEGER,
        last_error TEXT
    );
    CREATE TABLE deliveries (
        event_id TEXT PRIMARY KEY NOT NULL REFERENCES events(event_id),
        server_sequence INTEGER,
        confirmed_ms INTEGER,
        CHECK ((confirmed_ms IS NULL) = (server_sequence IS NULL))
    );
    CREATE INDEX delivery_pending ON deliveries(confirmed_ms, event_id);
    CREATE UNIQUE INDEX receipt_sequence ON deliveries(server_sequence) WHERE server_sequence IS NOT NULL;
    PRAGMA user_version=2;
";

// Device preferences never travel with an archive or a remote event. Keep the
// v2 event schema readable by the previous CLI, including existing hook paths.
const ACTIVITY_SETTINGS: &str = "
    CREATE TABLE IF NOT EXISTS activity_settings (
        singleton INTEGER PRIMARY KEY CHECK(singleton=1),
        pending_workspace INTEGER NOT NULL DEFAULT 0,
        auto_sync INTEGER NOT NULL DEFAULT 0,
        codex_last_event_ms INTEGER
    );
    INSERT OR IGNORE INTO activity_settings(singleton) VALUES(1);
";

fn has_setup(db: &Connection) -> Result<bool> {
    has_table(db, "activity_settings")
}

fn has_table(db: &Connection, name: &str) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name=?1)",
        [name],
        |r| r.get(0),
    )?)
}

fn ensure_workspace(db: &Connection, expected: &str) -> Result<()> {
    ensure!(
        db.query_row("SELECT workspace_id=?1 FROM device", [expected], |r| r
            .get::<_, bool>(0))?,
        "Workspace changed during setup; retry with the current workspace"
    );
    Ok(())
}

// An explicit workspace (including a pre-upgrade journal) is never renamed.
// The first committed event pins the default label just as firmly as pairing.
fn may_adopt_workspace(db: &Connection) -> Result<bool> {
    Ok(db.query_row(
        "SELECT pending_workspace AND NOT EXISTS(SELECT 1 FROM events)
            AND NOT EXISTS(SELECT 1 FROM grants) AND NOT EXISTS(SELECT 1 FROM remote)
         FROM activity_settings",
        [],
        |r| r.get(0),
    )?)
}

/// Must be called in the same write transaction as pinning the first receiver.
fn bind_workspace(db: &Connection, workspace: &str) -> Result<()> {
    validate_id(workspace)?;
    ensure!(
        may_adopt_workspace(db)?,
        "Local history changed while pairing; reconnect"
    );
    db.execute(
        "UPDATE device SET workspace_id=?1, policy_revision=policy_revision+1",
        [workspace],
    )?;
    db.execute("UPDATE activity_settings SET pending_workspace=0", [])?;
    Ok(())
}

pub struct Journal {
    db: Connection,
    dir: PathBuf,
    workspace_id: String,
    device_id: String,
    redact_env: Vec<String>,
    legacy: bool,
}

#[derive(Serialize)]
pub struct Status {
    pub workspace_id: String,
    pub device_id: String,
    pub directory: PathBuf,
    pub paused: bool,
    pub redact_env: Vec<String>,
    pub routes: Vec<Route>,
    pub events: i64,
    pub evidence_sets: i64,
    pub latest_event_id: Option<String>,
    pub projects: Vec<String>,
    pub codex_enabled: bool,
    pub capture_gaps: i64,
    pub last_gap_ms: Option<i64>,
    #[serde(flatten)]
    pub sync: SyncStatus,
}

fn connect(dir: &Path, write: bool, create: bool) -> Result<(Connection, PathBuf)> {
    ensure!(
        dir.is_absolute(),
        "use an absolute journal directory outside your projects"
    );
    let file = dir.join("journal.sqlite");
    if create {
        let mut builder = fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder
            .create(dir)
            .context("create the private journal directory")?;
    }
    let directory =
        fs::symlink_metadata(dir).context("journal not initialized; run 'journal init'")?;
    ensure!(
        directory.is_dir(),
        "journal directory must not be a symlink"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        ensure!(
            directory.permissions().mode() & 0o077 == 0,
            "choose a private journal directory accessible only to its owner (0700)"
        );
    }
    if create {
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        if let Err(error) = options.open(&file)
            && error.kind() != std::io::ErrorKind::AlreadyExists
        {
            return Err(error).context("create the journal database");
        }
    }
    let meta =
        fs::symlink_metadata(&file).context("journal not initialized; run 'journal init'")?;
    ensure!(meta.is_file(), "expected a regular journal database");
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        ensure!(
            meta.mode() & 0o077 == 0 && meta.nlink() == 1,
            "expected a private, unlinked journal file (0600)"
        );
    }
    let mode = if write {
        OpenFlags::SQLITE_OPEN_READ_WRITE
    } else {
        OpenFlags::SQLITE_OPEN_READ_ONLY
    };
    let db = Connection::open_with_flags(file, mode | OpenFlags::SQLITE_OPEN_NOFOLLOW)?;
    db.busy_timeout(Duration::from_secs(5))?;
    db.execute_batch("PRAGMA foreign_keys=ON; PRAGMA temp_store=MEMORY;")?;
    if write {
        db.execute_batch("PRAGMA synchronous=EXTRA;")?;
    }
    Ok((db, dir.canonicalize()?))
}

impl Journal {
    /// Preserve the alpha journal in place. Desktop and headless clients must
    /// agree on the location without ever falling back to the working tree.
    pub fn default_directory() -> Result<PathBuf> {
        for key in ["TRUSTICANUM_JOURNAL", "RUSTY_KNOWLEDGE_JOURNAL"] {
            if let Some(value) = std::env::var_os(key).filter(|s| !s.is_empty()) {
                return Ok(value.into());
            }
        }
        let state = std::env::var_os("XDG_STATE_HOME")
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .or_else(|| {
                std::env::var_os("HOME")
                    .filter(|s| !s.is_empty())
                    .map(|s| PathBuf::from(s).join(".local/state"))
            })
            .context("set --dir or TRUSTICANUM_JOURNAL to a private absolute directory")?;
        let legacy = state.join("org.rustyknowledge.workspace/journal");
        let current = state.join("trusticanum/journal");
        if !current.join("journal.sqlite").try_exists()?
            && legacy.join("journal.sqlite").try_exists()?
        {
            return Ok(legacy);
        }
        Ok(current)
    }

    /// The normal entry point for project setup. It never grants access to a
    /// folder, installs a hook, or changes an existing device or redaction list.
    pub fn open_or_setup(dir: &Path) -> Result<Self> {
        Self::initialize(dir, "personal", vec![], true)
    }

    /// Browsing must not migrate a pre-existing store. At first use another
    /// client may have created the empty file but not yet committed its schema.
    pub fn inspect_or_setup(dir: &Path) -> Result<Self> {
        let file = dir.join("journal.sqlite");
        if !file.try_exists()? || file.symlink_metadata()?.len() == 0 {
            Self::open_or_setup(dir)
        } else {
            Self::open_read_only(dir)
        }
    }

    pub fn init(dir: &Path, workspace_id: &str, redact_env: Vec<String>) -> Result<Self> {
        Self::initialize(dir, workspace_id, redact_env, false)
    }

    fn initialize(
        dir: &Path,
        workspace_id: &str,
        mut redact_env: Vec<String>,
        automatic: bool,
    ) -> Result<Self> {
        validate_id(workspace_id)?;
        capture::validate_names(&redact_env)?;
        redact_env.sort();
        redact_env.dedup();
        let (mut db, dir) = connect(dir, true, true)?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if tx.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))? == 0 {
            let empty: bool =
                tx.query_row("SELECT NOT EXISTS(SELECT 1 FROM sqlite_schema)", [], |r| {
                    r.get(0)
                })?;
            ensure!(empty, "refusing to initialize an unrelated database");
            tx.execute_batch(SCHEMA)?;
            tx.execute(
                "INSERT INTO device(singleton, workspace_id, redact_env) VALUES (1, ?1, ?2)",
                params![workspace_id, serde_json::to_string(&redact_env)?],
            )?;
            tx.execute_batch(ACTIVITY_SETTINGS)?;
            if automatic {
                tx.execute("UPDATE activity_settings SET pending_workspace=1", [])?;
            }
        }
        tx.commit()?;
        let journal = Self::load(db, dir, true)?;
        if !automatic {
            ensure!(
                journal.workspace_id == workspace_id && journal.redact_env == redact_env,
                "this journal is already bound to another workspace or redaction configuration"
            );
            ensure!(
                journal.db.execute(
                    "UPDATE activity_settings SET pending_workspace=0
                     WHERE EXISTS(SELECT 1 FROM device WHERE workspace_id=?1)",
                    [workspace_id],
                )? == 1,
                "Workspace changed during setup; retry with the current workspace"
            );
        }
        Ok(journal)
    }

    pub fn open(dir: &Path) -> Result<Self> {
        let (db, dir) = connect(dir, true, false)?;
        Self::load(db, dir, true)
    }

    pub fn open_read_only(dir: &Path) -> Result<Self> {
        let (db, dir) = connect(dir, false, false)?;
        Self::load(db, dir, false)
    }

    fn load(mut db: Connection, dir: PathBuf, writable: bool) -> Result<Self> {
        let version: i64 = db.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        ensure!(
            matches!(version, 1 | 2)
                || (version == 3
                    && has_table(&db, "account_policy")?
                    && has_table(&db, "account_links")?),
            "unsupported journal schema version: {version}"
        );
        let (workspace_id, device_id, names): (String, String, String) = db.query_row(
            "SELECT workspace_id, device_id, redact_env FROM device WHERE singleton=1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?;
        let redact_env: Vec<String> =
            serde_json::from_str(&names).context("invalid redaction configuration")?;
        capture::validate_names(&redact_env)?;
        validate_id(&workspace_id)?;
        if version == 1 && writable {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            if tx.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))? == 1 {
                tx.execute_batch(SCHEMA_V2)?;
            }
            tx.commit()?;
        }
        if writable && (!has_setup(&db)? || !has_table(&db, "local_activity")?) {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            tx.execute_batch(ACTIVITY_SETTINGS)?;
            // An already installed 0.7.1 hook still updates the device marker
            // immediately after its local insert, in the same transaction.
            // Archive imports and remote fetches never update that marker.
            tx.execute_batch(
                "CREATE TABLE IF NOT EXISTS local_activity (
                    project_id TEXT PRIMARY KEY NOT NULL, observed_at_ms INTEGER NOT NULL
                 );
                 CREATE TRIGGER IF NOT EXISTS project_hook_activity
                 AFTER UPDATE OF codex_last_event_ms ON activity_settings
                 WHEN NEW.codex_last_event_ms IS NOT NULL BEGIN
                     INSERT OR REPLACE INTO local_activity
                       SELECT project_id, NEW.codex_last_event_ms FROM events
                        WHERE seq=(SELECT max(seq) FROM events)
                          AND json_extract(header,'$.device_id')=(SELECT device_id FROM device)
                          AND json_extract(header,'$.source')='codex'
                          AND json_extract(header,'$.observed_at_ms')=NEW.codex_last_event_ms;
                 END;",
            )?;
            tx.commit()?;
        }
        if writable && !has_table(&db, "event_arrivals")? {
            db.execute_batch(arrivals::SCHEMA)?;
        }
        Ok(Self {
            db,
            dir,
            workspace_id,
            device_id,
            redact_env,
            legacy: version == 1 && !writable,
        })
    }

    pub fn workspace_id(&self) -> &str {
        &self.workspace_id
    }

    pub fn device_id(&self) -> &str {
        &self.device_id
    }

    pub(crate) fn directory(&self) -> &Path {
        &self.dir
    }

    pub fn status(&self) -> Result<Status> {
        ensure_workspace(&self.db, &self.workspace_id)?;
        let (paused, events, evidence_sets, latest_event_id) = self.db.query_row(
            "SELECT paused, (SELECT count(*) FROM events), (SELECT count(*) FROM evidence),
             (SELECT event_id FROM events ORDER BY seq DESC LIMIT 1) FROM device",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )?;
        let (codex_enabled, capture_gaps, last_gap_ms) = if self.legacy {
            (false, 0, None)
        } else {
            self.db.query_row(
                "SELECT codex_enabled,capture_gaps,last_gap_ms FROM device",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )?
        };
        let projects = self
            .db
            .prepare(
                "SELECT project_id FROM routes WHERE project_id IS NOT NULL
                UNION SELECT project_id FROM events ORDER BY project_id",
            )?
            .query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(Status {
            workspace_id: self.workspace_id.clone(),
            device_id: self.device_id.clone(),
            directory: self.dir.clone(),
            paused,
            redact_env: self.redact_env.clone(),
            routes: capture::routes(&self.db)?,
            events,
            evidence_sets,
            latest_event_id,
            projects,
            codex_enabled,
            capture_gaps,
            last_gap_ms,
            sync: self.sync_status()?,
        })
    }

    pub fn get(&self, project: Option<&str>, event_id: &str) -> Result<Event> {
        self.find_event(project, event_id)?
            .context("event not found")
    }

    pub(crate) fn find_event(
        &self,
        project: Option<&str>,
        event_id: &str,
    ) -> Result<Option<Event>> {
        let event = load_event(&self.db, project, event_id)?;
        ensure!(
            event
                .as_ref()
                .is_none_or(|e| e.header.workspace_id == self.workspace_id),
            "journal workspace mismatch"
        );
        Ok(event)
    }

    /// The cursor is local insertion order, not a possibly skewed device clock.
    /// Search stays available without building embeddings or starting an indexer.
    pub fn list(
        &self,
        project: Option<&str>,
        query: Option<&str>,
        before: Option<i64>,
        limit: usize,
    ) -> Result<Page> {
        self.list_during(project, query, before, limit, None, None)
    }

    pub fn list_during(
        &self,
        project: Option<&str>,
        query: Option<&str>,
        before: Option<i64>,
        limit: usize,
        since_ms: Option<i64>,
        until_ms: Option<i64>,
    ) -> Result<Page> {
        ensure!(
            since_ms.unwrap_or(0) >= 0 && since_ms.unwrap_or(0) < until_ms.unwrap_or(i64::MAX),
            "expected a valid half-open Unix millisecond interval"
        );
        if let Some(id) = project {
            validate_id(id)?;
        }
        ensure!(
            (1..=100).contains(&limit),
            "limit must be between 1 and 100"
        );
        ensure!(before.is_none_or(|n| n > 0), "invalid timeline cursor");
        if let Some(q) = query {
            ensure!(
                !q.trim().is_empty() && q.len() <= 4096 && !q.contains('\0'),
                "invalid search query"
            );
        }
        let protected_through = self
            .cached_protection()?
            .and_then(|p| p.backup)
            .map(|p| p.through_sequence);
        let mut stmt = self.db.prepare(
            "SELECT e.seq, e.event_id, e.project_id, e.header, e.evidence_hash, b.body
             FROM events e LEFT JOIN evidence b ON e.project_id=b.project_id AND e.evidence_hash=b.hash
             WHERE (?1 IS NULL OR e.project_id=?1) AND e.seq < ?2
               AND (?3 IS NULL OR instr(lower(json_extract(b.body,'$.stderr')), lower(?3))>0
                    OR instr(lower(json_extract(b.body,'$.stdout')), lower(?3))>0
                    OR instr(lower(json_extract(b.body,'$.text')), lower(?3))>0
                    OR EXISTS(SELECT 1 FROM json_each(b.body, '$.argv') WHERE instr(lower(value), lower(?3))>0))
               AND (?5 IS NULL OR coalesce(json_extract(e.header,'$.occurred_at_ms'),json_extract(e.header,'$.observed_at_ms'))>=?5)
               AND (?6 IS NULL OR coalesce(json_extract(e.header,'$.occurred_at_ms'),json_extract(e.header,'$.observed_at_ms'))<?6)
             ORDER BY e.seq DESC LIMIT ?4"
        )?;
        let mut rows = stmt.query(params![
            project,
            before.unwrap_or(i64::MAX),
            query,
            limit as i64 + 1,
            since_ms,
            until_ms
        ])?;
        let mut events = Vec::new();
        let mut last = None;
        while let Some(row) = rows.next()? {
            if events.len() == limit {
                return Ok(Page {
                    events,
                    next_before: last,
                });
            }
            last = Some(row.get(0)?);
            let event = decode(row)?;
            ensure!(
                event.header.workspace_id == self.workspace_id,
                "journal workspace mismatch"
            );
            let mut item = Summary::from(event);
            item.delivery = self.delivery_of(&item.header.event_id)?;
            if let Some(through) = protected_through
                && item.delivery == "confirmed"
            {
                item.backed_up = self.db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM deliveries WHERE event_id=?1
                     AND confirmed_ms IS NOT NULL AND server_sequence BETWEEN 1 AND ?2)",
                    params![item.header.event_id, through],
                    |r| r.get(0),
                )?;
            }
            events.push(item);
        }
        Ok(Page {
            events,
            next_before: None,
        })
    }
}

// These queries all use [seq, event_id, project_id, header, evidence_hash, body].
fn load_event(db: &Connection, project: Option<&str>, id: &str) -> Result<Option<Event>> {
    let mut stmt = db.prepare_cached(
        "SELECT e.seq, e.event_id, e.project_id, e.header, e.evidence_hash, b.body
         FROM events e LEFT JOIN evidence b ON e.project_id=b.project_id AND e.evidence_hash=b.hash
         WHERE e.event_id=?1 AND (?2 IS NULL OR e.project_id=?2)",
    )?;
    let mut rows = stmt.query(params![id, project])?;
    rows.next()?.map(decode).transpose()
}

fn decode(row: &rusqlite::Row<'_>) -> Result<Event> {
    let header: Header = serde_json::from_str(row.get_ref(3)?.as_str()?)?;
    let body = row
        .get_ref(5)?
        .as_str()
        .context("missing journal evidence")?;
    ensure!(
        header.event_id == row.get_ref(1)?.as_str()?
            && header.project_id == row.get_ref(2)?.as_str()?
            && digest(body.as_bytes()) == row.get_ref(4)?.as_str()?,
        "damaged journal event"
    );
    header.validate()?;
    let evidence: Evidence = serde_json::from_str(body)?;
    evidence.validate(&header)?;
    Ok(Event { header, evidence })
}

/// Caller holds an immediate write transaction. Commit the occurrence and bytes
/// together. A retransmission must never edit an already observed result.
fn insert(db: &Connection, event: &mut Event, local_retry: bool) -> Result<Receipt> {
    let receipt = insert_event(db, event, local_retry)?;
    if receipt.inserted {
        arrivals::save(db, db.last_insert_rowid(), capture::now_ms()?)?;
    }
    Ok(receipt)
}

/// Integrate the immutable source data. Backup restore explicitly loads the
/// original receiver's arrivals instead of treating old events as new.
fn insert_event(db: &Connection, event: &mut Event, local_retry: bool) -> Result<Receipt> {
    let id = &event.header.event_id;
    event.header.validate()?;
    event.evidence.validate(&event.header)?;
    let inserted = if let Some(previous) = load_event(db, None, id)? {
        // The sender doesn't know our observation time when resubmitting stdin.
        if local_retry {
            event.header.observed_at_ms = previous.header.observed_at_ms;
        }
        ensure!(
            &previous == event,
            "event conflict: same occurrence, different evidence or metadata"
        );
        false
    } else {
        let body = serde_json::to_string(&event.evidence)?;
        let hash = digest(body.as_bytes());
        let project = &event.header.project_id;
        db.execute(
            "INSERT INTO evidence(project_id,hash,body) VALUES(?1,?2,?3)
                    ON CONFLICT(project_id,hash) DO NOTHING",
            params![project, hash, body],
        )?;
        db.execute(
            "INSERT INTO events(event_id,project_id,header,evidence_hash) VALUES(?1,?2,?3,?4)",
            params![id, project, serde_json::to_string(&event.header)?, hash],
        )?;
        true
    };
    Ok(Receipt {
        event_id: id.clone(),
        inserted,
        redacted: event.evidence.redacted,
    })
}
