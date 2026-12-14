#![cfg(unix)]

use std::fs;
use std::os::unix::fs::symlink;
use std::path::Path;
use std::process::Command;

use anyhow::{Context, Result};
use rusty_knowledge::git_evidence::GitPin;
use rusty_knowledge::journal::{Evidence, Journal, Origin};
use rusty_knowledge::portable::{self, Policy};
use rusty_knowledge::workspace::Workspace;
use serde_json::{Value, json};

fn text(path: &Path) -> &str {
    path.to_str().expect("UTF-8 fixture path")
}

#[test]
fn disjoint_folders_share_project_evidence_without_sharing_capture_consent() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let path = |name: &str| temp.path().join(name);
    for folder in ["api", "jobs", "docs", "sibling"] {
        fs::create_dir(path(folder))?;
    }
    let workspace = Workspace::init(&path("library"))?;
    let id = workspace
        .create_project_with_directory("Checkout", "", Some(&path("api")), None)?
        .id;
    let mut device = Journal::open_or_setup(&path("device"))?;
    let add =
        |name: &str| workspace.add_project_folder(&id, &path(name), None, Some(&path("device")));
    assert_eq!(
        add("jobs")?.working_folders,
        [text(&path("api")), text(&path("jobs"))]
    );
    assert_eq!(add("jobs")?.working_folders.len(), 2);
    assert!(add("library").is_err());
    assert!(add("device").is_err());
    assert!(device.status()?.routes.is_empty());
    let workspace = Workspace::open(workspace.root())?; // old v9 database, read without migration
    workspace.approve_project(&mut device, &id, &path("api"))?;
    let prepare = |device: &Journal, name| {
        device.prepare(
            &path(name),
            Origin::Run,
            "session".into(),
            None,
            &["emit".into()],
        )
    };
    assert!(prepare(&device, "jobs").is_err()); // linking a sibling never inherits capture
    let capture = prepare(&device, "api")?;
    let first = device.finish(
        capture,
        Evidence {
            exit_code: Some(0),
            ..Evidence::default()
        },
    )?;
    workspace.approve_project(&mut device, &id, &path("jobs"))?;
    let prepare_jobs = prepare(&device, "jobs")?;
    let second = device.finish(
        prepare_jobs,
        Evidence {
            exit_code: Some(3),
            ..Evidence::default()
        },
    )?;
    let events = device.list(Some(&id), None, None, 10)?.events;
    assert_eq!(events.len(), 2);
    assert_eq!(events[0].header.event_id, second.event_id);
    assert_eq!(events[1].header.event_id, first.event_id);
    assert!(prepare(&device, "sibling").is_err());
    let legacy_expected = [text(&path("api")).to_owned()];
    assert!(
        workspace
            .set_project_archived_folders_on_device(
                &id,
                true,
                &legacy_expected,
                Some(&path("device"))
            )
            .is_err()
    );
    assert_eq!(device.status()?.routes.len(), 2);
    workspace.remove_project_folder_on_device(
        &id,
        text(&path("jobs")),
        None,
        Some(&path("device")),
    )?;
    assert!(
        !workspace
            .get_project(&id)?
            .working_folders
            .contains(&text(&path("jobs")).to_owned())
    );
    assert!(prepare(&device, "jobs").is_err());
    assert!(prepare(&device, "api").is_ok());
    assert_eq!(
        device.get(Some(&id), &second.event_id)?.evidence.exit_code,
        Some(3)
    );
    add("jobs")?;
    workspace.approve_project(&mut device, &id, &path("jobs"))?;
    device.link(&path("docs"), Some("manual-scope"))?;
    let review = workspace.get_project(&id)?.working_folders;
    let archived = workspace.set_project_archived_folders_on_device(
        &id,
        true,
        &review,
        Some(&path("device")),
    )?;
    assert!(archived.archived_at_ms.is_some());
    assert_eq!(archived.working_folders, review);
    assert!(prepare(&device, "api").is_err() && prepare(&device, "jobs").is_err());
    assert!(prepare(&device, "docs").is_ok());
    assert!(add("sibling").is_err());
    assert!(
        workspace
            .approve_project(&mut device, &id, &path("api"))
            .is_err()
    );
    workspace.set_project_archived_folders_on_device(&id, false, &review, Some(&path("device")))?;
    assert!(prepare(&device, "api").is_err() && prepare(&device, "jobs").is_err());
    assert_eq!(device.list(Some(&id), None, None, 10)?.events.len(), 2);
    assert!(path("jobs").is_dir());
    Ok(())
}

