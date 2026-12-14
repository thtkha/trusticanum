use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};

use super::super::validate_device;
use super::{Journal, random_hex, valid_digest};
use crate::journal::{capture::now_ms, digest, ensure_workspace, validate_id};

#[derive(Serialize)]
pub struct PairingCode {
    pub workspace_id: String,
    pub code: String,
    pub read_only: bool,
    pub expires_at_ms: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Grant {
    pub workspace_id: String,
    pub server_id: String,
    pub device_id: String,
    pub read_only: bool,
    pub expires_at_ms: i64,
}

/// Returned to the human for confirmation. Contains neither the pairing
/// code nor the long-lived device credential.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Pairing {
    pub origin: String,
    pub ca_sha256: Option<String>,
    #[serde(flatten)]
    pub grant: Grant,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Review {
    pub device_id: String,
    pub receive_only: bool,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Claim {
    pub grant: Grant,
    pub token_hash: String,
}

pub(super) fn clean_code(code: &str) -> Result<String> {
    let code = code.trim().replace('-', "").to_ascii_lowercase();
    ensure!(
        code.len() == 24 && code.bytes().all(|b| b.is_ascii_hexdigit()),
        "Expected a 24-character pairing code"
    );
    Ok(code)
}

impl Journal {
    pub fn pairing_code(&mut self, read_only: bool, lifetime_secs: u64) -> Result<PairingCode> {
        ensure!(
            (1..=3600).contains(&lifetime_secs),
            "Choose an expiry of 1–3600 seconds"
        );
        self.require_https_server()?;
        let now = now_ms()?;
        let expires_at_ms = now + (lifetime_secs as i64) * 1000;
        let code = random_hex::<12>()?;
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute("DELETE FROM pairing_codes WHERE expires_at_ms<=?1", [now])?;
        tx.execute(
            "INSERT INTO pairing_codes(hash, expires_at_ms, read_only) VALUES(?1,?2,?3)",
            params![digest(code.as_bytes()), expires_at_ms, read_only],
        )?;
        tx.commit()?;
        let code = (0..6)
            .map(|i| &code[i * 4..i * 4 + 4])
            .collect::<Vec<_>>()
            .join("-");
        Ok(PairingCode {
            workspace_id: self.workspace_id.clone(),
            code,
            read_only,
            expires_at_ms,
        })
    }

    pub(super) fn review_code(&self, hash: &str, review: Review) -> Result<Grant> {
        review_grant(&self.db, hash, review)
    }

    /// The code and the grant are consumed/created together. A read-only
    /// code can never be upgraded by submitting a modified confirmation.
    pub(super) fn claim_code(&mut self, hash: &str, claim: Claim) -> Result<Grant> {
        ensure!(valid_digest(&claim.token_hash), "Invalid credential");
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let grant = review_grant(
            &tx,
            hash,
            Review {
                device_id: claim.grant.device_id.clone(),
                receive_only: claim.grant.read_only,
            },
        )?;
        ensure!(
            grant == claim.grant,
            "Pairing changed; review this workspace again"
        );
        let now = now_ms()?;
        ensure!(
            tx.execute(
                "DELETE FROM pairing_codes WHERE hash=?1 AND expires_at_ms>?2",
                params![hash, now]
            )? == 1,
            "Pairing code expired"
        );
        tx.execute(
            "INSERT INTO grants(device_id,read_only,granted_at_ms) VALUES(?1,?2,?3)",
            params![grant.device_id, grant.read_only, now],
        )?;
        tx.execute(
            "INSERT INTO https_access(device_id,token_hash) VALUES(?1,?2)",
            params![grant.device_id, claim.token_hash],
        )?;
        tx.commit()?;
        Ok(grant)
    }

    pub(super) fn check_offer(&self, grant: &Grant) -> Result<()> {
        ensure_workspace(&self.db, &self.workspace_id)?;
        validate_id(&grant.workspace_id)?;
        validate_device(&grant.server_id)?;
        ensure!(
            grant.device_id == self.device_id && grant.server_id != self.device_id,
            "This offer belongs to a different device"
        );
        ensure!(
            self.workspace_id == grant.workspace_id
                || crate::journal::may_adopt_workspace(&self.db)?,
            "This device already belongs to workspace '{}'. Use the same workspace or a separate device profile.",
            self.workspace_id
        );
        let pinned: Option<(String, bool)> = self
            .db
            .query_row("SELECT server_id,receive_only FROM remote", [], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })
            .optional()?;
        if let Some((server, ro)) = pinned {
            ensure!(
                server == grant.server_id,
                "This device is paired with another server"
            );
            ensure!(
                !ro || grant.read_only,
                "This device is receive-only. Request a receive-only connection."
            );
        }
        ensure!(
            !crate::journal::has_table(&self.db, "https_access")?
                && !self
                    .db
                    .query_row("SELECT EXISTS(SELECT 1 FROM grants)", [], |r| r
                        .get::<_, bool>(0))?,
            "Use a separate client device, not a server directory"
        );
        Ok(())
    }
}

fn review_grant(db: &Connection, hash: &str, review: Review) -> Result<Grant> {
    validate_device(&review.device_id)?;
    let (workspace_id, server_id, expires_at_ms, read_only): (String, String, i64, bool) = db
        .query_row(
            "SELECT workspace_id,device_id,expires_at_ms,read_only FROM device,pairing_codes
             WHERE hash=?1 AND expires_at_ms>?2 AND NOT EXISTS(SELECT 1 FROM remote)
               AND NOT EXISTS(SELECT 1 FROM grants WHERE device_id=?3)",
            params![hash, now_ms()?, review.device_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?
        .context("Code expired, already used or device already granted")?;
    ensure!(
        server_id != review.device_id,
        "A workspace cannot pair itself"
    );
    Ok(Grant {
        workspace_id,
        server_id,
        device_id: review.device_id,
        expires_at_ms,
        read_only: read_only || review.receive_only,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    fn review() -> Review {
        Review {
            device_id: "a".repeat(32),
            receive_only: false,
        }
    }

    #[test]
    fn preview_does_not_consume_and_claim_is_exact_one_use_and_revocable() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let mut server = Journal::init(&temp.path().join("remote"), "ops", vec![])?;
        assert!(server.pairing_code(false, 60).is_err());
        server.prepare_server()?;
        let code = server.pairing_code(true, 60)?;
        let hash = digest(clean_code(&code.code)?.as_bytes());
        let grant = server.review_code(&hash, review())?;
        assert!(server.devices()?.is_empty() && grant.read_only);
        let mut claim = Claim {
            grant: grant.clone(),
            token_hash: "b".repeat(64),
        };
        claim.grant.read_only = false;
        assert!(server.claim_code(&hash, claim).is_err());
        let token = "c".repeat(64);
        server.claim_code(
            &hash,
            Claim {
                grant: grant.clone(),
                token_hash: token.clone(),
            },
        )?;
        assert!(
            server
                .review_code(
                    &hash,
                    Review {
                        device_id: "d".repeat(32),
                        receive_only: false
                    }
                )
                .is_err()
        );
        assert_eq!(
            super::super::authorize(&server.db, &token)?,
            (grant.device_id.clone(), true)
        );
        use crate::journal::remote::protocol::{Request, VERSION};
        let hello = || Request::Hello {
            version: VERSION,
            workspace_id: "ops".into(),
            device_id: grant.device_id.clone(),
        };
        assert!(server.respond(&grant.device_id, false, hello()).is_err());
        assert!(
            server
                .respond_authenticated(&grant.device_id, Some(&token), false, hello())
                .is_ok()
        );
        server.revoke(&grant.device_id)?;
        server.grant(&grant.device_id, true)?;
        assert!(server.respond(&grant.device_id, false, hello()).is_ok());
        server.revoke(&grant.device_id)?;
        assert!(super::super::authorize(&server.db, &token).is_err());
        let code = server.pairing_code(false, 60)?;
        server
            .db
            .execute("UPDATE pairing_codes SET expires_at_ms=1", [])?;
        assert!(
            server
                .review_code(&digest(clean_code(&code.code)?.as_bytes()), review())
                .is_err()
        );
        Ok(())
    }
}
