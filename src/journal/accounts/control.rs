//! Administrative and management actions. The same transaction checks the
//! current actor, the revision reviewed by the human, the target and the audit.
use super::*;

pub(super) const DEVICE_MS: i64 = 30 * 24 * 60 * 60 * 1000;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Change {
    pub session_id: String,
    pub version: i64,
    pub project: Option<String>,
    pub operation: Operation,
}

// Removal is an explicit JSON null. An accidentally missing permission is
// malformed input, not a request to discard somebody's membership.
fn explicit_role<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<Access>, D::Error> {
    Option::<Access>::deserialize(d)
}

#[derive(Deserialize)]
#[serde(tag = "command", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Operation {
    CreateProject {
        project: String,
        name: String,
        manager: String,
    },
    AppointManager {
        project: String,
        user_id: String,
    },
    SetUser {
        user_id: String,
        admin: bool,
        disabled: bool,
    },
    SetMember {
        project: String,
        user_id: String,
        #[serde(deserialize_with = "explicit_role")]
        role: Option<Access>,
    },
    SetGroup {
        project: String,
        group: String,
        #[serde(deserialize_with = "explicit_role")]
        role: Option<Access>,
    },
    Connect {
        project: String,
        device: String,
        role: Role,
    },
    Invite {
        project: String,
        member: String,
        kind: MemberKind,
        role: Role,
        channel: Channel,
        device: String,
        lifetime_secs: u64,
    },
    Revoke {
        project: String,
        grant_id: String,
    },
    RevokeOwner {
        device_id: String,
    },
    RevokeSession {
        id: String,
    },
    Backup {},
    VerifyBackup {
        point_id: String,
    },
}

fn enabled(db: &Connection, id: &str) -> Result<()> {
    ensure!(
        db.query_row(
            "SELECT EXISTS(SELECT 1 FROM account_users WHERE id=?1 AND disabled=0 AND admitted=1)",
            [id],
            |row| row.get::<_, bool>(0)
        )?,
        Problem("not_found")
    );
    Ok(())
}

fn manager(db: &Connection, user: &str, project: &str) -> Result<()> {
    ensure!(db.query_row("SELECT EXISTS(SELECT 1 FROM account_roles WHERE user_id=?1 AND project=?2 AND role='manager')",
        params![user,project],|row| row.get::<_,bool>(0))?,DENIED);
    Ok(())
}

fn has_manager(db: &Connection, project: &str) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM account_roles r JOIN account_users u ON u.id=r.user_id
         WHERE r.project=?1 AND r.role='manager' AND u.disabled=0 AND u.admitted=1)",
        [project],
        |r| r.get(0),
    )?)
}

fn check_limits(db: &Connection) -> Result<()> {
    ensure!(
        db.query_row(
            "SELECT
        (SELECT count(*) FROM account_roles)+(SELECT count(*) FROM account_groups)<=?1
          AND (SELECT count(*) FROM account_projects)<=?2",
            params![MAX_ASSIGNMENTS, MAX_PROJECTS],
            |r| r.get::<_, bool>(0)
        )?,
        Problem("limit_reached")
    );
    Ok(())
}

fn membership(db: &Connection, project: &str, user: &str, role: Option<Access>) -> Result<()> {
    if let Some(role) = role {
        enabled(db, user)?;
        db.execute(
            "INSERT INTO account_roles(project,user_id,role) VALUES(?1,?2,?3)
            ON CONFLICT(project,user_id) DO UPDATE SET role=excluded.role",
            params![project, user, role.name()],
        )?;
    } else {
        ensure!(
            db.execute(
                "DELETE FROM account_roles WHERE project=?1 AND user_id=?2",
                params![project, user]
            )? == 1,
            Problem("not_found")
        );
    }
    ensure!(has_manager(db, project)?, Problem("last_manager"));
    if role != Some(Access::Manager) {
        session::revoke_issued(db, user, Some(project))?;
    }
    devices::retire_changed(db, Some(project), Some(user))?;
    Ok(())
}

