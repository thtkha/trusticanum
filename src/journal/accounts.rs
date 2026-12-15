//! Account identities, personal notebooks and project-specific authorization.
//!
//! This layer only runs on dedicated server state. A legacy owner credential
//! is never an account, and a server administrator is not a content reader.
//! Personal and team records use the same versioned store but disjoint IDs.
//! Session tokens, sign-in proofs and live device grants are not restorable.
use std::path::PathBuf;

use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};

use super::{Journal, capture::now_ms, digest, has_table, team, validate_id};
use team::{Channel, Grant, MemberKind, Role, random_hex};

mod control;
mod dashboard;
mod devices;
pub(super) use devices::authorized as authorized_device;
pub(super) mod recovery;
mod session;

pub(crate) use control::Change;
pub(crate) use dashboard::{AuditQuery, Dashboard};

const DENIED: &str = "This account cannot perform this action";
const PRIVATE: &str = "private:";
const MAX_ACCOUNTS: i64 = 1000;
const MAX_PROJECTS: i64 = 1000;
const MAX_ASSIGNMENTS: i64 = 20_000;
const MAX_SESSIONS: i64 = 16;

const SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS account_policy (
        singleton INTEGER PRIMARY KEY CHECK(singleton=1),
        issuer TEXT NOT NULL, groups_claim TEXT,
        version INTEGER NOT NULL DEFAULT 1,
        bootstrapped INTEGER NOT NULL DEFAULT 0 CHECK(bootstrapped IN (0,1))
    );
    CREATE TABLE IF NOT EXISTS account_users (
        id TEXT PRIMARY KEY NOT NULL,
        issuer TEXT NOT NULL, subject TEXT NOT NULL,
        personal_id TEXT UNIQUE NOT NULL, name TEXT NOT NULL,
        admin INTEGER NOT NULL CHECK(admin IN (0,1)),
        disabled INTEGER NOT NULL CHECK(disabled IN (0,1)),
        admitted INTEGER NOT NULL DEFAULT 1 CHECK(admitted IN (0,1)),
        groups_json TEXT NOT NULL DEFAULT '[]',
        last_login_ms INTEGER NOT NULL DEFAULT 0,
        UNIQUE(issuer,subject)
    );
    CREATE TABLE IF NOT EXISTS account_projects (
        id TEXT PRIMARY KEY NOT NULL, name TEXT NOT NULL
    );
    CREATE TABLE IF NOT EXISTS account_roles (
        project TEXT NOT NULL REFERENCES account_projects(id),
        user_id TEXT NOT NULL REFERENCES account_users(id),
        role TEXT NOT NULL CHECK(role IN ('reader','editor','manager')),
        PRIMARY KEY(project,user_id)
    );
    CREATE INDEX IF NOT EXISTS account_roles_person ON account_roles(user_id,project);
    CREATE TABLE IF NOT EXISTS account_groups (
        project TEXT NOT NULL REFERENCES account_projects(id),
        group_name TEXT NOT NULL,
        role TEXT NOT NULL CHECK(role IN ('reader','editor')),
        PRIMARY KEY(project,group_name)
    );
    CREATE INDEX IF NOT EXISTS account_groups_name ON account_groups(group_name,project);
    CREATE TABLE IF NOT EXISTS account_sessions (
        id TEXT PRIMARY KEY NOT NULL,
        token_hash TEXT UNIQUE NOT NULL, binding TEXT NOT NULL,
        user_id TEXT NOT NULL REFERENCES account_users(id),
        created_ms INTEGER NOT NULL, last_seen_ms INTEGER NOT NULL
    );
    CREATE INDEX IF NOT EXISTS account_session_user ON account_sessions(user_id,created_ms);
    CREATE TABLE IF NOT EXISTS account_credentials (
        grant_id TEXT PRIMARY KEY NOT NULL REFERENCES team_access(grant_id),
        issued_by TEXT NOT NULL REFERENCES account_users(id),
        expires_ms INTEGER NOT NULL
    );
    CREATE TABLE IF NOT EXISTS account_links (
        grant_id TEXT PRIMARY KEY NOT NULL REFERENCES account_credentials(grant_id)
    );
    CREATE TABLE IF NOT EXISTS account_environment (
        singleton INTEGER PRIMARY KEY CHECK(singleton=1), binding TEXT NOT NULL
    );
    CREATE TABLE IF NOT EXISTS account_audit (
        seq INTEGER PRIMARY KEY, at_ms INTEGER NOT NULL,
        actor TEXT NOT NULL, action TEXT NOT NULL, target TEXT NOT NULL
    );
    CREATE INDEX IF NOT EXISTS account_audit_kind ON account_audit(action,seq DESC);
    CREATE INDEX IF NOT EXISTS account_audit_receipt ON account_audit(target,seq DESC) WHERE action IN ('verified_backup','verification_failed');
    CREATE TRIGGER IF NOT EXISTS account_invitation_created
    AFTER INSERT ON team_access BEGIN
        UPDATE account_policy SET version=version+1;
        INSERT INTO account_audit(at_ms,actor,action,target)
        VALUES(CAST(unixepoch('subsec')*1000 AS INTEGER),'service','credential_issued',NEW.grant_id);
    END;
    CREATE TRIGGER IF NOT EXISTS account_invitation_joined
    AFTER UPDATE OF joined_at ON team_access WHEN OLD.joined_at IS NULL AND NEW.joined_at IS NOT NULL BEGIN
        UPDATE account_policy SET version=version+1;
        INSERT INTO account_audit(at_ms,actor,action,target)
        VALUES(CAST(unixepoch('subsec')*1000 AS INTEGER),'service','credential_joined',NEW.grant_id);
    END;
    CREATE TRIGGER IF NOT EXISTS account_invitation_revoked
    AFTER UPDATE OF revoked ON team_access WHEN OLD.revoked=0 AND NEW.revoked=1 BEGIN
        UPDATE account_policy SET version=version+1;
        INSERT INTO account_audit(at_ms,actor,action,target)
        VALUES(CAST(unixepoch('subsec')*1000 AS INTEGER),'service','credential_revoked',NEW.grant_id);
    END;
    CREATE TRIGGER IF NOT EXISTS no_private_invitation
    BEFORE INSERT ON team_access WHEN EXISTS(
        SELECT 1 FROM account_users WHERE personal_id=NEW.project_id)
    BEGIN SELECT RAISE(ABORT,'Private notebooks cannot be shared'); END;
    CREATE TRIGGER IF NOT EXISTS no_private_project
    BEFORE INSERT ON account_projects WHEN EXISTS(
        SELECT 1 FROM account_users WHERE personal_id=NEW.id)
    BEGIN SELECT RAISE(ABORT,'Private notebooks cannot be shared'); END;
    CREATE TRIGGER IF NOT EXISTS reserve_personal_notebook
    BEFORE INSERT ON account_users WHEN EXISTS(
        SELECT 1 FROM account_projects WHERE id=NEW.personal_id
        UNION ALL SELECT 1 FROM team_access WHERE project_id=NEW.personal_id)
    BEGIN SELECT RAISE(ABORT,'Notebook ID is already in use'); END;
    CREATE VIEW IF NOT EXISTS account_shared_projects AS
        SELECT id,coalesce((SELECT name FROM account_projects WHERE id=p.id),id) AS name
        FROM (SELECT id FROM account_projects UNION SELECT project_id FROM team_access
            UNION SELECT DISTINCT project_id FROM team_entries) p
        WHERE NOT EXISTS(SELECT 1 FROM account_users WHERE personal_id=p.id);
