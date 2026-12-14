#![cfg(target_os = "linux")]

use std::fs::{self, DirBuilder};
use std::io::{Cursor, Write};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::Result;
use rusqlite::{Connection, params};
use rusty_knowledge::journal::{Event, Evidence, Journal, Origin, backup};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

const WORKSPACE: &str = "kestrel.private";
const SECRET_KEY: &str = "BACKUP_TEST_LITERAL";
const SECRET: &str = "only-for-local-redaction-test";
const RECOVERY_DEVICE: &str = "39b51acbc84cf1f2c712817d017bdfd0";
const ARCHIVE: &str = "events.jsonl";
const MANIFEST: &str = "manifest.json";

struct Fixture {
    temp: tempfile::TempDir,
    state: PathBuf,
    storage: PathBuf,
    server: Journal,
    client: Journal,
    work: PathBuf,
}

impl Fixture {
    fn new() -> Result<Self> {
        let temp = tempfile::tempdir()?;
        let state = temp.path().join("receiver");
        let storage = temp.path().join("independent-backup");
        let work = temp.path().join("checkout");
        private_dir(&storage)?;
        fs::create_dir(&work)?;
        let mut client = Journal::init(&temp.path().join("writer"), WORKSPACE, vec![])?;
        client.link(&work, Some("kestrel"))?;
        let mut server = Journal::init(&state, WORKSPACE, vec![SECRET_KEY.into()])?;
        server.grant(client.device_id(), false)?;
        Ok(Self {
            temp,
            state,
            storage,
            server,
            client,
            work,
        })
    }

    fn path(&self, name: &str) -> PathBuf {
        self.temp.path().join(name)
    }

    fn capture(&mut self, message: &str) -> Result<Event> {
        let capture = self.client.prepare(
            &self.work,
            Origin::Run,
            "shell".into(),
            None,
            &["cargo".into(), "test".into()],
        )?;
        let receipt = self.client.finish(
            capture,
            Evidence {
                exit_code: Some(23),
                stderr: message.into(),
                ..Evidence::default()
            },
        )?;
        // Exercise the same archive input/validation as an operator migration.
        // Set the synthetic redaction value only for the isolated process.
        let mut bytes = Vec::new();
        self.client.export(None, &mut bytes)?;
        let mut child = Command::new(env!("CARGO_BIN_EXE_trusticanum"))
            .args(["journal", "--dir"])
            .arg(&self.state)
            .arg("import")
            .current_dir(self.temp.path())
            .env_clear()
            .env(SECRET_KEY, SECRET)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()?;
        child.stdin.take().unwrap().write_all(&bytes)?;
        let result = child.wait_with_output()?;
        assert!(result.status.success(), "{:?}", result.stderr);
        self.server.get(None, &receipt.event_id)
    }

    fn retain_library(&self, sequence: i64, data: &[u8], write_object: bool) -> Result<String> {
        let hash = format!("{:x}", Sha256::digest(data));
        let path = self.state.join("libraries");
        if !path.exists() {
            private_dir(&path)?;
        }
        let db = Connection::open(self.state.join("journal.sqlite"))?;
        db.execute_batch(
            "CREATE TABLE IF NOT EXISTS library_snapshots(
                seq INTEGER PRIMARY KEY,
                sha256 TEXT UNIQUE NOT NULL,
                bytes INTEGER NOT NULL,
                created_at_ms INTEGER NOT NULL,
                device_id TEXT NOT NULL
            )",
        )?;
        db.execute(
            "INSERT INTO library_snapshots VALUES (?1,?2,?3,100,?4)",
            params![sequence, hash, data.len() as i64, self.client.device_id()],
        )?;
        if write_object {
            private_file(&path.join(format!("{hash}.tc")), data)?;
        }
        Ok(hash)
    }
}

fn private_dir(path: &Path) -> Result<()> {
    DirBuilder::new().mode(0o700).create(path)?;
    Ok(())
}

fn private_file(path: &Path, bytes: &[u8]) -> Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?
        .write_all(bytes)?;
    Ok(())
}

fn eligible_points(root: &Path) -> Result<usize> {
    let entries = fs::read_dir(root)?.collect::<std::io::Result<Vec<_>>>()?;
    let dirs = entries.iter().filter(|entry| entry.path().is_dir());
    Ok(dirs.count())
}

