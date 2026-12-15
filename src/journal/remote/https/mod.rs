//! A second transport for the existing receipt protocol. A pairing code is
//! never an event credential. The server stores hashes, not reusable tokens.
mod browse;
mod client;
mod listener;
mod objects;
mod pairing;
mod recovery;
mod team_device;

use super::Journal;
use crate::journal::has_table;
use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior};

pub use browse::CacheReport;
pub(super) use client::Https;
pub use client::{canonical_origin, configured_ca};
pub use listener::{AccountConfig, serve, serve_configured, serve_with, serve_with_accounts};
pub use pairing::{Pairing, PairingCode};
pub use recovery::{Overview, Protection, Snapshot};
pub use team_device::{Destination, TeamClient, TeamDenied, TeamRejected, preview_team};

const SERVER_SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS pairing_codes (
        hash TEXT PRIMARY KEY NOT NULL, expires_at_ms INTEGER NOT NULL,
        read_only INTEGER NOT NULL CHECK(read_only IN (0,1))
    );
    CREATE TABLE IF NOT EXISTS https_access (
        device_id TEXT PRIMARY KEY NOT NULL REFERENCES grants(device_id) ON DELETE CASCADE,
        token_hash TEXT NOT NULL UNIQUE
    );";

fn random_hex<const N: usize>() -> Result<String> {
    let mut bytes = [0u8; N];
    rustls::crypto::aws_lc_rs::default_provider()
        .secure_random
        .fill(&mut bytes)
        .map_err(|_| anyhow::anyhow!("Cannot obtain operating system randomness"))?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

fn valid_digest(text: &str) -> bool {
    text.len() == 64
        && text
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

impl Journal {
    pub fn prepare_server(&mut self) -> Result<()> {
        self.require_server()?;
        if !has_table(&self.db, "https_access")? {
            let tx = self
                .db
                .transaction_with_behavior(TransactionBehavior::Immediate)?;
            tx.execute_batch(SERVER_SCHEMA)?;
            tx.commit()?;
        }
        Ok(())
    }

    pub fn require_https_server(&self) -> Result<()> {
        self.require_server()?;
        ensure!(
            has_table(&self.db, "https_access")?,
            "Not an HTTPS workspace. Use server init for a new workspace or server adopt --workspace NAME for an existing dedicated receiver."
        );
        Ok(())
    }
}

/// Call this in the same transaction as the protected operation. Even if a
/// request was admitted earlier, a revoked or replaced token must fail here.
pub(super) fn authorize(db: &Connection, hash: &str) -> Result<(String, bool)> {
    db.query_row(
        "SELECT device_id, read_only FROM grants JOIN https_access USING(device_id)
        WHERE token_hash=?1",
        [hash],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )
    .optional()?
    .context("Device is not authorized")
}
