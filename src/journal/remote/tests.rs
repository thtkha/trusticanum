use std::io::Cursor;
use std::path::Path;

use anyhow::{Result, bail};

use super::protocol::{self, Reply, Request, Transport, VERSION};
use super::{ConnectMode, Journal};
use crate::journal::{Evidence, Origin, may_adopt_workspace};

// Real server transactions with a deterministic fault between COMMIT and ACK.
// No SSH daemon, network, fake receipt table, or in-memory database needed.
#[derive(Default, PartialEq, Eq)]
enum Fault {
    #[default]
    None,
    LoseAck,
    BadHash,
    StopSecondPull,
    NoDiscovery,
    DisableAfterTransfer(std::path::PathBuf),
}
struct Wire<'a> {
    server: &'a mut Journal,
    device: String,
    greeted: bool,
    fault: Fault,
    pushes: usize,
}

impl<'a> Wire<'a> {
    fn new(server: &'a mut Journal, client: &Journal) -> Self {
        Self {
            server,
            device: client.device_id().to_owned(),
            greeted: false,
            fault: Fault::None,
            pushes: 0,
        }
    }
}
impl Transport for Wire<'_> {
    fn exchange(&mut self, request: Request) -> Result<Reply> {
        if matches!(request, Request::Push(_)) {
            self.pushes += 1;
        }
        if self.fault == Fault::NoDiscovery && matches!(request, Request::Discover { .. }) {
            bail!("old receiver closed the connection")
        }
        let mut frame = vec![];
        protocol::write(&mut frame, &request)?;
        let decoded = protocol::read(&mut Cursor::new(frame))?.unwrap();
        let reply = self.server.respond(&self.device, self.greeted, decoded)?;
        self.greeted = true;
        match (&self.fault, &reply) {
            (Fault::DisableAfterTransfer(dir), Reply::Stored { .. } | Reply::Item { .. }) => {
                Journal::open(dir)?.disable_automatic_sync()?;
            }
            (Fault::LoseAck, Reply::Stored { .. }) => bail!("connection closed after commit"),
            (
                Fault::BadHash,
                Reply::Stored {
                    event_id, sequence, ..
                },
            ) => {
                return Ok(Reply::Stored {
                    event_id: event_id.clone(),
                    sequence: *sequence,
                    sha256: "wrong".into(),
                });
            }
            (Fault::StopSecondPull, Reply::Item { sequence: 2, .. }) => {
                bail!("interrupted recovery")
            }
            _ => {}
        }
        let mut frame = vec![];
        protocol::write(&mut frame, &reply)?;
        Ok(protocol::read(&mut Cursor::new(frame))?.unwrap())
    }
}

fn record(client: &mut Journal, cwd: &Path, text: &str) -> Result<String> {
    let capture = client.prepare(cwd, Origin::Run, "shell".into(), None, &["test".into()])?;
    Ok(client
        .finish(
            capture,
            Evidence {
                exit_code: Some(23),
                stderr: text.to_owned(),
                ..Default::default()
            },
        )?
        .event_id)
}

fn setup(dir: &Path) -> Result<(Journal, Journal)> {
    let mut server = Journal::init(&dir.join("server"), "demo", vec![])?;
    let mut client = Journal::init(&dir.join("client"), "demo", vec![])?;
    std::fs::create_dir(dir.join("work"))?;
    client.link(&dir.join("work"), Some("proj"))?;
    server.grant(client.device_id(), false)?;
    Ok((server, client))
}

fn bind(
    server: &mut Journal,
    client: &mut Journal,
    mode: ConnectMode,
    include: bool,
) -> Result<()> {
    let mut wire = Wire::new(server, client);
    client.bind_remote(&mut wire, "demo-host", include, mode)
}

fn discover(server: &mut Journal, client: &mut Journal, mode: ConnectMode) -> Result<()> {
    let mut wire = Wire::new(server, client);
    client.bind_workspace_remote(&mut wire, "demo-host", mode)
}