fn receiver_fetch(journal: &mut Journal, device: &str) -> Result<Event> {
    let hello = json!({"hello": {"version":1,"workspace_id":WORKSPACE,"device_id":device}});
    let fetch = json!({"fetch":{"sequence":1}});
    let mut output = Vec::new();
    journal.serve(
        device,
        Cursor::new(format!("{hello}\n{fetch}\n")),
        &mut output,
    )?;
    let lines = String::from_utf8(output)?;
    let records = lines
        .lines()
        .map(serde_json::from_str)
        .collect::<Result<Vec<Value>, _>>()?;
    assert_eq!(records.len(), 2);
    assert_eq!(records[0]["ready"]["server_id"], journal.device_id());
    assert_eq!(records[1]["item"]["sequence"], 1);
    Ok(serde_json::from_value(records[1]["item"]["event"].clone())?)
}

#[test]
fn restores_exact_id_timeline_objects_policy_and_no_old_authority() -> Result<()> {
    let mut f = Fixture::new()?;
    let one = f.capture("manifest missing at 96 ms\n")?;
    let two = f.capture("changed retry behavior\n")?;
    let library_v1 = b"portable library object from before the API change";
    let library_v2 = b"portable library object after a different design";
    let hash1 = f.retain_library(1, library_v1, true)?;
    let hash2 = f.retain_library(2, library_v2, true)?;
    let server_id = f.server.device_id().to_owned();
    assert!(f.server.backup_point()?.is_none());
    f.server.pause(true)?;
    let saved = f.server.backup(&f.storage)?;
    assert_eq!(saved.events, 2);
    assert_eq!(saved.through_sequence, 2);
    assert_eq!(saved.snapshots, 2);
    assert_eq!(saved.library_sequence, 2);
    assert_eq!(saved.server_id, server_id);
    assert_eq!(saved.workspace_id, WORKSPACE);
    assert_eq!(f.server.backup_point()?, Some(saved.clone()));
    assert_eq!(
        f.server.backup(&f.storage)?,
        saved,
        "must skip unchanged state"
    );
    assert_eq!(eligible_points(&f.storage)?, 1);

    // Take the original receiver and checkout offline before recovery.
    let target = f.path("restored-on-clean-host");
    let unavailable = f.path("offline-serverside");
    fs::rename(&f.work, f.path("old-laptop"))?;
    drop(f.server);
    fs::rename(&f.state, &unavailable)?;
    let point_dir = f.storage.join(&saved.id);
    assert_eq!(backup::verify(&point_dir)?, saved);
    assert_eq!(backup::restore(&point_dir, &target)?, saved);
    let mut recovered = Journal::open(&target)?;
    let status = recovered.status()?;
    assert_eq!(status.device_id, server_id);
    assert_eq!(status.workspace_id, WORKSPACE);
    assert!(status.paused);
    assert_eq!(status.redact_env, vec![SECRET_KEY]);
    assert!(status.routes.is_empty());
    assert!(!status.codex_enabled);
    assert!(!recovered.automatic_sync()?);
    assert!(recovered.backup_point()?.is_none());
    assert!(recovered.devices()?.is_empty());
    assert!(receiver_fetch(&mut recovered, f.client.device_id()).is_err());
    recovered.grant(RECOVERY_DEVICE, true)?;
    assert_eq!(receiver_fetch(&mut recovered, RECOVERY_DEVICE)?, one);
    assert_eq!(recovered.get(None, &two.header.event_id)?, two);
    assert_eq!(status.events, 2);
    assert_eq!(fs::metadata(&target)?.permissions().mode() & 0o777, 0o700);
    assert_eq!(
        fs::read(target.join(format!("libraries/{hash1}.tc")))?,
        library_v1
    );
    assert_eq!(
        fs::read(target.join(format!("libraries/{hash2}.tc")))?,
        library_v2
    );
    let db = Connection::open(target.join("journal.sqlite"))?;
    let seq: i64 = db.query_row(
        "SELECT seq FROM events WHERE event_id=?1",
        [&two.header.event_id],
        |r| r.get(0),
    )?;
    assert_eq!(seq, 2);
    let old_upload_device: String = db.query_row(
        "SELECT device_id FROM library_snapshots WHERE seq=1",
        [],
        |r| r.get(0),
    )?;
    assert_eq!(
        old_upload_device,
        f.client.device_id(),
        "historical provenance, not a restored grant"
    );
    for name in [ARCHIVE, MANIFEST] {
        assert!(!fs::read_to_string(point_dir.join(name))?.contains(SECRET));
    }
    assert!(backup::restore(&point_dir, &target).is_err());
    Ok(())
}

