use super::*;
use serde_json::{Value, json};
use team::{Action, Content, Reply, Request};

struct Site {
    _temp: tempfile::TempDir,
    policy: Policy,
    db: Journal,
}

impl Site {
    fn new() -> Result<Self> {
        let temp = tempfile::tempdir()?;
        let mut db = Journal::init(&temp.path().join("service"), "orchard", vec![])?;
        db.prepare_server()?;
        let policy = Policy {
            issuer: "https://identity.example/realm".into(),
            groups_claim: Some("groups".into()),
            allowed_group: None,
            allow_signup: true,
            bootstrap_subject: Some("chosen".into()),
            admin_api: true,
            backup_to: None,
            binding: "policy-a".into(),
        };
        db.prepare_accounts(&policy)?;
        Ok(Self {
            _temp: temp,
            policy,
            db,
        })
    }

    fn login(&mut self, subject: &str, groups: &[&str]) -> Result<String> {
        self.db.account_login(
            &self.policy,
            &self.policy.issuer,
            subject,
            "Same name",
            groups.iter().map(|s| s.to_string()).collect(),
            None,
        )
    }

    fn dashboard(&self, token: &str) -> Result<Dashboard> {
        self.db
            .account_dashboard(&self.policy, token, None, None)?
            .context("not signed in")
    }

    fn change(&mut self, token: &str, operation: Value) -> Result<control::Updated> {
        let dashboard = self.dashboard(token)?;
        self.db.account_change(
            &self.policy,
            token,
            Change {
                project: None,
                session_id: dashboard.session_id,
                version: dashboard.version,
                operation: serde_json::from_value(operation)?,
            },
        )
    }

    fn request(&mut self, token: &str, grant: &Grant, action: Action) -> Result<Reply> {
        let session = self.dashboard(token)?.session_id;
        self.db.account_request(
            &self.policy,
            token,
            &session,
            Request {
                grant: grant.clone(),
                action,
            },
        )
    }

    fn create(&mut self, admin: &str, manager: &str) -> Result<Grant> {
        let id = self.dashboard(manager)?.me.id;
        self.change(admin,json!({"command":"create_project","project":"release","name":"Release notes","manager":id}))?;
        self.grant(manager)
    }

    fn grant(&self, token: &str) -> Result<Grant> {
        self.dashboard(token)?
            .projects
            .into_iter()
            .find(|p| p.id == "release")
            .and_then(|p| p.grant)
            .context("no project")
    }
}

fn write(text: &str) -> Action {
    Action::Write {
        operation_id: "retry-this".into(),
        base: None,
        resolves: None,
        reviewed: None,
        content: Box::new(Content::Iteration {
            title: text.into(),
            summary: "Review exact results".into(),
            references: vec![],
            open_work: vec![],
            verification: vec![],
        }),
    }
}

fn issue(kind: MemberKind) -> Value {
    json!({"command":"invite","project":"release","member":"builder","device":"runner","kind":kind,
        "role":"reader","channel":"device","lifetime_secs":600})
}

#[test]
fn provision_by_subject_private_by_default_across_roles_and_legacy_routes() -> Result<()> {
    let mut site = Site::new()?;
    let a = site.login("one", &[])?;
    let b = site.login("two", &["reviewers"])?;
    let admin = site.login("chosen", &[])?;
    let user = site.dashboard(&a)?;
    let other = site.dashboard(&b)?;
    assert!(!user.me.admin && user.projects.is_empty());
    assert!(site.dashboard(&admin)?.me.admin);
    assert_ne!(user.me.id, other.me.id);
    assert_ne!(user.personal.project_id, other.personal.project_id);
    let Reply::Written { entry: private, .. } =
        site.request(&a, &user.personal, write("private-needle"))?
    else {
        panic!()
    };
    let manager = site.create(&admin, &a)?;
    let Reply::Written { entry: shared, .. } =
        site.request(&a, &manager, write("reviewed copy"))?
    else {
        panic!()
    };
    assert_ne!(private.key, shared.key);
    for other in [&b, &admin] {
        let dashboard = serde_json::to_string(&site.dashboard(other)?)?;
        assert!(
            !dashboard.contains("private-needle") && !dashboard.contains(&user.personal.project_id)
        );
        assert!(
            site.request(
                other,
                &user.personal,
                Action::Read {
                    key: private.key.clone()
                }
            )
            .is_err()
        );
        assert!(
            site.request(
                other,
                &manager,
                Action::Read {
                    key: shared.key.clone()
                }
            )
            .is_err()
        );
    }
    assert!(
        site.request(
            &a,
            &manager,
            Action::Read {
                key: private.key.clone()
            }
        )
        .is_err()
    );
    assert!(
        site.db
            .team_invite(
                &user.personal.project_id,
                "teammate",
                MemberKind::Person,
                Role::Reader,
                Channel::Device,
                "other",
                90
            )
            .is_err()
    );
    assert!(site.change(&admin,json!({"command":"appoint_manager","project":user.personal.project_id,"user_id":other.me.id})).is_err());
    assert!(site.change(&admin, issue(MemberKind::Agent)).is_err());
    assert!(site.change(&admin,json!({"command":"set_member","project":"release","user_id":other.me.id,"role":"editor"})).is_err());
    assert!(site.change(&a,json!({"command":"create_project","project":"other","name":"Other","manager":user.me.id})).is_err());
    assert!(
        site.db
            .account_login(
                &site.policy,
                "https://other.invalid",
                "one",
                "Same name",
                vec![],
                None
            )
            .is_err()
    );
    site.db.account_logout(&site.policy, &a, &user.session_id)?;
    assert!(site.dashboard(&a).is_err());
    let again = site.login("one", &[])?;
    assert_eq!(site.dashboard(&again)?.personal, user.personal);
    assert_eq!(site.grant(&again)?, manager);
    assert!(matches!(
        site.request(&again, &manager, write("reviewed copy"))?,
        Reply::Written { replayed: true, .. }
    ));
    assert!(matches!(
        site.request(
            &again,
            &user.personal,
            Action::Read {
                key: private.key.clone()
            }
        )?,
        Reply::Read { .. }
    ));
    Ok(())
}

