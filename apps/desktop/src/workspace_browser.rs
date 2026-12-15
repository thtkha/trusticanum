//! Open a reviewed HTTPS origin outside the WebView, with no application
//! credentials or launch parameters supplied by the workspace.
use std::process::Stdio;
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use rusty_knowledge::journal::https::canonical_origin;

pub(super) fn open(origin: &str) -> Result<()> {
    ensure!(
        canonical_origin(origin)? == origin,
        "Review the complete HTTPS workspace address first."
    );
    let program = if cfg!(target_os = "macos") {
        "open"
    } else if cfg!(target_os = "windows") {
        "explorer.exe"
    } else {
        "xdg-open"
    };
    let mut child = rusty_knowledge::host::command(program)?
        .arg(format!("{origin}/"))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .context("Open the workspace in your browser")?;
    // Some launchers wait for the browser to close. Report immediate launch
    // failure but don't keep the desktop UI waiting for the browser.
    for _ in 0..10 {
        if let Some(status) = child.try_wait()? {
            ensure!(
                status.success() || cfg!(target_os = "windows"),
                "The system could not open your browser."
            );
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}
