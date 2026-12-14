use std::fs::{File, OpenOptions, TryLockError};
use std::path::Path;

use anyhow::{Context, Result};

pub struct LibraryLock {
    _file: File,
}

impl LibraryLock {
    pub fn read(root: &Path) -> Result<Self> {
        let file = File::open(root.join("library.lock"))
            .with_context(|| format!("Open library lock in {}", root.display()))?;
        file.lock_shared().context("Acquire shared library lock")?;
        Ok(Self { _file: file })
    }

    pub fn write(root: &Path, initialize: bool) -> Result<Self> {
        if initialize {
            std::fs::create_dir_all(root)?;
        }
        let file = OpenOptions::new()
            .write(true)
            .create(initialize)
            .truncate(false)
            .open(root.join("library.lock"))
            .with_context(|| format!("Open library lock in {}", root.display()))?;
        file.lock().context("Acquire exclusive library lock")?;
        Ok(Self { _file: file })
    }

    pub(crate) fn try_write(root: &Path) -> Result<Option<Self>> {
        let file = OpenOptions::new()
            .write(true)
            .open(root.join("library.lock"))
            .with_context(|| format!("Open library lock in {}", root.display()))?;
        match file.try_lock() {
            Ok(()) => Ok(Some(Self { _file: file })),
            Err(TryLockError::WouldBlock) => Ok(None),
            Err(TryLockError::Error(error)) => Err(error).context("Acquire exclusive library lock"),
        }
    }
}