#[test]
fn sessions_expire_without_expiring_memberships_and_stale_tabs_do_not_write() -> Result<()> {
    let mut site = Site::new()?;
    let original = site.login("chosen", &[])?;
    let view = site.dashboard(&original)?;
    let second = site.login("other", &[])?;
    assert!(
        site.db
            .account_logout(&site.policy, &second, &view.session_id)
            .is_err()
    );
    assert!(
        site.db
            .account_request(
                &site.policy,
                &second,
                &view.session_id,
                Request {
                    grant: view.personal.clone(),
                    action: write("stale")
                }
            )
            .is_err()
    );
    let change = Change {
        project: None,
        session_id: view.session_id.clone(),
        version: view.version,
        operation: control::Operation::CreateProject {
            project: "wrong".into(),
            name: "Wrong".into(),
            manager: view.me.id.clone(),
        },
    };
    assert_eq!(
        site.db
            .account_change(&site.policy, &original, change)
            .err()
            .unwrap()
            .downcast::<Problem>()?
            .0,
        "stale"
    );
    let last = now_ms()? - 2000;
    site.db.db.execute(
        "UPDATE account_sessions SET last_seen_ms=?1 WHERE id=?2",
        params![last, view.session_id],
    )?;
    site.request(&original, &view.personal, Action::Status)?;
    let read = || {
        site.db.db.query_row(
            "SELECT last_seen_ms FROM account_sessions WHERE id=?1",
            [&view.session_id],
            |r| r.get::<_, i64>(0),
        )
    };
    assert_eq!(read()?, last);
    site.db.db.execute(
        "UPDATE account_sessions SET last_seen_ms=?1 WHERE id=?2",
        params![now_ms()? - team::BROWSER_IDLE_MS, view.session_id],
    )?;
    assert!(site.dashboard(&original).is_err());
    let new = site.login("chosen", &[])?;
    let fresh = site.dashboard(&new)?;
    assert_eq!(fresh.personal, view.personal);
    site.db.db.execute(
        "UPDATE account_sessions SET created_ms=?1 WHERE id=?2",
        params![now_ms()? - team::BROWSER_LIMIT_MS, fresh.session_id],
    )?;
    assert!(site.dashboard(&new).is_err());
    site.policy.binding = "changed".into();
    assert!(site.dashboard(&second).is_err());
    Ok(())
}

#[test]
fn mapped_groups_compose_with_direct_roles_without_implicit_management() -> Result<()> {
    let mut site = Site::new()?;
    let admin = site.login("chosen", &[])?;
    let a = site.login("manager", &[])?;
    let b = site.login("other", &["Review", "Other-Private-Group"])?;
    let user = site.dashboard(&b)?.me.id;
    let manager = site.dashboard(&a)?.me.id;
    site.create(&admin, &a)?;
    assert!(
        site.change(
            &a,
            json!({"command":"set_member","project":"release","user_id":manager,"role":"editor"})
        )
        .is_err()
    );
    assert!(
        site.change(
            &a,
            json!({"command":"set_group","project":"release","group":"Review","role":"manager"})
        )
        .is_err()
    );
    site.change(
        &a,
        json!({"command":"set_group","project":"release","group":"Review","role":"reader"}),
    )?;
    assert!(!serde_json::to_string(&site.dashboard(&a)?)?.contains("Other-Private-Group"));
    let reader = site.grant(&b)?;
    assert_eq!(reader.role, Role::Reader);
    assert!(site.request(&b, &reader, write("denied")).is_err());
    site.change(
        &a,
        json!({"command":"set_member","project":"release","user_id":user,"role":"editor"}),
    )?;
    let editor = site.grant(&b)?;
    assert_eq!(editor.role, Role::Editor);
    site.request(&b, &editor, write("allowed"))?;
    assert!(site.change(&b, issue(MemberKind::Person)).is_err());
    assert!(
        site.change(
            &a,
            json!({"command":"set_member","project":"release","user_id":user})
        )
        .is_err()
    );
    site.change(
        &a,
        json!({"command":"set_member","project":"release","user_id":user,"role":null}),
    )?;
    assert_eq!(site.grant(&b)?, reader);
    assert!(site.request(&b, &editor, write("allowed")).is_err());
    site.change(
        &a,
        json!({"command":"set_group","project":"release","group":"Review","role":null}),
    )?;
    assert!(site.request(&b, &reader, Action::Status).is_err());
    assert!(site.dashboard(&b)?.projects.is_empty());
    site.change(
        &a,
        json!({"command":"set_group","project":"release","group":"Review","role":"reader"}),
    )?;
    let _next = site.login("other", &[])?;
    assert!(site.request(&b, &reader, Action::Status).is_err());
    Ok(())
}

