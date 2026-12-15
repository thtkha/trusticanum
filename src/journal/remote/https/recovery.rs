//! Owner-controlled library migration is separate from ongoing journal delivery.
//! Every remote operation is scoped to the pinned server. In particular a
//! locally reviewed digest is never permission to publish to another workspace.
use std::{fs::File, io, path::Path, time::Duration};

use anyhow::{Context, Result, ensure};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize, de::DeserializeOwned};

use super::super::validate_device;
use super::{Https, Journal, authorize, canonical_origin, client, valid_digest};
use crate::journal::{
    backup::{BackupProblem, MAX_LIBRARIES, MAX_LIBRARY, Point},
    has_table,
};
use crate::portable::{self, Policy, Preview};

pub(super) const TRANSFER_TIMEOUT: Duration = Duration::from_secs(900);

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Protection {
    /// Local time of the successful coverage query, not ordinary sync time.
    #[serde(default)]
    pub checked_at_ms: Option<i64>,
    pub workspace_id: String,
    pub server_id: String,
    pub events: i64,
    pub through_sequence: i64,
    pub library_sequence: i64,
    pub backup: Option<Point>,
    #[serde(default)]
    pub backup_problem: Option<BackupProblem>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Snapshot {
    pub sequence: i64,
    pub sha256: String,
    pub bytes: i64,
    pub created_at_ms: i64,
    pub device_id: String,
}

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Overview {
    pub protection: Protection,
    pub snapshots: Vec<Snapshot>,
}

impl Snapshot {
    pub(super) fn from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            sequence: row.get(0)?,
            sha256: row.get(1)?,
            bytes: row.get(2)?,
            created_at_ms: row.get(3)?,
            device_id: row.get(4)?,
        })
    }

    pub(super) fn validate(&self) -> Result<()> {
        validate_device(&self.device_id)?;
        ensure!(
            valid_digest(&self.sha256)
                && self.created_at_ms >= 0
                && (1..=MAX_LIBRARY as i64).contains(&self.bytes)
                && (1..=MAX_LIBRARIES as i64).contains(&self.sequence),
            "Invalid library receipt"
        );
        Ok(())
    }
}

impl Protection {
    pub(super) fn check(&self, workspace: &str, server: &str) -> Result<()> {
        validate_device(server)?;
        ensure!(
            self.workspace_id == workspace
                && self.server_id == server
                && self.events >= 0
                && self.through_sequence == self.events
                && (0..=MAX_LIBRARIES as i64).contains(&self.library_sequence),
            "Invalid workspace protection report"
        );
        if let Some(point) = &self.backup {
            ensure!(
                point.workspace_id == workspace
                    && point.server_id == server
                    && valid_digest(&point.id)
                    && point.created_at_ms >= 0
                    && (0..=self.through_sequence).contains(&point.through_sequence)
                    && (0..=self.library_sequence).contains(&point.library_sequence)
                    && point.events == point.through_sequence as u64
                    && point.snapshots == point.library_sequence as u64,
                "Invalid workspace backup receipt"
            );
        }
        Ok(())
    }
}

#[derive(PartialEq, Eq)]
struct Binding {
    origin: String,
    token: String,
    ca: Option<Vec<u8>>,
    receive_only: bool,
}

pub(crate) struct RecoverySession<'a> {
    device: &'a Journal,
    server: &'a str,
    binding: Binding,
    agent: ureq::Agent,
    write: bool,
}

impl Journal {
    /// Read one consistent prefix of the dedicated server, without exposing
    /// backup paths, pairing codes, policy or any other device credentials.
    pub(super) fn server_overview(
        &self,
        token: &str,
        server: &str,
        list: bool,
    ) -> Result<Overview> {
        let tx = self.db.unchecked_transaction()?;
        authorize(&tx, token)?;
        ensure!(self.device_id == server, "Unexpected server");
        let protection = self.read_protection()?;
        let snapshots = if list && protection.library_sequence > 0 {
            tx.prepare(
                "SELECT seq,sha256,bytes,created_at_ms,device_id FROM library_snapshots ORDER BY seq DESC LIMIT ?1")?
                .query_map([MAX_LIBRARIES as i64+1], Snapshot::from_row)?
                .collect::<rusqlite::Result<_>>()?
        } else {
            Vec::new()
        };
        tx.commit()?;
        Ok(Overview {
            protection,
            snapshots,
        })
    }