#[test]
fn stopping_automatic_sync_honors_in_flight_receipts_but_stops_the_batch() -> Result<()> {
    let d = tempfile::tempdir()?;
    let root = d.path();
    let (mut server, mut client) = setup(root)?;
    let mut wire = Wire::new(&mut server, &client);
    client.pair(
        &mut wire,
        "demo-host",
        false,
        ConnectMode::Default,
        Some(true),
    )?;
    assert!(client.automatic_sync()?);
    record(&mut client, &root.join("work"), "first")?;
    record(&mut client, &root.join("work"), "second")?;
    let mut wire = Wire::new(&mut server, &client);
    wire.fault = Fault::DisableAfterTransfer(root.join("client"));
    assert!(client.transfer_pass(&mut wire, "demo-host", true).is_err());
    assert_eq!(wire.pushes, 1);
    assert_eq!(server.status()?.events, 1);
    assert_eq!(client.sync_status()?.pending, 1);
    assert!(!client.automatic_sync()?);
    let mut wire = Wire::new(&mut server, &client);
    assert_eq!(client.transfer(&mut wire, "demo-host")?.acknowledged, 1);
    assert_eq!(server.status()?.events, 2);

    let mut reader = Journal::open_or_setup(&root.join("reader"))?;
    server.grant(reader.device_id(), true)?;
    let mut wire = Wire::new(&mut server, &reader);
    reader.pair(
        &mut wire,
        "demo-host",
        false,
        ConnectMode::Default,
        Some(true),
    )?;
    let mut wire = Wire::new(&mut server, &reader);
    wire.fault = Fault::DisableAfterTransfer(root.join("reader"));
    assert!(reader.transfer_pass(&mut wire, "demo-host", true).is_err());
    assert_eq!(reader.status()?.events, 0);
    assert!(!reader.automatic_sync()?);
    let mut wire = Wire::new(&mut server, &reader);
    assert_eq!(reader.transfer(&mut wire, "demo-host")?.recovered, 2);
    Ok(())
}

#[test]
fn authorized_discovery_adopts_workspace_preserves_identity_and_defaults_to_grant() -> Result<()> {
    let d = tempfile::tempdir()?;
    let root = d.path();
    let mut server = Journal::init(&root.join("server"), "engineering", vec![])?;
    let mut source = Journal::open_or_setup(&root.join("source"))?;
    let cwd = root.join("work");
    std::fs::create_dir(&cwd)?;
    source.link(&cwd, Some("proj"))?;
    let device = source.device_id().to_owned();
    let before = source.status()?.workspace_id;

    // Both the forced-command identity and an extant grant are required.
    assert!(discover(&mut server, &mut source, ConnectMode::Default).is_err());
    assert_eq!(source.status()?.workspace_id, before);
    server.grant(&device, false)?;
    let mut stale = Journal::open(&root.join("source"))?;
    let old_capture = stale.prepare(&cwd, Origin::Run, "shell".into(), None, &["test".into()])?;
    assert!(
        server
            .respond(
                &device,
                false,
                Request::Discover {
                    version: VERSION,
                    device_id: server.device_id().to_owned(),
                }
            )
            .is_err()
    );
    assert!(
        server
            .respond(
                &device,
                true,
                Request::Discover {
                    version: VERSION,
                    device_id: device.clone(),
                }
            )
            .is_err()
    );

    discover(&mut server, &mut source, ConnectMode::Default)?;
    let status = source.status()?;
    assert_eq!(status.workspace_id, "engineering");
    assert_eq!(status.device_id, device);
    assert_eq!(status.routes.len(), 1);
    assert_eq!(status.events, 0);
    assert!(!status.sync.receive_only);
    assert!(!may_adopt_workspace(&source.db)?);
    assert!(
        stale
            .finish(
                old_capture,
                Evidence {
                    exit_code: Some(23),
                    ..Default::default()
                }
            )
            .is_err()
    );
    // Neither a handle cached before pairing nor one of its captures can
    // mutate a project under the superseded workspace label.
    assert!(record(&mut stale, &cwd, "stale handle after pairing").is_err());
    assert!(stale.grant(server.device_id(), false).is_err());
    let id = record(&mut source, &cwd, "post-pairing evidence")?;
    assert_eq!(
        source
            .transfer(&mut Wire::new(&mut server, &source), "demo-host")?
            .acknowledged,
        1
    );

    let mut reader = Journal::open_or_setup(&root.join("reader"))?;
    server.grant(reader.device_id(), true)?;
    discover(&mut server, &mut reader, ConnectMode::Default)?;
    let status = reader.status()?;
    assert!(status.sync.receive_only && status.routes.is_empty());
    assert_eq!(status.workspace_id, "engineering");
    assert_eq!(
        reader
            .transfer(&mut Wire::new(&mut server, &reader), "demo-host")?
            .recovered,
        1
    );
    assert_eq!(reader.get(None, &id)?, source.get(None, &id)?);
    Ok(())
}

