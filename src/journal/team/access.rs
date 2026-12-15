//! Team grants are independent of legacy owner credentials. One transaction
//! consumes a reviewed invitation and installs its channel-specific grant.
use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

use super::{
    Action, Channel, Grant, Invitation, Joined, MemberKind, Offer, Reply, Request, Role, store,
};
use crate::journal::{Journal, capture::now_ms, digest, has_table, validate_id};

#[derive(Debug)]
pub(crate) struct RevokedCredential;
impl std::fmt::Display for RevokedCredential {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(DENIED)
    }
}
impl std::error::Error for RevokedCredential {}

#[derive(Debug)]
pub(crate) struct RejectedAction;
impl std::fmt::Display for RejectedAction {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Shared record operation rejected")
    }
}
impl std::error::Error for RejectedAction {}

const INVITE_BYTES: usize = 24;
const TOKEN_BYTES: usize = 32;
const DEVICE_PREFIX: &str = "td1.";
const MAX_INVITE_SECS: u64 = 3600;
pub(in crate::journal) const BROWSER_LIMIT_MS: i64 = 8 * 60 * 60 * 1000;
pub(in crate::journal) const BROWSER_IDLE_MS: i64 = 30 * 60 * 1000;
const DENIED: &str = "Team access is not available for this credential";
// Preserve a non-reusable fingerprint after revocation. This is access
// metadata, not content: neither this table nor active grants enter backups.
const ISSUED_SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS team_issued_credentials (
        hash TEXT PRIMARY KEY NOT NULL
    ) WITHOUT ROWID;
";

pub(in crate::journal) const SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS team_access (
        grant_id TEXT PRIMARY KEY NOT NULL,
        project_id TEXT NOT NULL,
        member TEXT NOT NULL,
        channel TEXT NOT NULL CHECK(channel IN ('device','browser')),
        grant_json TEXT NOT NULL,
        invite_hash TEXT UNIQUE,
        invite_issued_at INTEGER NOT NULL,
        invite_expires_at INTEGER NOT NULL,
        token_hash TEXT UNIQUE,
        joined_at INTEGER,
        last_seen_at INTEGER,
        session_expires_at INTEGER,
        revoked INTEGER NOT NULL DEFAULT 0 CHECK(revoked IN (0,1)),
        CHECK(grant_id IS json_extract(grant_json,'$.grant_id')),
        CHECK(project_id IS json_extract(grant_json,'$.project_id')),
        CHECK(member IS json_extract(grant_json,'$.member')),
        CHECK(channel IS json_extract(grant_json,'$.channel')),
        CHECK(invite_hash IS NULL OR token_hash IS NULL),
        CHECK(revoked=0 OR (invite_hash IS NULL AND token_hash IS NULL)),
        CHECK(token_hash IS NULL OR (joined_at IS NOT NULL AND last_seen_at IS NOT NULL)),
        CHECK(token_hash IS NULL OR ((channel='browser')=(session_expires_at IS NOT NULL)))
    );
    CREATE INDEX IF NOT EXISTS team_access_member ON team_access(project_id,member);
";

