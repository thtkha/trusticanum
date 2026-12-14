use super::super::{read_head, write_reply};
use super::*;
use crate::journal::digest;
use crate::journal::team::{Grant, Invitation, MemberKind, Reply};
use serde::Serialize;

const ORIGIN: &str = "https://team.example.test:8443";
const HOST: &str = "team.example.test:8443";
const ORIGIN_HEADER: &str = "Origin: https://team.example.test:8443\r\n";

fn web(root: &Path) -> Result<Web> {
    let path = root.join("web");
    std::fs::create_dir(&path)?;
    std::fs::write(path.join("team.html"), "<!doctype html><title>Team</title>")?;
    std::fs::write(path.join("app.js"), "console.log('team')")?;
    std::fs::write(path.join("app.css"), "body {}")?;
    std::fs::write(path.join("not-bundled.txt"), "not public")?;
    Web::load(&path, ORIGIN)
}

fn server() -> Result<(tempfile::TempDir, Journal)> {
    let dir = tempfile::tempdir()?;
    let mut store = Journal::init(&dir.path().join("server"), "staging", vec![])?;
    store.prepare_server()?;
    Ok((dir, store))
}

fn invite(store: &mut Journal, channel: Channel) -> Result<Invitation> {
    store.team_invite(
        "review",
        "reader",
        MemberKind::Person,
        Role::Reader,
        channel,
        "second-device",
        60,
    )
}

fn post(
    store: &mut Journal,
    web: Option<&Web>,
    path: &str,
    headers: &str,
    body: &impl Serialize,
) -> Result<Response> {
    let body = serde_json::to_string(body)?;
    let wire = format!(
        "POST {path} HTTP/1.1\r\nHost: {HOST}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n{headers}\r\n{body}",
        body.len()
    );
    let mut input = wire.as_bytes();
    let head = read_head(&mut input)?;
    dispatch(web, store, &head, &mut input)
}

fn data<T: DeserializeOwned>(response: Response) -> Result<T> {
    let Response::Json(body) = response else {
        anyhow::bail!("Expected ordinary JSON");
    };
    Ok(serde_json::from_slice(&body)?)
}

#[test]
fn web_is_opt_in_authority_matched_and_uses_only_preloaded_assets() -> Result<()> {
    let (dir, mut store) = server()?;
    let web = web(dir.path())?;
    for (target, mime) in [
        ("/", "text/html"),
        ("/app.js", "text/javascript"),
        ("/app.css", "text/css"),
    ] {
        let wire = format!("GET {target} HTTP/1.1\r\nHost: {HOST}\r\n\r\n");
        let head = read_head(&mut wire.as_bytes())?;
        let Response::Asset(body, file_mime) = web.asset(&head)? else {
            anyhow::bail!("Expected static asset");
        };
        assert!(file_mime.starts_with(mime));
        assert!(!body.is_empty());
    }
    for target in [
        "/not-bundled.txt",
        "/team.html",
        "/other",
        "/app.js?anything",
    ] {
        let wire = format!("GET {target} HTTP/1.1\r\nHost: {HOST}\r\n\r\n");
        assert!(web.asset(&read_head(&mut wire.as_bytes())?).is_err());
    }
    let wire = "GET / HTTP/1.1\r\nHost: other.example.test:8443\r\n\r\n";
    assert!(web.asset(&read_head(&mut wire.as_bytes())?).is_err());
    let pending = invite(&mut store, Channel::Browser)?;
    let headers = format!("{ORIGIN_HEADER}Authorization: Invite {}\r\n", pending.code);
    assert!(post(&mut store, None, "/v2/web/preview", &headers, &Empty {}).is_err());
    assert!(Web::load(&dir.path().join("web"), "http://team.example.test").is_err());
    #[cfg(unix)]
    {
        let linked = dir.path().join("linked");
        std::os::unix::fs::symlink(dir.path().join("web"), &linked)?;
        assert!(Web::load(&linked, ORIGIN).is_err());
    }
    Ok(())
}

