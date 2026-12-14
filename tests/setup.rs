//! Device setup uses a real CLI and private XDG roots, never the tester's profile.
#![cfg(unix)]
use std::fs;
use std::io::Write;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::Result;
use rusty_knowledge::journal::Journal;
use rusty_knowledge::projects::{RecordInput, RecordKind};
use rusty_knowledge::workspace::Workspace;
use serde_json::{Value, json};

struct Device(tempfile::TempDir);

impl Device {
    fn new() -> Result<Self> {
        Ok(Self(tempfile::tempdir()?))
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.path().join(name)
    }

    fn command(&self) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_trusticanum"));
        cmd.current_dir(self.0.path())
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", self.0.path())
            .env("XDG_CONFIG_HOME", self.path("config"))
            .env("XDG_STATE_HOME", self.path("state"))
            .env("XDG_DATA_HOME", self.path("data"))
            .env("CODEX_HOME", self.path("codex"))
            .stdin(Stdio::null());
        cmd
    }

    fn run(&self, args: &[&str]) -> Result<Value> {
        let output = self.command().args(args).output()?;
        assert!(
            output.status.success(),
            "{args:?} {}",
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(serde_json::from_slice(&output.stdout)?)
    }

    fn activity(&self) -> Result<Value> {
        Ok(self.run(&["status"])?["activity"].clone())
    }
}

#[test]
fn status_is_idempotent_and_does_not_opt_in_or_start_workers() -> Result<()> {
    let d = Device::new()?;
    let status = d.activity()?;
    assert_eq!(status["workspace_id"], "personal");
    assert_eq!(status["workspace_pending"], true);
    assert_eq!(status["device_id"].as_str().unwrap().len(), 32);
    assert_eq!(status["events"], 0);
    assert_eq!(status["routes"], json!([]));
    for field in ["auto_sync", "sync_running", "codex_enabled"] {
        assert_eq!(status[field], false);
    }
    assert_eq!(status["integration"]["installed"], false);
    assert_eq!(status, d.activity()?);
    assert!(d.path("state/trusticanum/journal/journal.sqlite").is_file());
    assert!(
        !d.path("data").exists() && !d.path("codex").exists() && !d.path(".knowledge").exists()
    );
    Ok(())
}

#[test]
fn archive_cli_keeps_project_links_decisions_and_activity_without_granting_restore_consent()
-> Result<()> {
    let d = Device::new()?;
    let folder = d.path("project");
    fs::create_dir(&folder)?;
    let notes = folder.join("notes.md");
    fs::write(&notes, "# Kept in place\n")?;
    let ws = Workspace::init(&d.path("lib"))?;
    let project = ws.create_project_with_directory("Project", "", Some(&folder), None)?;
    let id = project.id.as_str();
    let document = ws.register_file(&notes, Some(&folder))?;
    ws.set_project_document(id, &document.id, true)?;
    let record = ws.record_project(
        id,
        RecordKind::Decision,
        RecordInput {
            title: "Keep deterministic artifacts".into(),
            summary: "Pin the chosen input.".into(),
            ..Default::default()
        },
        "Tester",
    )?;
    let db = d.path("lib/library.sqlite");
    let before = fs::read(&db)?;
    let preview = d.run(&["-L", "lib", "activity", "archive", id])?;
    assert_eq!(preview["applied"], false);
    assert_eq!(preview["project"]["id"], id);
    assert_eq!(preview["project"]["working_directory"], json!(folder));
    assert_eq!(fs::read(&db)?, before);
    assert!(!d.path("state").exists());
    let version = || {
        rusqlite::Connection::open(&db)?
            .pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))
    };
    let schema = version()?;
    d.run(&["-L", "lib", "activity", "on", id, "--apply"])?;
    let run = || {
        d.command()
            .current_dir(&folder)
            .args(["journal", "run", "--", "sh", "-c", "echo retained"])
            .output()
    };
    assert!(run()?.status.success());
    let event_id = d.activity()?["latest_event_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let applied = d.run(&["-L", "lib", "activity", "archive", id, "--apply"])?;
    assert_eq!(applied["applied"], true);
    let archived = Workspace::open(ws.root())?.get_project(id)?;
    assert_eq!(
        json!(archived.archived_at_ms),
        applied["project"]["archived_at_ms"]
    );
    assert!(archived.archived_at_ms.unwrap() > 0);
    assert_eq!(archived.working_directory, project.working_directory);
    assert_eq!(ws.list_project_documents(id)?[0].id, document.id);
    assert_eq!(
        ws.get_project_record(id, &record.id, Some(&record.version_id))?,
        record
    );
    assert_eq!(fs::read_to_string(&notes)?, "# Kept in place\n");
    assert!(!run()?.status.success());
    assert_eq!(
        d.run(&["journal", "show", &event_id])?["evidence"]["stdout"],
        "retained\n"
    );
    assert_eq!(
        d.run(&["-L", "lib", "activity"])?["projects"][0]["state"],
        "archived"
    );
    for args in [
        vec!["-L", "lib", "activity", "on", id, "--apply"],
        vec!["-L", "lib", "add", "project", "--apply"],
    ] {
        let failed = d.command().args(args).output()?;
        assert!(!failed.status.success());
        assert!(String::from_utf8_lossy(&failed.stderr).contains("archived project"));
    }
    let restore_preview = d.run(&["-L", "lib", "activity", "restore", id])?;
    assert_eq!(restore_preview["applied"], false);
    assert_eq!(ws.get_project(id)?, archived);
    let restored = d.run(&["-L", "lib", "activity", "restore", id, "--apply"])?;
    assert_eq!(restored["project"], serde_json::to_value(&project)?);
    assert_eq!(d.activity()?["routes"], json!([]));
    assert!(!run()?.status.success());
    assert_eq!(version()?, schema);
    Ok(())
}

