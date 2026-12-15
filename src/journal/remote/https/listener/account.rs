//! Same-origin account API and the only cross-site route: a fixed OIDC code
//! callback. The single-use browser binding is not an account credential.
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use serde_json::json;
use std::{
    collections::{HashMap, VecDeque},
    io::Read,
    net::IpAddr,
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
    time::{Duration, Instant},
};

use super::{
    Head, Journal, Method, Response, json, oidc,
    team::{self, SessionCookie},
};
use crate::journal::{
    accounts::{AuditQuery, Change, Policy},
    digest,
    team::{Action, Grant, RejectedAction, Request, random_hex},
};

pub(super) const COOKIE: &str = "__Host-trusticanum-account";
pub(super) const FLOW_COOKIE: &str = "__Host-trusticanum-sign-in";
pub(super) const CALLBACK: &str = "/v3/oidc/callback?";
const DENIED: &str = "Account request denied";
const MAX_PENDING: usize = 256;
const LIFETIME: Duration = Duration::from_secs(600);

/// Only operator configuration. A browser cannot provide a URL to discover,
/// a client credential, a trust root, an administrator or a backup location.
pub struct AccountConfig {
    pub origin: String,
    pub issuer: String,
    pub client_id: String,
    pub secret_file: Option<PathBuf>,
    pub secret_post: bool,
    pub ca: Option<PathBuf>,
    pub label: String,
    pub scopes: Vec<String>,
    pub groups_claim: Option<String>,
    pub allowed_group: Option<String>,
    pub allow_signup: bool,
    pub bootstrap_subject: Option<String>,
    pub admin_api: bool,
    pub backup_to: Option<PathBuf>,
}

struct Login {
    source: IpAddr,
    started: Instant,
    browser_hash: String,
    pending: oidc::Pending,
    previous: Option<String>,
}

pub(super) struct Service {
    policy: Policy,
    origin: String,
    label: String,
    provider: OnceLock<oidc::Provider>,
    configuration: oidc::Config,
    last_discovery: Mutex<Option<Instant>>,
    exchanges: [Mutex<()>; 3],
    diagnostics: Mutex<HashMap<&'static str, Instant>>,
    starts: Mutex<Starts>,
    logins: Mutex<HashMap<String, Login>>,
}

#[derive(Default)]
struct Starts(VecDeque<(Instant, IpAddr)>);
impl Starts {
    fn admit(&mut self, source: IpAddr, now: Instant) -> bool {
        while self
            .0
            .front()
            .is_some_and(|(time, _)| now.duration_since(*time) >= Duration::from_secs(10))
        {
            self.0.pop_front();
        }
        if self.0.len() >= 96 || self.0.iter().filter(|(_, peer)| *peer == source).count() >= 24 {
            return false;
        }
        self.0.push_back((now, source));
        true
    }
}

fn secret(path: &Path) -> Result<String> {
    let file = crate::portable::open_regular(&std::path::absolute(path)?)
        .context("Open OIDC secret file")?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let meta = file.metadata()?;
        ensure!(
            meta.nlink() == 1 && meta.mode() & 0o077 == 0,
            "Keep the OIDC secret in a private, unlinked file (0600 or 0400)"
        );
    }
    let mut buffer = String::new();
    file.take(4097)
        .read_to_string(&mut buffer)
        .context("Read OIDC secret")?;
    ensure!(buffer.len() <= 4096, "OIDC secret is too long");
    let value = buffer.trim_end_matches(['\n', '\r']);
    ensure!(
        !value.is_empty() && !value.chars().any(char::is_control),
        "Invalid OIDC secret file"
    );
    Ok(value.to_owned())
}

fn callback(query: &str, issuer: &str) -> Result<(String, String)> {
    let mut state = None;
    let mut code = None;
    let mut iss = None;
    for (key, value) in url::form_urlencoded::parse(query.as_bytes()) {
        let slot = match key.as_ref() {
            "state" => &mut state,
            "code" => &mut code,
            "iss" => &mut iss,
            "error" | "access_token" | "id_token" => anyhow::bail!(DENIED),
            _ => continue,
        };
        ensure!(
            slot.is_none() && !value.is_empty() && !value.contains('\u{fffd}'),
            DENIED
        );
        *slot = Some(value.into_owned());
    }
    ensure!(iss.as_deref().is_none_or(|value| value == issuer), DENIED);
    Ok((state.context(DENIED)?, code.context(DENIED)?))
}