fn hex(value: &str, len: usize) -> bool {
    value.len() == len
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

pub(in crate::journal) fn random_hex<const N: usize>() -> Result<String> {
    let mut bytes = [0u8; N];
    rustls::crypto::aws_lc_rs::default_provider()
        .secure_random
        .fill(&mut bytes)
        .map_err(|_| anyhow::anyhow!("Cannot obtain operating system randomness"))?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

fn channel_name(channel: Channel) -> &'static str {
    match channel {
        Channel::Device => "device",
        Channel::Browser => "browser",
    }
}

fn grant_json(raw: &str) -> Result<Grant> {
    serde_json::from_str(raw).map_err(|_| anyhow::anyhow!(DENIED))
}

fn offer(db: &Connection, hash: &str, channel: Channel, now: i64) -> Result<Offer> {
    ensure!(has_table(db, "team_access")?, DENIED);
    let (raw, expires_at_ms): (String, i64) = db
        .query_row(
            "SELECT grant_json, invite_expires_at FROM team_access, device
             WHERE invite_hash=?1 AND channel=?2 AND revoked=0
               AND workspace_id=json_extract(grant_json,'$.workspace_id')
               AND device_id=json_extract(grant_json,'$.server_id')
               AND invite_issued_at<=?3 AND invite_expires_at>?3",
            params![hash, channel_name(channel), now],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?
        .context(DENIED)?;
    let grant = grant_json(&raw)?;
    ensure!(active_credential(db, &grant.grant_id, now)?, DENIED);
    Ok(Offer {
        grant,
        expires_at_ms,
    })
}

fn authorize(db: &Connection, hash: &str, channel: Channel, now: i64) -> Result<Grant> {
    ensure!(has_table(db, "team_access")?, DENIED);
    let raw: Option<String> = db
        .query_row(
            "SELECT grant_json FROM team_access, device
             WHERE token_hash=?1 AND channel=?2 AND revoked=0 AND joined_at<=?3
               AND workspace_id=json_extract(grant_json,'$.workspace_id')
               AND device_id=json_extract(grant_json,'$.server_id')
               AND (channel='device' OR (session_expires_at>?3
                    AND last_seen_at<=?3 AND last_seen_at>?3-?4))",
            params![hash, channel_name(channel), now, BROWSER_IDLE_MS],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(raw) = raw {
        let grant = grant_json(&raw)?;
        if active_credential(db, &grant.grant_id, now)? {
            return Ok(grant);
        }
        if channel == Channel::Device {
            return Err(RevokedCredential.into());
        }
        anyhow::bail!(DENIED);
    }
    // Only a known, retired proof warrants clearing the device credential.
    // Unknown server versions, unavailable databases and clock drift do not.
    if channel == Channel::Device
        && has_table(db, "team_issued_credentials")?
        && db.query_row(
            "SELECT EXISTS(SELECT 1 FROM team_issued_credentials WHERE hash=?1)
            AND NOT EXISTS(SELECT 1 FROM team_access WHERE token_hash=?1)",
            [hash],
            |r| r.get::<_, bool>(0),
        )?
    {
        return Err(RevokedCredential.into());
    }
    anyhow::bail!(DENIED)
}

fn checked_hash(token: &str, channel: Channel) -> Result<String> {
    let randomness = match channel {
        Channel::Device => token.strip_prefix(DEVICE_PREFIX).context(DENIED)?,
        Channel::Browser => token,
    };
    ensure!(hex(randomness, 2 * TOKEN_BYTES), DENIED);
    Ok(digest(token.as_bytes()))
}

fn touch_browser(db: &Connection, hash: &str, expected: &Grant) -> Result<()> {
    let now = now_ms()?;
    ensure!(
        authorize(db, hash, Channel::Browser, now)? == *expected,
        DENIED
    );
    // This only runs after a successful foreground operation. Do not extend an
    // expired/revoked session or let an old request rewind its idle timer.
    db.execute(
        "UPDATE team_access SET last_seen_at=?1 WHERE token_hash=?2",
        params![now, hash],
    )?;
    Ok(())
}

// Credentials issued from the account console have a second, nonrenewable
// lifetime and an explicit maintainer. Original operator grants are unchanged.
fn active_credential(db: &Connection, grant: &str, now: i64) -> Result<bool> {
    if !has_table(db, "account_credentials")? {
        return Ok(true);
    }
    crate::journal::accounts::authorized_device(db, grant, now)
}

/// Both operator and project-manager issuance run inside the authorizing transaction.
pub(in crate::journal) fn issue(
    tx: &Connection,
    grant: Grant,
    lifetime_secs: u64,
) -> Result<Invitation> {
    let Grant {
        project_id: project,
        member,
        device,
        channel,
        ..
    } = &grant;
    for id in [project, member, device] {
        validate_id(id)?;
    }
    ensure!(
        (1..=MAX_INVITE_SECS).contains(&lifetime_secs),
        "Choose a team invite expiry of 1–3600 seconds"
    );
    let code = random_hex::<INVITE_BYTES>()?;
    ensure!(
        !tx.is_autocommit(),
        "Invitation requires an authorization transaction"
    );
    if has_table(tx, "account_users")? {
        ensure!(
            !tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM account_users WHERE personal_id=?1)",
                [project],
                |row| row.get::<_, bool>(0)
            )?,
            "Personal notebooks cannot be shared"
        );
    }
    let now = now_ms()?;
    let expires_at_ms = now
        .checked_add((lifetime_secs as i64) * 1000)
        .context("Clock out of range")?;
    tx.execute(
        "INSERT INTO team_access(grant_id,project_id,member,channel,grant_json,invite_hash,
                                     invite_issued_at,invite_expires_at)
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8)",
        params![
            grant.grant_id,
            project,
            member,
            channel_name(*channel),
            serde_json::to_string(&grant)?,
            digest(code.as_bytes()),
            now,
            expires_at_ms
        ],
    )?;
    Ok(Invitation {
        offer: Offer {
            grant,
            expires_at_ms,
        },
        code,
    })
}

