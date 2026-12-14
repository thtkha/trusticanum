//! Programs installed by the OS must not load the AppImage's bundled libraries.
use std::ffi::{OsStr, OsString};
use std::path::Path;
use std::process::Command;

use anyhow::Result;

fn without_image(paths: &OsStr, app_dir: &Path) -> Result<OsString> {
    Ok(std::env::join_paths(std::env::split_paths(paths).filter(
        |entry| !entry.as_os_str().is_empty() && !entry.starts_with(app_dir),
    ))?)
}

pub fn command(program: impl AsRef<OsStr>) -> Result<Command> {
    let mut command = Command::new(program);
    if cfg!(target_os = "linux")
        && let Some(dir) = std::env::var_os("APPDIR")
    {
        let app_dir = Path::new(&dir);
        for name in [
            "PATH",
            "LD_LIBRARY_PATH",
            "XDG_DATA_DIRS",
            "GST_PLUGIN_SYSTEM_PATH",
        ] {
            if let Some(paths) = std::env::var_os(name) {
                let paths = without_image(&paths, app_dir)?;
                if paths.is_empty() {
                    command.env_remove(name);
                } else {
                    command.env(name, paths);
                }
            }
        }
        for name in [
            "GTK_DATA_PREFIX",
            "GSETTINGS_SCHEMA_DIR",
            "GI_TYPELIB_PATH",
            "GIO_MODULE_DIR",
            "GTK_EXE_PREFIX",
            "GTK_PATH",
            "GTK_IM_MODULE_FILE",
            "GDK_PIXBUF_MODULE_FILE",
        ] {
            if std::env::var_os(name).is_some_and(|value| Path::new(&value).starts_with(app_dir)) {
                command.env_remove(name);
            }
        }
    }
    Ok(command)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    #[test]
    fn host_paths_exclude_only_the_mounted_image_and_empty_components() -> Result<()> {
        let paths = OsStr::new("/tmp/image/usr/lib:/usr/lib::/tmp/image-other:/tmp/image/");
        assert_eq!(
            without_image(paths, Path::new("/tmp/image"))?,
            "/usr/lib:/tmp/image-other"
        );
        Ok(())
    }
}
