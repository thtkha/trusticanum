//! Team and browser transports are separate from v1 owner-device APIs.
//! Browser requests must target the configured HTTPS authority and origin.
use std::io::{Read, Write};
use std::path::Path;
use std::sync::Arc;

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, de::DeserializeOwned};

use super::{Head, Journal, Method, Response, json, valid_digest};
use crate::journal::team::{Action, Channel, Offer, Request, Role};
use crate::portable::open_regular;

const MAX_ASSET: u64 = 512 * 1024;
const MAX_REQUEST: u64 = 384 * 1024;
const MAX_CONTROL: u64 = 4096;
const COOKIE: &str = "__Host-trusticanum";

pub(super) struct Web {
    origin: String,
    home: Arc<[u8]>,
    script: Arc<[u8]>,
    style: Arc<[u8]>,
}

impl Web {
    pub(super) fn load(root: &Path, origin: &str) -> Result<Self> {
        let origin = super::super::canonical_origin(origin)?;
        let root = std::path::absolute(root)?;
        Ok(Self {
            origin,
            home: asset(&root, "team.html")?,
            script: asset(&root, "app.js")?,
            style: asset(&root, "app.css")?,
        })
    }

    fn authority(&self, head: &Head) -> bool {
        self.origin.strip_prefix("https://") == Some(head.host.as_str())
    }

    pub(super) fn asset(&self, head: &Head) -> Result<Response> {
        ensure!(
            head.method == Method::Get && self.authority(head),
            "Web interface unavailable"
        );
        let (bytes, mime) = match head.path.as_str() {
            "/" => (&self.home, "text/html; charset=utf-8"),
            "/app.js" => (&self.script, "text/javascript; charset=utf-8"),
            "/app.css" => (&self.style, "text/css; charset=utf-8"),
            _ => anyhow::bail!("Unknown web asset"),
        };
        Ok(Response::Asset(bytes.clone(), mime))
    }

    pub(super) fn permits_post(&self, head: &Head) -> bool {
        permits_post(&self.origin, head)
    }
}

pub(super) fn permits_post(origin: &str, head: &Head) -> bool {
    origin.strip_prefix("https://") == Some(head.host.as_str())
        && head.origin.as_deref() == Some(origin)
        && head
            .fetch_site
            .as_deref()
            .is_none_or(|value| value == "same-origin")
}

fn asset(root: &Path, name: &'static str) -> Result<Arc<[u8]>> {
    // open_regular rejects symlinks in path components and will not wait on a FIFO.
    let mut bytes = Vec::new();
    open_regular(&root.join(name))
        .with_context(|| format!("Open bundled team asset {name}"))?
        .take(MAX_ASSET + 1)
        .read_to_end(&mut bytes)?;
    ensure!(
        !bytes.is_empty() && bytes.len() as u64 <= MAX_ASSET && std::str::from_utf8(&bytes).is_ok(),
        "Expected a nonempty UTF-8 team asset up to 512 KiB: {name}"
    );
    Ok(bytes.into())
}

pub(super) enum SessionCookie {
    Set(String),
    Clear,
    Login(String),
    Account(String),
    ClearAccount,
}