#[test]
fn browser_invite_claim_session_and_logout_respect_origin_and_cookie_scope() -> Result<()> {
    let (dir, mut store) = server()?;
    let web = web(dir.path())?;
    let pending = invite(&mut store, Channel::Browser)?;
    let auth = format!("Authorization: Invite {}\r\n", pending.code);
    for origin in [
        "",
        "Origin: null\r\n",
        "Origin: https://other.example.test:8443\r\n",
        "Origin: https://team.example.test\r\n",
    ] {
        assert!(
            post(
                &mut store,
                Some(&web),
                "/v2/web/preview",
                &format!("{origin}{auth}"),
                &Empty {},
            )
            .is_err()
        );
    }
    let headers = format!("{ORIGIN_HEADER}{auth}");
    for more in [
        "Origin: https://team.example.test:8443\r\n",
        "Sec-Fetch-Site: same-site\r\n",
        "Sec-Fetch-Site: cross-site\r\n",
    ] {
        assert!(
            post(
                &mut store,
                Some(&web),
                "/v2/web/preview",
                &format!("{headers}{more}"),
                &Empty {}
            )
            .is_err()
        );
    }
    let raw = format!(
        "POST /v2/web/preview HTTP/1.1\r\nHost: other.example.test:8443\r\nContent-Type: application/json\r\nContent-Length: 2\r\n{headers}\r\n{{}}"
    );
    let mut input = raw.as_bytes();
    let mismatched = read_head(&mut input)?;
    assert!(dispatch(Some(&web), &mut store, &mismatched, &mut input).is_err());

    let let_it_through = format!("{headers}Sec-Fetch-Site: same-origin\r\n");
    let offer: Offer = data(post(
        &mut store,
        Some(&web),
        "/v2/web/preview",
        &let_it_through,
        &Empty {},
    )?)?;
    assert_eq!(offer, pending.offer);
    let mut drifted = offer.clone();
    drifted.grant.role = Role::Editor;
    let err = post(&mut store, Some(&web), "/v2/web/claim", &headers, &drifted)
        .err()
        .context("Expected refusal")?;
    assert!(err.is::<Unprocessable>());
    let response = post(&mut store, Some(&web), "/v2/web/claim", &headers, &offer)?;
    let Response::BrowserJson(body, SessionCookie::Set(token)) = response else {
        anyhow::bail!("Expected a browser session");
    };
    let grant: Grant = serde_json::from_slice(&body)?;
    assert_eq!(grant, offer.grant);
    assert!(
        !body
            .windows(token.len())
            .any(|part| part == token.as_bytes())
    );
    let mut sent = Vec::new();
    write_reply(
        &mut sent,
        "application/json",
        &body,
        Some(SessionCookie::Set(token.clone())),
    )?;
    let wire = std::str::from_utf8(&sent)?;
    for header in [
        "Secure; HttpOnly; SameSite=Strict",
        "Path=/",
        "Cache-Control: no-store",
        "Referrer-Policy: same-origin",
        "frame-ancestors 'none'",
        "X-Content-Type-Options: nosniff",
    ] {
        assert!(wire.contains(header));
    }
    assert!(!wire.contains("Access-Control-") && !wire.contains("Domain="));

    let browser = format!("{ORIGIN_HEADER}Cookie: {COOKIE}={token}\r\n");
    assert_eq!(
        data::<Grant>(post(
            &mut store,
            Some(&web),
            "/v2/web/session",
            &browser,
            &Empty {}
        )?)?,
        grant
    );
    let malformed = format!("{ORIGIN_HEADER}Cookie: {COOKIE}={token}; {COOKIE}={token}\r\n");
    assert!(
        post(
            &mut store,
            Some(&web),
            "/v2/web/session",
            &malformed,
            &Empty {}
        )
        .is_err()
    );
    let repeated = format!("{browser}Cookie: other=x\r\n");
    assert!(
        post(
            &mut store,
            Some(&web),
            "/v2/web/session",
            &repeated,
            &Empty {}
        )
        .is_err()
    );
    let request = Request {
        grant: grant.clone(),
        action: Action::Status,
    };
    assert!(
        post(
            &mut store,
            Some(&web),
            "/v2/team/request",
            &browser,
            &request
        )
        .is_err()
    );
    assert!(
        post(
            &mut store,
            Some(&web),
            "/v2/team/request",
            &format!("Authorization: Team {token}\r\n"),
            &request
        )
        .is_err()
    );
    assert!(
        post(
            &mut store,
            Some(&web),
            "/v2/web/session",
            &format!("{browser}Authorization: Team {token}\r\n"),
            &Empty {}
        )
        .is_err()
    );
    assert_eq!(
        data::<Reply>(post(
            &mut store,
            Some(&web),
            "/v2/web/request",
            &browser,
            &request
        )?)?
        .grant(),
        &grant
    );
    // Another tab can replace the cookie. A stale UI must not log out
    // whichever membership happens to be stored by the browser now.
    let mut stale = grant.clone();
    stale.grant_id = "0".repeat(32);
    assert!(post(&mut store, Some(&web), "/v2/web/logout", &browser, &stale).is_err());
    assert_eq!(store.team_check(&token, Channel::Browser)?, grant);
    let Response::BrowserJson(body, SessionCookie::Clear) =
        post(&mut store, Some(&web), "/v2/web/logout", &browser, &grant)?
    else {
        anyhow::bail!("Expected logout and session removal");
    };
    let mut cleared = Vec::new();
    write_reply(
        &mut cleared,
        "application/json",
        &body,
        Some(SessionCookie::Clear),
    )?;
    assert!(std::str::from_utf8(&cleared)?.contains("Max-Age=0"));
    assert!(
        post(
            &mut store,
            Some(&web),
            "/v2/web/session",
            &browser,
            &Empty {}
        )
        .is_err()
    );
    Ok(())
}