#[test]
fn managed_agents_expire_and_emergency_suspension_invalidates_pending_and_active_routes()
-> Result<()> {
    let mut site = Site::new()?;
    let admin = site.login("chosen", &[])?;
    let a = site.login("manager", &[])?;
    let b = site.login("successor", &[])?;
    let user = site.dashboard(&a)?.me.id;
    site.create(&admin, &a)?;
    let first = site
        .change(&a, issue(MemberKind::Agent))?
        .invitation
        .unwrap();
    let joined = site
        .db
        .team_claim(&first.code, Channel::Device, &first.offer)?;
    let pending = site
        .change(&a, issue(MemberKind::Agent))?
        .invitation
        .unwrap();
    assert!(site.db.team_check(&joined.token, Channel::Device).is_ok());
    site.db.db.execute(
        "UPDATE account_credentials SET expires_ms=0 WHERE grant_id=?1",
        [&joined.grant.grant_id],
    )?;
    assert!(site.db.team_check(&joined.token, Channel::Device).is_err());
    assert!(site.db.team_members()?.is_empty());
    let fresh = site
        .change(&a, issue(MemberKind::Agent))?
        .invitation
        .unwrap();
    let live = site
        .db
        .team_claim(&fresh.code, Channel::Device, &fresh.offer)?;
    site.change(
        &admin,
        json!({"command":"set_user","user_id":user,"admin":false,"disabled":true}),
    )?;
    assert!(site.dashboard(&a).is_err());
    assert!(site.login("manager", &[]).is_err());
    assert!(site.db.team_check(&live.token, Channel::Device).is_err());
    assert!(site.db.team_offer(&pending.code, Channel::Device).is_err());
    let next = site.dashboard(&b)?.me.id;
    site.change(
        &admin,
        json!({"command":"appoint_manager","project":"release","user_id":next}),
    )?;
    site.change(&b, issue(MemberKind::Agent))?;
    assert!(
        site.change(
            &admin,
            json!({"command":"appoint_manager","project":"release","user_id":user})
        )
        .is_err()
    );
    Ok(())
}

#[test]
fn policy_guards_bootstrap_admission_and_server_privilege() -> Result<()> {
    let mut site = Site::new()?;
    site.policy.allow_signup = false;
    assert!(site.login("unknown", &[]).is_err());
    let admin = site.login("chosen", &[])?;
    let id = site.dashboard(&admin)?.me.id;
    assert!(
        site.change(
            &admin,
            json!({"command":"set_user","user_id":id,"admin":false,"disabled":false})
        )
        .is_err()
    );
    site.policy.allowed_group = Some("employees".into());
    assert!(site.login("teammate", &["outsiders"]).is_err());
    let b = site.login("teammate", &["employees"])?;
    assert!(site.login("teammate", &[]).is_err());
    assert!(site.dashboard(&b).is_err());
    site.policy.admin_api = false;
    let admin = site.login("chosen", &["employees"])?;
    assert_eq!(
        serde_json::to_value(site.dashboard(&admin)?)?["admin"],
        Value::Null
    );
    assert!(
        site.change(
            &admin,
            json!({"command":"create_project","project":"project","name":"Project","manager":id})
        )
        .is_err()
    );
    site.policy.issuer = "https://replacement.invalid".into();
    assert!(site.db.prepare_accounts(&site.policy).is_err());
    Ok(())
}