impl Service {
    pub(super) fn new(store: &mut Journal, config: AccountConfig) -> Result<Self> {
        let origin = super::super::canonical_origin(&config.origin)?;
        ensure!(
            config.label.trim() == config.label
                && (1..=64).contains(&config.label.len())
                && !config.label.chars().any(char::is_control),
            "Choose a short OIDC provider label"
        );
        ensure!(
            !config.allow_signup || config.allowed_group.is_none(),
            "Use explicit open registration or a required group, not both"
        );
        if let Some(group) = config.allowed_group.as_deref() {
            ensure!(
                config.groups_claim.is_some()
                    && group.trim() == group
                    && (1..=256).contains(&group.len())
                    && !group.chars().any(char::is_control),
                "A required group needs a mapped groups claim"
            );
        }
        if let Some(subject) = config.bootstrap_subject.as_deref() {
            ensure!(
                !subject.is_empty()
                    && subject.is_ascii()
                    && subject.len() <= 255
                    && !subject.chars().any(char::is_control),
                "Invalid bootstrap subject"
            );
        }
        // Bind the exact trust roots loaded at startup, not the filename or
        // a second read at first login. Never persist or hash the client secret.
        let ca = super::super::client::load_ca(config.ca.as_deref())?;
        if ca.is_some() {
            super::super::client::client(ca.as_deref())?;
        }
        let binding = digest(&serde_json::to_vec(&(
            "trusticanum-account-v1",
            &origin,
            &config.issuer,
            &config.client_id,
            &config.groups_claim,
            &config.allowed_group,
            &config.scopes,
            config.admin_api,
            config.allow_signup,
            ca.as_deref().map(digest),
            config.secret_file.is_some(),
            config.secret_post,
        ))?);
        let configuration = oidc::Config {
            issuer: config.issuer.clone(),
            client_id: config.client_id,
            secret: config.secret_file.as_deref().map(secret).transpose()?,
            secret_post: config.secret_post,
            ca,
            scopes: config.scopes,
            groups_claim: config.groups_claim.clone(),
            redirect_url: format!("{origin}/v3/oidc/callback"),
        };
        oidc::Provider::validate(&configuration)?;
        let policy = Policy {
            issuer: config.issuer,
            groups_claim: config.groups_claim,
            allowed_group: config.allowed_group,
            allow_signup: config.allow_signup,
            bootstrap_subject: config.bootstrap_subject,
            admin_api: config.admin_api,
            backup_to: config.backup_to,
            binding,
        };
        store.prepare_accounts(&policy)?;
        Ok(Self {
            policy,
            origin,
            provider: OnceLock::new(),
            configuration,
            last_discovery: Mutex::new(None),
            diagnostics: Mutex::new(HashMap::new()),
            exchanges: std::array::from_fn(|_| Mutex::new(())),
            starts: Mutex::new(Starts::default()),
            label: config.label,
            logins: Mutex::new(HashMap::new()),
        })
    }

    pub(super) fn api_landing(&self, head: &Head) -> Result<Response> {
        ensure!(
            self.origin.strip_prefix("https://") == Some(head.host.as_str()),
            DENIED
        );
        Ok(Response::Asset(std::sync::Arc::from(
            b"Trusticanum account API. Return to your client to check sign-in. This server is not hosting the optional web workspace.".as_slice()
        ),"text/plain; charset=utf-8"))
    }

    fn note(&self, category: &'static str) {
        if let Ok(mut times) = self.diagnostics.lock()
            && times
                .get(category)
                .is_none_or(|t| t.elapsed() >= Duration::from_secs(30))
        {
            times.insert(category, Instant::now());
            eprintln!("Trusticanum account sign-in: {category}");
        }
    }

    /// Avoid coupling availability of owner sync and credential revocation
    /// to the identity provider. Discovery is single-flight, with a cooldown.
    fn ready(&self) -> Result<&oidc::Provider> {
        if let Some(provider) = self.provider.get() {
            return Ok(provider);
        }
        let mut last = self
            .last_discovery
            .try_lock()
            .map_err(|_| team::Uncertain)?;
        if let Some(provider) = self.provider.get() {
            return Ok(provider);
        }
        ensure!(
            last.is_none_or(|when| when.elapsed() >= Duration::from_secs(15)),
            team::Uncertain
        );
        let result = oidc::Provider::discover(self.configuration.clone());
        *last = Some(Instant::now());
        let provider = result.map_err(|_| {
            self.note(
                "provider unavailable or incompatible; check issuer, CA and client configuration",
            );
            team::Uncertain
        })?;
        Ok(self.provider.get_or_init(|| provider))
    }

