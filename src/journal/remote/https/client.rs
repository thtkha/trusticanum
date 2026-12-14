use std::{
    io::Read,
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Serialize, de::DeserializeOwned};
use ureq::{
    Agent,
    tls::{PemItem, RootCerts, TlsConfig},
};

use super::super::{
    ConnectMode,
    protocol::{Reply, Request, Transport},
};
use super::{
    Journal, Pairing,
    pairing::{Claim, Grant, Review, clean_code},
    random_hex, valid_digest,
};
use crate::journal::{archive::MAX_LINE, digest, has_table};

const MAX_ROOT_BYTES: u64 = 512 * 1024;
const CLIENT_SCHEMA:&str="CREATE TABLE IF NOT EXISTS https_client (
    singleton INTEGER PRIMARY KEY CHECK(singleton=1), origin TEXT NOT NULL, token TEXT NOT NULL, ca BLOB
);";

// Pending credentials have no delivery authority. Persist them before the
// one-use claim so a lost response doesn't strand an approved device.
const PENDING_SCHEMA: &str = "CREATE TABLE IF NOT EXISTS https_pending (
    singleton INTEGER PRIMARY KEY CHECK(singleton=1), code_hash TEXT NOT NULL,
    token TEXT NOT NULL, review TEXT NOT NULL
);";

const BROWSE_SCHEMA: &str = "CREATE TABLE IF NOT EXISTS https_browse(
    singleton INTEGER PRIMARY KEY CHECK(singleton=1)
);";

/// Only an HTTPS origin. Userinfo, path rewriting and URL-borne credentials
/// are never part of a stored or displayed workspace address.
pub fn canonical_origin(input: &str) -> Result<String> {
    let input = input.trim();
    let help = "Use an HTTPS workspace URL, e.g. https://knowledge.example.org:8443 (no password, path or query)";
    ensure!(
        input.len() <= 1024
            && input.starts_with("https://")
            && !input
                .bytes()
                .any(|b| b.is_ascii_whitespace() || b.is_ascii_control() || b"@?#\\%".contains(&b))
            && !input[8..].trim_end_matches('/').contains('/')
            && !input[8..].starts_with('/'),
        help
    );
    let parsed = url::Url::parse(input).ok().context(help)?;
    ensure!(
        parsed.has_host() && parsed.path() == "/" && parsed.port() != Some(0),
        help
    );
    Ok(parsed.origin().ascii_serialization())
}

pub fn configured_ca() -> Option<PathBuf> {
    std::env::var_os("TRUSTICANUM_CA_FILE")
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
}

pub(super) fn load_ca(path: Option<&Path>) -> Result<Option<Vec<u8>>> {
    let Some(path) = path else {
        return Ok(None);
    };
    let f = std::fs::File::open(path).context("Open the workspace CA certificate")?;
    ensure!(f.metadata()?.is_file(), "Expected a CA certificate file");
    let mut bytes = Vec::new();
    f.take(MAX_ROOT_BYTES + 1).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 <= MAX_ROOT_BYTES,
        "CA bundle is larger than 512 KiB"
    );
    Ok(Some(bytes))
}

pub(super) fn client(ca: Option<&[u8]>) -> Result<Agent> {
    let mut config = Agent::config_builder()
        .https_only(true)
        .max_redirects(0)
        .proxy(None)
        .http_status_as_error(false)
        .max_response_header_size(16 * 1024)
        .timeout_connect(Some(Duration::from_secs(8)))
        .timeout_global(Some(Duration::from_secs(60)));
    if let Some(bytes) = ca {
        let mut roots = Vec::new();
        let mut check = rustls::RootCertStore::empty();
        for entry in ureq::tls::parse_pem(bytes) {
            let PemItem::Certificate(cert) = entry.context("Read the CA bundle")? else {
                anyhow::bail!("Supply public CA certificates only, never private keys")
            };
            check
                .add(cert.der().to_owned().into())
                .context("Invalid root certificate")?;
            roots.push(cert);
        }
        ensure!(
            !roots.is_empty(),
            "No trusted root certificates in the CA file"
        );
        let tls = TlsConfig::builder()
            .root_certs(RootCerts::new_with_certs(&roots))
            .build();
        config = config.tls_config(tls);
    }
    Ok(config.build().into())
}