#[test]
fn discovery_does_not_change_explicit_or_nonempty_workspaces_and_old_hello_still_works()
-> Result<()> {
    let d = tempfile::tempdir()?;
    let root = d.path();
    let mut server = Journal::init(&root.join("server"), "engineering", vec![])?;
    let mut explicit = Journal::init(&root.join("explicit"), "test", vec![])?;
    let mut source = Journal::open_or_setup(&root.join("source"))?;
    let cwd = root.join("work");
    std::fs::create_dir(&cwd)?;
    source.link(&cwd, Some("proj"))?;
    let id = record(&mut source, &cwd, "private pre-pairing evidence")?;
    let workspace = source.status()?.workspace_id;
    for client in [&mut explicit, &mut source] {
        server.grant(client.device_id(), false)?;
        assert!(discover(&mut server, client, ConnectMode::Default).is_err());
        assert!(client.status()?.sync.remote_host.is_none());
    }
    assert_eq!(explicit.status()?.workspace_id, "test");
    assert_eq!(source.status()?.workspace_id, workspace);
    assert_eq!(source.delivery_of(&id)?, "local_only");
    assert_eq!(server.status()?.events, 0);

    let mut blank = Journal::open_or_setup(&root.join("blank"))?;
    server.grant(blank.device_id(), true)?;
    let mut wire = Wire::new(&mut server, &blank);
    wire.fault = Fault::NoDiscovery;
    let error = blank
        .bind_workspace_remote(&mut wire, "demo-host", ConnectMode::Default)
        .unwrap_err();
    assert!(error.to_string().contains("0.7.0 receiver"));
    assert!(may_adopt_workspace(&blank.db)?);
    assert!(blank.status()?.sync.remote_host.is_none());

    let mut matching = Journal::init(&root.join("matching"), "engineering", vec![])?;
    server.grant(matching.device_id(), false)?;
    let mut wire = Wire::new(&mut server, &matching);
    wire.fault = Fault::NoDiscovery;
    matching.bind_workspace_remote(&mut wire, "demo-host", ConnectMode::Default)?;
    assert_eq!(
        matching.status()?.sync.remote_host.as_deref(),
        Some("demo-host")
    );
    Ok(())
}