#[test]
fn incomplete_new_object_cannot_replace_the_last_point() -> Result<()> {
    let mut f = Fixture::new()?;
    let _ = f.capture("old receipt")?;
    let first = f.server.backup(&f.storage)?;
    let second_event = f.capture("new receipt")?;
    let data = b"new library";
    let digest = f.retain_library(1, data, false)?;
    assert!(f.server.backup(&f.storage).is_err());
    assert_eq!(f.server.backup_point()?, Some(first.clone()));
    assert_eq!(backup::verify(&f.storage.join(&first.id))?, first);
    assert_eq!(eligible_points(&f.storage)?, 1);
    let expected_object = f.state.join(format!("libraries/{digest}.tc"));
    private_file(&expected_object, b"wrong bytes")?;
    assert!(f.server.backup(&f.storage).is_err());
    assert_eq!(eligible_points(&f.storage)?, 1);
    fs::write(&expected_object, data)?;
    let second = f.server.backup(&f.storage)?;
    assert_ne!(second.id, first.id);
    assert_eq!(second.through_sequence, 2);
    assert_eq!(second.library_sequence, 1);
    assert_eq!(eligible_points(&f.storage)?, 2);
    let new = f.path("server-2");
    backup::restore(&f.storage.join(&second.id), &new)?;
    assert_eq!(
        Journal::open_read_only(&new)?.get(None, &second_event.header.event_id)?,
        second_event
    );
    Ok(())
}

#[test]
fn mount_identity_and_no_follow_checks_refuse_unintended_destinations() -> Result<()> {
    let mut f = Fixture::new()?;
    let child = f.state.join("inside-active");
    private_dir(&child)?;
    assert!(f.server.backup(&child).is_err());
    assert!(f.server.backup(f.temp.path()).is_err());
    let alias = f.path("alias");
    symlink(f.temp.path(), &alias)?;
    assert!(f.server.backup(&alias.join("independent-backup")).is_err());
    let exposed = f.path("world-readable");
    fs::create_dir(&exposed)?;
    fs::set_permissions(&exposed, fs::Permissions::from_mode(0o755))?;
    assert!(f.server.backup(&exposed).is_err());
    assert!(f.server.backup_point()?.is_none());
    assert!(f.server.backup(&f.path("unnamed")).is_err());

    let saved = f.server.backup(&f.storage)?;
    let mounted_elsewhere = f.path("unmounted-archive");
    fs::rename(&f.storage, &mounted_elsewhere)?;
    private_dir(&f.storage)?;
    assert!(f.server.backup(&f.storage).is_err());
    assert_eq!(fs::read_dir(&f.storage)?.count(), 0);
    assert_eq!(backup::verify(&mounted_elsewhere.join(&saved.id))?, saved);
    assert_eq!(f.server.backup_point()?, Some(saved));
    assert!(
        Journal::open_or_setup(&f.path("client2"))?
            .backup(&f.storage)
            .is_err()
    );
    assert!(
        f.client.backup(&f.storage).is_err(),
        "a client with routes is not a dedicated receiver"
    );
    Ok(())
}

