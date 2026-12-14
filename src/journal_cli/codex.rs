use std::io;
use std::path::Path;

use anyhow::Result;

pub(super) use rusty_knowledge::journal::integration::hook;
use rusty_knowledge::journal::{Journal, integration};

#[derive(clap::Subcommand)]
pub(super) enum Action {
    /// Allow trusted Codex hooks to record in linked folders.
    Enable,
    /// Stop recording from Codex without editing its hook configuration.
    Disable,
    /// Merge Trusticanum into your user hooks.json and enable capture.
    Install,
    /// Disable capture and remove Trusticanum's matching hook entries.
    Uninstall,
    /// Print the hook configuration fragment without changing anything.
    Print,
    /// Diagnose the installed settings and latest observed local capture.
    Status,
}

pub(super) fn configure(dir: &Path, action: Action) -> Result<()> {
    if matches!(action, Action::Print) {
        let journal = Journal::open_read_only(dir)?;
        let fragment = integration::preview(&journal, &std::env::current_exe()?.canonicalize()?)?;
        serde_json::to_writer_pretty(io::stdout().lock(), &fragment)?;
        println!();
        return Ok(());
    }
    if matches!(action, Action::Status) {
        let journal = Journal::open_read_only(dir)?;
        return crate::print_json(&integration::inspect(&journal));
    }

    let journal = Journal::open(dir)?;
    match action {
        Action::Enable => {
            journal.set_codex_enabled(true)?;
            eprintln!("Codex capture enabled for linked folders when trusted hooks run.");
        }
        Action::Disable => {
            journal.set_codex_enabled(false)?;
            eprintln!("Codex capture disabled. Saved history is unchanged.");
        }
        Action::Install => {
            integration::install(&journal, &std::env::current_exe()?.canonicalize()?)?;
            eprintln!("Installed Trusticanum hooks in Codex user settings.");
            eprintln!("Restart Codex, then use /hooks to review and trust the four entries.");
        }
        Action::Uninstall => {
            integration::uninstall(&journal)?;
            eprintln!("Codex capture disabled; Trusticanum hook entries removed if present.");
        }
        Action::Print | Action::Status => unreachable!(),
    }
    Ok(())
}
