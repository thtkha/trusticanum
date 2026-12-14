//! Small, headless companion embedded in the AppImage. A Codex command must
//! still work when the desktop has closed and its AppImage is unmounted.
use std::path::Path;

use anyhow::Result;
use rusty_knowledge::journal::{activity, integration};

fn main() -> Result<()> {
    if let Some(result) = activity::worker_if_requested() {
        return result;
    }
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    match args.as_slice() {
        [group, flag, dir, action]
            if group == "journal" && flag == "--dir" && action == "codex-hook" =>
        {
            integration::hook(Path::new(dir));
        }
        [group, flag, dir, action]
            if group == "journal" && flag == "--dir" && action == "claude-hook" =>
        {
            integration::claude::hook(Path::new(dir));
        }
        _ => anyhow::bail!("This is the Trusticanum activity helper, not the interactive CLI."),
    }
    Ok(())
}