#[test]
fn device_scope_is_explicit_and_never_uses_legacy_or_browser_credentials() -> Result<()> {
    let (dir, mut store) = server()?;
    let web = web(dir.path())?;
    let pending = invite(&mut store, Channel::Device)?;
    let headers = format!("Authorization: Invite {}\r\n", pending.code);
    assert!(
        post(
            &mut store,
            Some(&web),
            "/v2/web/preview",
            &format!("{ORIGIN_HEADER}{headers}"),
            &Empty {}
        )
        .is_err()
    );
    let previewed: Offer = data(post(
        &mut store,
        None,
        "/v2/team/preview",
        &headers,
        &Empty {},
    )?)?;
    let token = format!("td1.{}", "a".repeat(64));
    let hash = digest(token.as_bytes());
    let public_claim = serde_json::json!({"offer": previewed, "credential_hash": hash});
    assert!(
        post(&mut store, None, "/v2/team/claim", &headers, &previewed)
            .err()
            .is_some_and(|e| e.is::<Unprocessable>())
    );
    assert!(
        post(
            &mut store,
            None,
            "/v2/team/claim",
            &headers,
            &serde_json::json!({"offer": previewed, "credential_hash": token})
        )
        .err()
        .is_some_and(|e| e.is::<Unprocessable>())
    );
    let Response::Json(reply) = post(&mut store, None, "/v2/team/claim", &headers, &public_claim)?
    else {
        anyhow::bail!("Native claim must not create a browser session");
    };
    assert!(
        !reply
            .windows(token.len())
            .any(|part| part == token.as_bytes())
    );
    assert!(
        !reply
            .windows(hash.len())
            .any(|part| part == hash.as_bytes())
    );
    assert_eq!(
        serde_json::from_slice::<Grant>(&reply)?,
        pending.offer.grant
    );
    // The device needs only its previous preview and local token to recover
    // a lost reply. Replay of the one-use claim itself must not work.
    assert!(post(&mut store, None, "/v2/team/claim", &headers, &public_claim).is_err());
    assert!(
        !valid_digest(&token),
        "Native credential must not fit legacy Bearer framing"
    );
    let headers = format!("Authorization: Team {token}\r\n");
    let mut request = Request {
        grant: previewed.grant.clone(),
        action: Action::Status,
    };
    assert!(
        post(
            &mut store,
            Some(&web),
            "/v2/team/request",
            &format!("{headers}{ORIGIN_HEADER}"),
            &request,
        )
        .is_err()
    );
    assert!(
        post(
            &mut store,
            None,
            "/v2/team/request",
            &format!("Authorization: Bearer {token}\r\n"),
            &request,
        )
        .is_err()
    );
    request.grant.project_id = "private".into();
    assert!(post(&mut store, None, "/v2/team/request", &headers, &request).is_err());
    request.grant = previewed.grant.clone();
    assert!(
        post(
            &mut store,
            None,
            "/v2/team/request",
            &format!("Authorization: Team {hash}\r\n"),
            &request
        )
        .is_err()
    );
    assert_eq!(
        data::<Reply>(post(
            &mut store,
            None,
            "/v2/team/request",
            &headers,
            &request
        )?)?
        .grant(),
        &previewed.grant
    );
    assert!(
        post(&mut store, None, "/v2/team/request", &headers, &Empty {})
            .err()
            .is_some_and(|e| e.is::<Unprocessable>())
    );
    store.team_revoke(&previewed.grant.grant_id)?;
    assert!(post(&mut store, None, "/v2/team/request", &headers, &request).is_err());
    Ok(())
}

#[test]
fn team_body_format_is_strict_without_exposing_parse_details() -> Result<()> {
    for invalid in [b"[]".as_slice(), b"{\"extra\":1}", b"{}{}"] {
        assert!(
            object::<Empty>(invalid)
                .err()
                .is_some_and(|e| e.is::<Unprocessable>())
        );
    }
    let bad = [
        "GET / HTTP/1.1\r\nHost: localhost\r\nContent-Length: 1\r\n\r\n ",
        "POST /v2/web/session HTTP/1.1\r\nHost: localhost\r\n\r\n",
        "OPTIONS /v2/web/session HTTP/1.1\r\nHost: localhost\r\nContent-Length: 0\r\n\r\n",
    ];
    for request in bad {
        assert!(read_head(&mut request.as_bytes()).is_err());
    }
    let (_temp, mut store) = server()?;
    let head = read_head(
        &mut format!(
            "POST /v2/team/request HTTP/1.1\r\nHost: localhost\r\nContent-Length: {}\r\n\r\n",
            MAX_REQUEST + 1,
        )
        .as_bytes(),
    )?;
    assert!(
        dispatch(None, &mut store, &head, &mut &[][..])
            .err()
            .is_some_and(|e| e.is::<Unprocessable>())
    );
    Ok(())
}
