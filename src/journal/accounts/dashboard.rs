//! Role-filtered projections. A manager can look up teammates but does not
//! receive their unassigned directory groups, login activity or server roles.
use super::*;

#[derive(Serialize)]
pub(crate) struct Dashboard {
    pub session_id: String,
    pub version: i64,
    pub workspace_id: String,
    pub server_id: String,
    pub me: User,
    pub personal: Grant,
    pub projects: Vec<Project>,
    people: Vec<User>,
    devices: Vec<Device>,
    admin: Option<Administration>,
    groups_enabled: bool,
}

#[derive(Serialize)]
pub(crate) struct User {
    pub id: String,
    name: String,
    pub admin: bool,
    disabled: bool,
    admitted: bool,
    more_groups: usize,
    groups: Vec<String>,
    last_login_ms: i64,
}

#[derive(Serialize)]
pub(crate) struct Project {
    pub id: String,
    name: String,
    role: Option<Access>,
    pub grant: Option<Grant>,
    sources: Vec<String>,
    access: Option<Management>,
    #[serde(skip_serializing_if = "Option::is_none")]
    device_count: Option<i64>,
}

#[derive(Serialize)]
struct Direct {
    user_id: String,
    role: Access,
}

#[derive(Serialize)]
struct Mapping {
    group: String,
    role: Access,
}

#[derive(Serialize)]
struct Effective {
    user_id: String,
    role: Access,
    sources: Vec<String>,
}

#[derive(Serialize)]
struct Management {
    direct: Vec<Direct>,
    groups: Vec<Mapping>,
    effective: Vec<Effective>,
    devices: Vec<Device>,
}

#[derive(Serialize)]
struct Device {
    grant: Grant,
    state: &'static str,
    expires_at_ms: Option<i64>,
    last_seen_ms: Option<i64>,
    issued_by: Option<String>,
}

#[derive(Serialize)]
struct Administration {
    issuer: String,
    groups_claim: Option<String>,
    database_bytes: i64,
    backup: Backup,
    audit: Vec<Event>,
    owners: Vec<Owner>,
    sessions: Vec<Session>,
}
#[derive(Serialize)]
struct Backup {
    configured: bool,
    point_id: Option<String>,
    verified_at_ms: Option<i64>,
    verifiable: bool,
    last_run_ms: Option<i64>,
    status: &'static str,
    coverage: crate::journal::backup::BackupCoverage,
}
#[derive(Serialize)]
struct Event {
    at_ms: i64,
    actor: String,
    action: String,
    target: String,
}
#[derive(Serialize)]
struct Owner {
    device_id: String,
    write: bool,
}
#[derive(Serialize)]
struct Session {
    id: String,
    user_id: String,
    created_ms: i64,
    last_seen_ms: i64,
    current: bool,
}

pub(super) struct Bindings {
    direct: Vec<Direct>,
    groups: Vec<Mapping>,
}

impl Bindings {
    /// A group can contribute read or edit access, never management.
    pub(super) fn effective(&self, user: &str, groups: &[String]) -> Option<(Access, Vec<String>)> {
        let mut sources = Vec::new();
        let mut role = None;
        if let Some(assignment) = self.direct.iter().find(|d| d.user_id == user) {
            role = Some(assignment.role);
            sources.push(format!("Direct · {}", assignment.role.name()));
        }
        // Signed group arrays are sorted on admission. Bound explanations
        // without omitting an effective upgrade or changing the role.
        let mut extra = 0;
        for item in &self.groups {
            if groups.binary_search(&item.group).is_ok() {
                let raised = role.is_none_or(|current| current < item.role);
                role = role.max(Some(item.role));
                if sources.len() < 8 || raised {
                    sources.push(format!("{} · {}", item.group, item.role.name()));
                } else {
                    extra += 1;
                }
            }
        }
        if extra > 0 {
            sources.push(format!("+ {extra} other group rules"));
        }
        role.map(|role| (role, sources))
    }
}