#[test]
fn archive_neither_retires_manual_and_inherited_routes_nor_uses_a_stale_folder() -> Result<()> {
    let d = Device::new()?;
    let child = d.path("parent/child");
    let inherited = d.path("parent/inherited");
    let exact = d.path("separate");
    fs::create_dir_all(&child)?;
    fs::create_dir(&inherited)?;
    fs::create_dir(&exact)?;
    let ws = Workspace::init(&d.path("lib"))?;
    let device_dir = d.path("device");
    let mut device = Journal::open_or_setup(&device_dir)?;
    device.link(&d.path("parent"), Some("parent_route"))?;
    device.link(&child, None)?;
    device.link(&exact, Some("separate_route"))?;
    let child_project = ws.create_project_with_directory("Child", "", Some(&child), None)?;
    let inherited_project =
        ws.create_project_with_directory("Inherited", "", Some(&inherited), None)?;
    let exact_project = ws.create_project_with_directory("Separate", "", Some(&exact), None)?;
    let before = serde_json::to_value(device.status()?.routes)?;
    assert!(
        ws.set_project_archived_on_device(
            &exact_project.id,
            true,
            child.to_str(),
            Some(&device_dir)
        )
        .is_err()
    );
    assert_eq!(ws.get_project(&exact_project.id)?, exact_project);
    for project in [&child_project, &inherited_project, &exact_project] {
        let folder = project.working_directory.as_deref();
        let archived =
            ws.set_project_archived_on_device(&project.id, true, folder, Some(&device_dir))?;
        assert_eq!(
            ws.set_project_archived_on_device(&project.id, true, folder, Some(&device_dir))?,
            archived
        );
        assert_eq!(
            ws.set_project_archived_on_device(&project.id, false, folder, Some(&device_dir))?,
            *project
        );
    }
    assert_eq!(serde_json::to_value(device.status()?.routes)?, before);
    Ok(())
}

#[test]
fn archive_does_not_commit_when_recording_permission_cannot_be_checked() -> Result<()> {
    let d = Device::new()?;
    let folder = d.path("project");
    let broken_journal = d.path("broken");
    fs::create_dir(&folder)?;
    fs::create_dir(&broken_journal)?;
    fs::write(broken_journal.join("journal.sqlite"), "not a journal")?;
    let ws = Workspace::init(&d.path("lib"))?;
    let project = ws.create_project_with_directory("Project", "", Some(&folder), None)?;
    let failed = ws.set_project_archived_on_device(
        &project.id,
        true,
        folder.to_str(),
        Some(&broken_journal),
    );
    assert!(
        failed
            .unwrap_err()
            .to_string()
            .contains("project not archived")
    );
    assert_eq!(ws.get_project(&project.id)?, project);
    Ok(())
}