#[test]
fn discovery_rechecks_adoption_after_handshake_before_pinning() -> Result<()> {
    struct Race<'a> {
        wire: Wire<'a>,
        append: Option<Box<dyn FnOnce() -> Result<()>>>,
    }
    impl Transport for Race<'_> {
        fn exchange(&mut self, request: Request) -> Result<Reply> {
            let reply = self.wire.exchange(request)?;
            if let Some(append) = self.append.take() {
                append()?;
            }
            Ok(reply)
        }
    }

    let d = tempfile::tempdir()?;
    let root = d.path();
    let mut server = Journal::init(&root.join("server"), "engineering", vec![])?;
    let dir = root.join("source");
    let mut source = Journal::open_or_setup(&dir)?;
    let cwd = root.join("work");
    std::fs::create_dir(&cwd)?;
    source.link(&cwd, Some("proj"))?;
    let before = source.status()?.workspace_id;
    server.grant(source.device_id(), false)?;
    let mut stale = Journal::open(&dir)?;
    let mut race = Race {
        wire: Wire::new(&mut server, &source),
        append: Some(Box::new(move || {
            record(&mut stale, &cwd, "arrived during discovery")?;
            Ok(())
        })),
    };
    assert!(
        source
            .bind_workspace_remote(&mut race, "demo-host", ConnectMode::Default)
            .is_err()
    );
    let status = source.status()?;
    assert_eq!(status.workspace_id, before);
    assert_eq!(status.events, 1);
    assert!(status.sync.remote_host.is_none());
    assert_eq!(race.wire.server.status()?.events, 0);
    Ok(())
}

#[test]
fn lost_receipt_restarts_both_devices_and_replays_once_then_recovers_without_checkout() -> Result<()>
{
    let d = tempfile::tempdir()?;
    let root = d.path();
    let (mut server, mut source) = setup(root)?;
    let work = root.join("work");
    let private = record(&mut source, &work, "local only")?;
    bind(&mut server, &mut source, ConnectMode::Default, false)?;
    let first = record(&mut source, &work, "error:\n  😓 åäö 🦀")?;
    let second = record(&mut source, &work, "error:\n  😓 åäö 🦀")?;
    assert_ne!(first, second);
    let mut wire = Wire::new(&mut server, &source);
    wire.fault = Fault::LoseAck;
    assert!(source.transfer(&mut wire, "demo-host").is_err());
    assert_eq!(source.status()?.sync.pending, 2);
    assert_eq!(server.status()?.events, 1);
    drop((source, server));
    let mut server = Journal::open(&root.join("server"))?;
    let mut source = Journal::open(&root.join("client"))?;
    let mut wire = Wire::new(&mut server, &source);
    let report = source.transfer(&mut wire, "demo-host")?;
    assert_eq!((report.acknowledged, report.pending), (2, 0));
    assert_eq!(source.delivery_of(&private)?, "local_only");
    assert_eq!(
        source.status()?.sync.last_confirmed_event_id,
        Some(second.clone())
    );
    assert_eq!(server.status()?.events, 2);
    assert_eq!(server.status()?.evidence_sets, 1);
    let expected = source.get(None, &second)?;
    drop(source);
    // Only the server and a blank receiver remain available at these paths.
    std::fs::rename(root.join("client"), root.join("offline"))?;
    std::fs::rename(&work, root.join("offline-work"))?;
    let mut fresh = Journal::init(&root.join("fresh"), "demo", vec![])?;
    server.grant(fresh.device_id(), true)?;
    bind(&mut server, &mut fresh, ConnectMode::Default, false)?;
    let mut wire = Wire::new(&mut server, &fresh);
    wire.fault = Fault::StopSecondPull;
    assert!(fresh.transfer(&mut wire, "demo-host").is_err());
    assert_eq!(fresh.status()?.events, 1);
    assert_eq!(fresh.delivery_of(&first)?, "confirmed");
    drop(fresh);
    let mut fresh = Journal::open(&root.join("fresh"))?;
    let mut wire = Wire::new(&mut server, &fresh);
    assert_eq!(fresh.transfer(&mut wire, "demo-host")?.recovered, 1);
    let status = fresh.status()?;
    assert!(status.routes.is_empty() && status.sync.receive_only);
    assert_eq!(status.projects, vec!["proj"]);
    assert_eq!(fresh.get(Some("proj"), &second)?, expected);
    assert!(fresh.get(None, &private).is_err());
    Ok(())
}