pub(super) fn bindings(db: &Connection, project: &str) -> Result<Bindings> {
    let mut statement = db.prepare_cached(
        "SELECT user_id,role FROM account_roles WHERE project=?1 ORDER BY user_id",
    )?;
    let direct = statement
        .query_map([project], |row| Ok((row.get(0)?, row.get::<_, String>(1)?)))?
        .map(|r| {
            let (user_id, name) = r?;
            Ok(Direct {
                user_id,
                role: Access::from_name(&name)?,
            })
        })
        .collect::<Result<_>>()?;
    let mut statement = db.prepare_cached(
        "SELECT group_name,role FROM account_groups WHERE project=?1 ORDER BY group_name",
    )?;
    let groups = statement
        .query_map([project], |row| Ok((row.get(0)?, row.get::<_, String>(1)?)))?
        .map(|r| {
            let (group, name) = r?;
            Ok(Mapping {
                group,
                role: Access::from_name(&name)?,
            })
        })
        .collect::<Result<_>>()?;
    Ok(Bindings { direct, groups })
}

fn users(db: &Connection) -> Result<Vec<User>> {
    let mut statement=db.prepare("SELECT id,name,admin,disabled,groups_json,last_login_ms,admitted FROM account_users ORDER BY name,id")?;
    let mut rows = statement.query([])?;
    let mut people = Vec::new();
    while let Some(row) = rows.next()? {
        people.push(User {
            id: row.get(0)?,
            name: row.get(1)?,
            admin: row.get(2)?,
            disabled: row.get(3)?,
            admitted: row.get(6)?,
            more_groups: 0,
            groups: serde_json::from_str(row.get_ref(4)?.as_str()?)?,
            last_login_ms: row.get(5)?,
        });
    }
    Ok(people)
}

fn credential_counts(db: &Connection) -> Result<std::collections::BTreeMap<String, i64>> {
    let mut stmt = db.prepare(
        "SELECT project_id,count(*) FROM team_access a
        LEFT JOIN account_credentials c USING(grant_id) WHERE revoked=0
        AND (c.expires_ms IS NULL OR c.expires_ms>?1)
        AND ((invite_hash IS NOT NULL AND invite_expires_at>?1) OR
             (token_hash IS NOT NULL AND (channel='device' OR
                (session_expires_at>?1 AND last_seen_at>?1-?2)))) GROUP BY project_id",
    )?;
    Ok(stmt
        .query_map(params![now_ms()?, team::BROWSER_IDLE_MS], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })?
        .collect::<rusqlite::Result<_>>()?)
}

