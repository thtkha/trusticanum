//! Browser session lifetime and per-request authorization. Lifetimes match
//! the legacy web transport, but signing out never removes a membership.
use super::*;

fn cookie_hash(token: &str) -> String {
    digest(format!("account-session-v1:{token}").as_bytes())
}

pub(super) fn authenticate(
    db: &Connection,
    policy: &Policy,
    token: &str,
    expected: Option<&str>,
) -> Result<Option<Principal>> {
    let now = now_ms()?;
    let row = db
        .query_row(
            "SELECT u.id,s.id,u.personal_id,u.name,u.admin,u.groups_json,u.last_login_ms
         FROM account_sessions s JOIN account_users u ON u.id=s.user_id
         WHERE s.token_hash=?1 AND s.binding=?2 AND (?3 IS NULL OR s.id=?3)
           AND s.binding=(SELECT binding FROM account_environment WHERE singleton=1)
           AND u.disabled=0 AND u.admitted=1 AND u.issuer=?4 AND s.created_ms<=?5 AND s.last_seen_ms<=?5
           AND s.created_ms>?5-?6 AND s.last_seen_ms>?5-?7",
            params![
                cookie_hash(token),
                policy.binding,
                expected,
                policy.issuer,
                now,
                team::BROWSER_LIMIT_MS,
                team::BROWSER_IDLE_MS
            ],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get::<_, String>(5)?,
                    r.get(6)?,
                ))
            },
        )
        .optional()?;
    let Some((id, session_id, personal_id, name, admin, groups, last_login_ms)) = row else {
        return Ok(None);
    };
    let groups: Vec<String> = serde_json::from_str(&groups)?;
    if policy
        .allowed_group
        .as_ref()
        .is_some_and(|group| !groups.contains(group))
    {
        return Ok(None);
    }
    Ok(Some(Principal {
        id,
        session_id,
        personal_id,
        name,
        admin,
        groups,
        last_login_ms,
    }))
}

pub(super) fn touch(db: &Connection, policy: &Policy, token: &str, session: &str) -> Result<()> {
    ensure!(
        authenticate(db, policy, token, Some(session))?.is_some(),
        DENIED
    );
    db.execute(
        "UPDATE account_sessions SET last_seen_ms=?1 WHERE id=?2",
        params![now_ms()?, session],
    )?;
    Ok(())
}

pub(super) fn revoke_issued(db: &Connection, issuer: &str, project: Option<&str>) -> Result<()> {
    db.execute(
        "UPDATE team_access SET revoked=1,token_hash=NULL,invite_hash=NULL
        WHERE revoked=0 AND (?1 IS NULL OR project_id=?1)
          AND grant_id IN (SELECT grant_id FROM account_credentials WHERE issued_by=?2)
          AND (?1 IS NULL OR grant_id NOT IN (SELECT grant_id FROM account_links))",
        params![project, issuer],
    )?;
    Ok(())
}

fn register(db: &Connection, policy: &Policy, subject: &str, name: &str) -> Result<String> {
    let first_admin = policy.bootstrap_subject.as_deref() == Some(subject)
        && db.query_row("SELECT bootstrapped=0 FROM account_policy", [], |row| {
            row.get::<_, bool>(0)
        })?;
    ensure!(
        first_admin || policy.allow_signup || policy.allowed_group.is_some(),
        DENIED
    );
    ensure!(
        db.query_row("SELECT count(*) FROM account_users", [], |row| row
            .get::<_, i64>(0))?
            < MAX_ACCOUNTS,
        Problem("limit_reached")
    );
    let user = random_hex::<16>()?;
    let book = format!("{PRIVATE}{}", random_hex::<16>()?);
    ensure!(
        !db.query_row(
            "SELECT EXISTS(SELECT 1 FROM team_entries WHERE project_id=?1)",
            [&book],
            |row| row.get::<_, bool>(0)
        )?,
        DENIED
    );
    db.execute(
        "INSERT INTO account_users(id,issuer,subject,personal_id,name,admin,disabled)
          VALUES(?1,?2,?3,?4,?5,?6,0)",
        params![user, policy.issuer, subject, book, name, first_admin],
    )?;
    if first_admin {
        db.execute("UPDATE account_policy SET bootstrapped=1", [])?;
        audit(db, "operator", "bootstrap_admin", &user)?;
    }
    audit(db, &user, "account_created", &user)?;
    Ok(user)
}

impl Journal {
    // A login that replaces an active session is invalidated if that browser
    // signs out (or the operator revokes the session) during the IdP exchange.
    // Already-stale cookies do not prevent starting a genuinely fresh login.
    pub(crate) fn prior_account_hash(
        &self,
        policy: &Policy,
        token: &str,
    ) -> Result<Option<String>> {
        Ok(authenticate(&self.db, policy, token, None)?.map(|_| cookie_hash(token)))
    }

