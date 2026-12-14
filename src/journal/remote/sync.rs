use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

use super::https::Https;
use super::protocol::{Reply, Request, Transport, VERSION, fingerprint};
use super::ssh::Ssh;
use super::{ConnectMode, Journal, SyncReport, validate_device};
use crate::journal::capture::{Redactor, now_ms};
use crate::journal::{bind_workspace, ensure_workspace, insert, may_adopt_workspace, validate_id};

#[derive(Debug)]
enum Block {
    Policy,
    Receipt,
}

impl std::fmt::Display for Block {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.write_str(match self {
            Self::Policy => "Sync blocked by the local redaction policy. Check configured environment variables and retained evidence.",
            Self::Receipt => "Server history or evidence receipt mismatch. Verify the pinned server before retrying.",
        })
    }
}

pub(super) struct Peer {
    id: String,
    workspace_id: String,
    read_only: bool,
    pub(super) high_water: i64,
}

pub(super) fn confirm(db: &Connection, event_id: &str, sequence: i64) -> Result<()> {
    ensure!(
        sequence > 0
            && db.execute(
                "INSERT INTO deliveries(event_id, server_sequence, confirmed_ms) VALUES(?1,?2,?3)
        ON CONFLICT(event_id) DO UPDATE SET server_sequence=excluded.server_sequence,
          confirmed_ms=coalesce(confirmed_ms,excluded.confirmed_ms)
        WHERE server_sequence IS NULL OR server_sequence=excluded.server_sequence",
                params![event_id, sequence, now_ms()?]
            )? == 1,
        "server receipt changed"
    );
    Ok(())
}

impl Journal {
    /// Bind one remote identity. A successful handshake never publishes the
    /// existing local archive without an explicit include-existing request.
    pub fn connect_remote(
        &mut self,
        host: &str,
        include_existing: bool,
        mode: ConnectMode,
    ) -> Result<()> {
        self.bind_remote(&mut Ssh::open(host)?, host, include_existing, mode)
    }

    /// Pair an untouched, automatically initialized journal to the workspace
    /// its authenticated receiver advertises. An existing journal always uses
    /// the strict identity check, and this action never publishes old events.
    pub(in crate::journal) fn connect_workspace(
        &mut self,
        host: &str,
        mode: ConnectMode,
        automatic: bool,
    ) -> Result<()> {
        if host.starts_with("https://") {
            let mut http = Https::open(self, host)?;
            self.pair(&mut http, host, false, mode, Some(automatic))
        } else {
            self.pair(&mut Ssh::open(host)?, host, false, mode, Some(automatic))
        }
    }