#[test]
fn tampered_point_and_objects_refuse_restore_without_clobbering_anything() -> Result<()> {
    let mut f = Fixture::new()?;
    f.capture("original failure")?;
    let digest = f.retain_library(1, b"original snapshot bytes", true)?;
    let saved = f.server.backup(&f.storage)?;
    let point = f.storage.join(&saved.id);
    let original = fs::read(point.join(ARCHIVE))?;
    let damaged: Vec<u8> = original
        .iter()
        .map(|b| if *b == b'f' { b'g' } else { *b })
        .collect();
    fs::write(point.join(ARCHIVE), &damaged)?;
    let target = f.path("never-published");
    assert!(backup::verify(&point).is_err());
    assert!(backup::restore(&point, &target).is_err());
    assert!(!target.exists());
    fs::write(point.join(ARCHIVE), &original)?;
    let file = point.join(format!("libraries/{digest}.tc"));
    let hidden = f.path("private-object");
    fs::rename(&file, &hidden)?;
    symlink(&hidden, &file)?;
    assert!(backup::verify(&point).is_err());
    assert!(backup::restore(&point, &target).is_err());
    assert!(!target.exists());
    fs::remove_file(&file)?;
    fs::hard_link(&hidden, &file)?;
    assert!(backup::verify(&point).is_err());
    fs::remove_file(&file)?;
    fs::rename(&hidden, &file)?;
    assert_eq!(backup::verify(&point)?, saved);
    symlink(f.path("absent"), &target)?;
    assert!(backup::restore(&point, &target).is_err());
    assert!(target.symlink_metadata()?.is_symlink());
    assert_eq!(eligible_points(&f.storage)?, 1);

    let manifest = fs::read(point.join(MANIFEST))?;
    fs::write(point.join(MANIFEST), [manifest.as_slice(), b"\n"].concat())?;
    assert!(backup::verify(&point).is_err());
    assert_eq!(f.server.backup_point()?, Some(saved));
    Ok(())
}

#[test]
fn failed_new_backup_must_not_fall_back_to_a_damaged_older_point() -> Result<()> {
    let mut f = Fixture::new()?;
    f.capture("first failure")?;
    let first = f.server.backup(&f.storage)?;
    f.capture("new failure with later receipt")?;
    // Missing source bytes prevent completing a new restore point. An intact
    // older point remains useful, but a damaged one must not count as coverage.
    f.retain_library(1, b"missing source", false)?;
    assert!(f.server.backup(&f.storage).is_err());
    let partial = output_json(admin(&f.state).arg("status"))?;
    assert_eq!(partial["library_sequence"], 1);
    assert_eq!(partial["unprotected_snapshots"], 1);
    assert_eq!(partial["unprotected_events"], 1);
    assert_eq!(partial["backup"]["id"], first.id);

    fs::write(f.storage.join(&first.id).join(ARCHIVE), b"damaged")?;
    assert!(f.server.backup(&f.storage).is_err());
    assert!(f.server.backup_point()?.is_none());
    let failed = output_json(admin(&f.state).arg("status"))?;
    assert_eq!(failed["unprotected_events"], 2);
    assert_eq!(failed["unprotected_snapshots"], 1);
    assert!(failed["backup"].is_null());
    assert_eq!(failed["last_verified_backup"]["id"], first.id);
    Ok(())
}

#[test]
fn unchanged_primary_can_replace_a_damaged_or_missing_restore_point() -> Result<()> {
    let mut f = Fixture::new()?;
    let event = f.capture("retained failure")?;
    let original = b"immutable original library snapshot";
    let digest = f.retain_library(1, original, true)?;
    let first = f.server.backup(&f.storage)?;
    let point_dir = f.storage.join(&first.id);
    let point_file = point_dir.join(format!("libraries/{digest}.tc"));
    let source_file = f.state.join(format!("libraries/{digest}.tc"));
    let damaged = vec![b'x'; original.len()];
    fs::write(&point_file, &damaged)?;
    assert!(backup::verify(&point_dir).is_err());

    // A replacement may not advance status until it is independently verified.
    fs::write(&source_file, &damaged)?;
    let problem = f.server.backup(&f.storage).expect_err("damaged primary");
    assert_eq!(
        f.server.backup_point()?,
        None,
        "A known-bad point gives no coverage; observed error: {problem:#}"
    );
    assert_eq!(f.server.last_verified_backup()?, Some(first.clone()));
    assert!(
        f.server
            .backup_problem()?
            .unwrap()
            .message
            .contains("no longer")
    );
    assert_eq!(eligible_points(&f.storage)?, 1);
    fs::write(&source_file, original)?;

    let second = f.server.backup(&f.storage)?;
    assert_ne!(second.id, first.id);
    assert_eq!(second.through_sequence, first.through_sequence);
    assert_eq!(second.library_sequence, first.library_sequence);
    assert_eq!(backup::verify(&f.storage.join(&second.id))?, second);
    assert_eq!(f.server.backup_point()?, Some(second.clone()));
    assert_eq!(
        fs::read(&point_file)?,
        damaged,
        "do not overwrite the old point"
    );
    assert_eq!(eligible_points(&f.storage)?, 2);
    assert_eq!(
        f.server.backup(&f.storage)?,
        second,
        "healthy points still deduplicate"
    );

    fs::rename(
        f.storage.join(&second.id),
        f.path("removed-from-backup-root"),
    )?;
    let third = f.server.backup(&f.storage)?;
    assert_ne!(third.id, second.id);
    assert_ne!(third.id, first.id);
    assert_eq!(third.through_sequence, first.through_sequence);
    assert_eq!(third.library_sequence, first.library_sequence);
    assert_eq!(f.server.backup_point()?, Some(third.clone()));
    let recovered = f.path("fresh-restoration");
    backup::restore(&f.storage.join(&third.id), &recovered)?;
    assert_eq!(
        Journal::open_read_only(&recovered)?.get(None, &event.header.event_id)?,
        event
    );
    assert_eq!(eligible_points(&f.storage)?, 2);
    Ok(())
}

