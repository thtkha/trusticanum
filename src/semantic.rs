#[cfg(feature = "inference")]
use std::fs::File;
use std::fs::Metadata;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use anyhow::{Context, Result};
use serde::Serialize;
use tempfile::NamedTempFile;

const MODEL: &str = "bge-small-en-v1.5-q8_0.gguf";
pub const MODEL_BYTES: u64 = 36_806_944;
pub const MODEL_SHA256: &str = "ec38e8da142596baa913124ae50550de284b6916bf59577ef2f0cb9660c2f514";

#[cfg(feature = "inference")]
// An addressable static keeps one copy across compilation units. A const
// reference can inline the entire 35 MiB file at several use sites.
pub(crate) static BUNDLED: &[u8; MODEL_BYTES as usize] =
    include_bytes!("../models/bge-small-en-v1.5-q8_0.gguf");

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(tag = "phase", rename_all = "snake_case")]
pub enum Progress {
    PreparingIndex,
    Indexing {
        completed: u64,
        total: u64,
        chunks_indexed: usize,
    },
}

#[derive(Debug, serde::Deserialize, PartialEq, Eq, Serialize)]
pub(crate) struct FileIdentity {
    bytes: u64,
    modified: SystemTime,
    #[cfg(unix)]
    file_change: (u64, u64, i64, i64),
}

impl FileIdentity {
    pub(crate) fn read(metadata: &Metadata) -> io::Result<Self> {
        Ok(Self {
            bytes: metadata.len(),
            modified: metadata.modified()?,
            #[cfg(unix)]
            file_change: {
                use std::os::unix::fs::MetadataExt;
                (
                    metadata.dev(),
                    metadata.ino(),
                    metadata.ctime(),
                    metadata.ctime_nsec(),
                )
            },
        })
    }
}

/// Read-only: never materialize a model during a query. An existing verified
/// 0.6.x copy can be reused regardless of its former opt-in setting.
pub fn model(root: &Path) -> Option<PathBuf> {
    let path = root.join("models").join(MODEL);
    verified(&path).ok().filter(|valid| *valid).map(|_| path)
}

#[cfg(not(feature = "inference"))]
fn verified(_: &Path) -> Result<bool> {
    Ok(false)
}

#[cfg(feature = "inference")]
fn verified(path: &Path) -> Result<bool> {
    use std::fs;
    use std::io::Read;
    use std::sync::{Mutex, OnceLock};

    use sha2::{Digest, Sha256};

    // Do not repeatedly hash the same 35 MiB file during status polling.
    // The fingerprint includes the inode and change time on Unix, so an
    // external model replacement does not inherit the previous verification.
    static LAST: OnceLock<Mutex<Option<(PathBuf, FileIdentity)>>> = OnceLock::new();
    let parent = path.parent().context("Embedding model directory")?;
    if !fs::symlink_metadata(parent).is_ok_and(|entry| entry.is_dir()) {
        return Ok(false);
    }
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_file() && metadata.len() == MODEL_BYTES => metadata,
        Ok(_) => return Ok(false),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error).context("Inspect the local embedding model"),
    };
    let identity = FileIdentity::read(&metadata)?;
    let cache = LAST.get_or_init(|| Mutex::new(None));
    let already_verified = cache
        .lock()
        .ok()
        .and_then(|last| {
            last.as_ref()
                .map(|(stored_path, stored)| stored_path == path && *stored == identity)
        })
        .unwrap_or(false);
    if already_verified {
        return Ok(true);
    }

    let file = File::open(path).context("Read the local embedding model")?;
    if FileIdentity::read(&file.metadata()?)? != identity {
        return Ok(false);
    }
    let mut sha256 = Sha256::new();
    let size = io::copy(&mut file.take(MODEL_BYTES + 1), &mut sha256)?;
    let actual = format!("{:x}", sha256.finalize());
    let unchanged = FileIdentity::read(&fs::symlink_metadata(path)?)? == identity;
    let valid = unchanged && size == MODEL_BYTES && actual == MODEL_SHA256;
    if valid && let Ok(mut last) = cache.lock() {
        *last = Some((path.to_owned(), identity));
    }
    Ok(valid)
}

#[cfg(not(feature = "inference"))]
pub(crate) fn install(_: &Path) -> Result<PathBuf> {
    anyhow::bail!("This build supports keyword search only")
}

/// Atomically install the compiled model bytes, never fetch a replacement over
/// the network. The caller serializes installs with the indexing job lock.
#[cfg(feature = "inference")]
pub(crate) fn install(root: &Path) -> Result<PathBuf> {
    use std::fs;

    use anyhow::ensure;
    use sha2::{Digest, Sha256};

    let models = root.join("models");
    let path = models.join(MODEL);
    ensure!(
        root.join("library.sqlite").is_file(),
        "Initialize the library before indexing"
    );
    if verified(&path)? {
        return Ok(path);
    }
    ensure!(
        format!("{:x}", Sha256::digest(BUNDLED)) == MODEL_SHA256,
        "The bundled embedding model failed its SHA-256 check"
    );
    fs::create_dir_all(&models).context("Create the library model directory")?;
    ensure!(
        fs::symlink_metadata(&models)?.is_dir(),
        "The model directory must not be a symlink"
    );
    write_atomic(&path, BUNDLED)?;
    Ok(path)
}

pub(crate) fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut file =
        NamedTempFile::new_in(path.parent().context("File requires a parent directory")?)?;
    file.write_all(bytes)?;
    file.as_file().sync_all()?;
    file.persist(path)
        .with_context(|| format!("Save {}", path.display()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(feature = "inference")]
    use std::fs;

    #[test]
    fn finding_a_model_does_not_install_it() -> Result<()> {
        let temp = tempfile::tempdir()?;
        assert!(model(temp.path()).is_none());
        assert!(!temp.path().join("models").exists());
        Ok(())
    }

    #[cfg(feature = "inference")]
    #[test]
    fn repairs_a_same_size_corruption_and_ignores_legacy_opt_out() -> Result<()> {
        use sha2::{Digest, Sha256};
        use std::io::{Seek, SeekFrom};

        let temp = tempfile::tempdir()?;
        let root = temp.path();
        let _library = crate::library::Library::init(root)?;
        fs::create_dir(root.join("models"))?;
        let path = root.join("models").join(MODEL);
        fs::write(root.join("models/semantic.json"), br#"{"enabled":false}"#)?;
        assert!(model(root).is_none());
        assert_eq!(install(root)?, path);
        assert_eq!(model(root), Some(path.clone()));

        // Change bytes without changing the model's length. An app restart or
        // a status check must not mistake a stale fingerprint for validation.
        let mut modified = fs::OpenOptions::new().write(true).open(&path)?;
        modified.seek(SeekFrom::Start(0))?;
        modified.write_all(b"oops")?;
        modified.sync_all()?;
        assert!(model(root).is_none());
        assert_eq!(install(root)?, path);
        let mut file = File::open(&path)?;
        let mut hash = Sha256::new();
        assert_eq!(io::copy(&mut file, &mut hash)?, MODEL_BYTES);
        assert_eq!(format!("{:x}", hash.finalize()), MODEL_SHA256);
        let installed = FileIdentity::read(&file.metadata()?)?;
        install(root)?;
        assert_eq!(installed, FileIdentity::read(&fs::metadata(&path)?)?);
        Ok(())
    }
}
