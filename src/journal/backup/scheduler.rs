use std::path::PathBuf;
use std::sync::mpsc::{self, RecvTimeoutError, Sender, TryRecvError};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use anyhow::{Context, Result, ensure};

use super::Journal;

/// Tied to the foreground server; no installed timer, child process or live
/// database connection shared with request threads. Dropping this guard stops
/// new attempts and waits for any ongoing point to finish or fail atomically.
pub struct Scheduler {
    stop: Sender<()>,
    worker: Option<JoinHandle<()>>,
}

impl Scheduler {
    pub fn start(journal: &Journal, destination: PathBuf, interval: Duration) -> Result<Self> {
        ensure!(!interval.is_zero(), "Choose a positive backup interval");
        journal.require_server()?;
        // A missing network mount is often still a valid empty local
        // directory. Only an explicit operator action may establish its ID.
        let destination: PathBuf = std::path::absolute(destination)?.components().collect();
        ensure!(
            super::has_table(&journal.db, "backup_destinations")?
                && journal.db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM backup_destinations WHERE path=?1)",
                    [destination.to_str().context("Backup root must be UTF-8")?],
                    |r| r.get::<_, bool>(0)
                )?,
            "Check the independent mount and enroll it with 'server backup --to PATH' before enabling automatic backups"
        );
        let directory = journal.directory().to_owned();
        let server_id = journal.device_id().to_owned();
        let (stop, receiver) = mpsc::channel();
        let worker = thread::Builder::new()
            .name("workspace-backup".into())
            .spawn(move || {
                while matches!(receiver.try_recv(), Err(TryRecvError::Empty)) {
                    match Journal::open(&directory) {
                        Ok(mut active) if active.device_id() == server_id => {
                            if active.backup(&destination).is_err() {
                                eprintln!("Trusticanum backup attempt failed; check server status");
                            }
                        }
                        // A process bound to an old server may never back up a
                        // different workspace which later took its place.
                        Ok(_) => break,
                        Err(_) => {
                            eprintln!("Trusticanum backup could not open server state");
                        }
                    }
                    if receiver.recv_timeout(interval) != Err(RecvTimeoutError::Timeout) {
                        break;
                    }
                }
            })
            .context("Start the foreground server's backup worker")?;
        Ok(Self {
            stop,
            worker: Some(worker),
        })
    }
}

impl Drop for Scheduler {
    fn drop(&mut self) {
        let _ = self.stop.send(());
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}