";

/// One trusted issuer per server. The subject is opaque and case-sensitive.
/// Changes to client, origin or sign-in policy invalidate existing sessions.
pub(crate) struct Policy {
    pub issuer: String,
    pub groups_claim: Option<String>,
    pub allowed_group: Option<String>,
    pub allow_signup: bool,
    pub bootstrap_subject: Option<String>,
    pub admin_api: bool,
    pub backup_to: Option<PathBuf>,
    pub binding: String,
}

/// Session IDs may be shown in the console. Only an independently generated
/// 256-bit secret in an HttpOnly cookie can be used to authenticate.
pub(crate) struct Principal {
    id: String,
    session_id: String,
    personal_id: String,
    name: String,
    admin: bool,
    groups: Vec<String>,
    last_login_ms: i64,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Access {
    Reader,
    Editor,
    Manager,
}

impl Access {
    fn name(self) -> &'static str {
        match self {
            Self::Reader => "reader",
            Self::Editor => "editor",
            Self::Manager => "manager",
        }
    }

    fn from_name(name: &str) -> Result<Self> {
        match name {
            "reader" => Ok(Self::Reader),
            "editor" => Ok(Self::Editor),
            "manager" => Ok(Self::Manager),
            _ => anyhow::bail!("Invalid stored project role"),
        }
    }

