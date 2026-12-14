//! Consent, diagnostics and automatic delivery shared by CLI and desktop.
//! The worker has no command or capture interface. It can only repeat a sync
//! for the already-paired device named at launch, while the owner opts in.
use std::collections::BTreeMap;
use std::fs::{File, TryLockError};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, TransactionBehavior};
use serde::Serialize;

use super::{ConnectMode, Journal, Status, has_setup, integration};

const WORKER: &str = "--trusticanum-auto-sync";
/// All generations must continue to take the original transfer lock. Never
/// unlink it in order to start a new one: the previous worker may still own it.
const TRANSFER_LOCK: &str = "automatic-sync.lock";
const WORKER_LOCK: &str = "automatic-sync-v2.lock";
const HANDOFF_TIMEOUT: Duration = Duration::from_secs(75);
const IDLE_INTERVAL: Duration = Duration::from_secs(30);

const WORKER_SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS sync_worker_v2 (
        singleton INTEGER PRIMARY KEY CHECK(singleton=1),
        enabled INTEGER NOT NULL CHECK(enabled IN (0,1))
    );
    INSERT OR IGNORE INTO sync_worker_v2(singleton,enabled)
      SELECT singleton,auto_sync FROM activity_settings;
    CREATE TRIGGER IF NOT EXISTS retire_legacy_auto_sync
      AFTER UPDATE OF auto_sync ON activity_settings WHEN NEW.auto_sync!=0 BEGIN
        UPDATE activity_settings SET auto_sync=0 WHERE singleton=1;
      END;
    UPDATE activity_settings SET auto_sync=0 WHERE auto_sync!=0;
";

/// Used inside the same transaction as the action that changed the policy.
/// A pre-upgrade worker reads only activity_settings.auto_sync; pin that flag
/// off without revoking the user's consent for the new generation.
fn upgrade_worker(db: &Connection) -> Result<()> {
    if !super::has_table(db, "sync_worker_v2")? {
        db.execute_batch(WORKER_SCHEMA)?;
    }
    Ok(())
}

pub(super) fn set_sync_requested(db: &Connection, enabled: bool) -> Result<()> {
    upgrade_worker(db)?;
    ensure!(
        db.execute(
            "UPDATE sync_worker_v2 SET enabled=?1 WHERE singleton=1",
            [enabled],
        )? == 1,
        "Missing sync worker preference"
    );
    Ok(())
}

/// Both expressions are constants. Status on an existing store remains
/// read-only until the upgraded worker or an explicit sync action takes over.
pub(super) fn requested_expression(db: &Connection) -> Result<&'static str> {
    if super::has_table(db, "sync_worker_v2")? {
        Ok("(SELECT enabled FROM sync_worker_v2 WHERE singleton=1)")
    } else {
        Ok("(SELECT auto_sync FROM activity_settings WHERE singleton=1)")
    }
}

#[derive(Serialize)]
pub struct ActivityStatus {
    #[serde(flatten)]
    pub journal: Status,
    pub integration: integration::IntegrationStatus,
    pub claude: integration::IntegrationStatus,
    pub claude_enabled: bool,
    pub can_install: bool,
    pub workspace_pending: bool,
    pub auto_sync: bool,
    pub sync_running: bool,
    /// Only actual local captures count. Recovered or imported events may
    /// have been observed on an entirely different computer.
    pub project_activity: BTreeMap<String, i64>,
}