    fn start(&self, head: &Head, previous: Option<String>, source: IpAddr) -> Result<Response> {
        ensure!(
            self.starts
                .lock()
                .map_err(|_| team::Uncertain)?
                .admit(source, Instant::now()),
            team::Uncertain
        );
        let oidc::Start {
            url,
            state,
            pending,
        } = self.ready()?.begin()?;
        let browser = random_hex::<32>()?;
        let prior = team::cookie(head, FLOW_COOKIE)?.map(|s| digest(s.as_bytes()));
        let mut map = self.logins.lock().map_err(|_| team::Uncertain)?;
        map.retain(|_, login| {
            login.started.elapsed() < LIFETIME && Some(&login.browser_hash) != prior.as_ref()
        });
        // A single busy peer can replace only its own oldest pending flow.
        // Do not refuse every new login until a ten-minute timeout.
        let local = map.values().filter(|l| l.source == source).count() >= 48;
        if (local || map.len() >= MAX_PENDING)
            && let Some(oldest) = map
                .iter()
                .filter(|(_, l)| !local || l.source == source)
                .min_by_key(|(_, l)| l.started)
                .map(|(key, _)| key.clone())
        {
            map.remove(&oldest);
        }
        ensure!(!map.contains_key(&state), team::Uncertain);
        map.insert(
            state,
            Login {
                source,
                started: Instant::now(),
                browser_hash: digest(browser.as_bytes()),
                pending,
                previous,
            },
        );
        Ok(Response::BrowserJson(
            serde_json::to_vec(&json!({"url":url}))?,
            SessionCookie::Login(browser),
        ))
    }