    /// Called only after the provider's signature, issuer, audience and nonce
    /// have been verified. A name is a display label; never an account key.
    pub(crate) fn account_login(
        &mut self,
        policy: &Policy,
        issuer: &str,
        subject: &str,
        name: &str,
        mut groups: Vec<String>,
        previous_hash: Option<&str>,
    ) -> Result<String> {
        self.require_https_server()?;
        ensure!(
            issuer == policy.issuer
                && !subject.is_empty()
                && subject.len() <= 255
                && subject.is_ascii()
                && !subject.chars().any(char::is_control),
            DENIED
        );
        ensure!(
            groups.len() <= 256
                && groups.iter().all(|s| label(s, 256))
                && groups.iter().map(String::len).sum::<usize>() <= 16 * 1024,
            DENIED
        );
        if policy.groups_claim.is_none() {
            groups.clear();
        }
        groups.sort();
        groups.dedup();
        let name = if label(name, 96) { name } else { "Member" };
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        // A callback started before a policy change must not re-admit a
        // user (or mint a session) after the replacement policy took effect.
        ensure!(
            tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM account_environment WHERE singleton=1 AND binding=?1)",
                [&policy.binding],
                |r| r.get::<_, bool>(0)
            )?,
            DENIED
        );
        if let Some(hash) = previous_hash {
            ensure!(tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM account_sessions WHERE token_hash=?1 AND binding=?2
                 AND created_ms>?3-?4 AND last_seen_ms>?3-?5)",
                params![hash, policy.binding, now_ms()?, team::BROWSER_LIMIT_MS, team::BROWSER_IDLE_MS],
                |r| r.get::<_,bool>(0)
            )?, DENIED);
        }
        let prior:Option<(String,bool,String,String)>=tx.query_row(
            "SELECT id,disabled,name,groups_json FROM account_users WHERE issuer=?1 AND subject=?2",
            params![issuer,subject],|row| Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?))).optional()?;
        if policy
            .allowed_group
            .as_ref()
            .is_some_and(|group| !groups.contains(group))
        {
            if let Some((id, _, _, _)) = prior {
                tx.execute("DELETE FROM account_sessions WHERE user_id=?1", [&id])?;
                tx.execute(
                    "UPDATE account_users SET groups_json='[]',admitted=0 WHERE id=?1",
                    [&id],
                )?;
                revoke_issued(&tx, &id, None)?;
                audit(&tx, &id, "admission_lost", &id)?;
                changed(&tx)?;
                tx.commit()?;
            }
            anyhow::bail!(DENIED);
        }
        let groups = serde_json::to_string(&groups)?;
        let id = match prior {
            Some((id, disabled, old_name, old_groups)) => {
                ensure!(!disabled, DENIED);
                if old_name != name || old_groups != groups {
                    changed(&tx)?;
                }
                id
            }
            None => {
                let id = register(&tx, policy, subject, name)?;
                changed(&tx)?;
                id
            }
        };
        let now = now_ms()?;
        tx.execute(
            "UPDATE account_users SET name=?1,groups_json=?2,last_login_ms=?3,admitted=1 WHERE id=?4",
            params![name, groups, now, id],
        )?;
        devices::retire_changed(&tx, None, Some(&id))?;
        // Never reuse a previous tab's login or keep an unbounded session set.
        tx.execute(
            "DELETE FROM account_sessions WHERE created_ms<=?1-?2 OR last_seen_ms<=?1-?3
            OR token_hash=?4",
            params![
                now,
                team::BROWSER_LIMIT_MS,
                team::BROWSER_IDLE_MS,
                previous_hash
            ],
        )?;
        tx.execute(
            "DELETE FROM account_sessions WHERE id IN (SELECT id FROM account_sessions
           WHERE user_id=?1 ORDER BY created_ms DESC,id DESC LIMIT -1 OFFSET ?2)",
            params![id, MAX_SESSIONS - 1],
        )?;
        let token = random_hex::<32>()?;
        tx.execute("INSERT INTO account_sessions(id,token_hash,binding,user_id,created_ms,last_seen_ms) VALUES(?1,?2,?3,?4,?5,?5)",
            params![random_hex::<16>()?,cookie_hash(&token),policy.binding,id,now])?;
        audit(&tx, &id, "sign_in", &id)?;
        tx.commit()?;
        Ok(token)
    }

    pub(crate) fn account_logout(
        &mut self,
        policy: &Policy,
        token: &str,
        session_id: &str,
    ) -> Result<()> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let actor = authenticate(&tx, policy, token, Some(session_id))?.context(DENIED)?;
        tx.execute("DELETE FROM account_sessions WHERE id=?1", [session_id])?;
        audit(&tx, &actor.id, "sign_out", &actor.id)?;
        tx.commit()?;
        Ok(())
    }

    pub(crate) fn account_request(
        &mut self,
        policy: &Policy,
        token: &str,
        session_id: &str,
        request: team::Request,
    ) -> Result<team::Reply> {
        let renew = !matches!(request.action, team::Action::Status);
        let tx = self.db.transaction_with_behavior(if renew {
            TransactionBehavior::Immediate
        } else {
            TransactionBehavior::Deferred
        })?;
        let actor = authenticate(&tx, policy, token, Some(session_id))?.context(DENIED)?;
        let grant = authorize(&tx, &actor, &request.grant.project_id)?;
        ensure!(grant == request.grant, DENIED);
        ensure!(
            grant.role == Role::Editor || !matches!(request.action, team::Action::Write { .. }),
            DENIED
        );
        let reply = team::execute(&tx, &grant, request.action).map_err(|error| {
            if error.is::<rusqlite::Error>() || error.is::<serde_json::Error>() {
                error
            } else {
                error.context(team::RejectedAction)
            }
        })?;
        ensure!(reply.grant() == &grant, DENIED);
        if renew {
            touch(&tx, policy, token, session_id)?;
        }
        tx.commit()?;
        // Do not return stale results on a racing session revocation or role change.
        let post = self.db.transaction()?;
        let actor = authenticate(&post, policy, token, Some(session_id))?.context(DENIED)?;
        ensure!(
            authorize(&post, &actor, &grant.project_id)? == grant,
            DENIED
        );
        post.commit()?;
        Ok(reply)
    }
}

fn authorize(db: &Connection, actor: &Principal, project: &str) -> Result<Grant> {
    let role = if actor.personal_id == project {
        Access::Editor
    } else {
        let grants = dashboard::bindings(db, project)?;
        grants
            .effective(&actor.id, &actor.groups)
            .context(DENIED)?
            .0
    };
    scoped_grant(db, actor, project, role)
}
