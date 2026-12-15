//! Self-service enrollment reuses the established native claim protocol.
//! Unlike an independent guest/agent grant this is capped by the person's
//! current access on every operation. A lost basis permanently retires it.
use super::*;

pub(super) fn owned(db: &Connection, user: &str, grant: &str) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM account_links JOIN account_credentials USING(grant_id)
        WHERE issued_by=?1 AND grant_id=?2)",
        params![user, grant],
        |r| r.get(0),
    )?)
}

fn sufficient(access: Access, requested: Role) -> bool {
    requested == Role::Reader || access >= Access::Editor
}

pub(in crate::journal) fn authorized(db: &Connection, grant: &str, now: i64) -> Result<bool> {
    let managed = db
        .query_row(
            "SELECT c.expires_ms,c.issued_by,(u.disabled OR NOT u.admitted),u.groups_json,a.project_id,a.grant_json,
                  EXISTS(SELECT 1 FROM account_links WHERE grant_id=c.grant_id)
         FROM account_credentials c JOIN account_users u ON u.id=c.issued_by
             JOIN team_access a ON a.grant_id=c.grant_id WHERE c.grant_id=?1",
            [grant],
            |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, bool>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, String>(5)?,
                    r.get::<_, bool>(6)?,
                ))
            },
        )
        .optional()?;
    let Some((expires, user, disabled, groups, project, raw, linked)) = managed else {
        return Ok(true);
    };
    if disabled || expires <= now {
        return Ok(false);
    }
    let groups: Vec<String> = serde_json::from_str(&groups)?;
    let bindings = dashboard::bindings(db, &project)?;
    let Some((access, _)) = bindings.effective(&user, &groups) else {
        return Ok(false);
    };
    if !linked {
        return Ok(access == Access::Manager);
    }
    let grant: Grant = serde_json::from_str(&raw)?;
    // If a longer-lived direct grant now depends on a group, require a
    // fresh, explicitly group-scoped enrollment rather than extending it.
    if !bindings
        .effective(&user, &[])
        .is_some_and(|(r, _)| sufficient(r, grant.role))
    {
        let issued: i64 = db.query_row(
            "SELECT invite_issued_at FROM team_access WHERE grant_id=?1",
            [&grant.grant_id],
            |r| r.get(0),
        )?;
        if expires > issued + team::BROWSER_LIMIT_MS {
            return Ok(false);
        }
    }
    Ok(grant.kind == MemberKind::Person
        && grant.channel == Channel::Device
        && grant.member == format!("account-{user}")
        && sufficient(access, grant.role))
}

/// Called in the same transaction that changes a role or claim; a later
/// re-grant must not silently resurrect an old invitation or device.
pub(super) fn retire_changed(
    db: &Connection,
    project: Option<&str>,
    user: Option<&str>,
) -> Result<()> {
    let ids = db
        .prepare(
            "SELECT grant_id FROM account_links
        JOIN account_credentials USING(grant_id) JOIN team_access USING(grant_id)
        WHERE revoked=0 AND (?1 IS NULL OR project_id=?1) AND (?2 IS NULL OR issued_by=?2)",
        )?
        .query_map(params![project, user], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let now = now_ms()?;
    for id in ids {
        if !authorized(db, &id, now)? {
            db.execute("UPDATE team_access SET revoked=1,invite_hash=NULL,token_hash=NULL WHERE grant_id=?1",[&id])?;
            audit(db, "operator", "device_access_ended", &id)?;
        }
    }
    Ok(())
}

pub(super) fn connect(
    db: &Connection,
    policy: &Policy,
    actor: &Principal,
    project: &str,
    device: &str,
    role: Role,
) -> Result<team::Invitation> {
    ensure!(validate_id(device).is_ok(), Problem("invalid_input"));
    let bindings = dashboard::bindings(db, project)?;
    let effective = bindings
        .effective(&actor.id, &actor.groups)
        .context(DENIED)?
        .0;
    ensure!(sufficient(effective, role), DENIED);
    let direct = bindings
        .effective(&actor.id, &[])
        .is_some_and(|(r, _)| sufficient(r, role));
    let now = now_ms()?;
    let expires = if direct && policy.allowed_group.is_none() {
        now + control::DEVICE_MS
    } else {
        actor.last_login_ms + team::BROWSER_LIMIT_MS
    };
    let seconds = 600.min((expires - now) / 1000);
    ensure!(seconds > 0, DENIED);
    ensure!(db.query_row("SELECT count(*)<16 FROM account_links
        JOIN account_credentials USING(grant_id) JOIN team_access USING(grant_id)
        WHERE issued_by=?1 AND revoked=0 AND expires_ms>?2 AND (token_hash IS NOT NULL OR invite_expires_at>?2)",
        params![actor.id,now],|r|r.get::<_,bool>(0))?,Problem("limit_reached"));
    let (workspace_id, server_id) =
        db.query_row("SELECT workspace_id,device_id FROM device", [], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })?;
    let grant_id = random_hex::<16>()?;
    let grant = Grant {
        workspace_id,
        server_id,
        project_id: project.to_owned(),
        grant_id: grant_id.clone(),
        member: format!("account-{}", actor.id),
        kind: MemberKind::Person,
        role,
        channel: Channel::Device,
        device: device.to_owned(),
    };
    let result = team::issue(db, grant, seconds as u64)?;
    db.execute(
        "INSERT INTO account_credentials(grant_id,issued_by,expires_ms) VALUES(?1,?2,?3)",
        params![grant_id, actor.id, expires],
    )?;
    db.execute(
        "INSERT INTO account_links(grant_id) VALUES(?1)",
        [&grant_id],
    )?;
    Ok(result)
}