#[test]
fn recording_is_a_project_setting_not_another_copy_of_a_project() -> Result<()> {
    let d = Device::new()?;
    for folder in ["alpha", "beta"] {
        fs::create_dir(d.path(folder))?;
    }
    let ws = Workspace::init(&d.path("lib"))?;
    let a = ws.create_project_with_directory("Alpha", "", Some(&d.path("alpha")), None)?;
    let b = ws.create_project_with_directory("Beta", "", Some(&d.path("beta")), None)?;
    let activity = |opts: &[&str]| {
        let mut args = vec!["-L", "lib", "activity"];
        args.extend_from_slice(opts);
        d.run(&args)
    };
    assert_eq!(activity(&[])?["projects"][0]["state"], "off");
    let preview = activity(&["on", &a.id, &b.id])?;
    assert_eq!(preview["applied"], false);
    assert_eq!(preview["projects"].as_array().unwrap().len(), 2);
    assert_eq!(d.activity()?["routes"], json!([]));
    activity(&["on", &a.id, "--apply"])?;
    assert_eq!(d.activity()?["routes"].as_array().unwrap().len(), 1);
    let run = |project: &str| {
        d.command()
            .current_dir(d.path(project))
            .args(["journal", "run", "--", "sh", "-c", "echo fixture"])
            .output()
    };
    assert!(run("alpha")?.status.success());
    assert!(!run("beta")?.status.success());
    let history = d.activity()?;
    assert!(history["project_activity"][&a.id].is_i64());
    assert!(history["project_activity"][&b.id].is_null());
    assert_eq!(history["events"], 1);
    activity(&["off", &a.id, "--apply"])?;
    assert!(!run("alpha")?.status.success());
    assert_eq!(activity(&[])?["projects"][0]["state"], "off");
    assert_eq!(d.activity()?["events"], 1);
    assert_eq!(ws.list_projects()?.len(), 2);
    assert_eq!(fs::read_dir(d.path("alpha"))?.count(), 0);
    Ok(())
}

#[test]
fn multi_project_consent_rechecks_the_whole_selection_and_original_route() -> Result<()> {
    use rusty_knowledge::projects::ProjectApproval;
    let d = Device::new()?;
    let ws = Workspace::init(&d.path("lib"))?;
    let mut device = Journal::open_or_setup(&d.path("device"))?;
    let mut approved = Vec::new();
    for folder in ["alpha", "beta"] {
        let path = d.path(folder);
        fs::create_dir(&path)?;
        let project = ws.create_project_with_directory(folder, "", Some(&path), None)?;
        approved.push(ProjectApproval {
            project_id: project.id,
            path,
        });
    }
    let old = approved[1].path.clone();
    approved[1].path = d.path("alpha");
    assert!(ws.approve_projects(&mut device, &approved).is_err());
    assert!(device.status()?.routes.is_empty());
    approved[1].path = old;
    ws.approve_projects(&mut device, &approved)?;
    assert_eq!(device.status()?.routes.len(), 2);
    assert!(!device.revoke_approval(&approved[0].path, Some(&approved[1].project_id))?);
    assert_eq!(device.status()?.routes.len(), 2);
    Ok(())
}

#[test]
fn explicitly_named_070_device_and_policy_survive_in_place() -> Result<()> {
    let d = Device::new()?;
    let legacy = d.path("state/org.rustyknowledge.workspace/journal");
    let work = d.path("service");
    fs::create_dir(&work)?;
    let mut device = Journal::init(&legacy, "test", vec!["MY_API_KEY".into()])?;
    device.link(&work, Some("stable-id"))?;
    device.pause(true)?;
    let id = device.device_id().to_owned();
    drop(device);
    // 0.7.0 schema v2 predates the additive setup preferences.
    rusqlite::Connection::open(legacy.join("journal.sqlite"))?
        .execute_batch("DROP TABLE activity_settings;")?;
    let before = d.activity()?;
    assert_eq!(before["workspace_id"], "test");
    assert_eq!(before["workspace_pending"], false);
    assert_eq!(before["device_id"], id);
    assert_eq!(before["paused"], true);
    assert_eq!(before["redact_env"], json!(["MY_API_KEY"]));
    assert_eq!(before["routes"][0]["project_id"], "stable-id");
    assert_eq!(before["auto_sync"], false);
    let result = d.run(&["add", "service", "--apply"])?;
    assert_eq!(result["projects"][0]["project_id"], "stable-id");
    assert_eq!(d.activity()?, before);
    assert!(!d.path("state/trusticanum").exists());
    assert!(!d.path("codex").exists());
    Ok(())
}