fn admin(dir: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_trusticanum"));
    command.env_clear().args(["server", "--dir"]).arg(dir);
    command
}

fn output_json(command: &mut Command) -> Result<Value> {
    let result = command.output()?;
    assert!(
        result.status.success(),
        "operator command failed: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    Ok(serde_json::from_slice(&result.stdout)?)
}

#[test]
fn operator_can_verify_and_restore_without_a_live_server_or_old_credentials() -> Result<()> {
    let mut f = Fixture::new()?;
    let event = f.capture("operator backup rehearsal")?;
    output_json(admin(&f.state).args(["adopt", "--workspace", WORKSPACE]))?;
    let pairing = output_json(admin(&f.state).args(["pair", "--read-only"]))?;
    let secret = pairing["code"].as_str().unwrap();
    let before = output_json(admin(&f.state).arg("status"))?;
    assert!(before["backup"].is_null());
    assert_eq!(before["unprotected_events"], 1);
    assert_eq!(before["unprotected_snapshots"], 0);
    assert!(before["backup_problem"].is_null());
    assert!(!before.to_string().contains(secret));

    let refused = admin(&f.state)
        .args([
            "serve",
            "--cert",
            "unavailable.pem",
            "--key",
            "absent.pem",
            "--backup-to",
        ])
        .arg(&f.storage)
        .args(["--backup-interval", "1"])
        .output()?;
    assert!(!refused.status.success());
    assert_eq!(
        fs::read_dir(&f.storage)?.count(),
        0,
        "a failed listener must not start a worker"
    );
    let refused_interval = admin(&f.state)
        .args([
            "serve",
            "--cert",
            "no.pem",
            "--key",
            "no.pem",
            "--backup-interval",
            "1",
        ])
        .output()?;
    assert!(!refused_interval.status.success());
    assert!(String::from_utf8(refused_interval.stderr)?.contains("--backup-to"));

    let point = output_json(admin(&f.state).args(["backup", "--to"]).arg(&f.storage))?;
    let point_dir = f.storage.join(point["id"].as_str().unwrap());
    assert_eq!(point["through_sequence"], 1);
    let status = output_json(admin(&f.state).arg("status"))?;
    assert_eq!(status["backup"], point);
    assert_eq!(status["unprotected_events"], 0);
    assert_eq!(status["unprotected_snapshots"], 0);
    assert!(status["backup_problem"].is_null());
    assert!(!status.to_string().contains(secret));
    assert!(!fs::read_to_string(point_dir.join(MANIFEST))?.contains(secret));

    // Verification does not even need a valid HOME or an operator state path.
    let verified = output_json(
        Command::new(env!("CARGO_BIN_EXE_trusticanum"))
            .env_clear()
            .args(["server", "verify"])
            .arg(&point_dir),
    )?;
    assert_eq!(verified, point);
    let bad_destination = f.path("unavailable-offsite");
    let failed = admin(&f.state)
        .args(["backup", "--to"])
        .arg(&bad_destination)
        .output()?;
    assert!(!failed.status.success());
    assert!(failed.stdout.is_empty());
    let summary = output_json(admin(&f.state).arg("status"))?;
    assert_eq!(
        summary["backup"], point,
        "failure must not move the verified point"
    );
    assert!(summary["backup_problem"]["attempted_at_ms"].is_i64());
    assert!(!summary["backup_problem"].to_string().contains(secret));
    assert!(
        !summary["backup_problem"]
            .to_string()
            .contains("unavailable-offsite")
    );
    output_json(admin(&f.state).args(["backup", "--to"]).arg(&f.storage))?;
    assert!(output_json(admin(&f.state).arg("status"))?["backup_problem"].is_null());

    let new = f.path("replacement");
    let offline = f.path("old-server-offline");
    drop(f.server);
    fs::rename(&f.state, &offline)?;
    assert_eq!(
        output_json(admin(&new).arg("restore").arg(&point_dir))?,
        point
    );
    let status = output_json(admin(&new).arg("status"))?;
    assert_eq!(status["server_id"], point["server_id"]);
    assert_eq!(status["https_enabled"], true);
    assert_eq!(status["devices"], 0);
    assert!(status["backup"].is_null());
    assert!(status["backup_problem"].is_null());
    let restored = Journal::open_read_only(&new)?;
    assert_eq!(restored.get(None, &event.header.event_id)?, event);
    let db = Connection::open(new.join("journal.sqlite"))?;
    let count: i64 = db.query_row("SELECT count(*) FROM pairing_codes", [], |r| r.get(0))?;
    assert_eq!(count, 0, "unused old code must not survive restore");
    Ok(())
}

#[test]
fn automatic_backup_retries_when_independent_storage_returns_and_stops_with_owner() -> Result<()> {
    use std::thread;
    use std::time::{Duration, Instant};

    fn wait<T>(mut read: impl FnMut() -> Result<Option<T>>) -> Result<T> {
        let until = Instant::now() + Duration::from_secs(8);
        loop {
            if let Some(value) = read()? {
                return Ok(value);
            }
            assert!(
                Instant::now() < until,
                "backup worker did not reach expected state"
            );
            thread::sleep(Duration::from_millis(20));
        }
    }

    let mut f = Fixture::new()?;
    f.capture("first confirmed event")?;
    let interval = Duration::from_millis(100);
    assert!(backup::Scheduler::start(&f.server, f.storage.clone(), interval).is_err());
    assert_eq!(
        fs::read_dir(&f.storage)?.count(),
        0,
        "Never auto-enroll an unintended mount"
    );
    f.server.backup(&f.storage)?;
    let worker = backup::Scheduler::start(&f.server, f.storage.clone(), interval)?;
    let first = wait(|| f.server.backup_point())?;
    assert_eq!(first.through_sequence, 1);
    assert_eq!(backup::verify(&f.storage.join(&first.id))?, first);

    let independent = f.path("unavailable-mount");
    fs::rename(&f.storage, &independent)?;
    private_dir(&f.storage)?;
    f.capture("new receipt while backup destination unavailable")?;
    let failure = wait(|| f.server.backup_problem())?;
    assert!(
        failure
            .message
            .contains("Previous verified point unchanged")
    );
    assert_eq!(f.server.backup_point()?, Some(first.clone()));
    assert_eq!(
        fs::read_dir(&f.storage)?.count(),
        0,
        "do not fall through to local disk"
    );

    fs::rename(&f.storage, f.path("empty-fallback"))?;
    fs::rename(&independent, &f.storage)?;
    let second = wait(|| {
        Ok(f.server
            .backup_point()?
            .filter(|point| point.through_sequence == 2))
    })?;
    assert!(f.server.backup_problem()?.is_none());
    assert_eq!(backup::verify(&f.storage.join(&second.id))?, second);
    assert_eq!(eligible_points(&f.storage)?, 2);
    drop(worker);

    f.capture("this event has no active automatic backup worker")?;
    thread::sleep(interval * 3);
    assert_eq!(f.server.backup_point()?, Some(second));
    assert_eq!(eligible_points(&f.storage)?, 2);
    Ok(())
}