fn devices(db: &Connection, project: Option<&str>, owner: Option<&str>) -> Result<Vec<Device>> {
    let mut stmt=db.prepare_cached("SELECT a.grant_json,a.invite_hash IS NOT NULL,
         a.invite_expires_at,a.session_expires_at,a.last_seen_at,c.issued_by,c.expires_ms
         FROM team_access a LEFT JOIN account_credentials c USING(grant_id)
         WHERE (?1 IS NULL OR project_id=?1) AND revoked=0 AND (c.expires_ms IS NULL OR c.expires_ms>?2)
          AND (?4 IS NULL OR (c.issued_by=?4 AND a.grant_id IN (SELECT grant_id FROM account_links)))
          AND ((invite_hash IS NOT NULL AND invite_expires_at>?2)
            OR (token_hash IS NOT NULL AND (channel='device'
                OR (session_expires_at>?2 AND last_seen_at>?2-?3))))
         ORDER BY member,a.grant_id")?;
    let mut rows = stmt.query(params![project, now_ms()?, team::BROWSER_IDLE_MS, owner])?;
    let mut devices = Vec::new();
    while let Some(row) = rows.next()? {
        let pending: bool = row.get(1)?;
        let grant: Grant = serde_json::from_str(row.get_ref(0)?.as_str()?)?;
        ensure!(project.is_none_or(|id| grant.project_id == id), DENIED);
        let expires_at_ms = if pending {
            Some(row.get(2)?)
        } else {
            let session: Option<i64> = row.get(3)?;
            let credential: Option<i64> = row.get(6)?;
            session.into_iter().chain(credential).min()
        };
        devices.push(Device {
            grant,
            state: if pending { "pending" } else { "active" },
            expires_at_ms,
            last_seen_ms: row.get(4)?,
            issued_by: row.get(5)?,
        });
    }
    Ok(devices)
}

fn projects(
    db: &Connection,
    actor: &Principal,
    admin: bool,
    detail: Option<&str>,
) -> Result<(Vec<Project>, Vec<User>)> {
    // Regular members never scan the history of every notebook to build
    // their navigation. Legacy projects appear only to service admins.
    let mut stmt = db.prepare(if admin {
        "SELECT id,name FROM account_shared_projects WHERE ?1 IS NOT NULL ORDER BY name,id"
    } else {
        "SELECT id,name FROM account_projects WHERE id IN (
          SELECT project FROM account_roles WHERE user_id=?1
          UNION SELECT project FROM account_groups WHERE group_name IN
            (SELECT value FROM json_each((SELECT groups_json FROM account_users WHERE id=?1))))
          ORDER BY name,id"
    })?;
    let mut rows = stmt.query([&actor.id])?;
    let counts = if admin {
        credential_counts(db)?
    } else {
        Default::default()
    };
    let mut projects = Vec::new();
    let mut people = if admin { users(db)? } else { vec![] };
    while let Some(row) = rows.next()? {
        let id: String = row.get(0)?;
        let bindings = bindings(db, &id)?;
        let effective = bindings.effective(&actor.id, &actor.groups);
        let role = effective.as_ref().map(|(r, _)| *r);
        if role.is_none() && !admin {
            continue;
        }
        let grant = role
            .map(|current| scoped_grant(db, actor, &id, current))
            .transpose()?;
        let sources = effective.map_or_else(Vec::new, |(_, s)| s);
        let access = if detail == Some(id.as_str()) && (admin || role == Some(Access::Manager)) {
            if people.is_empty() {
                people = users(db)?;
            }
            let effective = people
                .iter()
                .filter(|p| !p.disabled && p.admitted)
                .filter_map(|p| {
                    let (role, sources) = bindings.effective(&p.id, &p.groups)?;
                    Some(Effective {
                        user_id: p.id.clone(),
                        role,
                        sources,
                    })
                })
                .collect();
            Some(Management {
                devices: devices(db, Some(&id), None)?,
                effective,
                direct: bindings.direct,
                groups: bindings.groups,
            })
        } else {
            None
        };
        let device_count = if admin {
            Some(counts.get(&id).copied().unwrap_or_default())
        } else {
            access.as_ref().map(|m| m.devices.len() as i64)
        };
        projects.push(Project {
            id,
            device_count,
            name: row.get(1)?,
            role,
            grant,
            sources,
            access,
        });
    }
    if admin {
        for p in &mut people {
            p.more_groups = p.groups.len().saturating_sub(24);
            p.groups.truncate(24);
        }
    } else {
        for p in &mut people {
            p.groups.clear();
            p.last_login_ms = 0;
            p.admin = false;
        }
    }
    Ok((projects, people))
}