#[test]
fn discovery_previews_only_visible_direct_children_and_unifies_projects() -> Result<()> {
    let d = Device::new()?;
    for subdir in ["Code/.private", "Code/alpha", "Code/with spaces/subdir"] {
        fs::create_dir_all(d.path(subdir))?;
    }
    fs::write(d.path("Code/README.md"), "# Index")?;
    symlink(d.path("Code/alpha"), d.path("Code/shortcut"))?;
    let preview = d.run(&["add", "Code", "--discover"])?;
    assert_eq!(preview["applied"], false);
    assert_eq!(
        preview["folders"],
        json!([d.path("Code/alpha"), d.path("Code/with spaces")])
    );
    assert!(!d.path("state").exists() && !d.path("data").exists());
    let applied = d.run(&["add", "Code", "--discover", "--apply"])?;
    assert_eq!(applied["applied"], true);
    assert_eq!(applied["projects"], d.activity()?["routes"]);
    let second = d.run(&["add", "Code/with spaces", "--apply"])?;
    assert_eq!(applied["projects"][1], second["projects"][0]);
    let lib = d.path("data/org.rustyknowledge.workspace/library");
    assert_eq!(d.run(&["status"])?["library_path"], json!(lib));
    let ws = Workspace::open(&lib)?;
    let projects = ws.list_projects()?;
    assert_eq!(projects.len(), 2);
    assert_eq!(projects[1].title, "with spaces");
    assert_eq!(projects[1].id, second["projects"][0]["project_id"]);
    assert_eq!(d.run(&["list"])?, json!([]));
    assert_eq!(fs::read_dir(d.path("Code/alpha"))?.count(), 0);
    assert_eq!(fs::read_dir(d.path("Code/with spaces"))?.count(), 1);
    assert!(!d.path(".knowledge").exists());
    // An unconfigured MCP process must not automatically expose every project.
    assert!(!d.command().arg("mcp").output()?.status.success());
    Ok(())
}

#[test]
fn explicit_and_legacy_libraries_take_precedence_over_the_user_default() -> Result<()> {
    let d = Device::new()?;
    fs::create_dir(d.path("tools"))?;
    let root = d.path("user-selected");
    let conf = d.path("config/org.rustyknowledge.workspace");
    fs::create_dir_all(&conf)?;
    fs::write(conf.join("library.json"), serde_json::to_vec(&root)?)?;
    assert_eq!(d.run(&["add", "tools"])?["library"], json!(root));
    let local = d.path(".knowledge");
    Workspace::init(&local)?;
    assert_eq!(d.run(&["add", "tools"])?["library"], json!(local));
    assert_eq!(
        d.run(&["--library", "other", "add", "tools"])?["library"],
        json!(d.path("other"))
    );
    assert!(!root.exists() && !d.path("other").exists() && !d.path("state").exists());
    Ok(())
}

#[test]
fn conflicting_batch_rolls_back_both_projects_and_permissions() -> Result<()> {
    let d = Device::new()?;
    let a = d.path("A");
    let b = d.path("B/private");
    fs::create_dir(&a)?;
    fs::create_dir_all(&b)?;
    let ws = Workspace::init(&d.path("library"))?;
    let mut device = Journal::open_or_setup(&d.path("device"))?;
    device.link(&d.path("B"), Some("existing"))?;
    device.link(&b, None)?;
    let selection = [a, b.clone()];
    assert!(ws.approve_project_folders(&mut device, &selection).is_err());
    assert!(ws.list_projects()?.is_empty());
    assert!(!device.revoke_approval(&b, None)?);
    let routes = device.status()?.routes;
    assert_eq!(routes.len(), 2);
    assert_eq!(routes[1].path, b);
    assert!(routes[1].project_id.is_none());
    Ok(())
}

