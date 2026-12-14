use anyhow::{Result, ensure};
use rusty_knowledge::journal::{Journal, https};
use std::io::{self, BufRead, IsTerminal, Read, Write};
use std::path::{Path, PathBuf};

pub(super) fn connect(
    journal: &mut Journal,
    origin: &str,
    receive_only: bool,
    browse_only: bool,
    expected: Option<&str>,
    ca: Option<PathBuf>,
    worker: Option<&Path>,
) -> Result<()> {
    let code = if expected.is_some() {
        ensure!(
            !io::stdin().is_terminal(),
            "For an interactive pairing, omit --code-stdin and --workspace"
        );
        let mut line = String::new();
        io::stdin().lock().take(129).read_line(&mut line)?;
        ensure!(line.len() <= 128, "Invalid pairing code");
        line
    } else {
        ensure!(
            io::stdin().is_terminal() && io::stderr().is_terminal(),
            "Use an interactive terminal or pipe a pairing code with --code-stdin --workspace NAME"
        );
        prompt_code()?
    };
    let ca = ca.or_else(https::configured_ca);
    let review =
        journal.preview_https(origin, &code, browse_only || receive_only, ca.as_deref())?;
    if let Some(name) = expected {
        ensure!(
            review.grant.workspace_id == name,
            "Wrong workspace; no access granted"
        );
    } else {
        let mode = if browse_only {
            "Browse online without publishing or downloading the journal. You can cache individual projects later."
        } else if review.grant.read_only {
            "Receive only. No local activity will be published."
        } else {
            "Receive history and publish new activity in approved folders. Previous local-only work stays here."
        };
        eprintln!(
            "Workspace: {} at {}\n{mode}",
            review.grant.workspace_id, review.origin
        );
        if !super::confirmed(false, "Connect this device?")? {
            eprintln!("Pairing canceled. No device grant created.");
            return Ok(());
        }
    }
    if browse_only {
        journal.pair_https_browse(&review, &code, ca.as_deref())
    } else {
        journal.pair_https(&review, &code, ca.as_deref(), worker)
    }
}

#[cfg(unix)]
pub(crate) fn prompt_code() -> Result<String> {
    use rustix::termios::{self, LocalModes, OptionalActions, Termios};
    struct Restore(Termios);
    impl Drop for Restore {
        fn drop(&mut self) {
            let _ = termios::tcsetattr(io::stdin(), OptionalActions::Now, &self.0);
            eprintln!();
        }
    }
    let saved = Restore(termios::tcgetattr(io::stdin())?);
    let mut hidden = saved.0.clone();
    hidden
        .local_modes
        .remove(LocalModes::ECHO | LocalModes::ICANON | LocalModes::ISIG);
    termios::tcsetattr(io::stdin(), OptionalActions::Now, &hidden)?;
    eprint!("One-time pairing code (hidden): ");
    io::stderr().flush()?;
    let mut code = String::new();
    for byte in io::stdin().lock().bytes() {
        match byte? {
            b'\r' | b'\n' => break,
            3 | 4 | 27 => anyhow::bail!("Pairing canceled"),
            8 | 127 => {
                code.pop();
            }
            b if code.len() < 128 => code.push(char::from(b)),
            _ => anyhow::bail!("Invalid pairing code"),
        }
    }
    Ok(code)
}

#[cfg(not(unix))]
pub(crate) fn prompt_code() -> Result<String> {
    anyhow::bail!("Provide a code using --code-stdin --workspace NAME on this platform")
}
