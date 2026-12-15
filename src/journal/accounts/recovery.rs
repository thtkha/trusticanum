//! Durable account directory, restored without any live credentials.
//! The mutable directory is copied under the same read transaction as the
//! journal prefixes. Its audit stream is append-only and staged by sequence.
//! No groups from an ID token, live permissions or credentials are installed.
use super::*;
use std::collections::BTreeSet;

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::journal) struct Snapshot {
    issuer: String,
    groups_claim: Option<String>,
    users: Vec<Owner>,
    projects: Vec<(String, String)>,
    direct: Vec<(String, String, Access)>,
    groups: Vec<(String, String, Access)>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Owner {
    id: String,
    subject: String,
    notebook: String,
    name: String,
    was_admin: bool,
    was_disabled: bool,
}

fn assignments(db: &Connection, sql: &str) -> Result<Vec<(String, String, Access)>> {
    let mut statement = db.prepare(sql)?;
    statement
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get::<_, String>(2)?)))?
        .map(|row| {
            let (project, target, role) = row?;
            Ok((project, target, Access::from_name(&role)?))
        })
        .collect()
}

pub(in crate::journal) fn snapshot(db: &Connection) -> Result<Option<(Snapshot, i64)>> {
    if !has_table(db, "account_policy")? {
        return Ok(None);
    }
    let (issuer, groups_claim) = db.query_row(
        "SELECT issuer,groups_claim FROM account_policy",
        [],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    let through = db.query_row(
        "SELECT coalesce(max(seq),0) FROM account_audit",
        [],
        |row| row.get(0),
    )?;
    let mut statement = db.prepare(
        "SELECT id,subject,personal_id,name,admin,disabled FROM account_users ORDER BY id",
    )?;
    let users = statement
        .query_map([], |row| {
            Ok(Owner {
                id: row.get(0)?,
                subject: row.get(1)?,
                notebook: row.get(2)?,
                name: row.get(3)?,
                was_admin: row.get(4)?,
                was_disabled: row.get(5)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    let projects = db
        .prepare("SELECT id,name FROM account_projects ORDER BY id")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let direct = assignments(
        db,
        "SELECT project,user_id,role FROM account_roles ORDER BY project,user_id",
    )?;
    let groups = assignments(
        db,
        "SELECT project,group_name,role FROM account_groups ORDER BY project,group_name",
    )?;
    let snapshot = Snapshot {
        issuer,
        groups_claim,
        users,
        projects,
        direct,
        groups,
    };
    snapshot.validate()?;
    Ok(Some((snapshot, through)))
}

fn uuid(value: &str) -> bool {
    value.len() == 32
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

impl Snapshot {
    pub(in crate::journal) fn validate(&self) -> Result<()> {
        let issuer = url::Url::parse(&self.issuer)?;
        ensure!(
            issuer.scheme() == "https"
                && issuer.has_host()
                && issuer.username().is_empty()
                && issuer.password().is_none()
                && issuer.query().is_none()
                && issuer.fragment().is_none()
                && self.groups_claim.as_deref().is_none_or(|c| label(c, 256))
                && self.users.len() <= MAX_ACCOUNTS as usize
                && self.projects.len() <= MAX_PROJECTS as usize
                && self.direct.len() + self.groups.len() <= MAX_ASSIGNMENTS as usize,
            "Invalid directory policy or size"
        );
        let (mut ids, mut subjects, mut notebooks) =
            (BTreeSet::new(), BTreeSet::new(), BTreeSet::new());
        for u in &self.users {
            ensure!(
                uuid(&u.id)
                    && u.notebook.strip_prefix(PRIVATE).is_some_and(uuid)
                    && label(&u.name, 96)
                    && u.subject.is_ascii()
                    && (1..=255).contains(&u.subject.len())
                    && !u.subject.chars().any(char::is_control)
                    && ids.insert(&u.id)
                    && subjects.insert(&u.subject)
                    && notebooks.insert(&u.notebook),
                "Invalid or duplicate directory identity"
            );
        }
        let mut projects = BTreeSet::new();
        for (project, name) in &self.projects {
            validate_id(project)?;
            ensure!(
                label(name, 128) && !notebooks.contains(project) && projects.insert(project),
                "Invalid directory project"
            );
        }
        let mut direct = BTreeSet::new();
        for (project, user, _) in &self.direct {
            ensure!(
                projects.contains(project) && ids.contains(user) && direct.insert((project, user)),
                "Invalid prior membership"
            );
        }
        let mut groups = BTreeSet::new();
        for (project, group, role) in &self.groups {
            ensure!(
                projects.contains(project)
                    && label(group, 256)
                    && *role != Access::Manager
                    && self.groups_claim.is_some()
                    && groups.insert((project, group)),
                "Invalid prior group rule"
            );
        }
        Ok(())
    }

    pub(in crate::journal) fn restore(&self, db: &Connection) -> Result<()> {
        setup(db)?;
        db.execute("INSERT INTO account_policy(singleton,issuer,groups_claim,bootstrapped) VALUES(1,?1,?2,?3)",
            params![self.issuer,self.groups_claim,!self.users.is_empty()])?;
        for u in &self.users {
            db.execute(
                "INSERT INTO account_users(id,issuer,subject,personal_id,name,admin,disabled,admitted)
                         VALUES(?1,?2,?3,?4,?5,0,1,0)",
                params![u.id, self.issuer, u.subject, u.notebook, u.name],
            )?;
        }
        for (project, name) in &self.projects {
            db.execute(
                "INSERT INTO account_projects(id,name) VALUES(?1,?2)",
                params![project, name],
            )?;
        }
        Ok(())
    }

    /// Keep a review trail, not an authorization source. A restore point may
    /// predate a departure; no administrator or project role is reanimated.
    pub(in crate::journal) fn review(&self, db: &Connection) -> Result<()> {
        for u in &self.users {
            audit(
                db,
                "operator",
                "prior_account",
                &format!(
                    "{} · admin={} disabled={}",
                    u.id, u.was_admin, u.was_disabled
                ),
            )?;
        }
        for (p, id, role) in &self.direct {
            audit(
                db,
                "operator",
                "prior_membership",
                &format!("{p} · {id} · {}", role.name()),
            )?;
        }
        for (p, name, role) in &self.groups {
            audit(
                db,
                "operator",
                "prior_group",
                &format!("{p} · {name} · {}", role.name()),
            )?;
        }
        audit(
            db,
            "operator",
            "restored",
            "Accounts disabled; grant access again after review",
        )
    }
}