    fn content_role(self) -> Role {
        match self {
            Self::Reader => Role::Reader,
            Self::Editor | Self::Manager => Role::Editor,
        }
    }
}

#[derive(Debug)]
pub(crate) struct Problem(pub &'static str);
impl std::fmt::Display for Problem {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.write_str(self.0)
    }
}
impl std::error::Error for Problem {}

fn label(s: &str, max: usize) -> bool {
    !s.is_empty()
        && s.len() <= max
        && s.trim() == s
        && !s
            .chars()
            .any(|c| c.is_control() || matches!(c,'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}'))
}

fn setup(db: &Connection) -> Result<()> {
    db.execute_batch(team::GRANT_SCHEMA)?;
    team::setup_team_history(db)?;
    db.execute_batch(SCHEMA)?;
    // Direct CLI operations and code redemption can change the very same
    // credentials a browser is reviewing. Record the resulting state change
    // atomically (separate from any human request) without recording a code,
    // a token or a fingerprint thereof. Scratch verifiers have no owner grants.
    if has_table(db, "grants")? {
        db.execute_batch("
            CREATE TRIGGER IF NOT EXISTS account_owner_added
            AFTER INSERT ON grants BEGIN
                UPDATE account_policy SET version=version+1;
                INSERT INTO account_audit(at_ms,actor,action,target)
                VALUES(CAST(unixepoch('subsec')*1000 AS INTEGER),'service','owner_device_added',NEW.device_id);
            END;
            CREATE TRIGGER IF NOT EXISTS account_owner_updated
            AFTER UPDATE OF read_only,granted_at_ms ON grants BEGIN
                UPDATE account_policy SET version=version+1;
                INSERT INTO account_audit(at_ms,actor,action,target)
                VALUES(CAST(unixepoch('subsec')*1000 AS INTEGER),'service','owner_device_updated',NEW.device_id);
            END;
            CREATE TRIGGER IF NOT EXISTS account_owner_revoked
            AFTER DELETE ON grants BEGIN
                UPDATE account_policy SET version=version+1;
                INSERT INTO account_audit(at_ms,actor,action,target)
                VALUES(CAST(unixepoch('subsec')*1000 AS INTEGER),'service','owner_device_revoked',OLD.device_id);
            END;")?;
    }
    // Older servers must not serve or back up this data without the account
    // authorization layer. Existing unconfigured journals stay at v2.
    db.pragma_update(None, "user_version", 3)?;
    Ok(())
}

fn audit(db: &Connection, actor: &str, action: &str, target: &str) -> Result<()> {
    ensure!(
        !db.is_autocommit(),
        "Access changes must be audited atomically"
    );
    db.execute(
        "INSERT INTO account_audit(at_ms,actor,action,target) VALUES(?1,?2,?3,?4)",
        params![now_ms()?, actor, action, target],
    )?;
    Ok(())
}

fn changed(db: &Connection) -> Result<()> {
    db.execute("UPDATE account_policy SET version=version+1", [])?;
    Ok(())
}

fn revision(db: &Connection) -> Result<i64> {
    Ok(db.query_row("SELECT version FROM account_policy", [], |row| row.get(0))?)
}

pub(super) fn account_grant_id(server: &str, project: &str, user: &str) -> Result<String> {
    Ok(digest(&serde_json::to_vec(&(
        "account-grant-v1",
        server,
        project,
        user,
    ))?)[..32]
        .to_owned())
}

fn scoped_grant(db: &Connection, user: &Principal, project: &str, role: Access) -> Result<Grant> {
    let (workspace_id, server_id): (String, String) =
        db.query_row("SELECT workspace_id,device_id FROM device", [], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })?;
    // Grant ID binds authored versions/retries to the stable principal, not
    // an expiring credential. The public grant alone is never authorization.
    let id = account_grant_id(&server_id, project, &user.id)?;
    Ok(Grant {
        workspace_id,
        server_id,
        project_id: project.to_owned(),
        grant_id: id,
        member: format!("{} · {}", user.name, &user.id[..8]),
        kind: MemberKind::Person,
        role: role.content_role(),
        channel: Channel::Browser,
        device: "web".to_owned(),
    })
}

