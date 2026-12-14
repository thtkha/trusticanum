use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};

use anyhow::Result;
use rusty_knowledge::{
    journal::{Evidence, Journal, Origin},
    workspace::Workspace,
};
use serde_json::Value;

const START: i64 = 1_767_225_600_000; // 2026-01-01 00:00:00 UTC
const END: i64 = START + 86_400_000;

struct TestWorkspace {
    tmp: tempfile::TempDir,
    projects: Vec<String>,
    device_id: String,
    keys: Vec<String>,
}

impl TestWorkspace {
    fn new() -> Result<Self> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        let library = Workspace::init(&root.join("library"))?;
        let mut journal = Journal::open_or_setup(&root.join("history"))?;
        let mut projects = Vec::new();
        for name in ["gateway", "billing"] {
            let folder = root.join(name);
            fs::create_dir(&folder)?;
            let project = library.create_project_with_directory(name, "", Some(&folder), None)?;
            library.approve_project(&mut journal, &project.id, &folder)?;
            projects.push(project.id);
        }
        let device_id = journal.device_id().to_owned();
        let mut keys = Vec::new();
        // A late submission falls at the very start of the selected date. One
        // entry at midnight of the following day must not cross the end bound.
        for (i, (name, at, session, detail)) in [
            ("gateway", END, "checkout", "deadline reached later"),
            (
                "billing",
                START + 250,
                "checkout",
                "deadline reached privately",
            ),
            ("gateway", START, "checkout", "deadline reached"),
            (
                "gateway",
                START + 500,
                "setup",
                "deadline reached during setup",
            ),
            ("gateway", START + 750, "checkout", "a different result"),
        ]
        .into_iter()
        .enumerate()
        {
            let pending = journal.prepare(
                &root.join(name),
                Origin::Record {
                    source_id: format!("result-{i}"),
                    source_sequence: None,
                    occurred_at_ms: Some(at),
                },
                session.into(),
                Some("operator".into()),
                &["verify".into()],
            )?;
            let receipt = journal.finish(
                pending,
                Evidence {
                    stderr: detail.into(),
                    exit_code: Some(23),
                    ..Default::default()
                },
            )?;
            keys.push(format!("event:{}", receipt.event_id));
        }
        Ok(Self {
            tmp,
            projects,
            device_id,
            keys,
        })
    }

    fn root(&self) -> &Path {
        self.tmp.path()
    }

    fn run(&self, cwd: PathBuf, args: &[&str]) -> Result<Output> {
        Ok(Command::new(env!("CARGO_BIN_EXE_trusticanum"))
            .env_clear()
            .env("HOME", self.root())
            .env("XDG_STATE_HOME", self.root().join("state"))
            .env("XDG_DATA_HOME", self.root().join("data"))
            .env("TRUSTICANUM_JOURNAL", self.root().join("history"))
            .env("TRUSTICANUM_LIBRARY", self.root().join("library"))
            .current_dir(cwd)
            .arg("timeline")
            .args(args)
            .output()?)
    }

    fn page(&self, cwd: PathBuf, args: &[&str]) -> Result<Value> {
        let output = self.run(cwd, args)?;
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let json: Value = serde_json::from_slice(&output.stdout)?;
        assert_eq!(json["action"], "timeline");
        Ok(json)
    }
}

