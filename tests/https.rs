//! Administrative and upgrade boundaries independent of networking.
//! See tests/recovery.rs for the separate loopback TLS and recovery tests.
use std::process::Command;

use anyhow::Result;
use rusty_knowledge::journal::{Journal, https};
use serde_json::Value;

#[test]
fn inspecting_a_named_legacy_device_does_not_make_it_an_https_receiver() -> Result<()> {
    let lab = tempfile::tempdir()?;
    let dir = lab.path().join("named-profile");
    let previous = Journal::init(&dir, "test", Vec::new())?;
    let device = previous.device_id().to_owned();
    drop(previous);
    let admin = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_trusticanum"))
            .env_clear()
            .env("HOME", lab.path())
            .args(["server", "--dir"])
            .arg(&dir)
            .args(args)
            .output()
    };
    let before = std::fs::read(dir.join("journal.sqlite"))?;
    let status: Value = serde_json::from_slice(&admin(&["status"])?.stdout)?;
    assert_eq!(status["server_id"], device);
    assert_eq!(status["https_enabled"], false);
    assert!(admin(&["devices"])?.status.success());
    assert_eq!(std::fs::read(dir.join("journal.sqlite"))?, before);
    assert!(!admin(&["pair"])?.status.success());
    assert!(!admin(&["adopt", "--workspace", "other"])?.status.success());
    assert!(admin(&["adopt", "--workspace", "test"])?.status.success());
    assert!(admin(&["pair", "--read-only"])?.status.success());
    assert_eq!(Journal::open_read_only(&dir)?.device_id(), device);
    Ok(())
}

#[test]
fn client_routes_and_pairing_secrets_cannot_become_server_status() -> Result<()> {
    let lab = tempfile::tempdir()?;
    let root = lab.path().join("state");
    let mut device = Journal::open_or_setup(&root)?;
    assert!(device.prepare_server().is_err());
    let mut receiver = Journal::init(&lab.path().join("dedicated"), "one", vec![])?;
    receiver.prepare_server()?;
    let code = receiver.pairing_code(false, 300)?;
    assert!(!serde_json::to_string(&receiver.status()?)?.contains(&code.code));
    assert!(receiver.devices()?.is_empty());
    assert!(https::canonical_origin("http://server/").is_err());
    let data = std::fs::read(receiver.status()?.directory.join("journal.sqlite"))?;
    let raw_code = code.code.replace('-', "");
    assert!(
        !data
            .windows(raw_code.len())
            .any(|part| part == raw_code.as_bytes())
    );
    Ok(())
}
