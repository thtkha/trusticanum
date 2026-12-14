//! Managed Claude Code user hooks. See the upstream hook reference for the
//! event envelopes; capture does not execute Claude or inspect its credentials.
use std::io;
use std::path::Path;

use anyhow::{Context, Result, ensure};
use serde_json::Value;

use super::{
    CLAUDE_DEVICE_MARKER, Connector, IntegrationStatus, Registration, connector_home,
    hook::{MAX_HOOK_BYTES, bounded},
    inspect_connector, preview_connector, update_config,
};
use crate::journal::{Journal, assistant::known_receiver};

const CONNECTOR: Connector = Connector {
    name: "Claude Code",
    executable: "claude",
    home_var: "CLAUDE_CONFIG_DIR",
    home_basename: ".claude",
    config: "settings.json",
    hook: "claude-hook",
    marker: CLAUDE_DEVICE_MARKER,
    events: &[
        ("SessionStart", None),
        ("SessionEnd", None),
        ("UserPromptSubmit", None),
        ("PreToolUse", Some("^Bash$")),
        ("PostToolUse", Some("^Bash$")),
        ("PostToolUseFailure", Some("^Bash$")),
        ("Stop", None),
        ("StopFailure", None),
        ("Interrupt", None),
        ("CwdChanged", None),
        ("DirectoryAdded", None),
    ],
};

pub fn inspect(journal: &Journal) -> IntegrationStatus {
    inspect_connector(
        journal,
        &CONNECTOR,
        "Can't read the Claude Code hook settings safely. Review your user settings.json.",
        || journal.last_claude_event_ms(),
    )
}

pub fn install(journal: &Journal, executable: &Path) -> Result<()> {
    ensure!(
        !known_receiver(&journal.db)?,
        "Install assistant capture on a device, not on the workspace receiver"
    );
    let registration = Registration::new(journal, &CONNECTOR)?;
    let command = registration.command(executable)?;
    let home =
        connector_home(journal, &CONNECTOR, true)?.context("Cannot create Claude Code home")?;
    update_config(&home, &registration, Some(&command), |changed| {
        if changed {
            journal.clear_claude_observation()?;
        }
        journal.set_claude_enabled(true)
    })
}

pub fn uninstall(journal: &Journal) -> Result<()> {
    journal.set_claude_enabled(false)?;
    let registration = Registration::new(journal, &CONNECTOR)?;
    if let Some(home) = connector_home(journal, &CONNECTOR, false)? {
        update_config(&home, &registration, None, |_| {
            journal.set_claude_enabled(false)
        })?;
    }
    Ok(())
}

pub fn preview(journal: &Journal, executable: &Path) -> Result<Value> {
    preview_connector(journal, &CONNECTOR, executable)
}

pub fn hook(dir: &Path) {
    let data = bounded(io::stdin().lock(), MAX_HOOK_BYTES);
    if std::env::var_os("CLAUDE_CODE_REMOTE").is_some_and(|value| value == "true") {
        return;
    }
    let Ok(mut journal) = Journal::open(dir) else {
        return;
    };
    let marker = std::env::var_os(CLAUDE_DEVICE_MARKER);
    if marker.as_deref() != Some(std::ffi::OsStr::new(journal.device_id()))
        || journal.claude_enabled().ok() != Some(true)
    {
        return;
    }
    match data.and_then(|data| Ok(serde_json::from_slice(&data)?)) {
        Ok(input) => {
            if journal.capture_claude(input).ok() == Some(true) {
                journal.resume_after_capture();
            }
        }
        Err(_) => {
            let _ = journal.note_claude_gap();
        }
    }
}