#[test]
fn bad_ack_and_missing_redaction_policy_never_confirm_and_revocation_is_immediate() -> Result<()> {
    let d = tempfile::tempdir()?;
    let (mut server, mut client) = setup(d.path())?;
    bind(&mut server, &mut client, ConnectMode::Default, false)?;
    let id = record(&mut client, &d.path().join("work"), "trusticanum")?;
    for variable in ["TRUSTICANUM_TEST_MISSING_32A51F9D", "CARGO_PKG_NAME"] {
        client.redact_env = vec![variable.to_owned()];
        let mut wire = Wire::new(&mut server, &client);
        assert!(client.transfer(&mut wire, "demo-host").is_err());
        assert_eq!(wire.pushes, 0);
    }
    client.redact_env.clear();
    let mut wire = Wire::new(&mut server, &client);
    wire.fault = Fault::BadHash;
    assert!(client.transfer(&mut wire, "demo-host").is_err());
    assert_eq!(client.delivery_of(&id)?, "pending");
    let mut changed = client.get(None, &id)?;
    changed.evidence.stderr = "modified".into();
    assert!(wire.exchange(Request::Push(Box::new(changed))).is_err());
    wire.server.revoke(&wire.device)?;
    assert!(wire.exchange(Request::Fetch { sequence: 1 }).is_err());
    assert!(
        wire.exchange(Request::Push(Box::new(client.get(None, &id)?)))
            .is_err()
    );
    assert_eq!(server.get(None, &id)?.evidence.stderr, "trusticanum");
    assert_eq!(client.status()?.sync.confirmed, 0);
    Ok(())
}

#[test]
fn identity_bound_grants_forbid_foreign_or_read_only_posts_and_retargeting() -> Result<()> {
    let d = tempfile::tempdir()?;
    let (mut server, mut client) = setup(d.path())?;
    bind(&mut server, &mut client, ConnectMode::Default, false)?;
    let id = record(&mut client, &d.path().join("work"), "queued")?;
    let original = client.get(None, &id)?;
    let request = || Request::Push(Box::new(original.clone()));
    let mut other = Journal::init(&d.path().join("other"), "demo", vec![])?;
    other.grant(client.device_id(), false)?;
    assert!(bind(&mut other, &mut client, ConnectMode::Default, false).is_err());
    assert!(
        client
            .transfer(&mut Wire::new(&mut other, &client), "demo-host")
            .is_err()
    );
    assert_eq!(other.status()?.events, 0);
    server.grant(other.device_id(), false)?;
    assert!(server.respond(other.device_id(), true, request()).is_err());
    assert!(
        server
            .respond(
                other.device_id(),
                false,
                Request::Hello {
                    version: VERSION,
                    workspace_id: "demo".into(),
                    device_id: client.device_id().to_owned()
                }
            )
            .is_err()
    );
    server.grant(client.device_id(), true)?;
    assert!(server.respond(client.device_id(), true, request()).is_err());
    assert!(
        server
            .respond(client.device_id(), false, request())
            .is_err()
    );
    assert_eq!(server.status()?.events, 0);
    assert_eq!(client.status()?.sync.pending, 1);
    Ok(())
}

#[test]
fn paused_and_disconnected_captures_and_receive_only_consent_are_distinct() -> Result<()> {
    let d = tempfile::tempdir()?;
    let (mut server, mut client) = setup(d.path())?;
    let cwd = d.path().join("work");
    bind(&mut server, &mut client, ConnectMode::ReceiveOnly, false)?;
    client.disconnect()?;
    let id = record(&mut client, &cwd, "kept private")?;
    bind(&mut server, &mut client, ConnectMode::Default, false)?;
    assert!(client.status()?.sync.receive_only);
    record(&mut client, &cwd, "still private")?;
    assert_eq!(client.status()?.sync.pending, 0);
    assert!(bind(&mut server, &mut client, ConnectMode::Default, true).is_err());
    bind(&mut server, &mut client, ConnectMode::AllowUploads, false)?;
    let pending = record(&mut client, &cwd, "queued")?;
    client.pause(true)?;
    assert!(record(&mut client, &cwd, "capture still denied").is_err());
    let mut wire = Wire::new(&mut server, &client);
    let report = client.transfer(&mut wire, "demo-host")?;
    assert_eq!((report.acknowledged, report.pending), (1, 0));
    assert_eq!(client.delivery_of(&pending)?, "confirmed");
    client.pause(false)?;
    let queued = record(&mut client, &cwd, "queued while connected")?;
    client.disconnect()?;
    assert_eq!(client.status()?.sync.pending, 1);
    assert!(
        client
            .transfer(&mut Wire::new(&mut server, &client), "demo-host")
            .is_err()
    );
    bind(&mut server, &mut client, ConnectMode::Default, true)?;
    let report = client.transfer(&mut Wire::new(&mut server, &client), "demo-host")?;
    assert_eq!(report.acknowledged, 3);
    assert_eq!(client.delivery_of(&id)?, "confirmed");
    assert_eq!(client.delivery_of(&queued)?, "confirmed");
    Ok(())
}