pub(in crate::journal::remote) struct Https {
    pub(super) agent: Agent,
    pub(super) origin: String,
    pub(super) token: String,
    ca: Option<Vec<u8>>,
    expected: Option<Grant>,
    browse_only: bool,
}

impl Https {
    pub(in crate::journal::remote) fn open(journal: &Journal, host: &str) -> Result<Self> {
        let origin = canonical_origin(host)?;
        let unpaired = "No device credentials for this URL. Pair it using a new code.";
        ensure!(has_table(&journal.db, "https_client")?, unpaired);
        let (token, ca): (String, Option<Vec<u8>>) = journal
            .db
            .query_row(
                "SELECT token,ca FROM https_client WHERE origin=?1",
                [&origin],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?
            .context(unpaired)?;
        ensure!(valid_digest(&token), "Invalid device credentials");
        Ok(Self {
            agent: client(ca.as_deref())?,
            origin,
            token,
            ca,
            expected: None,
            browse_only: false,
        })
    }

    fn browsing(mut self) -> Self {
        self.browse_only = true;
        self
    }

    pub(super) fn call<T: DeserializeOwned>(
        &self,
        path: &str,
        payload: &impl Serialize,
    ) -> Result<T> {
        self.call_limited(path, payload, MAX_LINE)
    }

    pub(super) fn call_limited<T: DeserializeOwned>(
        &self,
        path: &str,
        payload: &impl Serialize,
        response_limit: u64,
    ) -> Result<T> {
        post(
            &self.agent,
            &self.origin,
            path,
            &format!("Bearer {}", self.token),
            payload,
            response_limit,
        )
    }
}

pub(super) fn post<T: DeserializeOwned>(
    agent: &Agent,
    origin: &str,
    path: &str,
    auth: &str,
    payload: &impl Serialize,
    limit: u64,
) -> Result<T> {
    let body = serde_json::to_vec(payload)?;
    ensure!(body.len() as u64 <= MAX_LINE, "Workspace request too large");
    let mut response = agent
        .post(format!("{origin}{path}"))
        .header("Content-Type", "application/json")
        .header("Accept-Encoding", "identity")
        .header("Authorization", auth)
        .send(body.as_slice())
        .ok()
        .context("HTTPS request failed. Check the URL, certificate, network and server.")?;
    let status = response.status().as_u16();
    if path.starts_with("/v2/team/") {
        if status == 403 {
            let retired = response
                .headers()
                .get("X-Trusticanum-Session")
                .is_some_and(|value| value == "revoked");
            if retired || path == "/v2/team/preview" {
                return Err(super::TeamDenied.into());
            }
            anyhow::bail!(
                "Cannot verify team access. Check the server and grant; the device credential was retained."
            );
        }
        if status == 422 {
            return Err(super::TeamRejected.into());
        }
    }
    if path == super::browse::PATH && status != 200 {
        if let Some(issue) = super::browse::BrowseIssue::from_status(status) {
            return Err(issue.into());
        }
        anyhow::bail!(
            "The workspace denied browsing. Check device access, workspace identity and server version."
        );
    }
    ensure!(
        status == 200,
        "Workspace refused the request. Check the pairing code, expiry and device access."
    );
    let output = response
        .body_mut()
        .with_config()
        .limit(limit)
        .read_to_vec()
        .context("Incomplete or oversized HTTPS reply")?;
    serde_json::from_slice(&output)
        .ok()
        .context("Invalid workspace reply")
}

impl Transport for Https {
    fn exchange(&mut self, request: Request) -> Result<Reply> {
        let reply = self.call("/v1/journal", &request)?;
        ensure!(!matches!(reply, Reply::Refused), "Workspace refused access");
        if let Some(expected) = &self.expected {
            check_ready(expected, &reply)?;
        }
        Ok(reply)
    }