    /// Local operator status uses the same consistent prefix as paired devices.
    pub fn server_protection(&self) -> Result<Protection> {
        let tx = self.db.unchecked_transaction()?;
        self.require_server()?;
        let protection = self.read_protection()?;
        tx.commit()?;
        Ok(protection)
    }

    fn read_protection(&self) -> Result<Protection> {
        let (events, through_sequence) = self.db.query_row(
            "SELECT count(*), coalesce(max(seq),0) FROM events",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let library_sequence = if has_table(&self.db, "library_snapshots")? {
            self.db.query_row(
                "SELECT coalesce(max(seq),0) FROM library_snapshots",
                [],
                |r| r.get(0),
            )?
        } else {
            0
        };
        let protection = Protection {
            checked_at_ms: None,
            workspace_id: self.workspace_id.clone(),
            server_id: self.device_id.clone(),
            events,
            through_sequence,
            library_sequence,
            backup: self.backup_point()?,
            backup_problem: self.backup_problem()?,
        };
        protection.check(&self.workspace_id, &self.device_id)?;
        Ok(protection)
    }

    /// The offline view is an observation of a specific server, not a
    /// promise that a recovery volume is still connected or intact.
    pub(in crate::journal) fn cached_protection(&self) -> Result<Option<Protection>> {
        if self.legacy || !has_table(&self.db, "remote_protection")? {
            return Ok(None);
        }
        let latest: Option<(String, String)> = self
            .db
            .query_row(
                "SELECT server_id,report FROM remote JOIN remote_protection USING(server_id)",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        latest
            .map(|(server, raw)| {
                let protection: Protection = serde_json::from_str(&raw)?;
                protection.check(&self.workspace_id, &server)?;
                Ok(protection)
            })
            .transpose()
    }

    fn cache_protection(
        &self,
        server: &str,
        origin: &str,
        token: &str,
        report: &mut Protection,
    ) -> Result<()> {
        report.check(&self.workspace_id, server)?;
        report.checked_at_ms = Some(crate::journal::capture::now_ms()?);
        let tx = self.db.unchecked_transaction()?;
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS remote_protection(
            server_id TEXT PRIMARY KEY NOT NULL, report TEXT NOT NULL)",
        )?;
        ensure!(
            tx.execute(
                "INSERT OR REPLACE INTO remote_protection(server_id,report)
             SELECT server_id,?1 FROM remote JOIN https_client ON https_client.origin=remote.host
             WHERE active=1 AND server_id=?2 AND remote.host=?3 AND https_client.token=?4
             AND EXISTS (SELECT 1 FROM device WHERE singleton=1 AND device_id=?5 AND workspace_id=?6)",
                params![serde_json::to_string(report)?, server, origin, token, self.device_id(), self.workspace_id()]
            )? == 1,
            "The connection changed"
        );
        tx.commit()?;
        Ok(())
    }

    pub(in crate::journal::remote) fn refresh_protection(&self, http: &Https) -> Result<()> {
        let id = self.connected_server()?;
        self.refresh_pinned_protection(http, &id)
    }

    pub(super) fn refresh_pinned_protection(&self, http: &Https, id: &str) -> Result<()> {
        let mut report: Protection = http.call("/v1/protection", &id)?;
        self.cache_protection(id, &http.origin, &http.token, &mut report)
    }

    pub fn connected_server(&self) -> Result<String> {
        self.db
            .query_row(
                "SELECT server_id FROM remote WHERE active=1 AND host LIKE 'https://%'",
                [],
                |r| r.get(0),
            )
            .optional()?
            .context("Connect to your HTTPS workspace first")
    }

    /// Resolve the browser destination from the locally pinned HTTPS pairing.
    /// No device token, CA bytes or URL components other than the origin leave
    /// the device store.
    pub fn connected_https_origin(&self, server: &str) -> Result<String> {
        Ok(self.recovery_binding(server, false)?.origin)
    }

    /// One SQLite statement selects policy, auth and the bound origin from
    /// the same connection row. Never combine a current URL with a former
    /// credential, or silently reuse a stable server ID at a different URL.
    fn recovery_binding(&self, server: &str, write: bool) -> Result<Binding> {
        validate_device(server)?;
        let changed = "The connection changed. Review the current workspace.";
        ensure!(has_table(&self.db, "https_client")?, "{changed}");
        let binding = self
            .db
            .query_row(
                "SELECT remote.host,token,ca,receive_only FROM remote
             JOIN https_client ON https_client.origin=remote.host
             WHERE active=1 AND server_id=?1",
                [server],
                |r| {
                    Ok(Binding {
                        origin: r.get(0)?,
                        token: r.get(1)?,
                        ca: r.get(2)?,
                        receive_only: r.get(3)?,
                    })
                },
            )
            .optional()?
            .context(changed)?;
        ensure!(
            canonical_origin(&binding.origin)? == binding.origin && valid_digest(&binding.token),
            "The saved workspace connection is invalid"
        );
        ensure!(
            !write || !binding.receive_only,
            "Receive-only devices cannot publish libraries"
        );
        Ok(binding)
    }

    pub(crate) fn recovery_session<'a>(
        &'a self,
        server: &'a str,
        expected_origin: Option<&str>,
        write: bool,
    ) -> Result<RecoverySession<'a>> {
        let binding = self.recovery_binding(server, write)?;
        ensure!(
            expected_origin.is_none_or(|origin| origin == binding.origin),
            "The workspace origin changed. Review the current workspace."
        );
        let agent = client::client(binding.ca.as_deref())?;
        Ok(RecoverySession {
            device: self,
            server,
            binding,
            agent,
            write,
        })
    }

    pub fn recovery_overview(&self, server: &str) -> Result<Overview> {
        let peer = self.recovery_session(server, None, false)?;
        let mut current = peer.overview()?;
        peer.cache(&mut current.protection)?;
        Ok(current)
    }

    pub fn publish_library(
        &self,
        server: &str,
        root: &Path,
        policy: &Policy,
        reviewed_hash: &str,
        base: Option<&str>,
    ) -> Result<Snapshot> {
        self.recovery_session(server, None, true)?
            .publish(root, policy, reviewed_hash, base)
    }

    pub fn recover_library(
        &self,
        server: &str,
        snapshot: &str,
        destination: &Path,
    ) -> Result<Preview> {
        self.recovery_session(server, None, false)?
            .recover(snapshot, destination)
    }
}

