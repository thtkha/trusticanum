use std::path::Path;

use anyhow::Result;

use rusty_knowledge::journal::{Journal, integration::claude};

#[derive(clap::Subcommand)]
pub(super) enum Action {
    /// Allow previously configured Claude Code hooks to record in linked folders.
    Enable,
    /// Stop Claude Code capture without changing its settings.
    Disable,
    /// Merge Trusticanum into Claude Code user settings and enable capture.
    Install,
    /// Disable capture and remove just this device's matching hooks.
    Uninstall,
    /// Print the settings fragment and make no changes.
    Print,
    /// Show consent, installed hooks and last local observation.
    Status,
}

pub(super) fn configure(dir: &Path, action: Action) -> Result<()> {
    match action {
        Action::Print => crate::print_json(&claude::preview(
            &Journal::open_read_only(dir)?,
            &std::env::current_exe()?.canonicalize()?,
        )?),
        Action::Status => {
            let journal = Journal::open_read_only(dir)?;
            crate::print_json(&serde_json::json!({
                "enabled":journal.claude_enabled()?,
                "integration":claude::inspect(&journal)
            }))
        }
        action => {
            let journal = Journal::open(dir)?;
            match action {
                Action::Enable => journal.set_claude_enabled(true)?,
                Action::Disable => journal.set_claude_enabled(false)?,
                Action::Install => {
                    claude::install(&journal, &std::env::current_exe()?.canonicalize()?)?;
                    eprintln!(
                        "Restart Claude Code, inspect /hooks, and start a fresh session in an approved folder."
                    );
                }
                Action::Uninstall => claude::uninstall(&journal)?,
                _ => unreachable!(),
            }
            Ok(())
        }
    }
}
