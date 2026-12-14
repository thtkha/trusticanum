//! One pinned device per SSH forced-command session. No remote file paths,
//! arbitrary commands, or client-supplied acknowledgements are interpreted.
use std::io::{BufRead, Read, Write};

use anyhow::{Context, Result, ensure};
use rusqlite::{TransactionBehavior, params};
use serde::{Deserialize, Serialize, de::DeserializeOwned};

use super::{Journal, validate_device};
use crate::journal::archive::MAX_LINE;
use crate::journal::capture::{Redactor, active_revision};
use crate::journal::{Event, digest, ensure_workspace, insert, load_event};

pub(super) const VERSION: u8 = 1;
pub(super) const COMMAND: &str = "trusticanum-journal-v1";

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "snake_case")]
pub(super) enum Request {
    Hello {
        version: u8,
        workspace_id: String,
        device_id: String,
    },
    /// Like Hello, but the client has no workspace identity yet. Only reply
    /// after checking the SSH-bound identity and its current server grant.
    Discover {
        version: u8,
        device_id: String,
    },
    Check {
        sequence: i64,
        event_id: String,
        sha256: String,
    },
    Push(Box<Event>),
    Fetch {
        sequence: i64,
    },
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "snake_case")]
pub(super) enum Reply {
    Ready {
        version: u8,
        server_id: String,
        workspace_id: String,
        device_id: String,
        read_only: bool,
        high_water: i64,
    },
    Checked,
    Stored {
        event_id: String,
        sha256: String,
        sequence: i64,
    },
    Item {
        event: Box<Event>,
        sequence: i64,
    },
    Refused,
}

pub(super) fn fingerprint(event: &Event) -> Result<String> {
    Ok(digest(&serde_json::to_vec(event)?))
}

pub(super) fn read<T: DeserializeOwned>(input: &mut impl BufRead) -> Result<Option<T>> {
    let mut buffer = Vec::new();
    if input.take(MAX_LINE + 1).read_until(b'\n', &mut buffer)? == 0 {
        return Ok(None);
    }
    ensure!(
        buffer.len() as u64 <= MAX_LINE && buffer.last() == Some(&b'\n'),
        "incomplete or oversized sync frame"
    );
    Ok(Some(
        serde_json::from_slice(&buffer)
            .ok()
            .context("invalid journal message")?,
    ))
}

pub(super) fn write<T: Serialize>(out: &mut impl Write, message: &T) -> Result<()> {
    serde_json::to_writer(&mut *out, message)?;
    out.write_all(b"\n")?;
    out.flush()?;
    Ok(())
}

pub(super) trait Transport {
    fn exchange(&mut self, request: Request) -> Result<Reply>;
    /// Store the approved credential with the origin and server pin, never
    /// before the authenticated handshake. SSH uses its own key manager.
    fn persist(&self, _db: &rusqlite::Connection) -> Result<()> {
        Ok(())
    }
}

impl Journal {
    /// Only call from a trusted local administrator or a per-key forced command.
    /// The device identity is never chosen by the remote request.
    pub fn serve(
        &mut self,
        device: &str,
        mut input: impl BufRead,
        mut output: impl Write,
    ) -> Result<()> {
        validate_device(device)?;
        let mut greeted = false;
        while let Some(request) = read(&mut input)? {
            let response = self.respond(device, greeted, request);
            match response {
                Ok(reply) => {
                    // In particular, Stored cannot reach the pipe before COMMIT.
                    write(&mut output, &reply)?;
                    greeted = true;
                }
                Err(_) => {
                    write(&mut output, &Reply::Refused)?;
                    anyhow::bail!("journal request refused");
                }
            }
        }
        Ok(())
    }

    pub(super) fn respond(
        &mut self,
        device: &str,
        greeted: bool,
        request: Request,
    ) -> Result<Reply> {
        self.respond_authenticated(device, None, greeted, request)
    }

