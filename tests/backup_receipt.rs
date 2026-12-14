use std::fs;
use std::os::unix::fs::DirBuilderExt;
use std::path::Path;
use std::process::{Command, Output};

use anyhow::Result;
use rusty_knowledge::journal::{Journal, backup::Point, team};
use serde_json::{Value, json};

fn server(home: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_trusticanum"));
    cmd.env_clear().env("HOME", home).arg("server");
    cmd
}

fn result(output: Output) -> Result<Value> {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(serde_json::from_slice(&output.stdout)?)
}

fn rejected(output: Output, diagnostic: &str) {
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains(diagnostic), "{stderr}");
}

#[test]
fn operator_verifies_exact_receipt_before_publishing_a_restored_server() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let path = temp.path();
    let mut journal = Journal::init(&path.join("server"), "release", vec![])?;
    journal.prepare_server()?;
    let backup_root = path.join("points");
    fs::DirBuilder::new().mode(0o700).create(&backup_root)?;
    let earlier = journal.backup(&backup_root)?;
    let invitation = journal.team_invite(
        "delivery",
        "fixture-editor",
        team::MemberKind::Person,
        team::Role::Editor,
        team::Channel::Device,
        "fixture-device",
        60,
    )?;
    let editor = journal.team_claim(&invitation.code, team::Channel::Device, &invitation.offer)?;
    journal.team_request(
        &editor.token,
        team::Channel::Device,
        team::Request {
            grant: editor.grant,
            action: team::Action::Write {
                operation_id: "new-iteration".into(),
                base: None,
                resolves: None,
                content: Box::new(team::Content::Iteration {
                    title: "Test restart".into(),
                    summary: "Verify all receipts after a restore.".into(),
                    references: vec![],
                    open_work: vec![],
                    verification: vec![],
                }),
                reviewed: None,
            },
        },
    )?;
    let current = journal.backup(&backup_root)?;
    assert_ne!(earlier.id, current.id);
    let point_path = backup_root.join(&current.id);
    let restored = path.join("replacement");

    // Nothing to do with the running server's state (or even an existing home).
    let clean_home = path.join("absent-home");
    let verify = |args: &[&str]| {
        server(&clean_home)
            .arg("verify")
            .arg(&point_path)
            .args(args)
            .output()
    };
    let restore = |args: &[&str]| {
        server(&clean_home)
            .arg("--dir")
            .arg(&restored)
            .arg("restore")
            .arg(&point_path)
            .args(args)
            .output()
    };
    let diagnostic = "does not match the expected backup receipt";
    rejected(verify(&["--expect", &earlier.id, "--details"])?, diagnostic);
    rejected(restore(&["--expect", &earlier.id])?, diagnostic);
    rejected(
        restore(&["--expect", "bad-sha"])?,
        "64 lowercase hexadecimal",
    );
    rejected(
        verify(&["--expect", "bad-sha"])?,
        "64 lowercase hexadecimal",
    );
    assert!(!restored.exists());
    assert!(!clean_home.exists());

    let plain = result(verify(&[])?)?;
    assert_eq!(plain, serde_json::to_value(&current)?);
    assert_eq!(result(verify(&["--expect", &current.id])?)?, plain);
    assert_eq!(
        result(verify(&["--expect", &current.id, "--details"])?)?,
        json!({
            "point": plain,
            "format_version": 3,
            "known_arrivals": 0,
            "unknown_arrivals": 0,
            "includes_team_history": true,
            "team_versions": 1
        }),
    );
    assert_eq!(
        serde_json::from_value::<Point>(result(restore(&["--expect", &current.id])?)?)?,
        current,
    );
    let replacement = Journal::open_read_only(&restored)?;
    assert_eq!(replacement.team_backup_coverage()?.team_versions, 1);
    assert!(replacement.team_members()?.is_empty());
    assert!(!clean_home.exists());

    // An honest receipt does not bypass actual payload integrity checks.
    let damaged_path = tempfile::tempdir_in(path)?;
    let damaged = damaged_path.path().join(&current.id);
    fs::DirBuilder::new().mode(0o700).create(&damaged)?;
    fs::copy(
        point_path.join("manifest.json"),
        damaged.join("manifest.json"),
    )?;
    fs::copy(
        point_path.join("events.jsonl"),
        damaged.join("events.jsonl"),
    )?;
    fs::copy(
        point_path.join("event-arrivals.bin"),
        damaged.join("event-arrivals.bin"),
    )?;
    let unwritten = path.join("unwritten");
    let output = server(&clean_home)
        .arg("--dir")
        .arg(&unwritten)
        .arg("restore")
        .arg(&damaged)
        .args(["--expect", &current.id])
        .output()?;
    rejected(output, "shared history");
    assert!(!unwritten.exists());
    Ok(())
}