impl RecoverySession<'_> {
    pub(crate) fn origin(&self) -> &str {
        &self.binding.origin
    }

    fn check(&self) -> Result<()> {
        ensure!(
            self.device.recovery_binding(self.server, self.write)? == self.binding,
            "The workspace origin, credential or delivery mode changed. Review the current workspace.",
        );
        Ok(())
    }

    fn call<T: DeserializeOwned>(&self, path: &str) -> Result<T> {
        self.check()?;
        let result = client::post(
            &self.agent,
            &self.binding.origin,
            path,
            &format!("Bearer {}", self.binding.token),
            &self.server,
            crate::journal::archive::MAX_LINE,
        )?;
        self.check()?;
        Ok(result)
    }

    fn cache(&self, proof: &mut Protection) -> Result<()> {
        self.device.cache_protection(
            self.server,
            &self.binding.origin,
            &self.binding.token,
            proof,
        )
    }

    /// Check the exact pinned workspace without altering local receipts or
    /// migrating the owner's journal on a read-only launcher.
    pub(crate) fn overview(&self) -> Result<Overview> {
        let mut current: Overview = self.call("/v1/recovery")?;
        ensure!(
            current.snapshots.len() <= MAX_LIBRARIES
                && current.snapshots.len() as i64 == current.protection.library_sequence,
            "Incomplete library snapshot list"
        );
        current
            .protection
            .check(self.device.workspace_id(), self.server)?;
        current.protection.checked_at_ms = Some(crate::journal::capture::now_ms()?);
        for (index, snapshot) in current.snapshots.iter().enumerate() {
            snapshot.validate()?;
            ensure!(
                snapshot.sequence == (current.snapshots.len() - index) as i64,
                "Missing library sequence"
            );
        }
        Ok(current)
    }

    pub(crate) fn publish(
        &self,
        root: &Path,
        policy: &Policy,
        reviewed_hash: &str,
        base: Option<&str>,
    ) -> Result<Snapshot> {
        ensure!(
            self.write,
            "Open a write-enabled recovery session to publish"
        );
        ensure!(
            valid_digest(reviewed_hash) && base.is_none_or(valid_digest),
            "Review the exact library and latest workspace snapshot first"
        );
        let stage = tempfile::tempdir_in(&self.device.dir)?;
        let path = stage.path().join("reviewed.tc");
        let review = portable::export(root, policy, &path)?;
        ensure!(
            review.content_sha256 == reviewed_hash,
            "The library or available originals changed. Review the preview again."
        );
        let latest = self.overview()?;
        let head = latest.snapshots.first();
        let same_head = head.is_some_and(|s| s.sha256 == reviewed_hash);
        ensure!(
            same_head || !latest.snapshots.iter().any(|s| s.sha256 == reviewed_hash),
            "Those exact contents are already retained as an earlier snapshot. Recover it by its SHA-256; the latest snapshot has not changed."
        );
        ensure!(
            same_head || head.map(|s| s.sha256.as_str()) == base,
            "A different snapshot is now current. Review the workspace again."
        );
        let file = File::open(path)?;
        let length = file.metadata()?.len();
        self.check()?;
        let mut response = self
            .agent
            .post(format!(
                "{}/v1/library/publish/{}/{reviewed_hash}/{}",
                self.binding.origin,
                self.server,
                base.unwrap_or("empty")
            ))
            .config()
            .timeout_global(Some(TRANSFER_TIMEOUT))
            .build()
            .header("Content-Type", "application/octet-stream")
            .header("Accept-Encoding", "identity")
            .header("Authorization", format!("Bearer {}", self.binding.token))
            .send(file)
            .ok()
            .context("Snapshot upload interrupted. Check the latest snapshot before retrying.")?;
        ensure!(
            response.status().as_u16() == 200,
            "Workspace refused publication. Check your access and review the latest snapshot."
        );
        let bytes = response
            .body_mut()
            .with_config()
            .limit(4096)
            .read_to_vec()?;
        let saved: Snapshot = serde_json::from_slice(&bytes).context("Invalid library receipt")?;
        saved.validate()?;
        ensure!(
            saved.sha256 == reviewed_hash
                && saved.bytes == length as i64
                && saved.sequence == latest.protection.library_sequence + i64::from(!same_head),
            "Workspace receipt does not match the reviewed library"
        );
        self.check().context(
            "Publication was received at the pinned origin before the connection changed",
        )?;
        if let Ok(mut report) = self.call("/v1/protection") {
            let _ = self.cache(&mut report);
        }
        Ok(saved)
    }

    pub(crate) fn recover(&self, snapshot: &str, destination: &Path) -> Result<Preview> {
        ensure!(
            valid_digest(snapshot),
            "Expected a full library snapshot SHA-256"
        );
        let overview = self.overview()?;
        let entry = overview
            .snapshots
            .iter()
            .find(|s| s.sha256 == snapshot)
            .context("This snapshot is not in the connected workspace")?;
        self.check()?;
        let mut response = self
            .agent
            .post(format!("{}/v1/library/read", self.binding.origin))
            .config()
            .timeout_global(Some(TRANSFER_TIMEOUT))
            .build()
            .header("Content-Type", "application/json")
            .header("Accept-Encoding", "identity")
            .header("Authorization", format!("Bearer {}", self.binding.token))
            .send(serde_json::to_vec(&(self.server, snapshot))?.as_slice())
            .ok()
            .context("Could not retrieve the library snapshot")?;
        ensure!(
            response.status().as_u16() == 200
                && response.body().content_length() == Some(entry.bytes as u64),
            "Workspace refused this snapshot or returned an unexpected length"
        );
        let mut stage = tempfile::NamedTempFile::new_in(&self.device.dir)?;
        let mut reader = response
            .body_mut()
            .with_config()
            .limit(entry.bytes as u64)
            .reader();
        let copied = io::copy(&mut reader, &mut stage)?;
        ensure!(copied == entry.bytes as u64, "Incomplete library download");
        // Check the whole-file hash *before* any materialization. A perfectly
        // valid but different archive is not the snapshot the user selected.
        ensure!(
            portable::verify(stage.path())?.content_sha256 == snapshot,
            "Library snapshot checksum mismatch"
        );
        self.check()?;
        portable::restore(stage.path(), destination)
    }
}
