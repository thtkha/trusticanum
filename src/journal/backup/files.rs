use std::ffi::OsStr;
use std::fs::File;
use std::io::{self, Read};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result, ensure};
use rustix::fs::{
    AtFlags, Mode, OFlags, RenameFlags, mkdirat, open, openat, renameat_with, statat,
};

use super::{ROOT_MARKER, lower_hex};

/// Resolve every directory through a no-follow fd, then use relative
/// operations so a moved path cannot write backup bytes to a different mount.
pub(super) struct Dir(File);

const DIR_FLAGS: OFlags = OFlags::RDONLY
    .union(OFlags::DIRECTORY)
    .union(OFlags::NOFOLLOW)
    .union(OFlags::CLOEXEC);
const FILE_FLAGS: OFlags = OFlags::NOFOLLOW
    .union(OFlags::CLOEXEC)
    .union(OFlags::NONBLOCK);

impl Dir {
    pub(super) fn child(&self, name: impl AsRef<Path>) -> Result<Self> {
        let name = name.as_ref();
        Ok(Self(
            openat(&self.0, name, DIR_FLAGS, Mode::empty())
                .with_context(|| format!("Open backup directory {}", name.display()))?
                .into(),
        ))
    }

    pub(super) fn require_private(&self) -> Result<()> {
        ensure!(
            self.0.metadata()?.mode() & 0o077 == 0,
            "Backup directory must be private (0700)"
        );
        Ok(())
    }

    pub(super) fn same(&self, other: &Self) -> Result<bool> {
        let a = self.0.metadata()?;
        let b = other.0.metadata()?;
        Ok(a.dev() == b.dev() && a.ino() == b.ino())
    }

    pub(super) fn create(&self, name: &str) -> Result<File> {
        Ok(openat(
            &self.0,
            name,
            FILE_FLAGS | OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL,
            Mode::from_bits_truncate(0o600),
        )
        .with_context(|| format!("Create backup file {name}"))?
        .into())
    }

    fn read_opened(&self, name: &str) -> io::Result<File> {
        Ok(openat(&self.0, name, FILE_FLAGS | OFlags::RDONLY, Mode::empty())?.into())
    }

    pub(super) fn read(&self, name: &str) -> Result<File> {
        let file = self
            .read_opened(name)
            .with_context(|| format!("Open backup file {name}"))?;
        private_regular(&file)?;
        Ok(file)
    }

    pub(super) fn lock_file(&self, name: &str) -> Result<File> {
        let file: File = openat(
            &self.0,
            name,
            FILE_FLAGS | OFlags::RDWR | OFlags::CREATE,
            Mode::from_bits_truncate(0o600),
        )?
        .into();
        private_regular(&file)?;
        Ok(file)
    }

    pub(super) fn marker(&self) -> Result<Option<String>> {
        let file = match self.read_opened(ROOT_MARKER) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error).context("Open independent backup marker"),
        };
        private_regular(&file)?;
        let mut code = String::new();
        file.take(33).read_to_string(&mut code)?;
        ensure!(lower_hex(&code, 32), "Invalid independent backup marker");
        Ok(Some(code))
    }

    // Only the staging helpers use these kernel-created aliases. Every
    // operator-controlled input path is opened by directory() without symlinks.
    pub(super) fn fd_path(&self) -> PathBuf {
        PathBuf::from(format!("/proc/self/fd/{}", self.0.as_raw_fd()))
    }

    pub(super) fn staging(&self) -> Result<tempfile::TempDir> {
        Ok(tempfile::Builder::new()
            .prefix(".trusticanum-incomplete-")
            .permissions(std::fs::Permissions::from_mode(0o700))
            .tempdir_in(self.fd_path())?)
    }

    pub(super) fn publish(&self, staging: &OsStr, name: impl AsRef<Path>) -> Result<()> {
        renameat_with(
            &self.0,
            staging,
            &self.0,
            name.as_ref(),
            RenameFlags::NOREPLACE,
        )
        .context("Publish verified state without overwriting an existing directory")?;
        self.0.sync_all()?;
        Ok(())
    }
    pub(super) fn mkdir(&self, name: &str) -> Result<Self> {
        mkdirat(&self.0, name, Mode::from_bits_truncate(0o700))?;
        self.child(name)
    }

    pub(super) fn sync(&self) -> Result<()> {
        self.0.sync_all()?;
        Ok(())
    }

    pub(super) fn require_missing(&self, name: &OsStr) -> Result<()> {
        match statat(&self.0, name, AtFlags::SYMLINK_NOFOLLOW) {
            Ok(_) => anyhow::bail!("Restore target already exists; choose a fresh directory"),
            Err(rustix::io::Errno::NOENT) => Ok(()),
            Err(error) => Err(error).context("Check the restore target"),
        }
    }
}

pub(super) fn directory(path: &Path) -> Result<(PathBuf, Dir)> {
    let path: PathBuf = std::path::absolute(path)?.components().collect();
    let mut resolved = Dir(open("/", DIR_FLAGS, Mode::empty())?.into());
    for component in path.components() {
        match component {
            Component::RootDir => {}
            Component::Normal(name) => resolved = resolved.child(name)?,
            _ => anyhow::bail!("Use a directory without .. or symlinks"),
        }
    }
    Ok((path, resolved))
}

fn private_regular(file: &File) -> Result<()> {
    let meta = file.metadata()?;
    ensure!(
        meta.is_file() && meta.mode() & 0o077 == 0 && meta.nlink() == 1,
        "Expected a private regular backup file (0600), not a symlink or hard link"
    );
    Ok(())
}

pub(super) fn stage_name(staging: &tempfile::TempDir) -> Result<&OsStr> {
    staging
        .path()
        .file_name()
        .context("Missing staging directory")
}

pub(super) fn independent(
    root_path: &Path,
    root: &Dir,
    state_path: &Path,
    state: &Dir,
) -> Result<()> {
    ensure!(
        !root_path.starts_with(state_path) && !state_path.starts_with(root_path),
        "Backup destination must be outside the active server directory"
    );
    // Detect ordinary aliases such as a bind mount of one of the directories.
    // Whether the operator's destination is physically independent is an
    // operational requirement; a local process cannot certify that.
    for (path, other) in [(root_path, state), (state_path, root)] {
        for ancestor in path.ancestors() {
            ensure!(
                !directory(ancestor)?.1.same(other)?,
                "Backup destination overlaps the active server directory"
            );
        }
    }
    Ok(())
}

pub(super) fn assert_destination(path: &Path, old: &Dir, id: &str) -> Result<()> {
    let current = directory(path)?.1;
    ensure!(
        old.same(&current)? && current.marker()?.as_deref() == Some(id),
        "Backup destination changed during backup; check the independent mount"
    );
    Ok(())
}