fn keys(page: &Value) -> Vec<&str> {
    page["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|hit| hit["key"].as_str().unwrap())
        .collect()
}

#[test]
fn timeline_requires_scope_and_infers_only_its_current_project() -> Result<()> {
    let lab = TestWorkspace::new()?;
    let no_scope = lab.run(lab.root().into(), &[])?;
    assert!(!no_scope.status.success());
    assert!(String::from_utf8_lossy(&no_scope.stderr).contains("--project ID or --all"));
    let ambiguous_scope = lab.run(lab.root().into(), &["--all", "--project", &lab.projects[0]])?;
    assert!(!ambiguous_scope.status.success());

    let gateway = lab.page(lab.root().join("gateway"), &[])?;
    assert_eq!(
        keys(&gateway),
        [&lab.keys[0], &lab.keys[4], &lab.keys[3], &lab.keys[2]]
    );
    assert!(
        gateway["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|hit| hit["project_id"] == lab.projects[0])
    );
    let billing = lab.page(lab.root().into(), &["--project", &lab.projects[1]])?;
    assert_eq!(keys(&billing), [&lab.keys[1]]);
    let all = lab.page(lab.root().into(), &["--all"])?;
    assert_eq!(
        keys(&all),
        [
            &lab.keys[0],
            &lab.keys[4],
            &lab.keys[3],
            &lab.keys[1],
            &lab.keys[2]
        ]
    );
    Ok(())
}

#[test]
fn timeline_filters_before_paginating_and_marks_source_time() -> Result<()> {
    let lab = TestWorkspace::new()?;
    let filters = [
        "--all",
        "--since",
        "2026-01-01",
        "--until",
        "2026-01-02",
        "--source",
        "commands",
        "--device-id",
        &lab.device_id,
        "--session-id",
        "checkout",
        "--query",
        "DEADLINE REACHED",
        "--oldest-first",
        "--limit",
        "1",
    ];
    let first = lab.page(lab.root().into(), &filters)?;
    assert_eq!(keys(&first), [&lab.keys[2]]);
    assert_eq!(first["items"][0]["timestamp_ms"], START);
    assert_eq!(first["items"][0]["time_basis"], "occurred");
    assert_eq!(first["items"][0]["session_id"], "checkout");
    assert_eq!(first["items"][0]["device_id"], lab.device_id);
    assert_eq!(first["items"][0]["actor"], "operator");
    let cursor = first["next_cursor"].as_str().expect("next page");
    let second = lab.page(
        lab.root().into(),
        &[filters.as_slice(), &["--cursor", cursor]].concat(),
    )?;
    assert_eq!(keys(&second), [&lab.keys[1]]);
    assert!(second["next_cursor"].is_null());
    let re_scoped = lab.run(
        lab.root().into(),
        &[
            &["--project", &lab.projects[0], "--cursor", cursor][..],
            &filters[1..],
        ]
        .concat(),
    )?;
    assert!(
        !re_scoped.status.success(),
        "The cursor kept a broader scope"
    );
    assert!(String::from_utf8_lossy(&re_scoped.stderr).contains("cursor"));

    let start = START.to_string();
    let end = END.to_string();
    let ms_filters = [
        &["--all", "--since-ms", &start, "--until-ms", &end][..],
        &filters[5..],
    ]
    .concat();
    assert_eq!(
        first["items"],
        lab.page(lab.root().into(), &ms_filters)?["items"]
    );
    let ms = lab.page(
        lab.root().into(),
        &[
            "--all",
            "--since-ms",
            &start,
            "--until-ms",
            &end,
            "--source",
            "imports",
        ],
    )?;
    assert!(keys(&ms).is_empty());
    Ok(())
}

#[test]
fn timeline_rejects_malformed_dates_limits_and_cursors() -> Result<()> {
    let lab = TestWorkspace::new()?;
    for (flags, diagnostic) in [
        (vec!["--since", "2026-02-29"], "valid utc date"),
        (vec!["--since", "2026-01-01T00:00:00Z"], "yyyy-mm-dd"),
        (
            vec!["--since", "2026-01-01", "--since-ms", "1"],
            "cannot be used with",
        ),
        (vec!["--limit", "51"], "1..=50"),
        (vec!["--cursor", "bogus"], "cursor"),
    ] {
        let output = lab.run(lab.root().into(), &[&["--all"], flags.as_slice()].concat())?;
        assert!(!output.status.success(), "{flags:?} unexpectedly succeeded");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.to_lowercase().contains(diagnostic), "{stderr}");
    }
    Ok(())
}