#[test]
fn verified_restore_preserves_private_bindings_and_audit_but_no_live_access() -> Result<()> {
    use crate::journal::backup;
    let mut site = Site::new()?;
    let admin = site.login("chosen", &[])?;
    let owner = site.login("owner", &["Sensitive group membership"])?;
    let owner_view = site.dashboard(&owner)?;
    let admin_id = site.dashboard(&admin)?.me.id;
    let grant = site.create(&admin, &owner)?;
    let Reply::Written { entry: private, .. } =
        site.request(&owner, &owner_view.personal, write("private-needle"))?
    else {
        panic!()
    };
    let Reply::Written { entry: shared, .. } =
        site.request(&owner, &grant, write("reviewed-edition"))?
    else {
        panic!()
    };
    let live = site
        .change(&owner, issue(MemberKind::Agent))?
        .invitation
        .unwrap();
    let joined = site
        .db
        .team_claim(&live.code, Channel::Device, &live.offer)?;
    let pending = site
        .change(&owner, issue(MemberKind::Person))?
        .invitation
        .unwrap();
    let target = tempfile::tempdir()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(target.path(), std::fs::Permissions::from_mode(0o700))?;
    }
    site.policy.backup_to = Some(target.path().to_owned());
    assert!(site.change(&owner, json!({"command":"backup"})).is_err());
    let _ = site.change(&admin, json!({"command":"backup"}))?;
    let point = site.db.backup_point()?.context("missing point")?;
    let origin = target.path().join(&point.id);
    let details = backup::verify_details(&origin, Some(&point.id))?;
    assert_eq!(details.format_version, 4);
    assert_eq!(details.team_versions, Some(1));
    assert_eq!(details.personal_versions, Some(1));
    let coverage = site.db.team_backup_coverage()?;
    assert_eq!(coverage.team_versions, 1);
    assert_eq!(coverage.protected_team_versions, 1);
    assert_eq!(coverage.personal_versions, 1);
    assert_eq!(coverage.protected_personal_versions, 1);
    assert!(details.account_audit_events.is_some_and(|n| n > 0));
    assert_eq!(site.db.backup(target.path())?, point);
    let checked = site.change(
        &admin,
        json!({"command":"verify_backup","point_id":point.id}),
    )?;
    assert!(
        serde_json::to_value(checked.session)?["admin"]["backup"]["verified_at_ms"].is_number()
    );
    assert!(
        site.change(
            &owner,
            json!({"command":"verify_backup","point_id":point.id})
        )
        .is_err()
    );
    assert!(
        site.change(
            &admin,
            json!({"command":"verify_backup","point_id":"../../etc"})
        )
        .is_err()
    );
    let path = origin.join("account-directory.jsonl");
    let bytes = std::fs::read_to_string(&path)?;
    for secret in [
        &owner,
        &admin,
        &pending.code,
        &joined.token,
        &owner_view.session_id,
        "Sensitive group membership",
    ] {
        assert!(!bytes.contains(secret));
    }
    let fresh = site._temp.path().join("fresh");
    backup::restore_checked(&origin, &fresh, Some(&point.id))?;
    let mut restored = Journal::open(&fresh)?;
    restored.prepare_server()?;
    restored.prepare_accounts(&site.policy)?;
    assert!(restored.accounts()?.iter().all(|u| u.disabled && !u.admin));
    assert!(restored.team_offer(&pending.code, Channel::Device).is_err());
    assert!(restored.team_check(&joined.token, Channel::Device).is_err());
    assert!(
        restored
            .team_invite(
                &owner_view.personal.project_id,
                "spy",
                MemberKind::Person,
                Role::Reader,
                Channel::Browser,
                "web",
                90
            )
            .is_err()
    );
    site.db = restored;
    assert!(site.dashboard(&owner).is_err());
    assert!(site.login("chosen", &[]).is_err());
    site.db.recover_admin(&admin_id)?;
    let admin = site.login("chosen", &[])?;
    assert!(site.grant(&admin).is_err());
    let info = serde_json::to_string(&site.dashboard(&admin)?)?;
    assert!(info.contains("prior_membership") && !info.contains(&owner_view.personal.project_id));
    site.change(
        &admin,
        json!({"command":"set_user","user_id":owner_view.me.id,"admin":false,"disabled":false}),
    )?;
    let new_owner = site.login("owner", &[])?;
    assert_eq!(site.dashboard(&new_owner)?.personal, owner_view.personal);
    assert!(site.grant(&new_owner).is_err());
    assert!(matches!(
        site.request(
            &new_owner,
            &owner_view.personal,
            Action::Read { key: private.key }
        )?,
        Reply::Read { .. }
    ));
    site.change(
        &admin,
        json!({"command":"appoint_manager","project":"release","user_id":owner_view.me.id}),
    )?;
    assert!(matches!(
        site.request(&new_owner, &grant, Action::Read { key: shared.key })?,
        Reply::Read { .. }
    ));
    let mut corruption = bytes.into_bytes();
    corruption[0] = b'!';
    std::fs::write(&path, corruption)?;
    assert!(backup::verify(&origin).is_err());
    let bad = site._temp.path().join("not-restored");
    assert!(backup::restore_checked(&origin, &bad, Some(&point.id)).is_err());
    assert!(!bad.exists());
    Ok(())
}

#[test]
fn legacy_project_can_be_managed_without_auto_enrolling_the_server_administrator() -> Result<()> {
    let mut site = Site::new()?;
    let code = site.db.team_invite(
        "legacy",
        "archivist",
        MemberKind::Person,
        Role::Reader,
        Channel::Device,
        "laptop",
        90,
    )?;
    let admin = site.login("chosen", &[])?;
    let manager = site.login("m", &[])?;
    let before = site.dashboard(&admin)?;
    assert_eq!(before.projects.len(), 1);
    assert!(before.projects[0].grant.is_none());
    let id = site.dashboard(&manager)?.me.id;
    site.change(
        &admin,
        json!({"command":"appoint_manager","project":"legacy","user_id":id}),
    )?;
    assert_eq!(
        site.dashboard(&manager)?.projects[0]
            .grant
            .as_ref()
            .unwrap()
            .role,
        Role::Editor
    );
    site.change(
        &manager,
        json!({"command":"revoke","project":"legacy","grant_id":code.offer.grant.grant_id}),
    )?;
    assert!(site.db.team_offer(&code.code, Channel::Device).is_err());
    Ok(())
}