    pub(super) fn respond_authenticated(
        &mut self,
        device: &str,
        token_hash: Option<&str>,
        greeted: bool,
        request: Request,
    ) -> Result<Reply> {
        ensure!(
            matches!(request, Request::Hello { .. } | Request::Discover { .. }) != greeted,
            "expected a single handshake"
        );
        let behavior = if matches!(request, Request::Push(_)) {
            TransactionBehavior::Immediate
        } else {
            TransactionBehavior::Deferred
        };
        let tx = self.db.transaction_with_behavior(behavior)?;
        ensure_workspace(&tx, &self.workspace_id)?;
        // Validate at every request in the same snapshot as the operation.
        let read_only: bool = if let Some(hash) = token_hash {
            let (id, read_only) = super::https::authorize(&tx, hash)?;
            ensure!(id == device, "Device credential changed");
            read_only
        } else {
            // Re-enrolling a revoked SSH device over HTTPS must never
            // reactivate a stale forced-command key with the same device ID.
            if crate::journal::has_table(&tx, "https_access")? {
                ensure!(
                    !tx.query_row(
                        "SELECT EXISTS(SELECT 1 FROM https_access WHERE device_id=?1)",
                        [device],
                        |r| r.get::<_, bool>(0)
                    )?,
                    "Device is authorized only via HTTPS"
                );
            }
            tx.query_row(
                "SELECT read_only FROM grants WHERE device_id=?1",
                [device],
                |r| r.get(0),
            )?
        };
        let reply = match request {
            Request::Hello {
                version,
                workspace_id,
                device_id,
            } => {
                ensure!(
                    version == VERSION && workspace_id == self.workspace_id && device_id == device,
                    "workspace or device not authorized"
                );
                ready(&tx, workspace_id, &self.device_id, device_id, read_only)?
            }
            Request::Discover { version, device_id } => {
                ensure!(
                    version == VERSION && device_id == device,
                    "workspace or device not authorized"
                );
                ready(
                    &tx,
                    self.workspace_id.clone(),
                    &self.device_id,
                    device_id,
                    read_only,
                )?
            }
            Request::Check {
                sequence,
                event_id,
                sha256,
            } => {
                ensure!(
                    tx.query_row(
                        "SELECT EXISTS(SELECT 1 FROM events WHERE seq=?1 AND event_id=?2)",
                        params![sequence, event_id],
                        |row| row.get::<_, bool>(0)
                    )?,
                    "server history changed"
                );
                let stored = load_event(&tx, None, &event_id)?.context("missing evidence")?;
                ensure!(fingerprint(&stored)? == sha256, "server evidence changed");
                Reply::Checked
            }
            Request::Push(mut event) => {
                ensure!(
                    !read_only
                        && event.header.workspace_id == self.workspace_id
                        && event.header.device_id == device,
                    "unauthorized event"
                );
                active_revision(&tx)?;
                Redactor::load(&self.redact_env)?.check_event(&event)?;
                let receipt = insert(&tx, &mut event, false)?;
                let sequence = tx.query_row(
                    "SELECT seq FROM events WHERE event_id=?1",
                    [&receipt.event_id],
                    |row| row.get(0),
                )?;
                Reply::Stored {
                    event_id: receipt.event_id,
                    sha256: fingerprint(&event)?,
                    sequence,
                }
            }
            Request::Fetch { sequence } => {
                let id: String = tx.query_row(
                    "SELECT event_id FROM events WHERE seq=?1",
                    [sequence],
                    |r| r.get(0),
                )?;
                let event = load_event(&tx, None, &id)?.context("missing remote event")?;
                ensure!(
                    event.header.workspace_id == self.workspace_id,
                    "workspace mismatch"
                );
                Reply::Item {
                    event: Box::new(event),
                    sequence,
                }
            }
        };
        tx.commit()?;
        Ok(reply)
    }
}

fn ready(
    db: &rusqlite::Connection,
    workspace_id: String,
    server_id: &str,
    device_id: String,
    read_only: bool,
) -> Result<Reply> {
    let high_water = db.query_row("SELECT coalesce(max(seq),0) FROM events", [], |row| {
        row.get(0)
    })?;
    Ok(Reply::Ready {
        version: VERSION,
        workspace_id,
        server_id: server_id.to_owned(),
        device_id,
        read_only,
        high_water,
    })
}

pub fn check_forced_command() -> Result<()> {
    if std::env::var_os("SSH_CONNECTION").is_some()
        || std::env::var_os("SSH_ORIGINAL_COMMAND").is_some()
    {
        ensure!(
            std::env::var("SSH_ORIGINAL_COMMAND").as_deref() == Ok(COMMAND),
            "an SSH session must use the Trusticanum forced command"
        );
    }
    Ok(())
}