impl Journal {
    #[allow(clippy::too_many_arguments)] // The issuer must explicitly choose each grant field.
    pub fn team_invite(
        &mut self,
        project: &str,
        member: &str,
        kind: MemberKind,
        role: Role,
        channel: Channel,
        device: &str,
        lifetime_secs: u64,
    ) -> Result<Invitation> {
        self.require_https_server()?;
        let grant = Grant {
            workspace_id: self.workspace_id().to_owned(),
            server_id: self.device_id().to_owned(),
            project_id: project.into(),
            grant_id: random_hex::<16>()?,
            member: member.into(),
            kind,
            role,
            channel,
            device: device.into(),
        };
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute_batch(SCHEMA)?;
        store::setup(&tx)?;
        let invitation = issue(&tx, grant, lifetime_secs)?;
        tx.commit()?;
        Ok(invitation)
    }

    pub fn team_members(&self) -> Result<Vec<Grant>> {
        self.require_https_server()?;
        if !has_table(&self.db, "team_access")? {
            return Ok(vec![]);
        }
        let now = now_ms()?;
        let mut stmt = self.db.prepare(
            "SELECT grant_json FROM team_access, device
             WHERE token_hash IS NOT NULL AND revoked=0 AND joined_at<=?1
               AND workspace_id=json_extract(grant_json,'$.workspace_id')
               AND device_id=json_extract(grant_json,'$.server_id')
               AND (channel='device' OR (session_expires_at>?1 AND last_seen_at<=?1
                                        AND last_seen_at>?1-?2))
             ORDER BY project_id,member,grant_id",
        )?;
        let rows = stmt.query_map(params![now, BROWSER_IDLE_MS], |r| r.get::<_, String>(0))?;
        let mut members = Vec::new();
        for row in rows {
            let grant = grant_json(&row?)?;
            if active_credential(&self.db, &grant.grant_id, now)? {
                members.push(grant);
            }
        }
        Ok(members)
    }

    pub fn team_revoke(&mut self, grant_id: &str) -> Result<usize> {
        self.require_https_server()?;
        ensure!(hex(grant_id, 32), "Expected a team grant ID");
        if !has_table(&self.db, "team_access")? {
            return Ok(0);
        }
        Ok(self.db.execute(
            "UPDATE team_access SET revoked=1,invite_hash=NULL,token_hash=NULL WHERE grant_id=?1 AND revoked=0",
            [grant_id],
        )?)
    }

    pub fn team_revoke_member(&mut self, project: &str, member: &str) -> Result<usize> {
        self.require_https_server()?;
        validate_id(project)?;
        validate_id(member)?;
        if !has_table(&self.db, "team_access")? {
            return Ok(0);
        }
        Ok(self.db.execute(
            "UPDATE team_access SET revoked=1,invite_hash=NULL,token_hash=NULL
             WHERE project_id=?1 AND member=?2 AND revoked=0",
            params![project, member],
        )?)
    }

    pub fn team_offer(&self, code: &str, channel: Channel) -> Result<Offer> {
        self.require_https_server()?;
        ensure!(hex(code, 2 * INVITE_BYTES), DENIED);
        offer(&self.db, &digest(code.as_bytes()), channel, now_ms()?)
    }

    /// Mint a browser session secret. Disposable server-side fixtures may
    /// also explicitly mint a device secret. The native HTTPS claim route
    /// always uses team_claim_device and never returns a secret.
    pub fn team_claim(&mut self, code: &str, channel: Channel, expected: &Offer) -> Result<Joined> {
        let token = if channel == Channel::Device {
            format!("{DEVICE_PREFIX}{}", random_hex::<TOKEN_BYTES>()?)
        } else {
            random_hex::<TOKEN_BYTES>()?
        };
        let grant =
            self.claim_with_hash(code, channel, expected, &checked_hash(&token, channel)?)?;
        Ok(Joined { grant, token })
    }