#[derive(Serialize)]
pub struct AccountSummary {
    pub id: String,
    pub issuer: String,
    pub subject: String,
    pub name: String,
    pub admin: bool,
    pub disabled: bool,
}

impl Journal {
    pub(crate) fn prepare_accounts(&mut self, policy: &Policy) -> Result<()> {
        self.require_https_server()?;
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        setup(&tx)?;
        tx.execute(
            "INSERT OR IGNORE INTO account_policy(singleton,issuer,groups_claim) VALUES(1,?1,?2)",
            params![policy.issuer, policy.groups_claim],
        )?;
        // Permit correction of initial discovery/configuration mistakes
        // without ever reassigning an existing identity to another issuer.
        tx.execute(
            "UPDATE account_policy SET issuer=?1,groups_claim=?2
             WHERE NOT EXISTS(SELECT 1 FROM account_users)",
            params![policy.issuer, policy.groups_claim],
        )?;
        ensure!(
            tx.query_row(
                "SELECT issuer=?1 AND groups_claim IS ?2 FROM account_policy",
                params![policy.issuer, policy.groups_claim],
                |row| row.get::<_, bool>(0)
            )?,
            "This server is bound to another OIDC issuer or groups claim. Do not silently remap accounts or groups."
        );
        let previous: Option<String> = tx
            .query_row("SELECT binding FROM account_environment", [], |row| {
                row.get(0)
            })
            .optional()?;
        if previous
            .as_deref()
            .is_some_and(|prior| prior != policy.binding)
        {
            // A different client or admission policy must not carry over
            // credentials that were admitted under the old trust boundary.
            tx.execute("DELETE FROM account_sessions", [])?;
            tx.execute(
                "UPDATE account_users SET groups_json='[]',admitted=?1",
                [policy.allowed_group.is_none()],
            )?;
            tx.execute(
                "UPDATE team_access SET revoked=1,token_hash=NULL,invite_hash=NULL
                WHERE grant_id IN (SELECT grant_id FROM account_credentials)",
                [],
            )?;
            changed(&tx)?;
            audit(
                &tx,
                "operator",
                "policy_changed",
                "Account sessions and issued credentials revoked",
            )?;
        }
        tx.execute(
            "INSERT OR REPLACE INTO account_environment(singleton,binding) VALUES(1,?1)",
            [&policy.binding],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// The local operator may inspect issuer/subject bindings, including
    /// disabled accounts after restore. Neither is used as a login credential.
    pub fn accounts(&self) -> Result<Vec<AccountSummary>> {
        self.require_https_server()?;
        if !has_table(&self.db, "account_users")? {
            return Ok(vec![]);
        }
        let mut stmt = self.db.prepare(
            "SELECT id,issuer,subject,name,admin,disabled FROM account_users ORDER BY id",
        )?;
        Ok(stmt
            .query_map([], |r| {
                Ok(AccountSummary {
                    id: r.get(0)?,
                    issuer: r.get(1)?,
                    subject: r.get(2)?,
                    name: r.get(3)?,
                    admin: r.get(4)?,
                    disabled: r.get(5)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?)
    }

    /// Deliberate, local recovery of an existing, verified identity only.
    /// This does not grant access to any shared project or legacy journal.
    pub fn recover_admin(&mut self, id: &str) -> Result<()> {
        self.require_https_server()?;
        ensure!(
            has_table(&self.db, "account_users")?,
            "No account directory"
        );
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        ensure!(
            tx.execute(
                "UPDATE account_users SET admin=1,disabled=0 WHERE id=?1",
                [id]
            )? == 1,
            "Unknown account"
        );
        tx.execute("UPDATE account_policy SET bootstrapped=1", [])?;
        tx.execute("DELETE FROM account_sessions WHERE user_id=?1", [id])?;
        changed(&tx)?;
        audit(&tx, "operator", "recover_admin", id)?;
        tx.commit()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests;