#[test]
fn self_service_device_cannot_outlive_or_exceed_its_membership() -> Result<()> {
    let mut site = Site::new()?;
    let admin = site.login("chosen", &[])?;
    let owner = site.login("manager", &[])?;
    let teammate = site.login("other", &["Review"])?;
    let account = site.dashboard(&teammate)?.me.id;
    let project = site.create(&admin, &owner)?;
    let connect =
        |role: &str| json!({"command":"connect","project":"release","device":"laptop","role":role});
    assert!(site.change(&admin, connect("reader")).is_err());
    let assign = |role: Option<&str>| json!({"command":"set_member","project":"release","user_id":account,"role":role});
    site.change(&owner, assign(Some("reader")))?;
    assert!(site.change(&teammate, connect("editor")).is_err());
    let pending = site
        .change(&teammate, connect("reader"))?
        .invitation
        .unwrap();
    let grant_id = pending.offer.grant.grant_id.clone();
    assert_eq!(pending.offer.grant.member, format!("account-{account}"));
    let credential = site
        .db
        .team_claim(&pending.code, Channel::Device, &pending.offer)?;
    let dashboard = serde_json::to_value(site.dashboard(&teammate)?)?;
    assert_eq!(dashboard["devices"][0]["grant"]["grant_id"], grant_id);
    assert_eq!(dashboard["devices"][0]["state"], "active");
    let status = || Request {
        grant: credential.grant.clone(),
        action: Action::Status,
    };
    site.db
        .team_request(&credential.token, Channel::Device, status())?;
    site.change(&owner, assign(None))?;
    site.change(&owner, assign(Some("editor")))?;
    assert!(
        site.db
            .team_request(&credential.token, Channel::Device, status())
            .is_err()
    );
    let fresh = site
        .change(&teammate, connect("editor"))?
        .invitation
        .unwrap();
    site.change(
        &teammate,
        json!({"command":"revoke","project":"release","grant_id":fresh.offer.grant.grant_id}),
    )?;
    assert!(site.db.team_offer(&fresh.code, Channel::Device).is_err());
    site.change(&owner, assign(None))?;
    site.change(
        &owner,
        json!({"command":"set_group","project":"release","group":"Review","role":"reader"}),
    )?;
    let pending = site
        .change(&teammate, connect("reader"))?
        .invitation
        .unwrap();
    let credential = site
        .db
        .team_claim(&pending.code, Channel::Device, &pending.offer)?;
    let expires: i64 = site.db.db.query_row(
        "SELECT expires_ms FROM account_credentials WHERE grant_id=?1",
        [&credential.grant.grant_id],
        |row| row.get(0),
    )?;
    assert!(expires <= now_ms()? + team::BROWSER_LIMIT_MS);
    let next = site.login("other", &[])?;
    assert!(
        site.db
            .team_check(&credential.token, Channel::Device)
            .is_err()
    );
    assert!(site.request(&next, &project, Action::Status).is_err());
    Ok(())
}

#[test]
fn losing_server_group_is_distinct_from_suspension_and_unblocks_manager_recovery() -> Result<()> {
    let mut site = Site::new()?;
    site.policy.allowed_group = Some("employees".to_owned());
    site.policy.allow_signup = false;
    let admin = site.login("chosen", &["employees"])?;
    let owner = site.login("owner", &["employees"])?;
    let next = site.login("other", &["employees"])?;
    let owner_id = site.dashboard(&owner)?.me.id;
    let next_id = site.dashboard(&next)?.me.id;
    site.create(&admin, &owner)?;
    assert!(site.login("owner", &[]).is_err());
    let dashboard = site
        .db
        .account_dashboard(&site.policy, &admin, None, Some("release"))?
        .unwrap();
    let data = serde_json::to_value(dashboard)?;
    assert!(
        data["people"]
            .as_array()
            .unwrap()
            .iter()
            .any(|u| u["id"] == owner_id && u["admitted"] == false && u["disabled"] == false)
    );
    assert_eq!(data["projects"][0]["access"]["effective"], json!([]));
    assert!(
        site.change(
            &admin,
            json!({"command":"appoint_manager","project":"release","user_id":owner_id})
        )
        .is_err()
    );
    site.change(
        &admin,
        json!({"command":"appoint_manager","project":"release","user_id":next_id}),
    )?;
    assert_eq!(site.grant(&next)?.role, Role::Editor);
    Ok(())
}

#[test]
fn replay_after_rename_preserves_author_and_does_not_duplicate() -> Result<()> {
    let mut site = Site::new()?;
    let token = site.login("one", &[])?;
    let grant = site.dashboard(&token)?.personal;
    let Reply::Written {
        entry: original, ..
    } = site.request(&token, &grant, write("original"))?
    else {
        panic!()
    };
    let later = site.db.account_login(
        &site.policy,
        &site.policy.issuer,
        "one",
        "Renamed",
        vec![],
        None,
    )?;
    let after = site.dashboard(&later)?.personal;
    assert_ne!(after.member, grant.member);
    assert_eq!(after.grant_id, grant.grant_id);
    let Reply::Written {
        entry, replayed, ..
    } = site.request(&later, &after, write("original"))?
    else {
        panic!()
    };
    assert!(replayed);
    assert_eq!(entry, original);
    assert!(site.request(&later, &after, write("altered")).is_err());
    Ok(())
}