impl SessionCookie {
    pub(super) fn write(self, out: &mut impl Write) -> Result<()> {
        const FLAGS: &str = "; Path=/; Secure; HttpOnly; SameSite=Strict";
        match self {
            Self::Login(token) => {
                ensure!(valid_digest(&token), "Invalid sign-in transaction");
                write!(
                    out,
                    "Set-Cookie: {}={token}; Path=/; Secure; HttpOnly; SameSite=Lax; Max-Age=600\r\n",
                    super::account::FLOW_COOKIE
                )?;
            }
            Self::Account(token) => {
                ensure!(valid_digest(&token), "Invalid account credential");
                write!(
                    out,
                    "Set-Cookie: {}={token}{FLAGS}\r\n",
                    super::account::COOKIE
                )?;
                write!(
                    out,
                    "Set-Cookie: {}={FLAGS}; Max-Age=0\r\n",
                    super::account::FLOW_COOKIE
                )?;
                // Do not surface a previous visitor's legacy browser grant on sign out.
                Self::Clear.write(out)?;
            }
            Self::ClearAccount => {
                for name in [super::account::COOKIE, super::account::FLOW_COOKIE] {
                    write!(out, "Set-Cookie: {name}={FLAGS}; Max-Age=0\r\n")?;
                }
            }
            Self::Set(token) => {
                ensure!(valid_digest(&token), "Invalid session credential");
                write!(out, "Set-Cookie: {COOKIE}={token}{FLAGS}\r\n")?;
            }
            Self::Clear => {
                write!(out, "Set-Cookie: {COOKIE}={FLAGS}; Max-Age=0\r\n")?;
            }
        }
        Ok(())
    }
}

fn session_token(head: &Head) -> Result<Option<&str>> {
    cookie(head, COOKIE)
}

pub(super) fn cookie<'a>(head: &'a Head, expected: &str) -> Result<Option<&'a str>> {
    let Some(header) = head.cookie.as_deref() else {
        return Ok(None);
    };
    ensure!(!header.contains(','), "Invalid cookie header");
    let mut token = None;
    for pair in header.split(';') {
        let (name, value) = pair
            .trim()
            .split_once('=')
            .context("Invalid cookie header")?;
        ensure!(
            !name.is_empty()
                && name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b)),
            "Invalid cookie header"
        );
        if name == expected {
            ensure!(
                token.is_none() && valid_digest(value),
                "Invalid session credential"
            );
            token = Some(value);
        }
    }
    Ok(token)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Route {
    Preview,
    Claim,
    Request,
    Session,
    Logout,
}

impl Route {
    fn parse(path: &str) -> Result<(Channel, Self)> {
        let (channel, action) = if let Some(action) = path.strip_prefix("/v2/team/") {
            (Channel::Device, action)
        } else if let Some(action) = path.strip_prefix("/v2/web/") {
            (Channel::Browser, action)
        } else {
            anyhow::bail!("Unknown team endpoint");
        };
        let route = match action {
            "preview" => Self::Preview,
            "claim" => Self::Claim,
            "request" => Self::Request,
            "session" if channel == Channel::Browser => Self::Session,
            "logout" => Self::Logout,
            _ => anyhow::bail!("Unknown team endpoint"),
        };
        Ok((channel, route))
    }
}

#[derive(Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
struct Empty {}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DeviceClaim {
    offer: Offer,
    credential_hash: String,
}

#[derive(Debug)]
pub(super) struct Uncertain;
impl std::fmt::Display for Uncertain {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.write_str("The outcome of this operation could not be verified")
    }
}
impl std::error::Error for Uncertain {}

#[derive(Debug)]
pub(super) struct Unprocessable;

impl std::fmt::Display for Unprocessable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("The team operation was not accepted")
    }
}
impl std::error::Error for Unprocessable {}

fn object<T: DeserializeOwned>(body: &[u8]) -> Result<T> {
    ensure!(
        body.iter().find(|b| !b.is_ascii_whitespace()) == Some(&b'{'),
        Unprocessable
    );
    serde_json::from_slice(body).map_err(|_| Unprocessable.into())
}

pub(super) fn json_body<T: DeserializeOwned>(head: &Head, body: &[u8]) -> Result<T> {
    ensure!(
        head.content_type
            .as_deref()
            .is_some_and(|mime| mime.eq_ignore_ascii_case("application/json")),
        Unprocessable
    );
    object(body)
}