#[test]
fn browse_uses_reviewed_roots_and_portable_membership_has_no_local_paths() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let path = |name| temp.path().join(name);
    let a = path("portal");
    let b = path("payments");
    let c = path("unrelated");
    for (folder, content) in [
        (&a, "portal status"),
        (&b, "payments status"),
        (&c, "not part of this project"),
    ] {
        fs::create_dir(folder)?;
        fs::write(folder.join("status.md"), content)?;
    }
    let old_name = text(&a);
    let b_name = text(&b);
    let workspace = Workspace::init(&path("library"))?;
    let p = workspace.create_project_with_directory("Account UX", "", Some(&a), None)?;
    let unrelated = workspace.create_project_with_directory("Unrelated", "", Some(&c), None)?;
    symlink(&b, path("alias"))?;
    assert!(
        workspace
            .add_project_folder(&p.id, &path("alias"), None, None)
            .is_err()
    );
    assert!(workspace.add_project_folder(&p.id, &c, None, None).is_err());
    assert!(
        workspace
            .add_project_folder(&p.id, &b, Some(&a), None)
            .is_err()
    );
    workspace.add_project_folder(&p.id, &b, None, None)?;

    fs::create_dir(b.join("nested"))?;
    assert!(
        workspace
            .add_project_folder(&p.id, &b.join("nested"), None, None)
            .is_err()
    );
    assert_eq!(
        workspace.read_project_file(&p.id, "status.md", None)?.text,
        "portal status"
    );
    assert_eq!(
        workspace
            .read_project_file_at(&p.id, Some(b_name), "status.md", None)?
            .text,
        "payments status"
    );
    assert!(
        workspace
            .read_project_file_at(&p.id, Some(b_name), "status.md", Some(&a))
            .is_err()
    );
    assert!(
        workspace
            .read_project_file_at(&unrelated.id, Some(b_name), "status.md", None)
            .is_err()
    );
    symlink(c.join("status.md"), b.join("outside.md"))?;
    assert!(
        workspace
            .read_project_file_at(&p.id, Some(b_name), "outside.md", None)
            .is_err()
    );

    let first = workspace.register_file(&a.join("status.md"), None)?;
    let second = workspace.register_file(&b.join("status.md"), None)?;
    let other = workspace.register_file(&c.join("status.md"), None)?;
    let members = workspace.list_project_documents(&p.id)?;
    assert_eq!(members.len(), 2);
    assert!(members.iter().any(|d| d.id == first.id) && members.iter().any(|d| d.id == second.id));
    assert_eq!(
        workspace.list_project_documents(&unrelated.id)?[0].id,
        other.id
    );
    let archive = path("portable.tc");
    portable::export(workspace.root(), &Policy::default(), &archive)?;
    let bytes = fs::read(&archive)?;
    for name in [old_name, b_name] {
        assert!(
            !bytes
                .windows(name.len())
                .any(|part| part == name.as_bytes())
        );
    }
    fs::rename(&b, path("gone"))?;
    symlink(&c, &b)?;
    assert!(
        workspace
            .read_project_file_at(&p.id, Some(b_name), "status.md", None)
            .is_err()
    );
    portable::restore(&archive, &path("restored"))?;
    let restored = Workspace::open(&path("restored"))?;
    let remote_project = restored.get_project(&p.id)?;
    assert!(
        remote_project.working_directory.is_none() && remote_project.working_folders.is_empty()
    );
    let retained = restored.list_project_documents(&p.id)?;
    assert_eq!(retained.len(), 2);
    assert!(retained.iter().all(|d| d.source_path.is_none()));
    Ok(())
}