#[test]
fn session_projects_are_summaries_and_admin_can_page_the_inert_review_trail() -> Result<()> {
    let mut site = Site::new()?;
    let admin = site.login("chosen", &[])?;
    let owner = site.login("owner", &[])?;
    site.create(&admin, &owner)?;
    let id = site.dashboard(&owner)?.me.id;
    site.change(
        &admin,
        json!({"command":"create_project","project":"beta","name":"Beta","manager":id}),
    )?;
    let summary = serde_json::to_value(site.dashboard(&owner)?)?;
    assert!(
        summary["projects"]
            .as_array()
            .unwrap()
            .iter()
            .all(|p| p["access"].is_null())
    );
    assert_eq!(summary["people"], json!([]));
    let full = site
        .db
        .account_dashboard(&site.policy, &owner, None, Some("release"))?
        .unwrap();
    let projects = serde_json::to_value(full.projects)?;
    assert_eq!(projects[0]["id"], "beta");
    assert!(projects[0]["access"].is_null());
    assert_eq!(projects[1]["access"]["direct"][0]["user_id"], id);
    let tx = site.db.db.transaction()?;
    for n in 0..103 {
        audit(&tx, "operator", "prior_membership", &format!("review-{n}"))?;
    }
    tx.commit()?;
    let query = |session: &str, cursor: Option<i64>| {
        serde_json::from_value::<AuditQuery>(
            json!({"session_id":session,"before":cursor,"recovery_only":true}),
        )
    };
    let account = site.dashboard(&admin)?;
    let first = serde_json::to_value(site.db.account_audit(
        &site.policy,
        &admin,
        query(&account.session_id, None)?,
    )?)?;
    assert_eq!(first["events"].as_array().unwrap().len(), 100);
    assert_eq!(first["events"][0]["target"], "review-102");
    let next = serde_json::to_value(site.db.account_audit(
        &site.policy,
        &admin,
        query(&account.session_id, first["next_before"].as_i64())?,
    )?)?;
    assert_eq!(next["events"].as_array().unwrap().len(), 3);
    assert_eq!(next["events"][2]["target"], "review-0");
    assert!(next["next_before"].is_null());
    assert!(
        site.db
            .account_audit(
                &site.policy,
                &owner,
                query(&site.dashboard(&owner)?.session_id, None)?
            )
            .is_err()
    );
    Ok(())
}

#[test]
fn only_account_servers_cross_the_compatibility_boundary() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut v2 = Journal::init(&dir.path().join("old"), "stable", vec![])?;
    v2.prepare_server()?;
    let version = |db: &Journal| {
        db.db
            .pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))
    };
    assert_eq!(version(&v2)?, 2);
    v2.prepare_accounts(&Site::new()?.policy)?;
    assert_eq!(version(&v2)?, 3);
    let reopened = Journal::open_read_only(v2.directory())?;
    assert_eq!(version(&reopened)?, 3);
    Ok(())
}

#[test]
fn operator_and_device_changes_invalidate_open_controls_without_auditing_codes() -> Result<()> {
    let mut site = Site::new()?;
    let admin = site.login("chosen", &[])?;
    let owner = "abcd1234abcd1234abcd1234abcd1234";
    site.db.grant(owner, false)?;
    let stale = site.dashboard(&admin)?;
    site.db.revoke(owner)?;
    site.db.grant(owner, true)?;
    let revoke = Change {
        project: None,
        version: stale.version,
        session_id: stale.session_id,
        operation: control::Operation::RevokeOwner {
            device_id: owner.to_owned(),
        },
    };
    assert_eq!(
        site.db
            .account_change(&site.policy, &admin, revoke)
            .err()
            .unwrap()
            .downcast::<Problem>()?
            .0,
        "stale"
    );
    assert_eq!(site.db.devices()?.len(), 1);
    let code = site.db.team_invite(
        "legacy",
        "archivist",
        MemberKind::Agent,
        Role::Reader,
        Channel::Device,
        "worker",
        90,
    )?;
    let before = site.dashboard(&admin)?.version;
    let joined = site
        .db
        .team_claim(&code.code, Channel::Device, &code.offer)?;
    let after = site.dashboard(&admin)?.version;
    assert!(after > before);
    site.db.team_revoke(&joined.grant.grant_id)?;
    assert!(site.dashboard(&admin)?.version > after);
    let rows = site
        .db
        .db
        .prepare("SELECT action,target FROM account_audit WHERE actor='service' ORDER BY seq")?
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let grant = joined.grant.grant_id.as_str();
    assert_eq!(
        rows.iter()
            .map(|(a, t)| (a.as_str(), t.as_str()))
            .collect::<Vec<_>>(),
        [
            ("owner_device_added", owner),
            ("owner_device_revoked", owner),
            ("owner_device_added", owner),
            ("credential_issued", grant),
            ("credential_joined", grant),
            ("credential_revoked", grant),
        ]
    );
    Ok(())
}