    fn persist(&self, db: &Connection) -> Result<()> {
        if self.expected.is_some() {
            ensure!(
                db.execute("DELETE FROM https_pending WHERE token=?1", [&self.token])? == 1,
                "Another pairing replaced this request. Check server devices."
            );
        }
        db.execute_batch(CLIENT_SCHEMA)?;
        db.execute(
            "INSERT OR REPLACE INTO https_client(singleton,origin,token,ca) VALUES(1,?1,?2,?3)",
            params![self.origin, self.token, self.ca],
        )?;
        if self.browse_only {
            db.execute_batch(BROWSE_SCHEMA)?;
            db.execute(
                "INSERT OR IGNORE INTO https_browse(singleton) VALUES(1)",
                [],
            )?;
        } else if has_table(db, "https_browse")? {
            db.execute("DELETE FROM https_browse", [])?;
        }
        Ok(())
    }
}

fn check_ready(expected: &Grant, reply: &Reply) -> Result<()> {
    if let Reply::Ready {
        workspace_id,
        server_id,
        device_id,
        read_only,
        ..
    } = reply
    {
        ensure!(
            workspace_id == &expected.workspace_id
                && server_id == &expected.server_id
                && device_id == &expected.device_id
                && read_only == &expected.read_only,
            "Authenticated workspace or access differs from the reviewed offer"
        );
    }
    Ok(())
}

impl Journal {
    pub fn browse_only(&self) -> Result<bool> {
        Ok(!self.legacy
            && has_table(&self.db, "https_browse")?
            && self.db.query_row(
                "SELECT EXISTS(SELECT 1 FROM https_browse,remote WHERE host LIKE 'https://%')",
                [],
                |row| row.get::<_, bool>(0),
            )?)
    }

    /// Reopen an already paired HTTPS origin without fetching its history.
    pub fn connect_browse(&mut self, url: &str) -> Result<()> {
        let origin = canonical_origin(url)?;
        let mut peer = Https::open(self, &origin)?.browsing();
        self.pair(
            &mut peer,
            &origin,
            false,
            ConnectMode::ReceiveOnly,
            Some(false),
        )
    }

