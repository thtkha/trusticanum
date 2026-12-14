//! Native team membership has no owner transport, event sync or library lease.
//! One explicitly selected grant per private device profile. Never persist
//! shared record bodies; the server authorizes every read, including history.
use std::path::Path;

use anyhow::{Context, Result, ensure};
use rusqlite::{OptionalExtension, TransactionBehavior, params};
use serde::Serialize;

use super::{
    Journal, canonical_origin,
    client::{client, load_ca, post},
    has_table, valid_digest,
};
use crate::journal::{
    event::validate_id,
    team::{Action, Channel, Entry, Grant, Offer, Reply, Request, Role, Summary},
};

const SCHEMA: &str = "CREATE TABLE IF NOT EXISTS team_client(
    singleton INTEGER PRIMARY KEY CHECK(singleton=1), origin TEXT NOT NULL,
    grant_id TEXT NOT NULL, approved TEXT NOT NULL, token TEXT, ca BLOB
);";
const MAX_REPLY: u64 = 256 * 1024;
const REJOIN: &str =
    "The selected team membership has changed. Check team status before continuing.";

#[derive(Debug)]
pub struct TeamDenied;
impl std::fmt::Display for TeamDenied {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.write_str(
            "Team access ended or was refused. Ask the administrator for a new invitation.",
        )
    }
}
impl std::error::Error for TeamDenied {}

#[derive(Debug)]
pub struct TeamRejected;
impl std::fmt::Display for TeamRejected {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.write_str("Team operation rejected. Check your role, project, operation ID, references and current version.")
    }
}
impl std::error::Error for TeamRejected {}

#[derive(Clone, Debug, Serialize)]
pub struct Destination {
    pub origin: String,
    pub grant: Grant,
}

fn check_grant(grant: &Grant) -> Result<()> {
    for s in [
        &grant.workspace_id,
        &grant.project_id,
        &grant.member,
        &grant.device,
    ] {
        validate_id(s)?;
    }
    for id in [&grant.server_id, &grant.grant_id] {
        ensure!(
            id.len() == 32
                && id
                    .bytes()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()),
            "Invalid team identity"
        );
    }
    ensure!(
        grant.channel == Channel::Device,
        "Use a device invitation, not a browser invitation"
    );
    Ok(())
}

fn valid_id(id: &str) -> bool {
    id.len() == 32
        && id
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}
fn valid_key(key: &str) -> bool {
    key.strip_prefix("shared:").is_some_and(valid_digest)
}

fn entry_valid(entry: &Entry, target: &Grant) -> bool {
    valid_key(&entry.key)
        && valid_id(&entry.record_id)
        && entry.created_at_ms > 0
        && entry.project_id == target.project_id
        && entry.author.project_id == target.project_id
        && entry.author.workspace_id == target.workspace_id
        && entry.author.server_id == target.server_id
        && valid_id(&entry.author.grant_id)
        && entry.author.role == Role::Editor
        && entry.base.as_deref().is_none_or(valid_key)
        && entry.resolves.as_deref().is_none_or(valid_key)
}

fn rows_valid(
    items: &[Summary],
    offset: usize,
    next: Option<usize>,
    history: Option<&str>,
) -> bool {
    let mut keys = std::collections::BTreeSet::new();
    items.len() <= 20
        && next.is_none_or(|n| !items.is_empty() && Some(n) == offset.checked_add(items.len()))
        && items.iter().all(|r| {
            valid_key(&r.key)
                && keys.insert(&r.key)
                && valid_id(&r.record_id)
                && r.created_at_ms > 0
                && history.is_none_or(|id| id == r.record_id)
        })
}

fn invitation(code: &str) -> Result<String> {
    let code = code.trim();
    ensure!(
        code.len() == 48 && code.bytes().all(|b| b.is_ascii_hexdigit()),
        "Expected a one-time device invitation"
    );
    Ok(format!("Invite {}", code.to_ascii_lowercase()))
}

pub fn preview_team(origin: &str, code: &str, ca: Option<&Path>) -> Result<Offer> {
    let origin = canonical_origin(origin)?;
    let agent = client(load_ca(ca)?.as_deref())?;
    let offer: Offer = post(
        &agent,
        &origin,
        "/v2/team/preview",
        &invitation(code)?,
        &serde_json::json!({}),
        4096,
    )?;
    check_grant(&offer.grant)?;
    Ok(offer)
}

// Credential is deliberately not Clone, Debug, Serialize, or available through
// the webview. A member can have both an owner device and a team on this machine.
pub struct TeamClient {
    destination: Destination,
    agent: ureq::Agent,
    token: String,
}