    fn finish(&self, journal: &mut Journal, head: &Head, query: &str) -> Result<String> {
        let browser = team::cookie(head, FLOW_COOKIE)?.context(DENIED)?;
        let (state, code) = callback(query, &self.policy.issuer)?;
        let transaction = {
            let mut map = self.logins.lock().map_err(|_| team::Uncertain)?;
            let login = map.get(&state).context(DENIED)?;
            ensure!(
                login.started.elapsed() < LIFETIME
                    && login.browser_hash == digest(browser.as_bytes()),
                DENIED
            );
            map.remove(&state).context(DENIED)?
        };
        // Never hold the map or SQLite lock while talking to the provider.
        let _slot = self
            .exchanges
            .iter()
            .find_map(|m| m.try_lock().ok())
            .context(team::Uncertain)?;
        let identity = self
            .provider
            .get()
            .context(team::Uncertain)?
            .finish(code, transaction.pending)
            .map_err(|_| {
                self.note("provider exchange or signed identity validation failed");
                team::Uncertain
            })?;
        journal
            .account_login(
                &self.policy,
                &identity.issuer,
                &identity.subject,
                &identity.name,
                identity.groups,
                transaction.previous.as_deref(),
            )
            .inspect_err(|error| {
                if error.is::<rusqlite::Error>() || error.is::<std::io::Error>() {
                    self.note("account storage unavailable");
                } else {
                    self.note(
                        "account not admitted; review registration policy and account status",
                    );
                }
            })
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Empty {}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Overview {
    project: Option<String>,
}
#[derive(serde::Serialize)]
struct SignInStatus<'a> {
    enabled: bool,
    login_label: &'a str,
    session: Option<crate::journal::accounts::Dashboard>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Session {
    session_id: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Scoped {
    session_id: String,
    grant: Grant,
    action: Action,
}

pub(super) fn dispatch(
    service: Option<&Service>,
    web: Option<&team::Web>,
    journal: &mut Journal,
    head: &Head,
    source: IpAddr,
    rx: &mut impl Read,
) -> Result<Response> {
    ensure!(head.authorization.is_none(), DENIED);
    if head.method == Method::Get {
        let service = service.context(DENIED)?;
        ensure!(
            service.origin.strip_prefix("https://") == Some(head.host.as_str()),
            DENIED
        );
        let query = head.path.strip_prefix(CALLBACK).context(DENIED)?;
        // Never render an IdP error, include a secret in a response body or
        // redirect to any target controlled by a request.
        return Ok(Response::SignIn(service.finish(journal, head, query).ok()));
    }
    ensure!(head.method == Method::Post, DENIED);
    let limit = if head.path == "/v3/request" {
        384 * 1024
    } else {
        8192
    };
    ensure!(head.length <= limit, team::Unprocessable);
    let mut body = Vec::new();
    rx.take(head.length).read_to_end(&mut body)?;
    ensure!(body.len() as u64 == head.length, team::Unprocessable);
    let Some(service) = service else {
        ensure!(
            head.path == "/v3/session" && web.is_some_and(|w| w.permits_post(head)),
            DENIED
        );
        let _: Empty = team::json_body(head, &body)?;
        return json(&json!({"enabled":false,"login_label":"","session":null}));
    };
    ensure!(team::permits_post(&service.origin, head), DENIED);
    let policy = &service.policy;
    let token = team::cookie(head, COOKIE)?;
    match head.path.as_str() {
        "/v3/session" => {
            let overview: Overview = team::json_body(head, &body)?;
            let session = match token {
                None => None,
                Some(t) => {
                    journal.account_dashboard(policy, t, None, overview.project.as_deref())?
                }
            };
            json(&SignInStatus {
                enabled: true,
                login_label: &service.label,
                session,
            })
        }
        "/v3/oidc/start" => {
            let _: Empty = team::json_body(head, &body)?;
            let previous = token
                .map(|t| journal.prior_account_hash(policy, t))
                .transpose()?
                .flatten();
            service.start(head, previous, source)
        }
        "/v3/logout" => {
            let Session { session_id } = team::json_body(head, &body)?;
            journal.account_logout(policy, token.context(DENIED)?, &session_id)?;
            if let Some(browser) = team::cookie(head, FLOW_COOKIE)? {
                let hash = digest(browser.as_bytes());
                service
                    .logins
                    .lock()
                    .map_err(|_| team::Uncertain)?
                    .retain(|_, l| l.browser_hash != hash);
            }
            Ok(Response::BrowserJson(
                br#"{"ok":true}"#.to_vec(),
                SessionCookie::ClearAccount,
            ))
        }
        "/v3/request" => {
            let Scoped {
                session_id,
                grant,
                action,
            } = team::json_body(head, &body)?;
            match journal.account_request(
                policy,
                token.context(DENIED)?,
                &session_id,
                Request { grant, action },
            ) {
                Ok(reply) => json(&reply),
                Err(error) if error.is::<RejectedAction>() => Err(team::Unprocessable.into()),
                Err(error) => Err(error),
            }
        }
        "/v3/audit" => {
            let query: AuditQuery = team::json_body(head, &body)?;
            json(&journal.account_audit(policy, token.context(DENIED)?, query)?)
        }
        "/v3/account" => {
            let change: Change = team::json_body(head, &body)?;
            json(&journal.account_change(policy, token.context(DENIED)?, change)?)
        }
        _ => anyhow::bail!(DENIED),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn start_budget_recovers_without_waiting_for_an_entire_sign_in_expiry() {
        let mut starts = super::Starts::default();
        let now = std::time::Instant::now();
        let a = "127.0.0.1".parse().unwrap();
        let b = "127.0.0.2".parse().unwrap();
        for _ in 0..24 {
            assert!(starts.admit(a, now));
        }
        assert!(!starts.admit(a, now));
        assert!(starts.admit(b, now));
        assert!(starts.admit(a, now + std::time::Duration::from_secs(10)));
    }

    #[test]
    fn only_a_single_bound_code_response() {
        let parse = |q| super::callback(q, "https://issuer");
        assert_eq!(
            parse("state=a&code=b&iss=https%3A%2F%2Fissuer&session_state=x").unwrap(),
            ("a".into(), "b".into())
        );
        for invalid in [
            "code=a",
            "state=a",
            "state=&code=a",
            "state=a&code=b&iss=https://other",
            "state=a&code=b&state=a",
            "state=a&code=b&%63ode=a",
            "state=a&code=b&error=oops",
            "state=a&code=b&id_token=abc",
        ] {
            assert!(parse(invalid).is_err());
        }
    }
}
