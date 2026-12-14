#![cfg(target_os = "linux")]

use std::fs::{self, DirBuilder, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use rusty_knowledge::journal::{Journal, backup, team::*};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

const WORKSPACE: &str = "team-backup-fixture";
const SHARED: &str = "team-history.jsonl";
const ARRIVALS: &str = "event-arrivals.bin";
const MANIFEST: &str = "manifest.json";

fn join(
    server: &mut Journal,
    project: &str,
    member: &str,
    role: Role,
    channel: Channel,
) -> Result<Joined> {
    let offer = server.team_invite(
        project,
        member,
        MemberKind::Person,
        role,
        channel,
        member,
        900,
    )?;
    assert_eq!(server.team_offer(&offer.code, channel)?, offer.offer);
    server.team_claim(&offer.code, channel, &offer.offer)
}

fn request(server: &mut Journal, joined: &Joined, action: Action) -> Result<Reply> {
    server.team_request(
        &joined.token,
        joined.grant.channel,
        Request {
            grant: joined.grant.clone(),
            action,
        },
    )
}

fn change(op: &str, title: &str, base: Option<&str>, resolves: Option<&str>) -> Action {
    Action::Write {
        operation_id: op.into(),
        base: base.map(ToOwned::to_owned),
        resolves: resolves.map(ToOwned::to_owned),
        content: Box::new(Content::Iteration {
            title: title.into(),
            summary: "Verify release".into(),
            references: vec![],
            open_work: vec![],
            verification: vec![],
        }),
        reviewed: None,
    }
}

fn write(server: &mut Journal, joined: &Joined, action: Action) -> Result<(Entry, bool)> {
    let Reply::Written {
        entry, replayed, ..
    } = request(server, joined, action)?
    else {
        anyhow::bail!("Expected a shared write");
    };
    Ok((*entry, replayed))
}

fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn private_dir(path: &Path) -> Result<()> {
    DirBuilder::new().mode(0o700).create(path)?;
    Ok(())
}

fn file(path: &Path, raw: &[u8]) -> Result<()> {
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?
        .write_all(raw)?;
    Ok(())
}

fn tampered_point(
    original: &Path,
    root: &Path,
    manifest: &Value,
    shared: Option<&[u8]>,
) -> Result<PathBuf> {
    private_dir(root)?;
    let raw = serde_json::to_vec(manifest)?;
    let dest = root.join(digest(&raw));
    private_dir(&dest)?;
    file(&dest.join(MANIFEST), &raw)?;
    for item in ["events.jsonl", ARRIVALS] {
        file(&dest.join(item), &fs::read(original.join(item))?)?;
    }
    if let Some(shared) = shared {
        file(&dest.join(SHARED), shared)?;
    }
    Ok(dest)
}

#[test]
fn shared_history_has_independent_coverage_and_no_restored_authority() -> Result<()> {
    let lab = tempfile::tempdir()?;
    let store = lab.path().join("point-store");
    private_dir(&store)?;
    let mut server = Journal::init(&lab.path().join("receiver"), WORKSPACE, vec![])?;
    server.prepare_server()?;
    let initial = server.backup(&store)?;
    let alice = join(
        &mut server,
        "shared",
        "alice",
        Role::Editor,
        Channel::Device,
    )?;
    let bob = join(&mut server, "shared", "bob", Role::Editor, Channel::Browser)?;
    let secret = join(
        &mut server,
        "separate",
        "separate-author",
        Role::Editor,
        Channel::Device,
    )?;
    let pending = server.team_invite(
        "shared",
        "pending",
        MemberKind::Agent,
        Role::Reader,
        Channel::Device,
        "fixture",
        900,
    )?;
    let legacy = server.pairing_code(true, 900)?;
    assert_eq!(
        server.backup(&store)?,
        initial,
        "Issuing credentials didn't change shared history"
    );
    let (version, _) = write(
        &mut server,
        &alice,
        change("new", "Original iteration", None, None),
    )?;
    let (current, _) = write(
        &mut server,
        &alice,
        change("edit", "Current iteration", Some(&version.key), None),
    )?;
    let stale = change("edit", "Stale branch", Some(&version.key), None);
    let (branch, replayed) = write(&mut server, &bob, stale.clone())?;
    assert!(!replayed && branch.conflict);
    assert_eq!(
        write(&mut server, &bob, stale.clone())?,
        (branch.clone(), true)
    );
    let (isolated, _) = write(
        &mut server,
        &secret,
        change("new", "Unrelated shared record", None, None),
    )?;
    let before = server.team_backup_coverage()?;
    assert_eq!(
        (before.team_versions, before.protected_team_versions),
        (4, 0)
    );
    let point = server.backup(&store)?;
    assert_ne!(
        point, initial,
        "An edit on the team plane must invalidate no-op backup"
    );
    assert_eq!(server.backup(&store)?, point);
    assert_eq!((point.events, point.snapshots), (0, 0));
    assert!(
        serde_json::to_value(&point)?.get("team_versions").is_none(),
        "Legacy protection would expose private team metadata"
    );
    let covered = server.team_backup_coverage()?;
    assert_eq!(
        (covered.team_versions, covered.protected_team_versions),
        (4, 4)
    );

    let old_point = store.join(&point.id);
    for filename in [MANIFEST, "events.jsonl", ARRIVALS, SHARED] {
        let bytes = fs::read(old_point.join(filename))?;
        for secret in [
            &alice.token,
            &bob.token,
            &secret.token,
            &pending.code,
            &legacy.code,
        ] {
            assert!(
                !bytes
                    .windows(secret.len())
                    .any(|window| window == secret.as_bytes())
            );
            let token_hash = digest(secret.as_bytes());
            assert!(
                !bytes
                    .windows(token_hash.len())
                    .any(|window| window == token_hash.as_bytes())
            );
        }
    }
    assert_eq!(backup::verify(&old_point)?, point);
    let target = lab.path().join("recovered");
    assert_eq!(backup::restore(&old_point, &target)?, point);
    let mut fresh = Journal::open(&target)?;
    assert_eq!(fresh.device_id(), server.device_id());
    fresh.prepare_server()?;
    assert_eq!(fresh.backup_point()?, None);
    let recovered = fresh.team_backup_coverage()?;
    assert_eq!(
        (recovered.team_versions, recovered.protected_team_versions),
        (4, 0)
    );
    assert!(fresh.team_members()?.is_empty());
    assert!(fresh.devices()?.is_empty());
    assert!(fresh.team_offer(&pending.code, Channel::Device).is_err());
    assert!(request(&mut fresh, &alice, Action::Status).is_err());
    assert!(request(&mut fresh, &bob, stale).is_err());
    let new = join(
        &mut fresh,
        "shared",
        "new-editor",
        Role::Editor,
        Channel::Device,
    )?;
    assert_ne!(new.grant.grant_id, alice.grant.grant_id);
    assert!(request(&mut fresh, &new, Action::Read { key: isolated.key }).is_err());
    let Reply::Read {
        entry: restored, ..
    } = request(
        &mut fresh,
        &new,
        Action::Read {
            key: branch.key.clone(),
        },
    )?
    else {
        anyhow::bail!("Expected the saved conflict");
    };
    assert_eq!(*restored, branch);
    let Reply::History { items, .. } = request(
        &mut fresh,
        &new,
        Action::History {
            record_id: version.record_id.clone(),
            offset: 0,
            snapshot: None,
        },
    )?
    else {
        anyhow::bail!("Expected shared history");
    };
    assert_eq!(items.len(), 3);
    assert!(items[0].conflict && items[0].unresolved == 1);
    let merge = change(
        "resolve",
        "Reviewed conflict",
        Some(&current.key),
        Some(&branch.key),
    );
    let (resolved, replayed) = write(&mut fresh, &new, merge.clone())?;
    assert!(!replayed && !resolved.conflict);
    assert_eq!(write(&mut fresh, &new, merge)?, (resolved, true));
    assert_eq!(fresh.team_backup_coverage()?.team_versions, 5);
    Ok(())
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ArchiveVersion {
    seq: i64,
    operation_id: String,
    request_hash: String,
    entry: Entry,
}

fn canonical(rows: &[ArchiveVersion]) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    for row in rows {
        serde_json::to_writer(&mut out, row)?;
        out.push(b'\n');
    }
    Ok(out)
}

fn update_sidecar(manifest: &Value, bytes: &[u8]) -> Value {
    let mut result = manifest.clone();
    result["team"]["bytes"] = bytes.len().into();
    result["team"]["sha256"] = digest(bytes).into();
    result
}

fn rehash(value: &mut ArchiveVersion) -> Result<()> {
    let entry = &mut value.entry;
    value.request_hash = digest(&serde_json::to_vec(&(
        "team-request-v1",
        &value.operation_id,
        &entry.base,
        &entry.resolves,
        &entry.content,
        Option::<&str>::None,
    ))?);
    entry.key = format!(
        "shared:{}",
        digest(&serde_json::to_vec(&(
            "team-version-v1",
            &entry.author,
            &entry.record_id,
            entry.created_at_ms,
            &entry.base,
            entry.conflict,
            &entry.resolves,
            &entry.content,
            &value.operation_id,
            &value.request_hash
        ))?)
    );
    Ok(())
}

#[test]
fn shared_payload_omissions_and_cross_scope_references_never_publish() -> Result<()> {
    let lab = tempfile::tempdir()?;
    let store = lab.path().join("point-store");
    private_dir(&store)?;
    let mut server = Journal::init(&lab.path().join("receiver"), WORKSPACE, vec![])?;
    server.prepare_server()?;
    let editor = join(
        &mut server,
        "shared",
        "member",
        Role::Editor,
        Channel::Device,
    )?;
    let other = join(
        &mut server,
        "isolated",
        "other",
        Role::Editor,
        Channel::Device,
    )?;
    let (isolated, _) = write(
        &mut server,
        &other,
        change("new", "Other scope", None, None),
    )?;
    write(
        &mut server,
        &editor,
        change("new", "Publish approved iteration", None, None),
    )?;
    let point = server.backup(&store)?;
    let original = store.join(&point.id);
    let manifest: Value = serde_json::from_slice(&fs::read(original.join(MANIFEST))?)?;
    assert_eq!(manifest["format"], 3);
    assert_eq!(manifest["state"]["team_through_sequence"], 2);
    let bytes = fs::read(original.join(SHARED))?;
    let rejected = |tag: &str, manifest: &Value, bytes: Option<&[u8]>| -> Result<()> {
        let path = tampered_point(&original, &lab.path().join(tag), manifest, bytes)?;
        let target = lab.path().join(format!("{tag}-rejected"));
        assert!(backup::verify(&path).is_err(), "{tag} passed verification");
        assert!(
            backup::restore(&path, &target).is_err(),
            "{tag} passed restore"
        );
        assert!(!target.exists(), "{tag} published partial data");
        Ok(())
    };
    rejected("missing-file", &manifest, None)?;
    let mut missing = manifest.clone();
    missing
        .as_object_mut()
        .context("Expected manifest object")?
        .remove("team");
    rejected("omitted-descriptor", &missing, Some(&bytes))?;
    let last = bytes[..bytes.len() - 1]
        .iter()
        .rposition(|b| *b == b'\n')
        .context("Expected two rows")?
        + 1;
    let prefix = &bytes[..last];
    rejected(
        "missing-tail",
        &update_sidecar(&manifest, prefix),
        Some(prefix),
    )?;
    let reversed = [&bytes[last..], prefix].concat();
    rejected(
        "wrong-order",
        &update_sidecar(&manifest, &reversed),
        Some(&reversed),
    )?;
    let mut modified = bytes.clone();
    let at = modified
        .windows(b"approved".len())
        .position(|value| value == b"approved")
        .unwrap();
    modified[at] = b'A';
    rejected("checksum", &manifest, Some(&modified))?;

    let mut rows: Vec<ArchiveVersion> = bytes
        .split(|b| *b == b'\n')
        .filter(|line| !line.is_empty())
        .map(serde_json::from_slice)
        .collect::<std::result::Result<_, _>>()?;
    let tail = &mut rows[1];
    let Content::Iteration { references, .. } = &mut tail.entry.content else {
        anyhow::bail!("Expected iteration");
    };
    references.push(isolated.key);
    rehash(tail)?;
    let cross_scope = canonical(&rows)?;
    rejected(
        "cross-scope",
        &update_sidecar(&manifest, &cross_scope),
        Some(&cross_scope),
    )?;

    let tail = &mut rows[1];
    let Content::Iteration { references, .. } = &mut tail.entry.content else {
        anyhow::bail!("Expected iteration");
    };
    references.clear();
    tail.entry.author.workspace_id = "other-world".into();
    rehash(tail)?;
    let foreign = canonical(&rows)?;
    rejected(
        "foreign-owner",
        &update_sidecar(&manifest, &foreign),
        Some(&foreign),
    )?;
    assert_eq!(
        backup::verify(&original)?,
        point,
        "The original remained unchanged"
    );
    Ok(())
}

#[test]
fn dedicated_server_refuses_local_team_client_credentials() -> Result<()> {
    let lab = tempfile::tempdir()?;
    let profile = lab.path().join("device");
    let mut device = Journal::init(&profile, WORKSPACE, vec![])?;
    let db = rusqlite::Connection::open(profile.join("journal.sqlite"))?;
    db.execute_batch("CREATE TABLE team_client (placeholder TEXT)")?;
    assert!(device.require_server().is_err());
    assert!(device.prepare_server().is_err());
    let path = lab.path().join("backup-target");
    private_dir(&path)?;
    assert!(device.backup(&path).is_err());
    let opted_in: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='https_access')",
        [],
        |row| row.get(0),
    )?;
    assert!(!opted_in);
    Ok(())
}