#[test]
fn paused_clients_recover_but_paused_servers_refuse_new_pushes() -> Result<()> {
    let d = tempfile::tempdir()?;
    let root = d.path();
    let (mut server, mut client) = setup(root)?;
    bind(&mut server, &mut client, ConnectMode::Default, false)?;
    let retained = record(&mut client, &root.join("work"), "confirmed first")?;
    client.transfer(&mut Wire::new(&mut server, &client), "demo-host")?;
    let pending = record(&mut client, &root.join("work"), "pending")?;
    server.pause(true)?;
    client.pause(true)?;
    assert!(
        client
            .transfer(&mut Wire::new(&mut server, &client), "demo-host")
            .is_err()
    );
    assert_eq!(client.delivery_of(&pending)?, "pending");
    assert_eq!(server.status()?.events, 1);

    let mut reader = Journal::init(&root.join("reader"), "demo", vec![])?;
    server.grant(reader.device_id(), true)?;
    reader.pause(true)?;
    let mut archive = Vec::new();
    server.export(None, &mut archive)?;
    assert!(reader.import(Cursor::new(archive)).is_err());
    assert_eq!(reader.status()?.events, 0);
    bind(&mut server, &mut reader, ConnectMode::Default, false)?;
    let report = reader.transfer(&mut Wire::new(&mut server, &reader), "demo-host")?;
    assert_eq!(report.recovered, 1);
    assert_eq!(reader.get(None, &retained)?, client.get(None, &retained)?);
    assert!(reader.status()?.paused);
    Ok(())
}

#[test]
fn only_ssh_aliases_and_complete_protocol_frames_are_accepted() {
    for invalid in [
        "",
        "-vv",
        "--",
        "user@example.org",
        "host name",
        "https://host",
        "a\nb",
        "$(expr)",
    ] {
        assert!(super::ssh::validate_host(invalid).is_err());
    }
    super::ssh::validate_host("work.archive-01").unwrap();
    let message = br#"{"fetch":{"sequence":1}}"#;
    assert!(protocol::read::<Request>(&mut Cursor::new(message)).is_err());
    assert!(protocol::read::<Request>(&mut Cursor::new(b"not-json\n")).is_err());
}

#[test]
fn server_must_still_have_the_acknowledged_evidence_before_resuming_uploads() -> Result<()> {
    let d = tempfile::tempdir()?;
    let (mut server, mut client) = setup(d.path())?;
    bind(&mut server, &mut client, ConnectMode::Default, false)?;
    record(&mut client, &d.path().join("work"), "confirmed error")?;
    client.transfer(&mut Wire::new(&mut server, &client), "demo-host")?;
    server.db.execute("UPDATE evidence SET body='{}'", [])?;
    let queued = record(&mut client, &d.path().join("work"), "still pending")?;
    let mut wire = Wire::new(&mut server, &client);
    assert!(client.transfer(&mut wire, "demo-host").is_err());
    assert_eq!(wire.pushes, 0);
    assert_eq!(client.delivery_of(&queued)?, "pending");
    Ok(())
}
