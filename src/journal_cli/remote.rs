use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use rusty_knowledge::journal::Journal;
use serde_json::json;

use crate::print_json;

fn shell_word(path: &Path) -> Result<String> {
    let path = path
        .to_str()
        .context("use a UTF-8 executable and journal path")?;
    ensure!(
        !path.chars().any(char::is_control),
        "control characters are not supported in forced commands"
    );
    Ok(format!("'{}'", path.replace('\'', "'\\''")))
}

pub(super) fn grant(dir: &Path, device: &str, read_only: bool) -> Result<()> {
    let mut journal = Journal::open(dir)?;
    let executable = shell_word(&std::env::current_exe()?.canonicalize()?)?;
    let directory = shell_word(&dir.canonicalize()?)?;
    journal.grant(device, read_only)?;
    // First quote for the remote shell, then for authorized_keys. The key
    // itself stays with the administrator and is never read by this program.
    let command = format!("{executable} journal --dir {directory} serve --device {device}");
    let prefix = format!("restrict,command=\"{}\"", command.replace('"', "\\\""));
    print_json(&json!({"device_id":device,"read_only":read_only,"authorized_keys_prefix":prefix}))
}

pub(super) fn sync(dir: &Path, watch: bool, interval: u64) -> Result<()> {
    let mut journal = Journal::open(dir)?;
    if !watch {
        return print_json(&journal.sync()?);
    }
    let mut first = true;
    let mut offline = false;
    loop {
        ensure!(
            !journal.browse_only()?,
            "This device is browsing only. Reconnect without browse mode to sync all activity."
        );
        match journal.sync() {
            Ok(report) => {
                if first || offline || report.recovered > 0 || report.acknowledged > 0 {
                    print_json(&report)?;
                }
                offline = false;
            }
            Err(error) if !offline => {
                eprintln!("Sync unavailable; retrying every {interval}s: {error}");
                offline = true;
            }
            Err(_) => {}
        }
        first = false;
        std::thread::sleep(Duration::from_secs(interval));
    }
}