    /// Install only a hash of the device's pre-persisted credential. After
    /// an uncertain response the device can authenticate with that secret;
    /// the invitation itself is still consumed exactly once.
    pub fn team_claim_device(
        &mut self,
        code: &str,
        expected: &Offer,
        credential_hash: &str,
    ) -> Result<Grant> {
        self.claim_with_hash(code, Channel::Device, expected, credential_hash)
    }

    fn claim_with_hash(
        &mut self,
        code: &str,
        channel: Channel,
        expected: &Offer,
        credential_hash: &str,
    ) -> Result<Grant> {
        self.require_https_server()?;
        ensure!(
            hex(code, 2 * INVITE_BYTES) && hex(credential_hash, 64),
            DENIED
        );
        let code_hash = digest(code.as_bytes());
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let now = now_ms()?;
        let actual = offer(&tx, &code_hash, channel, now)?;
        ensure!(
            actual == *expected,
            "Team invitation changed; review it again"
        );
        let absolute = if channel == Channel::Browser {
            Some(
                now.checked_add(BROWSER_LIMIT_MS)
                    .context("Clock out of range")?,
            )
        } else {
            None
        };
        ensure!(
            !tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM https_access WHERE token_hash=?1)
                    OR EXISTS(SELECT 1 FROM pairing_codes WHERE hash=?1)
                    OR EXISTS(SELECT 1 FROM team_access WHERE token_hash=?1 OR invite_hash=?1)",
                [credential_hash],
                |r| r.get::<_, bool>(0),
            )?,
            DENIED
        );
        tx.execute_batch(ISSUED_SCHEMA)?;
        ensure!(
            tx.execute(
                "INSERT INTO team_issued_credentials(hash) VALUES(?1) ON CONFLICT(hash) DO NOTHING",
                [credential_hash],
            )? == 1,
            DENIED
        );
        ensure!(
            tx.execute(
                "UPDATE team_access SET invite_hash=NULL,token_hash=?1,joined_at=?2,
                                        last_seen_at=?2,session_expires_at=?3
                 WHERE invite_hash=?4 AND revoked=0 AND invite_expires_at>?2",
                params![credential_hash, now, absolute, code_hash],
            )? == 1,
            DENIED
        );
        tx.commit()?;
        Ok(actual.grant)
    }

    pub fn team_logout(&mut self, token: &str, channel: Channel) -> Result<()> {
        self.require_https_server()?;
        let hash = checked_hash(token, channel)?;
        if has_table(&self.db, "team_access")? {
            self.db.execute(
                "UPDATE team_access SET revoked=1,token_hash=NULL WHERE token_hash=?1 AND channel=?2",
                params![hash, channel_name(channel)],
            )?;
        }
        Ok(())
    }

    pub(crate) fn team_check(&self, token: &str, channel: Channel) -> Result<Grant> {
        self.require_https_server()?;
        authorize(&self.db, &checked_hash(token, channel)?, channel, now_ms()?)
    }

    pub fn team_request(
        &mut self,
        token: &str,
        channel: Channel,
        request: Request,
    ) -> Result<Reply> {
        let admitted = self.team_check(token, channel)?;
        ensure!(admitted == request.grant, DENIED);
        let hash = checked_hash(token, channel)?;
        let writes = matches!(&request.action, Action::Write { .. });
        let renew = channel == Channel::Browser && !matches!(&request.action, Action::Status);
        ensure!(
            !writes || admitted.role == Role::Editor,
            "This team grant is read-only"
        );
        // Commit the record and idle renewal together. Returning a definite
        // rejection after a successful insert could cause a duplicate retry.
        let tx = self.db.transaction_with_behavior(if writes || renew {
            TransactionBehavior::Immediate
        } else {
            TransactionBehavior::Deferred
        })?;
        let grant = authorize(&tx, &hash, channel, now_ms()?)?;
        ensure!(grant == admitted, DENIED);
        let reply = match store::execute(&tx, &grant, request.action) {
            Ok(reply) => reply,
            Err(error) => {
                tx.rollback()?;
                ensure!(self.team_check(token, channel)? == grant, DENIED);
                if error.is::<rusqlite::Error>() || error.is::<serde_json::Error>() {
                    return Err(error);
                }
                // A definite validation failure, with no committed changes.
                return Err(error.context(RejectedAction));
            }
        };
        ensure!(reply.grant() == &grant, "Team reply has the wrong scope");
        if renew {
            touch_browser(&tx, &hash, &grant)?;
        } else {
            ensure!(authorize(&tx, &hash, channel, now_ms()?)? == grant, DENIED);
        }
        tx.commit()?;
        // Best-effort, minute-granularity activity metadata; it never
        // prolongs a device's absolute expiry or changes a write receipt.
        if channel == Channel::Device
            && !matches!(reply, Reply::Status { .. })
            && let Ok(now) = now_ms()
        {
            let _ = self.db.execute(
                "UPDATE team_access SET last_seen_at=?1
                WHERE token_hash=?2 AND revoked=0 AND last_seen_at<=?1-60000",
                params![now, hash],
            );
        }
        // Never translate a failed post-commit permission check into
        // validation failure: its delivery outcome is uncertain.
        ensure!(self.team_check(token, channel)? == grant, DENIED);
        Ok(reply)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{sync::Barrier, thread};

    fn new_server() -> Result<(tempfile::TempDir, Journal)> {
        let temp = tempfile::tempdir()?;
        let mut server = Journal::init(&temp.path().join("server"), "workspace", vec![])?;
        server.prepare_server()?;
        Ok((temp, server))
    }

    fn invite(
        server: &mut Journal,
        project: &str,
        role: Role,
        channel: Channel,
    ) -> Result<Invitation> {
        server.team_invite(
            project,
            "reviewer",
            MemberKind::Person,
            role,
            channel,
            "second-device",
            60,
        )
    }

    fn status(grant: &Grant) -> Request {
        Request {
            grant: grant.clone(),
            action: Action::Status,
        }
    }

    #[test]
    fn exact_preview_and_one_atomic_claim_do_not_grant_legacy_access() -> Result<()> {
        let (_temp, mut server) = new_server()?;
        assert!(server.team_members()?.is_empty());
        assert!(server.team_offer(&"a".repeat(48), Channel::Device).is_err());
        assert!(!has_table(&server.db, "team_access")?);
        let pending = invite(&mut server, "release", Role::Reader, Channel::Device)?;
        assert!(server.team_members()?.is_empty());
        assert_eq!(
            server.team_offer(&pending.code, Channel::Device)?,
            pending.offer
        );
        assert!(server.team_offer(&pending.code, Channel::Browser).is_err());
        let mut drifted = pending.offer.clone();
        drifted.grant.role = Role::Editor;
        assert!(
            server
                .team_claim(&pending.code, Channel::Device, &drifted)
                .is_err()
        );
        drifted = pending.offer.clone();
        drifted.grant.project_id = "private".into();
        assert!(
            server
                .team_claim(&pending.code, Channel::Device, &drifted)
                .is_err()
        );
        drifted = pending.offer.clone();
        drifted.expires_at_ms += 1;
        assert!(
            server
                .team_claim(&pending.code, Channel::Device, &drifted)
                .is_err()
        );
        assert_eq!(
            server.team_offer(&pending.code, Channel::Device)?,
            pending.offer
        );
        let path = server.directory().to_owned();
        let ready = Barrier::new(2);
        let f = || {
            let mut candidate = Journal::open(&path).unwrap();
            ready.wait();
            candidate.team_claim(&pending.code, Channel::Device, &pending.offer)
        };
        thread::scope(|s| -> Result<()> {
            let first = s.spawn(f);
            let second = s.spawn(f);
            let (a, b) = (first.join().unwrap(), second.join().unwrap());
            assert_ne!(a.is_ok(), b.is_ok());
            let joined = a.or(b)?;
            assert_eq!(joined.grant, pending.offer.grant);
            assert_eq!(server.team_members()?, vec![joined.grant.clone()]);
            assert!(server.devices()?.is_empty());
            let hash: String =
                server
                    .db
                    .query_row("SELECT token_hash FROM team_access", [], |r| r.get(0))?;
            assert_eq!(hash, digest(joined.token.as_bytes()));
            assert!(!server.db.query_row(
                "SELECT invite_hash IS NOT NULL FROM team_access",
                [],
                |r| r.get::<_, bool>(0)
            )?);
            assert!(server.team_offer(&pending.code, Channel::Device).is_err());
            assert!(server.team_check(&pending.code, Channel::Device).is_err());
            assert!(server.team_check(&joined.token, Channel::Browser).is_err());
            assert_eq!(
                server.team_check(&joined.token, Channel::Device)?,
                joined.grant
            );
            let raw = std::fs::read(path.join("journal.sqlite"))?;
            assert!(
                !raw.windows(joined.token.len())
                    .any(|x| x == joined.token.as_bytes())
            );
            assert!(
                !raw.windows(pending.code.len())
                    .any(|x| x == pending.code.as_bytes())
            );
            Ok(())
        })?;
        Ok(())
    }

    #[test]
    fn only_a_confirmed_revocation_is_terminal_for_a_saved_credential() -> Result<()> {
        let (_temp, mut server) = new_server()?;
        let bogus = "0".repeat(32);
        assert_eq!(server.team_revoke(&bogus)?, 0);
        let pending = invite(&mut server, "release", Role::Reader, Channel::Device)?;
        assert_eq!(server.team_revoke(&bogus)?, 0);
        assert_eq!(server.team_revoke(&pending.offer.grant.grant_id)?, 1);
        assert_eq!(server.team_revoke(&pending.offer.grant.grant_id)?, 0);
        let fresh = invite(&mut server, "release", Role::Reader, Channel::Device)?;
        let joined = server.team_claim(&fresh.code, Channel::Device, &fresh.offer)?;
        let unknown = format!("td1.{}", "0".repeat(64));
        assert!(
            !server
                .team_check(&unknown, Channel::Device)
                .unwrap_err()
                .is::<RevokedCredential>()
        );
        assert_eq!(server.team_revoke(&joined.grant.grant_id)?, 1);
        assert!(
            server
                .team_check(&joined.token, Channel::Device)
                .unwrap_err()
                .is::<RevokedCredential>()
        );
        assert_eq!(server.team_revoke(&joined.grant.grant_id)?, 0);
        Ok(())
    }

    #[test]
    fn failed_browser_renewal_never_contends_with_a_committed_save() -> Result<()> {
        let (_temp, mut server) = new_server()?;
        let invite = invite(&mut server, "release", Role::Editor, Channel::Browser)?;
        let joined = server.team_claim(&invite.code, Channel::Browser, &invite.offer)?;
        server.db.execute_batch("CREATE TEMP TRIGGER simulate_unavailable_renewal BEFORE UPDATE OF last_seen_at ON team_access BEGIN SELECT RAISE(ABORT,'cannot renew'); END;")?;
        let request = Request {
            grant: joined.grant,
            action: Action::Write {
                operation_id: "check-004".into(),
                base: None,
                resolves: None,
                reviewed: None,
                content: Box::new(super::super::Content::Iteration {
                    title: "Review".into(),
                    summary: "Gate not reached.".into(),
                    references: vec![],
                    open_work: vec![],
                    verification: vec![],
                }),
            },
        };
        assert!(
            server
                .team_request(&joined.token, Channel::Browser, request)
                .is_err()
        );
        let committed: i64 =
            server
                .db
                .query_row("SELECT count(*) FROM team_entries", [], |row| row.get(0))?;
        assert_eq!(committed, 0);
        Ok(())
    }

    #[test]
    fn request_uses_real_grant_and_refuses_reader_mutation() -> Result<()> {
        let (_temp, mut server) = new_server()?;
        let pending = invite(&mut server, "review", Role::Reader, Channel::Device)?;
        let joined = server.team_claim(&pending.code, Channel::Device, &pending.offer)?;
        let mut another_scope = status(&joined.grant);
        another_scope.grant.project_id = "unrelated".into();
        assert!(
            server
                .team_request(&joined.token, Channel::Device, another_scope)
                .is_err()
        );
        let mut elevated = status(&joined.grant);
        elevated.grant.role = Role::Editor;
        assert!(
            server
                .team_request(&joined.token, Channel::Device, elevated)
                .is_err()
        );
        assert_eq!(
            server
                .team_request(&joined.token, Channel::Device, status(&joined.grant))?
                .grant(),
            &joined.grant
        );
        let write = Request {
            grant: joined.grant.clone(),
            action: Action::Write {
                operation_id: "one".into(),
                base: None,
                resolves: None,
                reviewed: None,
                content: Box::new(crate::journal::team::Content::Iteration {
                    title: "Not authorized".into(),
                    summary: "Should not be saved".into(),
                    references: vec![],
                    open_work: vec![],
                    verification: vec![],
                }),
            },
        };
        assert!(
            server
                .team_request(&joined.token, Channel::Device, write)
                .is_err()
        );
        assert_eq!(
            server
                .db
                .query_row("SELECT count(*) FROM team_entries", [], |r| r
                    .get::<_, i64>(0))?,
            0
        );
        let legacy = server.pairing_code(true, 60)?;
        assert!(server.team_offer(&legacy.code, Channel::Device).is_err());
        assert!(server.team_logout(&joined.token, Channel::Browser).is_err());
        assert!(server.team_check(&joined.token, Channel::Device).is_ok());
        server.team_logout(&joined.token, Channel::Device)?;
        assert!(
            server
                .team_request(&joined.token, Channel::Device, status(&joined.grant))
                .is_err()
        );
        Ok(())
    }

    #[test]
    fn revocation_blocks_pending_and_claimed_devices_only_in_selected_project() -> Result<()> {
        let (_temp, mut server) = new_server()?;
        let pending = invite(&mut server, "review", Role::Editor, Channel::Device)?;
        let revoked = invite(&mut server, "review", Role::Editor, Channel::Browser)?;
        let allowed = invite(&mut server, "other", Role::Reader, Channel::Device)?;
        let authorized = server.team_claim(&allowed.code, Channel::Device, &allowed.offer)?;
        let joined = server.team_claim(&revoked.code, Channel::Browser, &revoked.offer)?;
        assert_eq!(server.team_revoke_member("review", "reviewer")?, 2);
        assert_eq!(server.team_revoke_member("review", "reviewer")?, 0);
        assert!(server.team_offer(&pending.code, Channel::Device).is_err());
        assert!(
            server
                .team_claim(&pending.code, Channel::Device, &pending.offer)
                .is_err()
        );
        assert!(server.team_check(&joined.token, Channel::Browser).is_err());
        assert_eq!(server.team_members()?, vec![authorized.grant.clone()]);
        assert_eq!(
            server.team_check(&authorized.token, Channel::Device)?,
            authorized.grant
        );
        server.team_revoke(&authorized.grant.grant_id)?;
        assert!(server.team_members()?.is_empty());
        let directly_revoked = invite(&mut server, "review", Role::Reader, Channel::Device)?;
        server.team_revoke(&directly_revoked.offer.grant.grant_id)?;
        assert!(
            server
                .team_offer(&directly_revoked.code, Channel::Device)
                .is_err()
        );
        Ok(())
    }

    #[test]
    fn browser_sessions_have_absolute_and_idle_expiry_without_status_renewal() -> Result<()> {
        let (_temp, mut server) = new_server()?;
        let expired = invite(&mut server, "review", Role::Reader, Channel::Browser)?;
        server.db.execute(
            "UPDATE team_access SET invite_expires_at=0 WHERE grant_id=?1",
            [&expired.offer.grant.grant_id],
        )?;
        assert!(server.team_offer(&expired.code, Channel::Browser).is_err());
        assert!(
            server
                .team_claim(&expired.code, Channel::Browser, &expired.offer)
                .is_err()
        );

        let pending = invite(&mut server, "review", Role::Reader, Channel::Browser)?;
        let joined = server.team_claim(&pending.code, Channel::Browser, &pending.offer)?;
        let actual: (i64, i64) = server.db.query_row(
            "SELECT joined_at,session_expires_at FROM team_access WHERE grant_id=?1",
            [&joined.grant.grant_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        assert_eq!(actual.1 - actual.0, BROWSER_LIMIT_MS);

        let stale = now_ms()? - 1000;
        server.db.execute(
            "UPDATE team_access SET last_seen_at=?1 WHERE grant_id=?2",
            params![stale, joined.grant.grant_id],
        )?;
        server.team_check(&joined.token, Channel::Browser)?;
        server.team_request(&joined.token, Channel::Browser, status(&joined.grant))?;
        let seen = |db: &Connection| {
            db.query_row(
                "SELECT last_seen_at FROM team_access WHERE grant_id=?1",
                [&joined.grant.grant_id],
                |r| r.get::<_, i64>(0),
            )
        };
        assert_eq!(seen(&server.db)?, stale);
        server.team_request(
            &joined.token,
            Channel::Browser,
            Request {
                grant: joined.grant.clone(),
                action: serde_json::from_value(serde_json::json!({
                    "action": "list", "query": null, "offset": 0
                }))?,
            },
        )?;
        assert!(seen(&server.db)? > stale);

        let token_hash = digest(joined.token.as_bytes());
        assert!(authorize(&server.db, &token_hash, Channel::Browser, actual.1).is_err());
        assert!(
            authorize(
                &server.db,
                &token_hash,
                Channel::Browser,
                seen(&server.db)? + BROWSER_IDLE_MS
            )
            .is_err()
        );
        assert!(
            authorize(
                &server.db,
                &token_hash,
                Channel::Browser,
                seen(&server.db)? - 1
            )
            .is_err()
        );
        assert!(server.team_check(&joined.token, Channel::Device).is_err());
        Ok(())
    }

    #[test]
    fn editor_writes_are_attributed_to_the_claimed_member_and_replay_once() -> Result<()> {
        let (_temp, mut server) = new_server()?;
        let pending = server.team_invite(
            "review",
            "review-agent",
            MemberKind::Agent,
            Role::Editor,
            Channel::Device,
            "agent-worker",
            60,
        )?;
        let joined = server.team_claim(&pending.code, Channel::Device, &pending.offer)?;
        let request = Request {
            grant: joined.grant.clone(),
            action: Action::Write {
                operation_id: "one".into(),
                base: None,
                resolves: None,
                reviewed: None,
                content: Box::new(crate::journal::team::Content::Iteration {
                    title: "Record the review gate".into(),
                    summary: "A human needs to acknowledge the change.".into(),
                    references: vec![],
                    open_work: vec![],
                    verification: vec![],
                }),
            },
        };
        let mut tampered = request.clone();
        tampered.grant.member = "other-person".into();
        assert!(
            server
                .team_request(&joined.token, Channel::Device, tampered)
                .is_err()
        );
        let Reply::Written {
            entry,
            replayed: false,
            ..
        } = server.team_request(&joined.token, Channel::Device, request.clone())?
        else {
            anyhow::bail!("Expected a new write");
        };
        assert_eq!(entry.author, joined.grant);
        assert_eq!(entry.project_id, "review");
        let Reply::Written {
            entry: replay,
            replayed: true,
            ..
        } = server.team_request(&joined.token, Channel::Device, request)?
        else {
            anyhow::bail!("Expected a replay receipt");
        };
        assert_eq!(entry, replay);
        Ok(())
    }

    #[test]
    fn a_device_claim_cannot_rebind_an_existing_credential() -> Result<()> {
        let (_temp, mut server) = new_server()?;
        let browser_invite = invite(&mut server, "review", Role::Reader, Channel::Browser)?;
        let browser = server.team_claim(
            &browser_invite.code,
            Channel::Browser,
            &browser_invite.offer,
        )?;
        let other_invite = invite(&mut server, "other", Role::Reader, Channel::Device)?;
        let other_device =
            server.team_claim(&other_invite.code, Channel::Device, &other_invite.offer)?;
        let legacy_id = "1".repeat(32);
        let legacy_hash = digest("2".repeat(64).as_bytes());
        server.grant(&legacy_id, true)?;
        server.db.execute(
            "INSERT INTO https_access(device_id,token_hash) VALUES(?1,?2)",
            params![legacy_id, legacy_hash],
        )?;

        let pending = invite(&mut server, "release", Role::Editor, Channel::Device)?;
        for forbidden in [
            legacy_hash,
            digest(browser.token.as_bytes()),
            digest(other_device.token.as_bytes()),
            digest(pending.code.as_bytes()),
        ] {
            assert!(
                server
                    .team_claim_device(&pending.code, &pending.offer, &forbidden)
                    .is_err()
            );
            assert_eq!(
                server.team_offer(&pending.code, Channel::Device)?,
                pending.offer
            );
        }
        let token = format!("{DEVICE_PREFIX}{}", "a".repeat(64));
        let token_hash = digest(token.as_bytes());
        let approved = server.team_claim_device(&pending.code, &pending.offer, &token_hash)?;
        assert_eq!(server.team_check(&token, Channel::Device)?, approved);
        assert!(server.team_check(&token, Channel::Browser).is_err());
        assert!(server.team_check(&token_hash, Channel::Device).is_err());
        assert!(
            server
                .team_claim_device(&pending.code, &pending.offer, &token_hash)
                .is_err()
        );
        server.team_revoke(&approved.grant_id)?;
        let renamed = invite(&mut server, "release", Role::Editor, Channel::Device)?;
        assert!(
            server
                .team_claim_device(&renamed.code, &renamed.offer, &token_hash)
                .is_err()
        );
        assert!(server.team_check(&token, Channel::Device).is_err());
        assert_eq!(
            server.team_offer(&renamed.code, Channel::Device)?,
            renamed.offer
        );
        Ok(())
    }
}