impl Journal {
    /// Materialize only the Rust helper that was built into the application,
    /// never a download, an executable from PATH or a WebView-supplied path.
    /// Version by digest so active hooks don't silently change on an upgrade.
    pub fn install_activity_helper(&self, image: &[u8]) -> Result<PathBuf> {
        ensure!(
            !image.is_empty(),
            "This development build has no bundled helper. Use the packaged application or CLI."
        );
        let name = format!("trusticanum-activity-{}", crate::library::digest(image));
        let dest = self.dir.join(name);
        if !dest.try_exists()? {
            let mut file = tempfile::NamedTempFile::new_in(&self.dir)?;
            file.write_all(image)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                file.as_file()
                    .set_permissions(std::fs::Permissions::from_mode(0o700))?;
            }
            file.as_file().sync_all()?;
            if let Err(error) = file.persist_noclobber(&dest)
                && error.error.kind() != std::io::ErrorKind::AlreadyExists
            {
                return Err(error.error).context("Install the private activity helper");
            }
        }
        let meta = std::fs::symlink_metadata(&dest)?;
        ensure!(
            meta.is_file() && meta.len() == image.len() as u64 && std::fs::read(&dest)? == image,
            "The installed activity helper differs from the bundled version; refused to use it"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            ensure!(
                meta.nlink() == 1 && meta.mode() & 0o7777 == 0o700,
                "The installed activity helper must be a private executable"
            );
        }
        Ok(dest)
    }

    pub fn activity_status(&self, can_install: bool) -> Result<ActivityStatus> {
        let auto_sync = self.automatic_sync()?;
        let current_worker_expected = auto_sync && super::has_table(&self.db, "sync_worker_v2")?;
        let project_activity = if super::has_table(&self.db, "local_activity")? {
            self.db
                .prepare("SELECT project_id, observed_at_ms FROM local_activity")?
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<rusqlite::Result<_>>()?
        } else {
            BTreeMap::new()
        };
        Ok(ActivityStatus {
            project_activity,
            journal: self.status()?,
            integration: integration::inspect(self),
            claude: integration::claude::inspect(self),
            claude_enabled: self.claude_enabled()?,
            can_install,
            workspace_pending: !self.legacy
                && has_setup(&self.db)?
                && super::may_adopt_workspace(&self.db)?,
            auto_sync,
            sync_running: if current_worker_expected {
                lock_active(&self.dir.join(WORKER_LOCK))?
            } else {
                // Disabling or disconnecting still reports a draining worker,
                // including a legacy process that's finishing its last request.
                running(&self.dir)?
            },
        })
    }

    pub fn automatic_sync(&self) -> Result<bool> {
        if self.legacy || !has_setup(&self.db)? || self.browse_only()? {
            return Ok(false);
        }
        let requested = requested_expression(&self.db)?;
        Ok(self.db.query_row(
            &format!("SELECT {requested} AND EXISTS(SELECT 1 FROM remote WHERE active=1)"),
            [],
            |r| r.get(0),
        )?)
    }

    /// The low-level SSH interface remains available for manual delivery.
    /// This convenience path pairs first; even if recovery is interrupted, the
    /// configured worker retries and the UI can report the partial receipts.
    pub fn connect_and_sync(
        &mut self,
        host: &str,
        mode: ConnectMode,
        worker: Option<&Path>,
    ) -> Result<()> {
        self.connect_workspace(host, mode, worker.is_some())?;
        self.initial_sync(worker)
    }

    pub(super) fn initial_sync(&mut self, worker: Option<&Path>) -> Result<()> {
        let initial = self.sync_pass(worker.is_some());
        match worker {
            // A failed pass is reported in status and retried by the worker.
            Some(exe) => self.ensure_worker(exe),
            None => initial.map(|_| ()),
        }
    }

    pub fn disable_automatic_sync(&self) -> Result<()> {
        let tx = self.db.unchecked_transaction()?;
        set_sync_requested(&tx, false)?;
        tx.commit()?;
        Ok(())
    }

    pub fn enable_automatic_sync(&self, executable: &Path) -> Result<()> {
        let tx = self.db.unchecked_transaction()?;
        ensure!(
            !self.browse_only()?,
            "This device is browsing only. Reconnect without browse mode to enable automatic sync."
        );
        ensure!(
            tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM remote WHERE active=1)",
                [],
                |r| r.get::<_, bool>(0),
            )?,
            "Connect a workspace before enabling automatic sync"
        );
        set_sync_requested(&tx, true)?;
        tx.commit()?;
        self.ensure_worker(executable)
    }

    fn ensure_worker(&self, executable: &Path) -> Result<()> {
        self.start_worker(executable)?;
        // Do not mistake a successful spawn for a running worker.
        for _ in 0..50 {
            if !self.automatic_sync()? || lock_active(&self.dir.join(WORKER_LOCK))? {
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        anyhow::bail!(
            "Automatic sync is enabled but the helper did not start. Retry or use Sync now."
        )
    }

    /// Resume after login or a previous worker exit, without ever blocking a
    /// capture hook on network access. The worker takes the actual device lock.
    pub fn start_worker(&self, executable: &Path) -> Result<()> {
        // The old worker locking TRANSFER_LOCK is not proof this version
        // started. A new contender can retire the old generation safely.
        if !self.automatic_sync()? || lock_active(&self.dir.join(WORKER_LOCK))? {
            return Ok(());
        }
        ensure!(
            executable.is_absolute(),
            "Expected an absolute path for the sync helper"
        );
        let mut command = crate::host::command(executable)?;
        command
            .arg(WORKER)
            .arg(&self.dir)
            .arg(&self.device_id)
            .current_dir(&self.dir)
            .env_remove(integration::DEVICE_MARKER)
            .env_remove(integration::CLAUDE_DEVICE_MARKER)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            command.process_group(0);
        }
        let mut child = command.spawn().context("Start automatic sync")?;
        std::thread::spawn(move || {
            let _ = child.wait();
        });
        Ok(())
    }

    pub fn resume_after_capture(&self) {
        // The submitted command's result must not depend on the network.
        if self.automatic_sync().unwrap_or(false)
            && let Ok(exe) = std::env::current_exe()
        {
            let _ = self.start_worker(&exe);
        }
    }
}