impl Journal {
    pub fn join_team(
        &mut self,
        origin: &str,
        code: &str,
        ca: Option<&Path>,
        expected: &Offer,
    ) -> Result<Grant> {
        check_grant(&expected.grant)?;
        let origin = canonical_origin(origin)?;
        let ca = load_ca(ca)?;
        let agent = client(ca.as_deref())?;
        // Serialize joins without holding a SQLite write transaction across
        // the network; stalled enrollment must not prevent evidence capture.
        let guard =
            crate::journal::activity::open_lock(&self.directory().join("team-join.lock"), true)?;
        guard
            .try_lock()
            .context("Another team enrollment is in progress")?;
        ensure!(
            !has_table(&self.db, "https_access")?,
            "Use a personal device profile, not a server directory"
        );
        self.db.execute_batch(SCHEMA)?;
        ensure!(
            self.team_client()?.is_none(),
            "Leave the current team first, or select a separate private device profile"
        );
        let auth = invitation(code)?;
        // Persist the random proof BEFORE consuming a one-use invitation.
        // On a dropped response the next authenticated status request recovers
        // the membership without redeeming or storing the invitation again.
        let credential_hash =
            self.prepare_team_enrollment(&origin, &expected.grant, ca.as_deref())?;
        let claim = serde_json::json!({"offer":expected, "credential_hash":credential_hash});
        let reply: Result<Grant> = post(&agent, &origin, "/v2/team/claim", &auth, &claim, 4096);
        match reply {
            Ok(joined) => {
                ensure!(joined == expected.grant, REJOIN);
                Ok(joined)
            }
            Err(err) if err.is::<TeamDenied>() || err.is::<TeamRejected>() => {
                self.clear_team_inner(&expected.grant.grant_id)?;
                Err(err)
            }
            Err(err) => Err(err.context(
                "Enrollment response uncertain. Check team status before trying again; the credential was saved.",
            )),
        }
    }

    fn prepare_team_enrollment(
        &mut self,
        origin: &str,
        grant: &Grant,
        ca: Option<&[u8]>,
    ) -> Result<String> {
        let token = format!("td1.{}", super::random_hex::<32>()?);
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        ensure!(
            !has_table(&tx, "https_access")?,
            "Cannot join a team as a server"
        );
        let written = tx.execute(
            "INSERT INTO team_client(singleton,origin,grant_id,approved,token,ca) VALUES(1,?1,?2,?3,?4,?5)
             ON CONFLICT(singleton) DO UPDATE SET origin=excluded.origin,grant_id=excluded.grant_id,
                approved=excluded.approved,token=excluded.token,ca=excluded.ca
             WHERE team_client.token IS NULL",
            params![origin, grant.grant_id, serde_json::to_string(grant)?, token, ca],
        )?;
        ensure!(written == 1, REJOIN);
        tx.commit()?;
        Ok(crate::journal::digest(token.as_bytes()))
    }

    pub fn team_client(&self) -> Result<Option<TeamClient>> {
        if !has_table(&self.db, "team_client")? {
            return Ok(None);
        }
        let row = self.db.query_row(
            "SELECT origin,grant_id,approved,token,ca FROM team_client WHERE singleton=1 AND token IS NOT NULL",
            [],
            |r| Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, Option<Vec<u8>>>(4)?,
            )),
        ).optional()?;
        let Some((origin, id, json, token, ca)) = row else {
            return Ok(None);
        };
        let grant: Grant = serde_json::from_str(&json)
            .context("Corrupt membership. Check your private device profile.")?;
        check_grant(&grant)?;
        ensure!(
            canonical_origin(&origin)? == origin
                && grant.grant_id == id
                && token.strip_prefix("td1.").is_some_and(valid_digest),
            REJOIN
        );
        Ok(Some(TeamClient {
            destination: Destination { origin, grant },
            agent: client(ca.as_deref())?,
            token,
        }))
    }

    /// Erase just the matching local credential after a confirmed denial or
    /// logout. A late reply cannot erase a newly selected membership.
    pub fn clear_team_credential(&self, grant_id: &str) -> Result<()> {
        let guard =
            crate::journal::activity::open_lock(&self.directory().join("team-join.lock"), true)?;
        guard.try_lock().context("Team enrollment in progress")?;
        self.clear_team_inner(grant_id)
    }

    fn clear_team_inner(&self, grant_id: &str) -> Result<()> {
        self.db.execute(
            "UPDATE team_client SET token=NULL,ca=NULL,approved='{}',origin='',grant_id='' WHERE singleton=1 AND grant_id=?1",
            [grant_id],
        )?;
        Ok(())
    }

    pub fn leave_team(&self, grant_id: &str) -> Result<()> {
        let c = self.team_client()?.context(REJOIN)?;
        ensure!(c.destination.grant.grant_id == grant_id, REJOIN);
        let done: Result<serde_json::Value> = post(
            &c.agent,
            &c.destination.origin,
            "/v2/team/logout",
            &c.auth(),
            &serde_json::json!({}),
            4096,
        );
        if let Err(e) = done
            && !e.is::<TeamDenied>()
        {
            return Err(e);
        }
        self.clear_team_credential(grant_id)
    }
}

