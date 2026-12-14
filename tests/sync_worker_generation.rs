use std::fs::{File, OpenOptions, TryLockError};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Result, ensure};
use rusqlite::Connection;
use rusty_knowledge::journal::Journal;

const LEGACY_LOCK: &str = "automatic-sync.lock";
const WORKER_LOCK: &str = "automatic-sync-v2.lock";
const WAIT: Duration = Duration::from_secs(8);

struct Guard(PathBuf);

impl Drop for Guard {
    fn drop(&mut self) {
        if let Ok(journal) = Journal::open(&self.0) {
            let _ = journal.disable_automatic_sync();
            let _ = eventually(|| {
                Ok(!held(&self.0.join(LEGACY_LOCK))? && !held(&self.0.join(WORKER_LOCK))?)
            });
        }
    }
}

fn held(path: &Path) -> Result<bool> {
    if !path.try_exists()? {
        return Ok(false);
    }
    Ok(matches!(
        File::open(path)?.try_lock_shared(),
        Err(TryLockError::WouldBlock)
    ))
}

fn eventually(mut condition: impl FnMut() -> Result<bool>) -> Result<()> {
    let deadline = Instant::now() + WAIT;
    while !condition()? {
        ensure!(
            Instant::now() < deadline,
            "timed out waiting for sync-worker state"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    Ok(())
}

#[test]
fn upgrades_retire_legacy_worker_without_overlap_or_rewriting_hooks() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let state = directory.path().join("journal");
    Journal::init(&state, "handoff", vec![])?;
    let db = Connection::open(state.join("journal.sqlite"))?;
    db.execute_batch(
        "INSERT INTO remote(singleton,host,server_id,receive_only)
         VALUES(1,'https://127.0.0.1:9','11111111111111111111111111111111',1);
         UPDATE activity_settings SET auto_sync=1;",
    )?;
    // Missing HTTPS credentials deliberately keep this fixture from making
    // any network request. last_error switches on when a worker attempts sync.
    let _stop = Guard(state.clone());
    let legacy_worker = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(state.join(LEGACY_LOCK))?;
    legacy_worker.lock()?;
    let old_inode = std::os::unix::fs::MetadataExt::ino(&legacy_worker.metadata()?);
    let hooks = directory.path().join("existing-hooks.json");
    let original_hooks = b"{\"hooks\":{\"an old trusted registration\":[]}}";
    std::fs::write(&hooks, original_hooks)?;
    let upgrade = Journal::open_read_only(&state)?;
    assert!(upgrade.automatic_sync()?);
    assert!(!state.join(WORKER_LOCK).exists());
    let initial: bool = db.query_row(
        "SELECT auto_sync AND NOT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='sync_worker_v2')
         FROM activity_settings",
        [],
        |r| r.get(0),
    )?;
    assert!(
        initial,
        "browsing/status must not change the legacy preference"
    );

    // This is the path taken when a new desktop opens while the old worker
    // still owns the original transfer lock.
    upgrade.start_worker(Path::new(env!("CARGO_BIN_EXE_trusticanum")))?;
    eventually(|| {
        if !held(&state.join(WORKER_LOCK))? {
            return Ok(false);
        }
        Ok(
            db.query_row("SELECT NOT auto_sync FROM activity_settings", [], |r| {
                r.get(0)
            })?,
        )
    })?;
    assert!(upgrade.automatic_sync()?);
    assert_eq!(upgrade.status()?.sync.last_error, None);
    assert!(
        held(&state.join(LEGACY_LOCK))?,
        "old transfer lock was stolen"
    );
    upgrade.start_worker(Path::new("/not-an-executable"))?; // A contender already owns the handoff.
    db.execute("UPDATE activity_settings SET auto_sync=1", [])?; // 0.8's preference writer.
    assert!(
        !db.query_row("SELECT auto_sync FROM activity_settings", [], |r| r
            .get::<_, bool>(0))?
    );

    drop(legacy_worker);
    eventually(|| {
        Ok(upgrade.status()?.sync.last_error.is_some() && held(&state.join(LEGACY_LOCK))?)
    })?;
    assert_eq!(
        std::os::unix::fs::MetadataExt::ino(&std::fs::metadata(state.join(LEGACY_LOCK))?),
        old_inode,
        "Does not unlink or swap the 0.8 lock inode"
    );
    assert_eq!(std::fs::read(hooks)?, original_hooks);

    let writable = Journal::open(&state)?;
    writable.disable_automatic_sync()?;
    eventually(|| Ok(!held(&state.join(WORKER_LOCK))? && !held(&state.join(LEGACY_LOCK))?))?;
    assert!(!upgrade.automatic_sync()?);
    Ok(())
}