pub(super) fn dispatch(
    web: Option<&Web>,
    journal: &mut Journal,
    head: &Head,
    rx: &mut impl Read,
) -> Result<Response> {
    let (channel, route) = Route::parse(&head.path)?;
    ensure!(head.method == Method::Post, "Expected a team POST");
    let limit = if route == Route::Request {
        MAX_REQUEST
    } else {
        MAX_CONTROL
    };
    ensure!(head.length <= limit, Unprocessable);
    // Drain only bounded bodies before rejecting an otherwise well-framed
    // request. This lets a client see a denial instead of a reset mid-upload.
    let mut body = Vec::new();
    rx.take(head.length).read_to_end(&mut body)?;
    ensure!(body.len() as u64 == head.length, Unprocessable);
    match channel {
        Channel::Browser => {
            ensure!(
                web.is_some_and(|web| web.permits_post(head)),
                "Web request denied"
            );
        }
        Channel::Device => {
            ensure!(
                head.cookie.is_none() && head.origin.is_none() && head.fetch_site.is_none(),
                "Browser identity does not authorize a device endpoint"
            );
        }
    }
    if matches!(route, Route::Preview | Route::Claim) {
        let code = head
            .authorization
            .as_deref()
            .and_then(|value| value.strip_prefix("Invite "))
            .context("Team invitation required")?;
        let offered = journal.team_offer(code, channel)?;
        if route == Route::Preview {
            let _: Empty = json_body(head, &body)?;
            return json(&offered);
        }
        return match channel {
            Channel::Device => {
                let DeviceClaim {
                    offer,
                    credential_hash,
                } = json_body(head, &body)?;
                ensure!(
                    offer == offered && valid_digest(&credential_hash),
                    Unprocessable
                );
                json(&journal.team_claim_device(code, &offer, &credential_hash)?)
            }
            Channel::Browser => {
                let reviewed: Offer = json_body(head, &body)?;
                ensure!(reviewed == offered, Unprocessable);
                let joined = journal.team_claim(code, channel, &reviewed)?;
                Ok(Response::BrowserJson(
                    serde_json::to_vec(&joined.grant)?,
                    SessionCookie::Set(joined.token),
                ))
            }
        };
    }

    let token = match channel {
        Channel::Browser => {
            ensure!(
                head.authorization.is_none(),
                "Browser credentials require a session cookie"
            );
            session_token(head)?
        }
        Channel::Device => Some(
            head.authorization
                .as_deref()
                .and_then(|value| value.strip_prefix("Team "))
                .context("Team device credential required")?,
        ),
    };
    if route == Route::Logout {
        let token = token.context("Team session required")?;
        let grant = journal.team_check(token, channel)?;
        if channel == Channel::Browser {
            // Different tabs share the cookie, even if they display different
            // grants. An old tab cannot sign out a newly joined project.
            let expected: crate::journal::team::Grant = json_body(head, &body)?;
            ensure!(grant == expected, "Team session changed");
        } else {
            let _: Empty = json_body(head, &body)?;
        }
        journal.team_logout(token, channel)?;
        let empty = Empty {};
        return match channel {
            Channel::Browser => Ok(Response::BrowserJson(
                serde_json::to_vec(&empty)?,
                SessionCookie::Clear,
            )),
            Channel::Device => json(&empty),
        };
    }
    let token = token.context("Team session required")?;
    let grant = journal.team_check(token, channel)?;
    match route {
        Route::Session => {
            let _: Empty = json_body(head, &body)?;
            json(&grant)
        }
        Route::Request => {
            let request: Request = json_body(head, &body)?;
            ensure!(
                request.grant == grant
                    && (!matches!(&request.action, Action::Write { .. })
                        || grant.role == Role::Editor),
                "Team access denied"
            );
            match journal.team_request(token, channel, request) {
                Ok(reply) => json(&reply),
                Err(e) if e.is::<crate::journal::team::RejectedAction>() => {
                    Err(Unprocessable.into())
                }
                Err(e) if e.is::<crate::journal::team::RevokedCredential>() => Err(e),
                Err(_) => Err(Uncertain.into()),
            }
        }
        _ => anyhow::bail!("Unknown team operation"),
    }
}

#[cfg(test)]
mod tests;