fn lock_exists(path: &Path) -> Result<bool> {
    match path.symlink_metadata() {
        Ok(meta) => {
            ensure!(meta.is_file(), "Expected a regular device lock");
            Ok(true)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}

pub(super) fn running(dir: &Path) -> Result<bool> {
    Ok(lock_active(&dir.join(WORKER_LOCK))? || lock_active(&dir.join(TRANSFER_LOCK))?)
}

fn lock_active(path: &Path) -> Result<bool> {
    if !lock_exists(path)? {
        return Ok(false);
    }
    let file = open_lock(path, false)?;
    match file.try_lock_shared() {
        Ok(()) => Ok(false),
        Err(TryLockError::WouldBlock) => Ok(true),
        Err(TryLockError::Error(e)) => Err(e.into()),
    }
}

pub(super) fn open_lock(path: &Path, create: bool) -> Result<File> {
    use rustix::fs::{Mode, OFlags, open};
    let access = if create {
        OFlags::RDWR | OFlags::CREATE
    } else {
        OFlags::RDONLY
    };
    let flags = access | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
    let file = File::from(open(path, flags, Mode::RUSR | Mode::WUSR)?);
    let meta = file.metadata()?;
    ensure!(meta.is_file(), "Expected a regular device lock");
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        ensure!(
            meta.nlink() == 1 && meta.mode() & 0o077 == 0,
            "Expected a private device lock"
        );
    }
    Ok(file)
}

pub fn worker_if_requested() -> Option<Result<()>> {
    let mut args = std::env::args_os().skip(1);
    if args.next()?.to_str()? != WORKER {
        return None;
    }
    Some((|| {
        let dir = PathBuf::from(args.next().context("Missing sync directory")?);
        let id = args.next().context("Missing sync device")?;
        ensure!(args.next().is_none(), "Unexpected sync argument");
        watch(&dir, id.to_str().context("Invalid sync device")?)
    })())
}

fn watch(dir: &Path, device: &str) -> Result<()> {
    let mut journal = Journal::open(dir)?;
    ensure!(
        journal.device_id() == device && journal.automatic_sync()?,
        "Sync is not enabled for this device"
    );
    let generation_lock = open_lock(&dir.join(WORKER_LOCK), true)?;
    // A status reader briefly takes a shared lock. Don't mistake that for
    // another worker during startup.
    for attempt in 0..=3 {
        match generation_lock.try_lock() {
            Ok(()) => break,
            Err(TryLockError::WouldBlock) if attempt < 3 => {
                std::thread::sleep(Duration::from_millis(10))
            }
            Err(TryLockError::WouldBlock) => return Ok(()),
            Err(TryLockError::Error(e)) => return Err(e.into()),
        }
    }
    {
        let workspace = &journal.workspace_id;
        let tx = journal
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        super::ensure_workspace(&tx, workspace)?;
        upgrade_worker(&tx)?;
        tx.commit()?;
    }
    let transfer_lock = open_lock(&dir.join(TRANSFER_LOCK), true)?;
    let handoff_deadline = Instant::now() + HANDOFF_TIMEOUT;
    loop {
        if journal.device_id() != device || !journal.automatic_sync()? {
            return Ok(());
        }
        match transfer_lock.try_lock() {
            Ok(()) => break,
            Err(TryLockError::WouldBlock) if Instant::now() < handoff_deadline => {
                std::thread::sleep(Duration::from_millis(100));
                journal = Journal::open(dir)?;
            }
            Err(TryLockError::WouldBlock) => {
                let message = "Previous sync worker still holds the transfer lock. Retry automatic sync or use Sync now.";
                journal.db.execute(
                    "UPDATE remote SET last_error=?1 WHERE active=1
                     AND (SELECT enabled FROM sync_worker_v2 WHERE singleton=1)",
                    [message],
                )?;
                anyhow::bail!("{message}")
            }
            Err(TryLockError::Error(e)) => return Err(e.into()),
        }
    }
    let mut failures = 0u32;
    let mut next_retry = Instant::now();
    loop {
        if journal.device_id() != device || !journal.automatic_sync()? {
            return Ok(());
        }
        let now = super::capture::now_ms()?;
        let due: bool = journal.db.query_row(
            "SELECT last_synced_at_ms IS NULL OR last_synced_at_ms > ?1 OR last_synced_at_ms <= ?2
                OR last_error IS NOT NULL OR (receive_only=0 AND EXISTS(
                SELECT 1 FROM deliveries WHERE confirmed_ms IS NULL))
             FROM remote",
            [now, now - IDLE_INTERVAL.as_millis() as i64],
            |r| r.get(0),
        )?;
        if due && Instant::now() >= next_retry {
            if journal.sync_pass(true).is_ok() {
                failures = 0;
            } else {
                failures = (failures + 1).min(6);
                next_retry = Instant::now() + Duration::from_secs(1 << failures);
            }
        }
        std::thread::sleep(Duration::from_secs(1));
        // Reopen so a removed/replaced device cannot keep using an unlinked DB.
        journal = Journal::open(dir)?;
    }
}