    fn pending_pair(&self, code_hash: &str) -> Result<Option<(String, Pairing)>> {
        if !has_table(&self.db, "https_pending")? {
            return Ok(None);
        }
        let row: Option<(String, String)> = self
            .db
            .query_row(
                "SELECT token,review FROM https_pending WHERE code_hash=?1",
                [code_hash],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        row.map(|(token, json)| Ok((token, serde_json::from_str(&json)?)))
            .transpose()
    }

    pub fn preview_https(
        &self,
        url: &str,
        code: &str,
        receive_only: bool,
        ca: Option<&Path>,
    ) -> Result<Pairing> {
        let origin = canonical_origin(url)?;
        let ca = load_ca(ca)?;
        let code = clean_code(code)?;
        if let Some((_, review)) = self.pending_pair(&digest(code.as_bytes()))?
            && review.origin == origin
            && review.ca_sha256 == ca.as_deref().map(digest)
            && (!receive_only || review.grant.read_only)
            && review.grant.expires_at_ms > crate::journal::capture::now_ms()?
        {
            self.check_offer(&review.grant)?;
            return Ok(review);
        }
        let auth = format!("Pair {code}");
        let grant: Grant = post(
            &client(ca.as_deref())?,
            &origin,
            "/v1/pair/preview",
            &auth,
            &Review {
                device_id: self.device_id.clone(),
                receive_only,
            },
            4096,
        )?;
        self.check_offer(&grant)?;
        ensure!(
            !receive_only || grant.read_only,
            "Workspace did not honor receive-only access"
        );
        Ok(Pairing {
            origin,
            grant,
            ca_sha256: ca.as_deref().map(digest),
        })
    }

    /// Enroll only the offer reviewed by this user on this particular device.
    /// The secret is generated here and never sent during the grant exchange.
    pub fn pair_https(
        &mut self,
        review: &Pairing,
        code: &str,
        ca: Option<&Path>,
        worker: Option<&Path>,
    ) -> Result<()> {
        self.enroll_https(review, code, ca, worker, false)
    }

    /// Pair a read-only device and pin its credentials without starting a
    /// background worker or automatically downloading the journal.
    pub fn pair_https_browse(
        &mut self,
        review: &Pairing,
        code: &str,
        ca: Option<&Path>,
    ) -> Result<()> {
        ensure!(
            review.grant.read_only,
            "Review receive-only access for browsing"
        );
        self.enroll_https(review, code, ca, None, true)
    }

    fn enroll_https(
        &mut self,
        review: &Pairing,
        code: &str,
        ca: Option<&Path>,
        worker: Option<&Path>,
        browse_only: bool,
    ) -> Result<()> {
        self.check_offer(&review.grant)?;
        let origin = canonical_origin(&review.origin)?;
        let ca = load_ca(ca)?;
        ensure!(
            review.ca_sha256 == ca.as_deref().map(digest) && origin == review.origin,
            "The workspace URL or CA changed. Review pairing again."
        );
        let code = clean_code(code)?;
        let code_hash = digest(code.as_bytes());
        let pending = self.pending_pair(&code_hash)?;
        let token = if let Some((key, prior)) = &pending {
            ensure!(
                review == prior,
                "The previous attempt had a different workspace or permission."
            );
            key.clone()
        } else {
            let key = random_hex::<32>()?;
            self.db.execute_batch(PENDING_SCHEMA)?;
            self.db.execute("INSERT OR REPLACE INTO https_pending(singleton,code_hash,token,review) VALUES(1,?1,?2,?3)",
                params![code_hash,key,serde_json::to_string(review)?])?;
            key
        };
        let mut peer = Https {
            agent: client(ca.as_deref())?,
            origin: origin.clone(),
            token,
            ca,
            expected: Some(review.grant.clone()),
            browse_only,
        };
        let mode = if review.grant.read_only {
            ConnectMode::ReceiveOnly
        } else {
            ConnectMode::Default
        };
        // A previous response may have been lost after the server committed.
        // Resume with the approved private credential, not a second grant.
        if pending.is_some()
            && self
                .pair(&mut peer, &origin, false, mode, Some(worker.is_some()))
                .is_ok()
        {
            return if browse_only {
                Ok(())
            } else {
                self.initial_sync(worker)
            };
        }
        let claim = Claim {
            grant: review.grant.clone(),
            token_hash: digest(peer.token.as_bytes()),
        };
        let result: Grant = post(
            &peer.agent,
            &origin,
            "/v1/pair/claim",
            &format!("Pair {code}"),
            &claim,
            4096,
        ).context("Pairing incomplete. Retry the same code here before expiry, or check server devices and revoke the unfinished grant before issuing a new code.")?;
        ensure!(result == review.grant, "Workspace offer changed");
        self.pair(&mut peer,&origin,false,mode,Some(worker.is_some()))
            .context("Enrollment issued but connection failed. Check server device grants before pairing again.")?;
        if browse_only {
            Ok(())
        } else {
            self.initial_sync(worker)
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn ready_must_match_the_reviewed_authority() {
        let grant = super::Grant {
            workspace_id: "one".into(),
            server_id: "a".repeat(32),
            device_id: "b".repeat(32),
            read_only: true,
            expires_at_ms: 30,
        };
        let response = |id: &str, access| super::Reply::Ready {
            version: 1,
            workspace_id: id.into(),
            server_id: grant.server_id.clone(),
            device_id: grant.device_id.clone(),
            read_only: access,
            high_water: 0,
        };
        assert!(super::check_ready(&grant, &response("one", true)).is_ok());
        assert!(super::check_ready(&grant, &response("two", true)).is_err());
        assert!(super::check_ready(&grant, &response("one", false)).is_err());
    }
    #[test]
    fn only_origin_urls_can_hold_credentials() {
        for value in [
            "http://archive",
            "https://user:pw@archive",
            "https://archive/secret",
            "https://archive?invite=x",
            "https://archive#ref",
            "https://archive:0",
            "https:///x",
            "https://host\\bad",
            "https://archive/\nother",
        ] {
            assert!(super::canonical_origin(value).is_err(), "{value}");
        }
        assert_eq!(
            super::canonical_origin("https://Example.org:443/").unwrap(),
            "https://example.org"
        );
        assert_eq!(
            super::canonical_origin("https://[::1]:9443").unwrap(),
            "https://[::1]:9443"
        );
        assert!(super::client(Some(b"no roots")).is_err());
    }
}
