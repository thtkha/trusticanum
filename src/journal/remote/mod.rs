//! Single-owner remote journal. Grants belong to this server; routes, local
//! consent and delivery cursors are not part of any replicated occurrence.
pub mod https;
mod protocol;
mod ssh;
mod sync;
#[cfg(test)]
mod tests;

use std::io::{BufRead, Write};

use anyhow::{Result, ensure};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::Serialize;

use super::capture::now_ms;
use super::{Journal, ensure_workspace};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConnectMode {
    /// Keep a previous receive-only choice, or use the initial server grant.
    Default,
    ReceiveOnly,
    AllowUploads,
}

#[derive(Debug, Serialize)]
pub struct DeviceGrant {
    pub device_id: String,
    pub read_only: bool,
    pub granted_at_ms: i64,
}

#[derive(Debug, Serialize)]
pub struct SyncStatus {
    pub delivery: &'static str,
    pub remote_host: Option<String>,
    pub server_id: Option<String>,
    pub protection: Option<https::Protection>,
    pub receive_only: bool,
    pub browse_only: bool,
    pub pending: i64,
    pub confirmed: i64,
    pub last_confirmed_event_id: Option<String>,
    pub last_synced_at_ms: Option<i64>,
    pub last_error: Option<String>,
}

#[derive(Debug, Default, Serialize)]
pub struct SyncReport {
    pub acknowledged: u64,
    pub recovered: u64,
    pub pending: i64,
}

fn validate_device(id: &str) -> Result<()> {
    ensure!(
        id.len() == 32
            && id
                .bytes()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()),
        "expected the 32-character device_id from journal status"
    );
    Ok(())
}

// The caller commits the occurrence, evidence and publication intent together.
// An imported archive is never implicitly forwarded.
pub(super) fn enqueue(db: &Connection, event_id: &str) -> Result<()> {
    db.execute(
        "INSERT INTO deliveries(event_id)
        SELECT ?1 FROM remote WHERE active=1 AND receive_only=0",
        [event_id],
    )?;
    Ok(())
}

impl Journal {
    pub fn grant(&mut self, device: &str, read_only: bool) -> Result<()> {
        validate_device(device)?;
        ensure!(
            device != self.device_id,
            "a server cannot grant itself access"
        );
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        ensure_workspace(&tx, &self.workspace_id)?;
        ensure!(
            !tx.query_row("SELECT EXISTS(SELECT 1 FROM remote)", [], |r| r
                .get::<_, bool>(0))?,
            "use a dedicated server journal, not a connected client"
        );
        if crate::journal::has_table(&tx, "https_access")? {
            ensure!(
                !tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM https_access WHERE device_id=?1)",
                    [device],
                    |r| r.get::<_, bool>(0)
                )?,
                "This is an HTTPS device. Revoke its active grant before changing transport."
            );
        }
        tx.execute("INSERT INTO grants(device_id,read_only,granted_at_ms) VALUES(?1,?2,?3)
                    ON CONFLICT(device_id) DO UPDATE SET read_only=excluded.read_only,granted_at_ms=excluded.granted_at_ms",
                    params![device,read_only,now_ms()?])?;
        tx.commit()?;
        Ok(())
    }

    pub fn revoke(&self, device: &str) -> Result<()> {
        validate_device(device)?;
        ensure!(
            self.db
                .execute("DELETE FROM grants WHERE device_id=?1", [device])?
                == 1,
            "unknown device"
        );
        Ok(())
    }

    pub fn devices(&self) -> Result<Vec<DeviceGrant>> {
        if self.legacy {
            return Ok(Vec::new());
        }
        let mut stmt = self.db.prepare("SELECT device_id, read_only, granted_at_ms FROM grants ORDER BY granted_at_ms,device_id")?;
        Ok(stmt
            .query_map([], |r| {
                Ok(DeviceGrant {
                    device_id: r.get(0)?,
                    read_only: r.get(1)?,
                    granted_at_ms: r.get(2)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?)
    }

    pub fn serve_stdio(
        &mut self,
        device: &str,
        input: impl BufRead,
        output: impl Write,
    ) -> Result<()> {
        protocol::check_forced_command()?;
        self.serve(device, input, output)
    }

    pub fn disconnect(&self) -> Result<()> {
        let tx = self.db.unchecked_transaction()?;
        ensure!(
            tx.execute("UPDATE remote SET active=0, last_error=NULL", [])? == 1,
            "no server configured"
        );
        super::activity::set_sync_requested(&tx, false)?;
        tx.commit()?;
        Ok(())
    }

    pub(super) fn delivery_of(&self, id: &str) -> Result<&'static str> {
        if self.legacy {
            return Ok("local_only");
        }
        Ok(self
            .db
            .query_row(
                "SELECT confirmed_ms IS NOT NULL FROM deliveries WHERE event_id=?1",
                [id],
                |row| row.get::<_, bool>(0),
            )
            .optional()?
            .map_or(
                "local_only",
                |sent| if sent { "confirmed" } else { "pending" },
            ))
    }

    pub(super) fn sync_status(&self) -> Result<SyncStatus> {
        let mut status = SyncStatus {
            delivery: "local_only",
            remote_host: None,
            server_id: None,
            protection: self.cached_protection()?,
            receive_only: false,
            browse_only: self.browse_only()?,
            pending: 0,
            confirmed: 0,
            last_confirmed_event_id: None,
            last_synced_at_ms: None,
            last_error: None,
        };
        if !self.legacy {
            self.db.query_row(
                "SELECT host,active,receive_only,last_synced_at_ms,last_error,
                  (SELECT count(*) FROM deliveries WHERE confirmed_ms IS NULL),
                  (SELECT count(*) FROM deliveries WHERE confirmed_ms IS NOT NULL),
                  (SELECT event_id FROM deliveries WHERE server_sequence IS NOT NULL ORDER BY server_sequence DESC LIMIT 1),
                  server_id
                  FROM remote", [], |row| {
                    if row.get::<_,bool>(1)? {
                        status.delivery="connected";
                    }
                    status.remote_host=row.get(0)?;
                    status.receive_only=row.get(2)?;
                    status.last_synced_at_ms=row.get(3)?;
                    status.last_error=row.get(4)?;
                    status.pending=row.get(5)?;
                    status.confirmed=row.get(6)?;
                    status.last_confirmed_event_id=row.get(7)?;
                    status.server_id=row.get(8)?;
                    Ok(())
                }).optional()?;
        }
        Ok(status)
    }
}