#[test]
fn only_the_reviewed_directory_can_be_approved_and_consent_never_moves() -> Result<()> {
    let d = Device::new()?;
    let a = d.path("A");
    let b = d.path("B");
    fs::create_dir(&a)?;
    fs::create_dir(&b)?;
    let ws = Workspace::init(&d.path("library"))?;
    let dir = d.path("device");
    let mut device = Journal::open_or_setup(&dir)?;
    let project = ws.create_project_with_directory("Compiler", "", Some(&a), None)?;
    assert!(ws.approve_project(&mut device, &project.id, &b).is_err());
    assert!(device.status()?.routes.is_empty());
    ws.approve_project(&mut device, &project.id, &a)?;
    assert_eq!(
        device.status()?.routes[0].project_id.as_ref(),
        Some(&project.id)
    );
    let update =
        |path: &Path| ws.set_project_directory_on_device(&project.id, Some(path), None, Some(&dir));
    assert!(update(&d.path("missing")).is_err());
    update(&a)?;
    assert_eq!(device.status()?.routes.len(), 1);
    update(&b)?;
    assert!(device.status()?.routes.is_empty());
    assert!(ws.approve_project(&mut device, &project.id, &a).is_err());
    ws.approve_project(&mut device, &project.id, &b)?;
    ws.remove_project_on_device(&project.id, Some(&dir))?;
    assert!(device.status()?.routes.is_empty() && b.is_dir());
    // A manually managed route with a different ID is never implicitly removed.
    device.link(&a, Some("legacy"))?;
    let project = ws.create_project_with_directory("Compiler", "", Some(&a), None)?;
    ws.remove_project_on_device(&project.id, Some(&dir))?;
    assert_eq!(
        device.status()?.routes[0].project_id.as_deref(),
        Some("legacy")
    );
    Ok(())
}

#[test]
fn integration_is_reviewable_and_the_private_packaged_helper_records_outside_the_desktop()
-> Result<()> {
    let d = Device::new()?;
    let folder = d.path("first project");
    fs::create_dir(&folder)?;
    d.run(&["add", "first project", "--apply"])?;
    let preview = d.run(&["integrate", "codex"])?;
    assert_eq!(preview["applied"], false);
    assert!(!d.path("codex").exists() && d.activity()?["codex_enabled"] == false);
    d.run(&["integrate", "codex", "--apply"])?;
    let state = d.run(&["integrate", "codex", "--check"])?;
    let integration = &state["activity"]["integration"];
    assert_eq!(integration["installed"], true);
    assert!(integration["last_event_ms"].is_null());
    let device = Journal::open(&d.path("state/trusticanum/journal"))?;
    let bytes = fs::read(env!("CARGO_BIN_EXE_trusticanum-activity"))?;
    let helper = device.install_activity_helper(&bytes)?;
    assert_eq!(helper, device.install_activity_helper(&bytes)?);
    assert_eq!(fs::metadata(&helper)?.permissions().mode() & 0o777, 0o700);
    let mut child = Command::new(&helper)
        .env_clear()
        .env("TRUSTICANUM_CODEX_CAPTURE", device.device_id())
        .args(["journal", "--dir"])
        .arg(d.path("state/trusticanum/journal"))
        .arg("codex-hook")
        .current_dir(&folder)
        .stdin(Stdio::piped())
        .spawn()?;
    let input = json!({
        "session_id":"fixture", "turn_id":"test", "cwd":folder,
        "hook_event_name":"UserPromptSubmit", "prompt":"Check the build output."
    });
    child
        .stdin
        .take()
        .unwrap()
        .write_all(&serde_json::to_vec(&input)?)?;
    assert!(child.wait()?.success());
    let after = d.activity()?;
    assert!(after["integration"]["last_event_ms"].is_i64());
    let project = after["routes"][0]["project_id"].as_str().unwrap();
    assert_eq!(
        after["project_activity"][project],
        after["integration"]["last_event_ms"]
    );
    assert_eq!(after["events"], 1);
    d.run(&["integrate", "codex", "--remove"])?;
    let off = d.activity()?;
    assert_eq!(off["codex_enabled"], false);
    assert_eq!(off["integration"]["installed"], false);
    assert_eq!(off["events"], 1);
    Ok(())
}

#[test]
fn bundled_helper_does_not_trust_a_tampered_file_or_symlink() -> Result<()> {
    let d = Device::new()?;
    let device = Journal::open_or_setup(&d.path("device"))?;
    let image = b"stub";
    let dest = device.install_activity_helper(image)?;
    fs::write(&dest, b"edit")?;
    assert!(device.install_activity_helper(image).is_err());
    let outside = d.path("outside");
    fs::rename(&dest, &outside)?;
    fs::write(&outside, image)?;
    symlink(&outside, &dest)?;
    assert!(device.install_activity_helper(image).is_err());
    assert!(device.install_activity_helper(&[]).is_err());
    Ok(())
}