fn administration(journal: &Journal, policy: &Policy, actor: &Principal) -> Result<Administration> {
    let db = &journal.db;
    let database_bytes = db.query_row(
        "SELECT page_count * page_size FROM pragma_page_count,pragma_page_size",
        [],
        |row| row.get(0),
    )?;
    let point = journal.backup_point()?;
    let problem = journal.backup_problem()?;
    let last_run_ms = problem
        .as_ref()
        .map(|p| p.attempted_at_ms)
        .or_else(|| point.as_ref().map(|p| p.created_at_ms));
    let status = match (problem.is_some(), point.is_some()) {
        (true, true) => "Last attempt failed · previous point retained",
        (true, false) => "Backup unavailable · check storage",
        (false, true) => "Verified at creation",
        (false, false) => "No verified restore point",
    };
    let point_id = point.as_ref().map(|p| p.id.clone());
    let verifiable =
        if let (Some(root), Some(point)) = (policy.backup_to.as_deref(), point.as_ref()) {
            journal.configured_receipt(root)?.as_ref() == Some(point)
        } else {
            false
        };
    let verified_at_ms = db
        .query_row(
            "SELECT CASE WHEN action='verified_backup' THEN at_ms END
        FROM account_audit WHERE action IN ('verified_backup','verification_failed')
          AND target=?1 ORDER BY seq DESC LIMIT 1",
            [&point_id],
            |row| row.get(0),
        )
        .optional()?
        .flatten();
    let backup = Backup {
        configured: policy.backup_to.is_some(),
        point_id,
        verified_at_ms,
        verifiable,
        last_run_ms,
        status,
        coverage: journal.account_backup_coverage(point.as_ref())?,
    };
    let mut stmt = db.prepare(
        "SELECT at_ms,actor,action,target FROM account_audit ORDER BY seq DESC LIMIT 100",
    )?;
    let audit = stmt
        .query_map([], |r| {
            Ok(Event {
                at_ms: r.get(0)?,
                actor: r.get(1)?,
                action: r.get(2)?,
                target: r.get(3)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    let owners = journal
        .devices()?
        .into_iter()
        .map(|g| Owner {
            device_id: g.device_id,
            write: !g.read_only,
        })
        .collect();
    let mut stmt = db.prepare(
        "SELECT s.id,s.user_id,s.created_ms,s.last_seen_ms FROM account_sessions s
        JOIN account_users u ON u.id=s.user_id WHERE u.disabled=0 AND binding=?1
        AND created_ms>?2-?3 AND last_seen_ms>?2-?4 ORDER BY last_seen_ms DESC,s.id",
    )?;
    let sessions = stmt
        .query_map(
            params![
                policy.binding,
                now_ms()?,
                team::BROWSER_LIMIT_MS,
                team::BROWSER_IDLE_MS
            ],
            |r| {
                let id: String = r.get(0)?;
                Ok(Session {
                    current: id == actor.session_id,
                    id,
                    user_id: r.get(1)?,
                    created_ms: r.get(2)?,
                    last_seen_ms: r.get(3)?,
                })
            },
        )?
        .collect::<rusqlite::Result<_>>()?;
    Ok(Administration {
        issuer: policy.issuer.clone(),
        groups_claim: policy.groups_claim.clone(),
        database_bytes,
        backup,
        audit,
        owners,
        sessions,
    })
}

impl Journal {
    pub(crate) fn account_dashboard(
        &self,
        policy: &Policy,
        token: &str,
        expected: Option<&str>,
        detail: Option<&str>,
    ) -> Result<Option<Dashboard>> {
        let tx = self.db.unchecked_transaction()?;
        let Some(actor) = session::authenticate(&tx, policy, token, expected)? else {
            return Ok(None);
        };
        let admin = actor.admin && policy.admin_api;
        let (projects, people) = projects(&tx, &actor, admin, detail)?;
        let result = Dashboard {
            version: revision(&tx)?,
            workspace_id: self.workspace_id().to_owned(),
            server_id: self.device_id().to_owned(),
            personal: scoped_grant(&tx, &actor, &actor.personal_id, Access::Editor)?,
            devices: devices(&tx, None, Some(&actor.id))?,
            projects,
            people,
            admin: admin
                .then(|| administration(self, policy, &actor))
                .transpose()?,
            groups_enabled: policy.groups_claim.is_some(),
            session_id: actor.session_id,
            me: User {
                id: actor.id,
                name: actor.name,
                admin: actor.admin,
                disabled: false,
                admitted: true,
                more_groups: 0,
                groups: actor.groups,
                last_login_ms: actor.last_login_ms,
            },
        };
        tx.commit()?;
        Ok(Some(result))
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct AuditQuery {
    session_id: String,
    before: Option<i64>,
    recovery_only: bool,
}

#[derive(Serialize)]
pub(crate) struct AuditPage {
    events: Vec<Event>,
    next_before: Option<i64>,
}

impl Journal {
    pub(crate) fn account_audit(
        &self,
        policy: &Policy,
        token: &str,
        query: AuditQuery,
    ) -> Result<AuditPage> {
        let tx = self.db.unchecked_transaction()?;
        let actor =
            session::authenticate(&tx, policy, token, Some(&query.session_id))?.context(DENIED)?;
        ensure!(actor.admin && policy.admin_api, DENIED);
        let before = query.before.unwrap_or(i64::MAX);
        ensure!(before > 0, Problem("invalid_input"));
        let mut events = Vec::new();
        let mut next_before = None;
        {
            let sql = if query.recovery_only {
                "SELECT seq,at_ms,actor,action,target FROM account_audit WHERE seq<?1
                  AND action IN ('prior_account','prior_membership','prior_group','restored') ORDER BY seq DESC LIMIT 101"
            } else {
                "SELECT seq,at_ms,actor,action,target FROM account_audit WHERE seq<?1 ORDER BY seq DESC LIMIT 101"
            };
            let mut stmt = tx.prepare(sql)?;
            let mut rows = stmt.query([before])?;
            let mut last = None;
            while let Some(row) = rows.next()? {
                if events.len() == 100 {
                    next_before = last;
                    break;
                }
                last = Some(row.get(0)?);
                events.push(Event {
                    at_ms: row.get(1)?,
                    actor: row.get(2)?,
                    action: row.get(3)?,
                    target: row.get(4)?,
                });
            }
        }
        tx.commit()?;
        Ok(AuditPage {
            events,
            next_before,
        })
    }
}