impl TeamClient {
    pub fn destination(&self) -> &Destination {
        &self.destination
    }

    fn auth(&self) -> String {
        format!("Team {}", self.token)
    }

    pub fn request(&self, expected: &Grant, action: Action) -> Result<Reply> {
        ensure!(expected == &self.destination.grant, REJOIN);
        if matches!(action, Action::Write { .. }) {
            ensure!(
                expected.role == Role::Editor,
                "This team membership is read-only"
            );
        }
        let request = Request {
            grant: expected.clone(),
            action,
        };
        let response: Reply = post(
            &self.agent,
            &self.destination.origin,
            "/v2/team/request",
            &self.auth(),
            &request,
            MAX_REPLY,
        )?;
        ensure!(response.grant() == expected, REJOIN);
        let valid = match (&request.action, &response) {
            (Action::Status, Reply::Status { .. }) => true,
            (
                Action::List {
                    offset, snapshot, ..
                },
                Reply::List {
                    items,
                    next_offset,
                    snapshot: pin,
                    ..
                },
            ) => {
                valid_digest(pin)
                    && snapshot.as_ref().is_none_or(|s| s == pin)
                    && rows_valid(items, *offset, *next_offset, None)
            }
            (
                Action::History {
                    record_id,
                    offset,
                    snapshot,
                },
                Reply::History {
                    items,
                    next_offset,
                    snapshot: pin,
                    ..
                },
            ) => {
                valid_digest(pin)
                    && snapshot.as_ref().is_none_or(|s| s == pin)
                    && rows_valid(items, *offset, *next_offset, Some(record_id))
            }
            (Action::Read { key }, Reply::Read { entry, .. }) => {
                entry_valid(entry, expected) && &entry.key == key
            }
            (
                Action::ReadWithContext { key },
                Reply::ReadWithContext {
                    entry,
                    current,
                    unresolved,
                    ..
                },
            ) => {
                entry_valid(entry, expected)
                    && &entry.key == key
                    && current.record_id == entry.record_id
                    && current.kind == entry.content.kind()
                    && valid_key(&current.key)
                    && !current.conflict
                    && (!entry.conflict || current.key != *key)
                    && (!*unresolved || entry.conflict)
                    && current.created_at_ms > 0
            }
            (
                Action::Write {
                    base,
                    resolves,
                    content,
                    ..
                },
                Reply::Written { entry, .. },
            ) => {
                entry_valid(entry, expected)
                    && entry.author == *expected
                    && &entry.base == base
                    && &entry.resolves == resolves
                    && entry.content == **content
            }
            _ => false,
        };
        ensure!(valid, "Team reply did not match the requested operation");
        Ok(response)
    }

    pub fn status(&self) -> Result<&Destination> {
        self.request(&self.destination.grant, Action::Status)?;
        Ok(&self.destination)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::journal::team::MemberKind;

    #[test]
    fn lost_device_claim_response_recovers_from_persisted_proof() -> Result<()> {
        let root = tempfile::tempdir()?;
        let dir = root.path().join("device");
        let mut server = Journal::init(&root.path().join("server"), "engineering", vec![])?;
        server.prepare_server()?;
        let invitation = server.team_invite(
            "release",
            "Reviewer",
            MemberKind::Person,
            Role::Reader,
            Channel::Device,
            "home",
            60,
        )?;
        let grant = &invitation.offer.grant;
        let mut device = Journal::open_or_setup(&dir)?;
        device.db.execute_batch(SCHEMA)?;
        let hash = device.prepare_team_enrollment("https://127.0.0.1:8443", grant, None)?;
        assert!(
            device
                .prepare_team_enrollment("https://127.0.0.1:8443", grant, None)
                .is_err()
        );
        // The server accepted, but no reply reached the client process.
        server.team_claim_device(&invitation.code, &invitation.offer, &hash)?;
        drop(device);
        let reopened = Journal::open(&dir)?;
        let restored = reopened
            .team_client()?
            .context("saved credential missing")?;
        assert_eq!(server.team_check(&restored.token, Channel::Device)?, *grant);
        assert!(
            server
                .team_offer(&invitation.code, Channel::Device)
                .is_err()
        );
        reopened.clear_team_credential("unrelated")?;
        assert!(reopened.team_client()?.is_some());
        reopened.clear_team_credential(&grant.grant_id)?;
        assert!(reopened.team_client()?.is_none());
        assert_eq!(server.team_members()?, vec![grant.clone()]);
        Ok(())
    }
}