#[test]
fn cli_links_and_previews_explicit_recording_without_writing_in_any_project() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let path = |name| temp.path().join(name);
    let a = path("one");
    let b = path("two");
    fs::create_dir(&a)?;
    fs::create_dir(&b)?;
    let command = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_trusticanum"))
            .current_dir(temp.path())
            .env_clear()
            .env("HOME", temp.path())
            .env("PATH", "/usr/bin:/bin")
            .env("TRUSTICANUM_JOURNAL", path("journal"))
            .args(["--library", text(&path("library")), "projects"])
            .args(args)
            .output()
    };
    let response = |args: &[&str]| -> Result<Value> {
        let out = command(args)?;
        assert!(
            out.status.success(),
            "{args:?} {}",
            String::from_utf8_lossy(&out.stderr)
        );
        Ok(serde_json::from_slice(&out.stdout)?)
    };
    assert_eq!(response(&["create", "CLI", text(&a)])?["applied"], false);
    assert!(!path("library").exists());
    let created = response(&["create", "CLI", text(&a), "--apply"])?;
    let id = created["project"]["id"]
        .as_str()
        .context("created project ID")?;
    let workspace = Workspace::open(&path("library"))?;
    assert!(!path("journal").exists());
    assert!(
        !command(&["create", "Duplicate", text(&a), "--apply"])?
            .status
            .success()
    );
    assert_eq!(response(&["link", id, text(&b)])?["applied"], false);
    let linked = response(&["link", id, text(&b), "--apply"])?;
    assert_eq!(linked["project"]["working_folders"], json!([a, b]));
    assert!(!path("journal").join("journal.sqlite").exists());
    assert!(!command(&["on", id, "--apply"])?.status.success());
    assert_eq!(
        response(&["on", id, "--folder", text(&b)])?["applied"],
        false
    );
    response(&["on", id, "--folder", text(&b), "--apply"])?;
    let info = response(&[])?;
    assert_eq!(info["projects"][0]["folder_activity"][0]["approved"], false);
    assert_eq!(info["projects"][0]["folder_activity"][1]["approved"], true);
    response(&["off", id, "--folder", text(&b), "--apply"])?;
    response(&["unlink", id, text(&b), "--apply"])?;
    assert_eq!(workspace.get_project(id)?.working_folders, [text(&a)]);
    assert!(fs::read_dir(&a)?.next().is_none() && fs::read_dir(&b)?.next().is_none());
    Ok(())
}

#[test]
fn an_explicit_local_clone_is_suggested_without_adding_it() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let a = temp.path().join("old clone");
    let b = temp.path().join("new clone");
    let fake = temp.path().join("different clone");
    for (path, origin) in [
        (
            &a,
            "https://placeholder-token@git.example.invalid/unit/project.git",
        ),
        (&b, "git@git.example.invalid:unit/project"),
        (&fake, "git@git.example.invalid:unit/project-other"),
    ] {
        fs::create_dir(path)?;
        let git = |args: &[&str]| -> Result<()> {
            let result = Command::new("git")
                .arg("-C")
                .arg(path)
                .args(args)
                .env_clear()
                .env("PATH", "/usr/bin:/bin")
                .env("HOME", temp.path())
                .output()?;
            assert!(
                result.status.success(),
                "{}",
                String::from_utf8_lossy(&result.stderr)
            );
            Ok(())
        };
        git(&["init", "-q"])?;
        git(&["remote", "add", "origin", origin])?;
        if path == &b {
            fs::write(path.join("choice.txt"), "Keep queue pressure bounded\n")?;
            git(&["add", "choice.txt"])?;
            git(&[
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.invalid",
                "-c",
                "commit.gpgSign=false",
                "commit",
                "-qm",
                "Capture secondary repo rationale",
            ])?;
        }
    }
    let workspace = Workspace::init(&temp.path().join("lib"))?;
    let project = workspace.create_project_with_directory("Project", "", Some(&a), None)?;
    assert_eq!(
        workspace
            .suggest_projects_for_folder(&b)?
            .first()
            .context("project match")?
            .id,
        project.id,
    );
    assert!(workspace.suggest_projects_for_folder(&fake)?.is_empty());
    assert_eq!(
        workspace.get_project(&project.id)?.working_folders,
        [text(&a)]
    );
    assert_eq!(workspace.list_git_repositories(&project.id)?.len(), 1);
    workspace.add_project_folder(&project.id, &b, None, None)?;
    let repos = workspace.list_git_repositories(&project.id)?;
    assert_eq!(repos.len(), 2);
    assert!(repos.iter().all(|repo| repo.working_directory));
    let repo = repos
        .iter()
        .find(|repo| repo.path == text(&b))
        .context("secondary repository")?;
    let pinned = workspace.pin_git_evidence(
        &project.id,
        GitPin {
            repository_id: repo.id.clone(),
            revision: None,
            path: Some("choice.txt".into()),
            line_start: Some(1),
            line_end: Some(1),
        },
        Some(temp.path()),
    )?;
    assert_eq!(
        workspace
            .open_git_evidence(&project.id, &pinned.reference)?
            .text
            .as_deref(),
        Some("Keep queue pressure bounded\n"),
    );
    Ok(())
}