fn apply(
    db: &Connection,
    policy: &Policy,
    actor: &Principal,
    op: Operation,
) -> Result<Option<team::Invitation>> {
    let admin = actor.admin && policy.admin_api;
    let mut invitation = None;
    let user = &actor.id;
    let (action, target) = match op {
        Operation::CreateProject {
            project,
            name,
            manager,
        } => {
            ensure!(admin, DENIED);
            ensure!(
                validate_id(&project).is_ok() && !project.starts_with(PRIVATE) && label(&name, 128),
                Problem("invalid_input")
            );
            ensure!(
                !db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM account_shared_projects WHERE id=?1)",
                    [&project],
                    |r| r.get::<_, bool>(0)
                )?,
                Problem("already_exists")
            );
            db.execute(
                "INSERT INTO account_projects(id,name) VALUES(?1,?2)",
                params![project, name],
            )?;
            membership(db, &project, &manager, Some(Access::Manager))?;
            ("create_project", format!("{project} · manager {manager}"))
        }
        Operation::AppointManager { project, user_id } => {
            ensure!(admin, DENIED);
            ensure!(!has_manager(db, &project)?, Problem("already_exists"));
            let name: String = db
                .query_row(
                    "SELECT name FROM account_shared_projects WHERE id=?1",
                    [&project],
                    |r| r.get(0),
                )
                .optional()?
                .context(Problem("not_found"))?;
            db.execute(
                "INSERT OR IGNORE INTO account_projects(id,name) VALUES(?1,?2)",
                params![project, name],
            )?;
            membership(db, &project, &user_id, Some(Access::Manager))?;
            ("appoint_manager", format!("{project} · {user_id}"))
        }
        Operation::SetUser {
            user_id,
            admin: new_admin,
            disabled,
        } => {
            ensure!(admin && user != &user_id, DENIED);
            ensure!(
                db.execute(
                    "UPDATE account_users SET admin=?1,disabled=?2 WHERE id=?3",
                    params![new_admin, disabled, user_id]
                )? == 1,
                Problem("not_found")
            );
            // A compromised manager must be suspendable immediately. The
            // admin can appoint a replacement for a now-orphaned project.
            db.execute("DELETE FROM account_sessions WHERE user_id=?1", [&user_id])?;
            if disabled {
                db.execute(
                    "UPDATE account_users SET groups_json='[]',admitted=?2 WHERE id=?1",
                    params![user_id, policy.allowed_group.is_none()],
                )?;
                session::revoke_issued(db, &user_id, None)?;
            }
            (
                "set_user",
                format!("{user_id} · admin={new_admin} disabled={disabled}"),
            )
        }
        Operation::SetMember {
            project,
            user_id,
            role,
        } => {
            manager(db, user, &project)?;
            membership(db, &project, &user_id, role)?;
            (
                "set_member",
                format!(
                    "{project} · {user_id} · {}",
                    role.map_or("removed", Access::name)
                ),
            )
        }
        Operation::SetGroup {
            project,
            group,
            role,
        } => {
            manager(db, user, &project)?;
            ensure!(
                policy.groups_claim.is_some() && label(&group, 256),
                Problem("invalid_input")
            );
            ensure!(role != Some(Access::Manager), Problem("invalid_role"));
            if let Some(role) = role {
                db.execute(
                    "INSERT INTO account_groups(project,group_name,role) VALUES(?1,?2,?3)
                 ON CONFLICT(project,group_name) DO UPDATE SET role=excluded.role",
                    params![project, group, role.name()],
                )?;
            } else {
                ensure!(
                    db.execute(
                        "DELETE FROM account_groups WHERE project=?1 AND group_name=?2",
                        params![project, group]
                    )? == 1,
                    Problem("not_found")
                );
            }
            devices::retire_changed(db, Some(&project), None)?;
            (
                "set_group",
                format!(
                    "{project} · {group} · {}",
                    role.map_or("removed", Access::name)
                ),
            )
        }
        Operation::Connect {
            project,
            device,
            role,
        } => {
            let new = devices::connect(db, policy, actor, &project, &device, role)?;
            let target = format!("{project} · {} · {role:?}", new.offer.grant.grant_id);
            invitation = Some(new);
            ("connect_device", target)
        }
        Operation::Invite {
            project,
            member,
            kind,
            role,
            channel,
            device,
            lifetime_secs,
        } => {
            manager(db, user, &project)?;
            ensure!(
                validate_id(&member).is_ok()
                    && validate_id(&device).is_ok()
                    && (1..=3600).contains(&lifetime_secs)
                    && !(kind == MemberKind::Agent && channel == Channel::Browser),
                Problem("invalid_input")
            );
            ensure!(db.query_row("SELECT count(*)<256 FROM team_access WHERE project_id=?1 AND revoked=0
                AND (invite_expires_at>?2 OR (token_hash IS NOT NULL AND coalesce(session_expires_at,?2+1)>?2))
                AND NOT EXISTS(SELECT 1 FROM account_credentials c WHERE c.grant_id=team_access.grant_id AND c.expires_ms<=?2)",
                params![project,now_ms()?],|r|r.get::<_,bool>(0))?,Problem("limit_reached"));
            let (workspace_id, server_id) =
                db.query_row("SELECT workspace_id,device_id FROM device", [], |row| {
                    Ok((row.get(0)?, row.get(1)?))
                })?;
            let grant_id = random_hex::<16>()?;
            let target = format!("{project} · {member} · {grant_id} · {kind:?} {role:?}");
            let grant = Grant {
                workspace_id,
                server_id,
                project_id: project,
                member,
                kind,
                role,
                channel,
                device,
                grant_id: grant_id.clone(),
            };
            // A manager admitted by a required group cannot delegate a
            // credential that outlives the fresh assertion admitting them.
            let now = now_ms()?;
            let expires = if policy.allowed_group.is_some() {
                actor.last_login_ms + team::BROWSER_LIMIT_MS
            } else {
                now + DEVICE_MS
            };
            let seconds = (lifetime_secs as i64).min((expires - now) / 1000);
            ensure!(seconds > 0, DENIED);
            invitation = Some(team::issue(db, grant, seconds as u64)?);
            db.execute(
                "INSERT INTO account_credentials(grant_id,issued_by,expires_ms) VALUES(?1,?2,?3)",
                params![grant_id, user, expires],
            )?;
            ("invite", target)
        }
        Operation::Revoke { project, grant_id } => {
            if !admin && !devices::owned(db, user, &grant_id)? {
                manager(db, user, &project)?;
            }
            ensure!(
                db.execute(
                    "UPDATE team_access SET revoked=1,token_hash=NULL,invite_hash=NULL
             WHERE project_id=?1 AND grant_id=?2 AND revoked=0",
                    params![project, grant_id]
                )? == 1,
                Problem("not_found")
            );
            ("revoke_grant", format!("{project} · {grant_id}"))
        }
        Operation::RevokeOwner { device_id } => {
            ensure!(admin, DENIED);
            ensure!(
                db.execute("DELETE FROM grants WHERE device_id=?1", [&device_id])? == 1,
                Problem("not_found")
            );
            ("revoke_owner", device_id)
        }
        Operation::RevokeSession { id } => {
            ensure!(admin && id != actor.session_id, DENIED);
            let owner: String = db
                .query_row(
                    "SELECT user_id FROM account_sessions WHERE id=?1",
                    [&id],
                    |r| r.get(0),
                )
                .optional()?
                .context(Problem("not_found"))?;
            db.execute("DELETE FROM account_sessions WHERE id=?1", [&id])?;
            ("revoke_session", owner)
        }
        Operation::VerifyBackup { point_id } => {
            ensure!(admin, DENIED);
            ensure!(policy.backup_to.is_some(), Problem("backup_unavailable"));
            ensure!(
                point_id.len() == 64 && point_id.bytes().all(|b| b.is_ascii_hexdigit()),
                Problem("invalid_input")
            );
            ("request_verification", point_id)
        }
        Operation::Backup {} => {
            ensure!(admin, DENIED);
            ensure!(policy.backup_to.is_some(), Problem("backup_unavailable"));
            ("request_backup", "configured destination".to_owned())
        }
    };
    check_limits(db)?;
    changed(db)?;
    audit(db, user, action, &target)?;
    Ok(invitation)
}