    pub(super) fn hello(&self, transport: &mut impl Transport, discover: bool) -> Result<Peer> {
        ensure_workspace(&self.db, &self.workspace_id)?;
        let reply = if discover {
            transport
                .exchange(Request::Discover {
                    version: VERSION,
                    device_id: self.device_id.clone(),
                })
                .context(
                    "Could not discover the workspace. Check the device credentials and server grant. \
                     For a 0.7.0 receiver, use 'journal init --workspace ID' in an unused journal directory, then 'journal connect'.",
                )?
        } else {
            transport.exchange(Request::Hello {
                version: VERSION,
                workspace_id: self.workspace_id.clone(),
                device_id: self.device_id.clone(),
            })?
        };
        let Reply::Ready {
            version,
            server_id,
            workspace_id,
            device_id,
            read_only,
            high_water,
        } = reply
        else {
            anyhow::bail!("unexpected journal handshake");
        };
        ensure!(
            version == VERSION
                && (discover || workspace_id == self.workspace_id)
                && device_id == self.device_id
                && server_id != self.device_id
                && high_water >= 0,
            "remote workspace or device mismatch"
        );
        validate_id(&workspace_id)?;
        validate_device(&server_id)?;
        if let Some(pinned) = self
            .db
            .query_row("SELECT server_id FROM remote", [], |row| {
                row.get::<_, String>(0)
            })
            .optional()?
        {
            ensure!(
                pinned == server_id,
                "different journal server; keep this device's history on the original server"
            );
        }
        // A server restored behind our latest receipt must not silently inherit
        // a cursor or receive new writes on a divergent timeline.
        let last: Option<(i64, String)> = self
            .db
            .query_row(
                "SELECT server_sequence,event_id FROM deliveries WHERE server_sequence IS NOT NULL
             ORDER BY server_sequence DESC LIMIT 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        if let Some((sequence, event_id)) = last {
            let sha256 = fingerprint(&self.get(None, &event_id)?).context(Block::Receipt)?;
            ensure!(
                sequence <= high_water
                    && matches!(
                        transport
                            .exchange(Request::Check {
                                sequence,
                                event_id,
                                sha256
                            })
                            .context(Block::Receipt)?,
                        Reply::Checked
                    ),
                Block::Receipt
            );
        }
        Ok(Peer {
            id: server_id,
            workspace_id,
            read_only,
            high_water,
        })
    }

    pub(super) fn bind_remote(
        &mut self,
        transport: &mut impl Transport,
        host: &str,
        include_existing: bool,
        mode: ConnectMode,
    ) -> Result<()> {
        self.pair(transport, host, include_existing, mode, None)
    }

    #[cfg(test)]
    pub(super) fn bind_workspace_remote(
        &mut self,
        transport: &mut impl Transport,
        host: &str,
        mode: ConnectMode,
    ) -> Result<()> {
        self.pair(transport, host, false, mode, Some(false))
    }

    pub(super) fn pair(
        &mut self,
        transport: &mut impl Transport,
        host: &str,
        include_existing: bool,
        mode: ConnectMode,
        automatic: Option<bool>,
    ) -> Result<()> {
        let discover = automatic.is_some() && may_adopt_workspace(&self.db)?;
        let peer = self.hello(transport, discover)?;
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        ensure_workspace(&tx, &self.workspace_id)?;
        let previous = tx
            .query_row("SELECT receive_only FROM remote", [], |row| {
                row.get::<_, bool>(0)
            })
            .optional()?;
        ensure!(
            mode != ConnectMode::AllowUploads || !peer.read_only,
            "server grant is read-only"
        );
        let receive_only = peer.read_only
            || match mode {
                ConnectMode::Default => previous.unwrap_or(false),
                ConnectMode::ReceiveOnly => true,
                ConnectMode::AllowUploads => false,
            };
        ensure!(
            !include_existing || !receive_only,
            "a receive-only connection cannot publish existing history"
        );
        ensure!(
            !crate::journal::has_table(&tx, "https_access")?
                && !tx.query_row("SELECT EXISTS(SELECT 1 FROM grants)", [], |r| r
                    .get::<_, bool>(0))?,
            "a server cannot also be a journal client"
        );
        if discover {
            // Revalidate eligibility after the handshake. A concurrently
            // committed capture, import, grant or connection must win.
            bind_workspace(&tx, &peer.workspace_id)?;
        }
        ensure!(tx.execute("INSERT INTO remote(singleton,host,server_id,receive_only) VALUES(1,?1,?2,?3)
            ON CONFLICT(singleton) DO UPDATE SET host=excluded.host,receive_only=excluded.receive_only,
            active=1,last_error=NULL WHERE server_id=excluded.server_id",params![host,peer.id,receive_only])?==1,
            "server identity changed during connection");
        if include_existing {
            tx.execute("INSERT OR IGNORE INTO deliveries(event_id)
               SELECT event_id FROM events WHERE json_extract(header,'$.device_id')=?1 ORDER BY seq",
                [&self.device_id])?;
        }
        // Pair and save the user's delivery choice atomically. An explicit
        // stop during initial recovery must win over the original connect.
        if let Some(automatic) = automatic {
            crate::journal::activity::set_sync_requested(&tx, automatic)?;
        }
        transport.persist(&tx)?;
        tx.commit()?;
        self.workspace_id = peer.workspace_id;
        Ok(())
    }

    pub fn sync(&mut self) -> Result<SyncReport> {
        self.sync_pass(false)
    }

    pub(in crate::journal) fn sync_pass(&mut self, automatic: bool) -> Result<SyncReport> {
        ensure!(
            !self.browse_only()?,
            "This device is browsing only. Reconnect without browse mode to sync all activity."
        );
        ensure!(
            !automatic || self.automatic_sync()?,
            "Automatic sync is off"
        );
        let host: String = self
            .db
            .query_row("SELECT host FROM remote WHERE active=1", [], |r| r.get(0))
            .optional()?
            .context("no active server; run journal connect first")?;
        let result = if host.starts_with("https://") {
            Https::open(self, &host).and_then(|mut http| {
                let report = self.transfer_pass(&mut http, &host, automatic)?;
                // An older HTTPS peer may only know the journal protocol. A
                // missing protection report must not invalidate committed receipts.
                let _ = self.refresh_protection(&http);
                Ok(report)
            })
        } else {
            Ssh::open(&host).and_then(|mut ssh| self.transfer_pass(&mut ssh, &host, automatic))
        };
        if let Err(error) = &result
            && (!automatic || self.automatic_sync()?)
        {
            // Diagnostics may come from an external program. Only a fixed message
            // is persisted; never store user-supplied payloads or credentials.
            let message = error.downcast_ref::<Block>().map_or_else(
                || "Sync interrupted. Check the network and device access, then retry.".to_owned(),
                |reason| reason.to_string(),
            );
            self.db.execute(
                "UPDATE remote SET last_error=?1 WHERE host=?2 AND active=1",
                params![message, host],
            )?;
        }
        result
    }

    #[cfg(test)]
    pub(super) fn transfer(
        &mut self,
        transport: &mut impl Transport,
        host: &str,
    ) -> Result<SyncReport> {
        self.transfer_pass(transport, host, false)
    }

    pub(super) fn transfer_pass(
        &mut self,
        transport: &mut impl Transport,
        host: &str,
        automatic: bool,
    ) -> Result<SyncReport> {
        ensure!(
            !automatic || self.automatic_sync()?,
            "Automatic sync is off"
        );
        let peer = self.hello(transport, false)?;
        let redactor = Redactor::load(&self.redact_env).context(Block::Policy)?;
        let mut report = SyncReport::default();
        let receive_only = check_connection(&self.db, host, &peer, automatic)?;
        ensure!(
            receive_only || !peer.read_only,
            "server access changed; reconnect to switch to receive-only"
        );
        // Bound each pass even if a very busy producer never stops appending.
        let through: i64 =
            self.db
                .query_row("SELECT coalesce(max(rowid),0) FROM deliveries", [], |r| {
                    r.get(0)
                })?;
        if !receive_only {
            loop {
                let pending = self.db.query_row(
                    "SELECT event_id FROM deliveries WHERE rowid<=?1 AND confirmed_ms IS NULL ORDER BY rowid LIMIT 1",
                    [through],|row| row.get::<_,String>(0)).optional()?;
                let Some(id) = pending else {
                    break;
                };
                let event = self.get(None, &id)?;
                ensure!(
                    event.header.device_id == self.device_id,
                    "refusing to forward another device's history"
                );
                redactor.check_event(&event).context(Block::Policy)?;
                let hash = fingerprint(&event)?;
                ensure!(
                    !check_connection(&self.db, host, &peer, automatic)?,
                    "connection changed before upload"
                );
                let reply = transport.exchange(Request::Push(Box::new(event)))?;
                let Reply::Stored {
                    event_id,
                    sha256,
                    sequence,
                } = reply
                else {
                    anyhow::bail!(Block::Receipt)
                };
                ensure!(event_id == id && sha256 == hash, Block::Receipt);
                // Even if disconnected just after sending, preserve a valid
                // durable receipt from the pinned server for this in-flight item.
                confirm(&self.db, &id, sequence).context(Block::Receipt)?;
                report.acknowledged += 1;
            }
        }
        loop {
            let cursor: i64 = self
                .db
                .query_row("SELECT pull_cursor FROM remote", [], |r| r.get(0))?;
            if cursor >= peer.high_water {
                break;
            }
            let next = cursor + 1;
            let known: Option<String> = self
                .db
                .query_row(
                    "SELECT event_id FROM deliveries WHERE server_sequence=?1",
                    [next],
                    |r| r.get(0),
                )
                .optional()?;
            check_connection(&self.db, host, &peer, automatic)?;
            let incoming = if known.is_none() {
                let Reply::Item { event, sequence } =
                    transport.exchange(Request::Fetch { sequence: next })?
                else {
                    anyhow::bail!("expected a server event")
                };
                ensure!(
                    sequence == next && event.header.workspace_id == self.workspace_id,
                    "invalid remote timeline"
                );
                redactor.check_event(&event).context(Block::Policy)?;
                Some(event)
            } else {
                None
            };
            let tx = self
                .db
                .transaction_with_behavior(TransactionBehavior::Immediate)?;
            check_connection(&tx, host, &peer, automatic)?;
            let event_id = if let Some(mut event) = incoming {
                let receipt = insert(&tx, &mut event, false)?;
                confirm(&tx, &receipt.event_id, next)?;
                if receipt.inserted {
                    report.recovered += 1;
                }
                receipt.event_id
            } else {
                known.context("missing confirmed event")?
            };
            // Simultaneous syncs may race; never roll an existing cursor back.
            tx.execute(
                "UPDATE remote SET pull_cursor=?1,pull_event_id=?2 WHERE pull_cursor=?3",
                params![next, event_id, cursor],
            )?;
            tx.commit()?;
        }
        check_connection(&self.db, host, &peer, automatic)?;
        self.db.execute(
            "UPDATE remote SET last_synced_at_ms=?1,last_error=NULL WHERE active=1 AND host=?2",
            params![now_ms()?, host],
        )?;
        report.pending = self.sync_status()?.pending;
        Ok(report)
    }
}

fn check_connection(db: &Connection, host: &str, peer: &Peer, automatic: bool) -> Result<bool> {
    // Pausing capture does not suspend delivery of already authorized events.
    // Always check the workspace and connection before sending or importing.
    ensure_workspace(db, &peer.workspace_id)?;
    if host.starts_with("https://") && crate::journal::has_table(db, "https_browse")? {
        ensure!(
            !db.query_row("SELECT EXISTS(SELECT 1 FROM https_browse)", [], |r| r
                .get::<_, bool>(0))?,
            "Device changed to browse-only mode"
        );
    }
    let requested = crate::journal::activity::requested_expression(db)?;
    db.query_row(
        &format!(
            "SELECT receive_only FROM remote WHERE host=?1 AND server_id=?2 AND active=1
            AND (NOT ?3 OR {requested})"
        ),
        params![host, peer.id, automatic],
        |r| r.get(0),
    )
    .optional()?
    .context("connection was closed or changed")
}
