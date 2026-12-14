//! Device-only deletion. This does not truncate a remote sequence, alter
//! projects or revoke access. A later sync can download confirmed events again.
use super::{Journal, activity, ensure_workspace, has_table};
use anyhow::{Result, ensure};
use rusqlite::TransactionBehavior;
use serde::Serialize;
use sha2::{Digest, Sha256};

#[derive(Serialize)]
pub struct DeletionReview {
    pub device_id: String,
    pub workspace_id: String,
    pub events: i64,
    pub confirmed: i64,
    pub pending: i64,
    pub local_only: i64,
    pub blocked_by: Vec<&'static str>,
    pub effect: &'static str,
    pub confirmation: Option<String>,
    pub deleted: i64,
}

impl Journal {
    pub fn delete_local(&mut self, confirm: Option<&str>) -> Result<DeletionReview> {
        ensure!(
            !self.legacy && has_table(&self.db, "local_activity")?,
            "Open this device in the current version before reviewing history deletion"
        );
        let tx = self.db.transaction_with_behavior(if confirm.is_some() {
            TransactionBehavior::Immediate
        } else {
            TransactionBehavior::Deferred
        })?;
        ensure_workspace(&tx, &self.workspace_id)?;
        // Dedicated receivers must preserve the dense sequence used by all
        // peers. Also reject an old SSH receiver after its grants were retired.
        ensure!(
            !has_table(&tx, "https_access")?
                && !has_table(&tx, "backup_destinations")?
                && !has_table(&tx, "library_snapshots")?
                && tx.query_row(
                    "SELECT NOT EXISTS(SELECT 1 FROM grants) AND
             (EXISTS(SELECT 1 FROM remote) OR NOT EXISTS(
               SELECT 1 FROM events WHERE json_extract(header,'$.device_id') != ?1))",
                    [&self.device_id],
                    |r| r.get::<_, bool>(0)
                )?,
            "Refusing to delete server or unscoped imported history. Use a capture device, not a receiver."
        );
        let (paused, revision, connected, events, pending, confirmed): (
            bool,
            i64,
            bool,
            i64,
            i64,
            i64,
        ) = tx.query_row(
            "SELECT paused,policy_revision,EXISTS(SELECT 1 FROM remote WHERE active=1),
                    (SELECT count(*) FROM events),
                    (SELECT count(*) FROM deliveries WHERE confirmed_ms IS NULL),
                    (SELECT count(*) FROM deliveries WHERE confirmed_ms IS NOT NULL)
             FROM device WHERE device_id=?1",
            [&self.device_id],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                ))
            },
        )?;
        let mut review = DeletionReview {
            device_id: self.device_id.clone(),
            workspace_id: self.workspace_id.clone(),
            events,
            confirmed,
            pending,
            local_only: events - confirmed - pending,
            blocked_by: Vec::new(),
            confirmation: None,
            deleted: 0,
            effect: "Deletes all activity on this device only. Local-only events will be lost. Reconnecting can download confirmed events again. Projects, capture settings, documents, server data, backups and exports are unchanged. This is not a secure disk wipe.",
        };
        if pending > 0 {
            review
                .blocked_by
                .push("Finish delivery of pending events first.");
        }
        if connected || activity::running(&self.dir)? {
            review
                .blocked_by
                .push("Disconnect this device and wait for sync to stop.");
        }
        if !paused {
            review
                .blocked_by
                .push("Pause capture first with 'journal pause'.");
        }
        if events == 0 {
            review.blocked_by.push("No local events to delete.");
        }
        if review.blocked_by.is_empty() {
            let mut hash = Sha256::new();
            hash.update(serde_json::to_vec(&review)?);
            hash.update(revision.to_le_bytes());
            let mut stmt = tx.prepare("SELECT event_id,evidence_hash FROM events ORDER BY seq")?;
            let mut rows = stmt.query([])?;
            while let Some(row) = rows.next()? {
                hash.update(row.get_ref(0)?.as_str()?);
                hash.update(row.get_ref(1)?.as_str()?);
            }
            review.confirmation = Some(format!("{:x}", hash.finalize()));
        }
        if let Some(token) = confirm {
            ensure!(
                review.confirmation.as_deref() == Some(token),
                "Not eligible or the reviewed history changed. Run 'journal delete-local' again without --apply."
            );
            crate::recall::clear_cache(&self.dir)?;
            // Invalidate existing conversations rather than allowing a stale
            // hook to reintroduce deleted history after capture resumes.
            tx.execute_batch("DELETE FROM deliveries;
                DELETE FROM events;
                DELETE FROM evidence;
                DELETE FROM local_activity;
                UPDATE codex_sessions SET blocked=1;
                UPDATE codex_turns SET blocked=1;
                UPDATE remote SET pull_cursor=0,pull_event_id=NULL,last_synced_at_ms=NULL,last_error=NULL;
                UPDATE device SET capture_gaps=0,last_gap_ms=NULL,policy_revision=policy_revision+1;
                UPDATE activity_settings SET codex_last_event_ms=NULL;")?;
            activity::set_sync_requested(&tx, false)?;
            if has_table(&tx, "cached_project_labels")? {
                tx.execute("DELETE FROM cached_project_labels", [])?;
            }
            if has_table(&tx, "remote_protection")? {
                tx.execute("DELETE FROM remote_protection", [])?;
            }
            if has_table(&tx, "claude_settings")? {
                tx.execute_batch(
                    "DELETE FROM claude_sessions;
                     UPDATE claude_settings SET last_event_ms=NULL;",
                )?;
            }
            review.deleted = events;
            review.confirmation = None;
        }
        tx.commit()?;
        Ok(review)
    }
}