#[derive(Serialize)]
pub(crate) struct Updated {
    pub session: Dashboard,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub invitation: Option<team::Invitation>,
    #[serde(skip_serializing_if = "Option::is_none")]
    message: Option<&'static str>,
}

fn backup_problem(error: anyhow::Error) -> Problem {
    if error.is::<crate::journal::backup::VerificationUnavailable>() {
        Problem("verification_unavailable")
    } else {
        Problem("backup_failed")
    }
}

impl Journal {
    pub(crate) fn account_change(
        &mut self,
        policy: &Policy,
        token: &str,
        change: Change,
    ) -> Result<Updated> {
        let Change {
            session_id,
            version,
            project,
            operation,
        } = change;
        let backup = matches!(operation, Operation::Backup {});
        let verify = match &operation {
            Operation::VerifyBackup { point_id } => Some(point_id.clone()),
            _ => None,
        };
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let actor =
            session::authenticate(&tx, policy, token, Some(&session_id))?.context(DENIED)?;
        ensure!(revision(&tx)? == version, Problem("stale"));
        let invitation = apply(&tx, policy, &actor, operation)?;
        session::touch(&tx, policy, token, &session_id)?;
        tx.commit()?;
        // Never hold the access transaction across off-host I/O. Only a
        // pre-enrolled operator destination can be passed by the listener.
        let message = if backup {
            self.backup(
                policy
                    .backup_to
                    .as_deref()
                    .context(Problem("backup_unavailable"))?,
            )
            .map_err(backup_problem)?;
            Some("Restore point verified.")
        } else if let Some(id) = verify {
            let path = policy
                .backup_to
                .as_deref()
                .context(Problem("backup_unavailable"))?;
            let result = self.recheck_backup(path, &id);
            let tx = self
                .db
                .transaction_with_behavior(TransactionBehavior::Immediate)?;
            audit(
                &tx,
                &actor.id,
                match &result {
                    Ok(()) => "verified_backup",
                    Err(e) if e.is::<crate::journal::backup::VerificationUnavailable>() => {
                        "verification_unavailable"
                    }
                    Err(_) => "verification_failed",
                },
                &id,
            )?;
            tx.commit()?;
            result.map_err(backup_problem)?;
            Some("Verified all payloads against the retained receipt.")
        } else {
            None
        };
        let session = self
            .account_dashboard(policy, token, Some(&session_id), project.as_deref())?
            .context(DENIED)?;
        Ok(Updated {
            session,
            invitation,
            message,
        })
    }
}
