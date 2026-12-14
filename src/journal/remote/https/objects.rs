//! Library objects are immutable and content addressed. A partial upload or a
//! file left by a crash is not a snapshot until a validated receipt is durable.
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::PathBuf;

use anyhow::{Context, Result, ensure};
use rusqlite::{OptionalExtension, TransactionBehavior, params};

use super::{Journal, Snapshot, authorize, valid_digest};
use crate::journal::{
    backup::{LIBRARY_SCHEMA, MAX_LIBRARIES, MAX_LIBRARY},
    capture::now_ms,
};
use crate::portable;

impl Journal {
    fn object_directory(&self, create: bool) -> Result<PathBuf> {
        let path = self.dir.join("libraries");
        if create {
            let mut builder = fs::DirBuilder::new();
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                builder.mode(0o700);
            }
            match builder.create(&path) {
                Ok(()) => File::open(&self.dir)?.sync_all()?,
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => (),
                Err(err) => return Err(err.into()),
            }
        }
        let meta = path.symlink_metadata()?;
        ensure!(meta.is_dir(), "Expected an object directory");
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            ensure!(meta.mode() & 0o077 == 0, "Library storage must be private");
        }
        Ok(path)
    }

    pub(super) fn receive_object(
        &mut self,
        token: &str,
        path: &str,
        bytes: u64,
        rx: &mut impl Read,
    ) -> Result<Snapshot> {
        let (server, rest) = path.split_once('/').context("Expected server identity")?;
        let (sha, base) = rest.split_once('/').context("Expected snapshot identity")?;
        ensure!(
            server == self.device_id
                && valid_digest(sha)
                && (base == "empty" || valid_digest(base))
                && (1..=MAX_LIBRARY).contains(&bytes),
            "Invalid snapshot request"
        );
        let (_, read_only) = authorize(&self.db, token)?;
        ensure!(!read_only, "Read-only device");

        let storage = self.object_directory(true)?;
        let mut stage = tempfile::NamedTempFile::new_in(&storage)?;
        ensure!(
            io::copy(&mut rx.take(bytes), &mut stage)? == bytes,
            "Incomplete library"
        );
        stage.as_file().sync_all()?;
        ensure!(
            portable::verify(stage.path())?.content_sha256 == sha,
            "Wrong library digest"
        );

        // No SQLite write lock is held during the network transfer or logical
        // validation. Check access again and compare the current head atomically.
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (device, read_only) = authorize(&tx, token)?;
        ensure!(!read_only, "Read-only device");
        tx.execute_batch(LIBRARY_SCHEMA)?;
        let latest = tx.query_row(
            "SELECT seq,sha256,bytes,created_at_ms,device_id FROM library_snapshots ORDER BY seq DESC LIMIT 1",
            [],Snapshot::from_row).optional()?;
        let object = storage.join(format!("{sha}.tc"));
        if let Some(head) = &latest
            && head.sha256 == sha
        {
            ensure!(
                head.bytes == bytes as i64 && portable::verify(&object)?.content_sha256 == sha,
                "Stored snapshot no longer matches its receipt"
            );
            return Ok(latest.unwrap());
        }
        ensure!(
            latest.as_ref().map_or("empty", |s| s.sha256.as_str()) == base,
            "The reviewed library changed"
        );
        let sequence = latest.map_or(1, |s| s.sequence + 1);
        ensure!(sequence <= MAX_LIBRARIES as i64, "Snapshot limit reached");
        let receipt = Snapshot {
            sequence,
            sha256: sha.to_owned(),
            bytes: bytes as i64,
            created_at_ms: now_ms()?,
            device_id: device,
        };
        // A crash after publication but before COMMIT can leave the correct
        // object behind. Never reuse an unchecked or different existing file.
        match stage.persist_noclobber(&object) {
            Ok(_) => (),
            Err(err) if err.error.kind() == io::ErrorKind::AlreadyExists => {
                let file = portable::open_regular(&object)?;
                require_object(&file, bytes)?;
                ensure!(
                    portable::verify(&object)?.content_sha256 == sha,
                    "Unexpected stored object"
                );
            }
            Err(err) => return Err(err.error).context("Publish snapshot"),
        }
        File::open(&storage)?.sync_all()?;
        tx.execute("INSERT INTO library_snapshots(seq,sha256,bytes,created_at_ms,device_id) VALUES(?1,?2,?3,?4,?5)",
            params![receipt.sequence,receipt.sha256,receipt.bytes,receipt.created_at_ms,receipt.device_id])?;
        tx.commit()?;
        Ok(receipt)
    }

    pub(super) fn serve_object(&self, token: &str, server: &str, sha: &str) -> Result<(File, u64)> {
        ensure!(
            server == self.device_id && valid_digest(sha),
            "Invalid snapshot request"
        );
        let tx = self.db.unchecked_transaction()?;
        authorize(&tx, token)?;
        let bytes: i64 = tx.query_row(
            "SELECT bytes FROM library_snapshots WHERE sha256=?1",
            [sha],
            |r| r.get(0),
        )?;
        let bytes = u64::try_from(bytes)?;
        let file = self.stored_library(sha, bytes)?;
        tx.commit()?;
        Ok((file, bytes))
    }

    pub(super) fn stored_library(&self, sha: &str, bytes: u64) -> Result<File> {
        ensure!(valid_digest(sha), "Invalid stored snapshot ID");
        let path = self.object_directory(false)?.join(format!("{sha}.tc"));
        let file = portable::open_regular(&path)?;
        require_object(&file, bytes)?;
        Ok(file)
    }
}

fn require_object(file: &File, bytes: u64) -> Result<()> {
    let meta = file.metadata()?;
    ensure!(
        (1..=MAX_LIBRARY).contains(&bytes) && meta.is_file() && meta.len() == bytes,
        "Invalid stored object"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        ensure!(
            meta.nlink() == 1 && meta.mode() & 0o077 == 0,
            "Unsafe object permissions"
        );
    }
    Ok(())
}