#[test]
fn directory_at_limits_does_not_fan_out_every_project_roster_on_refresh() -> Result<()> {
    let mut site = Site::new()?;
    let admin = site.login("chosen", &[])?;
    let tx = site.db.db.transaction()?;
    tx.execute_batch(
        "
        WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<999)
        INSERT INTO account_users (id,issuer,subject,personal_id,name,admin,disabled,groups_json)
        SELECT printf('%032x',i),'https://identity.example/realm','user-'||i,
            printf('private:%032x',i),'Person '||i,0,0,'[\"staff\"]' FROM n;
        WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<1000)
        INSERT INTO account_projects SELECT 'demo-'||i,'Project '||i FROM n;
        WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<20)
        INSERT INTO account_groups SELECT id,CASE WHEN i=1 THEN 'staff' ELSE 'group-'||i END,
            'reader' FROM account_projects CROSS JOIN n;",
    )?;
    tx.commit()?;
    let summary = site.dashboard(&admin)?;
    assert_eq!(summary.projects.len(), MAX_PROJECTS as usize);
    let bytes = serde_json::to_vec(&summary)?;
    assert!(bytes.len() < 1_000_000, "summary: {} bytes", bytes.len());
    let json: Value = serde_json::from_slice(&bytes)?;
    assert_eq!(
        json["people"].as_array().unwrap().len(),
        MAX_ACCOUNTS as usize
    );
    assert!(
        json["projects"]
            .as_array()
            .unwrap()
            .iter()
            .all(|p| p["access"].is_null())
    );
    let detail = site
        .db
        .account_dashboard(&site.policy, &admin, None, Some("demo-5"))?
        .unwrap();
    let bytes = serde_json::to_vec(&detail)?;
    assert!(bytes.len() < 1_000_000, "one roster: {} bytes", bytes.len());
    let selected: Vec<_> = serde_json::to_value(detail.projects)?
        .as_array()
        .unwrap()
        .iter()
        .filter(|p| !p["access"].is_null())
        .cloned()
        .collect();
    assert_eq!(selected.len(), 1);
    assert_eq!(selected[0]["id"], "demo-5");
    assert_eq!(
        selected[0]["access"]["effective"].as_array().unwrap().len(),
        999
    );
    // Capacity is enforced on writes, not by silently omitting existing users.
    assert!(site.login("one-too-many", &[]).is_err());
    Ok(())
}

#[test]
fn an_in_flight_login_cannot_outlive_signout_or_an_admission_change() -> Result<()> {
    let mut site = Site::new()?;
    let token = site.login("chosen", &[])?;
    let previous = site.db.prior_account_hash(&site.policy, &token)?.unwrap();
    let view = site.dashboard(&token)?;
    site.db
        .account_logout(&site.policy, &token, &view.session_id)?;
    assert!(site.db.prior_account_hash(&site.policy, &token)?.is_none());
    assert!(
        site.db
            .account_login(
                &site.policy,
                &site.policy.issuer,
                "chosen",
                "Before sign-out",
                vec![],
                Some(&previous)
            )
            .is_err()
    );

    let active = site.login("chosen", &[])?;
    // Simulate an exchange still completing under the old provider settings.
    let old = site.policy;
    site.policy = Policy {
        issuer: old.issuer.clone(),
        groups_claim: old.groups_claim.clone(),
        allowed_group: Some("staff".into()),
        allow_signup: false,
        bootstrap_subject: None,
        admin_api: true,
        backup_to: None,
        binding: "new-trust-policy".to_owned(),
    };
    site.db.prepare_accounts(&site.policy)?;
    assert!(
        site.db
            .account_dashboard(&old, &active, None, None)?
            .is_none()
    );
    assert!(
        site.db
            .account_login(&old, &old.issuer, "late", "Late callback", vec![], None)
            .is_err()
    );
    let fresh = site.login("chosen", &["staff"])?;
    assert_eq!(site.dashboard(&fresh)?.me.id, view.me.id);
    assert_eq!(site.db.accounts()?.len(), 1);
    Ok(())
}

#[test]
fn manager_cannot_delegate_beyond_fresh_required_group_admission() -> Result<()> {
    let mut site = Site::new()?;
    site.policy.allow_signup = false;
    site.policy.allowed_group = Some("staff".into());
    let admin = site.login("chosen", &["staff"])?;
    let owner = site.login("owner", &["staff"])?;
    site.create(&admin, &owner)?;
    let manager = site.dashboard(&owner)?.me.id;
    let last = now_ms()? - team::BROWSER_LIMIT_MS + 90_000;
    site.db.db.execute(
        "UPDATE account_users SET last_login_ms=?1 WHERE id=?2",
        params![last, manager],
    )?;
    let code = site
        .change(&owner, issue(MemberKind::Agent))?
        .invitation
        .unwrap();
    let grant = &code.offer.grant.grant_id;
    let expires: i64 = site.db.db.query_row(
        "SELECT expires_ms FROM account_credentials WHERE grant_id=?1",
        [grant],
        |r| r.get(0),
    )?;
    assert_eq!(expires, last + team::BROWSER_LIMIT_MS);
    assert!(code.offer.expires_at_ms <= now_ms()? + 90_000);
    let joined = site
        .db
        .team_claim(&code.code, Channel::Device, &code.offer)?;
    assert!(site.db.team_check(&joined.token, Channel::Device).is_ok());
    assert!(!devices::authorized(&site.db.db, grant, expires)?);
    Ok(())
}

#[test]
fn dashboard_reports_only_the_available_receipts_aggregate_prefixes() -> Result<()> {
    use crate::journal::{Evidence, Origin, backup, insert};
    use crate::portable;
    use std::fs;

    let mut site = Site::new()?;
    let admin = site.login("chosen", &[])?;
    let contributor = site.login("contributor", &[])?;
    let private = site.dashboard(&contributor)?.personal;
    let shared = site.create(&admin, &contributor)?;
    let view = |site: &Site| -> Result<Value> {
        Ok(serde_json::to_value(site.dashboard(&admin)?)?["admin"]["backup"].clone())
    };
    let prefix = |covered: Option<u64>, total: u64| json!({"total":total,"covered":covered});
    assert_eq!(view(&site)?["coverage"]["owner_events"], prefix(None, 0));
    assert_eq!(
        view(&site)?["coverage"]["notebook_versions"],
        prefix(None, 0)
    );
    site.request(&contributor, &private, write("not exposed"))?;

    // Produce a real local event and a hashed portable library, then integrate
    // their receipts without needing a TLS listener in this unit test.
    let work = site._temp.path().join("checkout");
    fs::create_dir(&work)?;
    let mut capturer = Journal::init(&site._temp.path().join("client"), "orchard", vec![])?;
    capturer.link(&work, Some("release"))?;
    let capture = capturer.prepare(&work, Origin::Run, "shell".into(), None, &["test".into()])?;
    let receipt = capturer.finish(
        capture,
        Evidence {
            exit_code: Some(1),
            ..Evidence::default()
        },
    )?;
    let mut event = capturer.get(None, &receipt.event_id)?;
    let tx = site
        .db
        .db
        .transaction_with_behavior(TransactionBehavior::Immediate)?;
    insert(&tx, &mut event, false)?;
    tx.commit()?;
    let library = crate::workspace::Workspace::init(&site._temp.path().join("library"))?;
    library.create_note("An example")?;
    let output = site._temp.path().join("library.tc");
    let exported = portable::export(library.root(), &portable::Policy::default(), &output)?;
    let objects = site.db.directory().join("libraries");
    fs::create_dir(&objects)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&objects, fs::Permissions::from_mode(0o700))?;
    }
    let size = i64::try_from(fs::metadata(&output)?.len())?;
    fs::rename(
        &output,
        objects.join(format!("{}.tc", exported.content_sha256)),
    )?;
    site.db.db.execute_batch(backup::LIBRARY_SCHEMA)?;
    site.db.db.execute(
        "INSERT INTO library_snapshots VALUES(1,?1,?2,?3,?4)",
        params![
            exported.content_sha256,
            size,
            now_ms()?,
            capturer.device_id()
        ],
    )?;

    let target = tempfile::tempdir()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(target.path(), fs::Permissions::from_mode(0o700))?;
    }
    site.policy.backup_to = Some(target.path().to_owned());
    let point = site.db.backup(target.path())?;
    let verified = backup::verify_details(&target.path().join(&point.id), Some(&point.id))?;
    let audit = verified.account_audit_events.unwrap();
    let full = view(&site)?;
    assert_eq!(
        full["coverage"],
        json!({
            "owner_events": prefix(Some(1), 1),
            "library_snapshots": prefix(Some(1), 1),
            "notebook_versions": prefix(Some(1), 1),
            "audit_entries": prefix(Some(audit), audit),
        })
    );
    assert!(serde_json::to_value(site.dashboard(&contributor)?)?["admin"].is_null());

    site.request(&contributor, &shared, write("new shared version"))?;
    site.change(
        &admin,
        json!({"command":"verify_backup","point_id":point.id}),
    )?;
    let older = view(&site)?;
    assert_eq!(older["coverage"]["notebook_versions"], prefix(Some(1), 2));
    assert_eq!(
        older["coverage"]["audit_entries"],
        // The authorized request and its outcome are audited separately.
        prefix(Some(audit), audit + 2)
    );
    assert_eq!(older["point_id"], point.id);

    // A suspect point remains retained for diagnosis but must advertise no
    // coverage. This corrupts only the test's disposable verification fixture.
    let history = target.path().join(&point.id).join("team-history.jsonl");
    fs::write(history, b"wrong bytes")?;
    assert!(
        site.change(
            &admin,
            json!({"command":"verify_backup","point_id":point.id})
        )
        .is_err()
    );
    let unavailable = view(&site)?;
    assert!(unavailable["point_id"].is_null());
    assert_eq!(
        unavailable["coverage"]["notebook_versions"],
        prefix(None, 2)
    );
    assert_eq!(unavailable["coverage"]["owner_events"], prefix(None, 1));
    assert_eq!(site.db.last_verified_backup()?.unwrap().id, point.id);
    Ok(())
}
