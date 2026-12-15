//! Deliberately narrow HTTP/1.1 endpoint: one fixed-length RPC per TLS
//! connection. No user-supplied redirects, pipelining, open-ended filesystem routes
//! or logs of header or payload contents. Legacy grants also work over SSH.
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use super::super::protocol::Request;
use super::{Journal, authorize, valid_digest};
use crate::journal::{archive::MAX_LINE, digest};
use anyhow::{Context, Result, ensure};
use rustls::{
    ServerConfig, ServerConnection, StreamOwned,
    pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject},
};
use serde::{Serialize, de::DeserializeOwned};

mod account;
mod oidc;
pub use account::AccountConfig;
mod team;

const MAX_HEADER: usize = 8192;
const CONNECTIONS: usize = 12;
const DEADLINE: Duration = Duration::from_secs(60);
// The three-file site embeds the licensed interface font in its stylesheet.
// Allow data fonts only; no external font URLs, styles or inline scripts.
const SECURITY_HEADERS: &str = "Cache-Control: no-store\r\n\
    Cross-Origin-Resource-Policy: same-origin\r\n\
    X-Content-Type-Options: nosniff\r\n\
    X-Frame-Options: DENY\r\n\
    Referrer-Policy: same-origin\r\n\
    Content-Security-Policy: default-src 'none'; script-src 'self'; style-src 'self'; font-src data:; connect-src 'self'; base-uri 'none'; frame-ancestors 'none'; form-action 'none'\r\n";

enum Response {
    Json(Vec<u8>),
    BrowserJson(Vec<u8>, team::SessionCookie),
    SignIn(Option<String>),
    Asset(Arc<[u8]>, &'static str),
    Library(std::fs::File, u64),
}

fn json(value: &impl Serialize) -> Result<Response> {
    Ok(Response::Json(serde_json::to_vec(value)?))
}

struct Server {
    tls: Arc<ServerConfig>,
    root: PathBuf,
    id: String,
    browse: super::browse::BrowseCache,
    web: Option<team::Web>,
    accounts: Option<account::Service>,
}

pub fn serve(root: &Path, address: SocketAddr, certificate: &Path, key: &Path) -> Result<()> {
    serve_with(root, address, certificate, key, |_| Ok(()))
}

/// Run an operator-owned helper only after the listener and credentials are
/// valid, and keep its stop guard scoped to the foreground listener.
pub fn serve_with<T>(
    root: &Path,
    address: SocketAddr,
    certificate: &Path,
    key: &Path,
    on_ready: impl FnOnce(&Journal) -> Result<T>,
) -> Result<()> {
    serve_configured(root, address, certificate, key, None, on_ready)
}

/// Optionally serve only the bundled team UI from one configured HTTPS
/// origin. Validate and preload its three assets before accepting traffic.
pub fn serve_configured<T>(
    root: &Path,
    address: SocketAddr,
    certificate: &Path,
    key: &Path,
    web: Option<(&Path, &str)>,
    on_ready: impl FnOnce(&Journal) -> Result<T>,
) -> Result<()> {
    serve_with_accounts(root, address, certificate, key, web, None, on_ready)
}

/// An account API may be deployed without static web assets. If both are
/// present they must use the exact same configured HTTPS origin.
pub fn serve_with_accounts<T>(
    root: &Path,
    address: SocketAddr,
    certificate: &Path,
    key: &Path,
    web: Option<(&Path, &str)>,
    accounts: Option<AccountConfig>,
    on_ready: impl FnOnce(&Journal) -> Result<T>,
) -> Result<()> {
    let mut store = Journal::open(root)?;
    store.require_https_server()?;
    // Account-enabled state must have a single admission policy and replay
    // cache. Preserve legacy owner-only multi-address listeners, but require
    // them all to stop before the first account-enabled start.
    let lease = std::fs::File::open(store.directory())?;
    if accounts.is_some() {
        lease.try_lock()
    } else {
        lease.try_lock_shared()
    }
    .context("Another HTTPS listener is using this server directory")?;
    ensure!(
        accounts.is_some() || !crate::journal::has_table(&store.db, "account_policy")?,
        "This server has accounts. Restore the OIDC configuration before serving it."
    );
    if let (Some((_, origin)), Some(config)) = (web, accounts.as_ref()) {
        ensure!(
            super::canonical_origin(origin)? == super::canonical_origin(&config.origin)?,
            "Account and web origins must match"
        );
    }
    let web = web
        .map(|(path, origin)| team::Web::load(path, origin))
        .transpose()?;
    let chain = CertificateDer::pem_file_iter(certificate)?.collect::<Result<Vec<_>, _>>()?;
    let key = PrivateKeyDer::from_pem_file(key)?;
    let mut config = ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::aws_lc_rs::default_provider(),
    ))
    .with_safe_default_protocol_versions()?
    .with_no_client_auth()
    .with_single_cert(chain, key)
    .context("Load server certificate and key")?;
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    let listener = TcpListener::bind(address).context("Bind the workspace HTTPS endpoint")?;
    let accounts = accounts
        .map(|config| account::Service::new(&mut store, config))
        .transpose()?;
    let _ready_guard = on_ready(&store)?;
    let server = Arc::new(Server {
        tls: Arc::new(config),
        root: store.directory().to_owned(),
        id: store.device_id().to_owned(),
        browse: Default::default(),
        web,
        accounts,
    });
    eprintln!(
        "Trusticanum HTTPS ready on {} (workspace {})",
        listener.local_addr()?,
        store.workspace_id()
    );
    drop(store);
    for stream in listener.incoming() {
        let Ok(socket) = stream else {
            std::thread::sleep(Duration::from_millis(100));
            continue;
        };
        // One strong reference per worker; no unbounded queue of handshakes.
        if Arc::strong_count(&server) > CONNECTIONS {
            continue;
        }
        let worker = server.clone();
        let _ = std::thread::Builder::new()
            .name("workspace-https".to_owned())
            .spawn(move || {
                let _ = worker.connection(socket);
            });
    }
    Ok(())
}

struct Deadline {
    socket: TcpStream,
    end: Instant,
}
impl Deadline {
    fn remaining(&self) -> io::Result<Duration> {
        self.end
            .checked_duration_since(Instant::now())
            .filter(|t| !t.is_zero())
            .ok_or_else(|| io::ErrorKind::TimedOut.into())
    }
}
impl Read for Deadline {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.socket.set_read_timeout(Some(self.remaining()?))?;
        self.socket.read(buf)
    }
}
impl Write for Deadline {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.socket.set_write_timeout(Some(self.remaining()?))?;
        self.socket.write(buf)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.socket.flush()
    }
}

fn write_reply(
    out: &mut impl Write,
    content_type: &str,
    body: &[u8],
    cookie: Option<team::SessionCookie>,
) -> Result<()> {
    write!(
        out,
        "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\n{SECURITY_HEADERS}Connection: close\r\n",
        body.len()
    )?;
    if let Some(cookie) = cookie {
        cookie.write(out)?;
    }
    out.write_all(b"\r\n")?;
    out.write_all(body)?;
    Ok(())
}

impl Server {
    fn connection(&self, socket: TcpStream) -> Result<()> {
        let io = Deadline {
            socket,
            end: Instant::now() + DEADLINE,
        };
        let mut tls = StreamOwned::new(ServerConnection::new(self.tls.clone())?, io);
        match self.handle(&mut BufReader::new(&mut tls)) {
            Ok(Response::Json(reply)) => {
                write_reply(&mut tls, "application/json", &reply, None)?;
            }
            Ok(Response::BrowserJson(reply, cookie)) => {
                write_reply(&mut tls, "application/json", &reply, Some(cookie))?;
            }
            Ok(Response::SignIn(session)) => {
                let target = if session.is_some() {
                    "/"
                } else {
                    "/#sign-in-failed"
                };
                let headers = SECURITY_HEADERS.replace(
                    "Referrer-Policy: same-origin",
                    "Referrer-Policy: no-referrer",
                );
                write!(
                    tls,
                    "HTTP/1.1 303 See Other\r\nLocation: {target}\r\nContent-Length: 0\r\n{headers}Connection: close\r\n"
                )?;
                if let Some(token) = session {
                    team::SessionCookie::Account(token).write(&mut tls)?;
                }
                tls.write_all(b"\r\n")?;
            }
            Ok(Response::Asset(bytes, mime)) => {
                write_reply(&mut tls, mime, &bytes, None)?;
            }
            Ok(Response::Library(file, length)) => {
                write!(
                    tls,
                    "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {length}\r\n{SECURITY_HEADERS}Connection: close\r\n\r\n"
                )?;
                io::copy(&mut file.take(length), &mut tls)?;
            }
            Err(error) if error.is::<crate::journal::accounts::Problem>() => {
                let code = error
                    .downcast_ref::<crate::journal::accounts::Problem>()
                    .unwrap()
                    .0;
                let status = if code == "stale" {
                    "409 Conflict"
                } else {
                    "422 Unprocessable Content"
                };
                let data = serde_json::to_vec(&serde_json::json!({"error":code}))?;
                write!(
                    tls,
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n{SECURITY_HEADERS}Connection: close\r\n\r\n",
                    data.len()
                )?;
                tls.write_all(&data)?;
            }
            Err(error) => {
                let revoked = error.is::<crate::journal::team::RevokedCredential>();
                let notice = if revoked {
                    "X-Trusticanum-Session: revoked\r\n"
                } else {
                    ""
                };
                let status = if error.is::<team::Unprocessable>() {
                    "422 Unprocessable Content"
                } else if error.is::<rusqlite::Error>()
                    || error.is::<std::io::Error>()
                    || error.is::<serde_json::Error>()
                    || error.is::<team::Uncertain>()
                {
                    "503 Service Unavailable"
                } else {
                    error
                        .downcast_ref::<super::browse::BrowseIssue>()
                        .map_or("403 Forbidden", |issue| issue.status())
                };
                write!(
                    tls,
                    "HTTP/1.1 {status}\r\nContent-Length: 0\r\n{notice}{SECURITY_HEADERS}Connection: close\r\n\r\n"
                )?;
            }
        }
        tls.conn.send_close_notify();
        tls.flush()?;
        Ok(())
    }

    fn handle(
        &self,
        rx: &mut BufReader<&mut StreamOwned<ServerConnection, Deadline>>,
    ) -> Result<Response> {
        let head = read_head(rx)?;
        if head.method == Method::Get && !head.path.starts_with(account::CALLBACK) {
            if self.web.is_none()
                && head.path == "/"
                && let Some(service) = &self.accounts
            {
                return service.api_landing(&head);
            }
            return self
                .web
                .as_ref()
                .context("Web interface is disabled")?
                .asset(&head);
        }
        let mut store = Journal::open(&self.root)?;
        ensure!(store.device_id() == self.id, "Workspace directory changed");
        store.require_https_server()?;
        if head.path.starts_with("/v3/") {
            return account::dispatch(
                self.accounts.as_ref(),
                self.web.as_ref(),
                &mut store,
                &head,
                rx.get_ref().sock.socket.peer_addr()?.ip(),
                rx,
            );
        }
        if head.path.starts_with("/v2/") {
            return team::dispatch(self.web.as_ref(), &mut store, &head, rx);
        }
        let authorization = head
            .authorization
            .as_deref()
            .context("Missing device credential")?;
        if let Some(code) = authorization.strip_prefix("Pair ") {
            ensure!(
                code.len() == 24 && code.bytes().all(|b| b.is_ascii_hexdigit()),
                "Invalid pairing"
            );
            let hash = digest(code.as_bytes());
            let offer = match head.path.as_str() {
                "/v1/pair/preview" => {
                    store.review_code(&hash, read_json(rx, head.length, 4096)?)?
                }
                "/v1/pair/claim" => store.claim_code(&hash, read_json(rx, head.length, 4096)?)?,
                _ => anyhow::bail!("Unknown endpoint"),
            };
            return json(&offer);
        }
        let token = authorization
            .strip_prefix("Bearer ")
            .context("Expected device credential")?;
        ensure!(valid_digest(token), "Invalid credential");
        let hash = digest(token.as_bytes());
        if head.path == super::browse::PATH {
            // The body is small and strictly bounded. Drain it before a
            // possible denial, so closing the TLS socket doesn't reset the
            // client mid-upload and turn a real 403 into a transport error.
            // server_recall checks authorization before exposing any data.
            let request = read_json(rx, head.length, super::browse::MAX_REQUEST)?;
            return Ok(Response::Json(store.server_recall(
                &hash,
                &self.browse,
                request,
            )?));
        }
        let (device, read_only) = authorize(&store.db, &hash)?;
        if head.path == "/v1/browse/cache" {
            let request = read_json(rx, head.length, super::browse::MAX_REQUEST)?;
            return json(&store.server_cache(&hash, request)?);
        }
        if head.path == "/v1/protection" || head.path == "/v1/recovery" {
            let server: String = read_json(rx, head.length, 256)?;
            let list = head.path == "/v1/recovery";
            let overview = store.server_overview(&hash, &server, list)?;
            return if list {
                json(&overview)
            } else {
                json(&overview.protection)
            };
        }
        if head.path == "/v1/library/read" {
            let (server, sha): (String, String) = read_json(rx, head.length, 256)?;
            let (file, bytes) = store.serve_object(&hash, &server, &sha)?;
            rx.get_mut().sock.end = Instant::now() + super::recovery::TRANSFER_TIMEOUT;
            return Ok(Response::Library(file, bytes));
        }
        if let Some(path) = head.path.strip_prefix("/v1/library/publish/") {
            ensure!(!read_only, "Read-only device");
            static UPLOAD: std::sync::Mutex<()> = std::sync::Mutex::new(());
            let _slot = UPLOAD
                .try_lock()
                .map_err(|_| anyhow::anyhow!("Retry library upload"))?;
            rx.get_mut().sock.end = Instant::now() + super::recovery::TRANSFER_TIMEOUT;
            return json(&store.receive_object(&hash, path, head.length, rx)?);
        }
        ensure!(head.path == "/v1/journal", "Unknown endpoint");
        // All control/read operations are tiny. Never admit a large body
        // before checking write access, or buffer many maximum frames at once.
        static LARGE_FRAME: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _budget = if head.length > 16 * 1024 {
            ensure!(!read_only, "Read-only device");
            Some(
                LARGE_FRAME
                    .try_lock()
                    .map_err(|_| anyhow::anyhow!("Retry large upload"))?,
            )
        } else {
            None
        };
        let request: Request = read_json(rx, head.length, MAX_LINE)?;
        // Each HTTPS operation identifies the device independently, not via
        // user-supplied request fields or a connection-scoped session cookie.
        let greeted = !matches!(request, Request::Hello { .. } | Request::Discover { .. });
        let reply = store.respond_authenticated(&device, Some(&hash), greeted, request)?;
        json(&reply)
    }
}

fn read_json<T: DeserializeOwned>(rx: &mut impl Read, length: u64, limit: u64) -> Result<T> {
    ensure!(length <= limit, "Oversized request");
    let mut bytes = Vec::new();
    rx.take(length).read_to_end(&mut bytes)?;
    ensure!(bytes.len() as u64 == length, "Truncated body");
    serde_json::from_slice(&bytes)
        .ok()
        .context("Invalid request")
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Method {
    Post,
    Get,
}

struct Head {
    method: Method,
    path: String,
    host: String,
    authorization: Option<String>,
    content_type: Option<String>,
    origin: Option<String>,
    fetch_site: Option<String>,
    cookie: Option<String>,
    length: u64,
}

fn read_head(rx: &mut impl BufRead) -> Result<Head> {
    let mut bytes = Vec::new();
    let mut bounded = rx.take(MAX_HEADER as u64);
    loop {
        let count = bounded.read_until(b'\n', &mut bytes)?;
        ensure!(
            count >= 2 && bytes.ends_with(b"\r\n"),
            "Incomplete HTTP header"
        );
        if count == 2 {
            break;
        }
    }
    let mut headers = [httparse::EMPTY_HEADER; 32];
    let mut req = httparse::Request::new(&mut headers);
    ensure!(
        req.parse(&bytes)?.is_complete() && req.version == Some(1),
        "Expected HTTP/1.1"
    );
    let method = match req.method {
        Some("POST") => Method::Post,
        Some("GET") => Method::Get,
        _ => anyhow::bail!("Unsupported HTTP method"),
    };
    let mut host = None;
    let mut authorization = None;
    let mut content_type = None;
    let mut origin = None;
    let mut fetch_site = None;
    let mut cookie = None;
    let mut length = None;
    for header in req.headers.iter() {
        match header.name.to_ascii_lowercase().as_str() {
            "host" => single_header(&mut host, header.value)?,
            "authorization" => single_header(&mut authorization, header.value)?,
            "content-type" => single_header(&mut content_type, header.value)?,
            "origin" => single_header(&mut origin, header.value)?,
            "sec-fetch-site" => single_header(&mut fetch_site, header.value)?,
            "cookie" => single_header(&mut cookie, header.value)?,
            "content-length" => {
                ensure!(
                    length.is_none()
                        && !header.value.is_empty()
                        && header.value.iter().all(u8::is_ascii_digit),
                    "Ambiguous request length"
                );
                length = Some(std::str::from_utf8(header.value)?.parse()?);
            }
            "transfer-encoding" | "expect" | "content-encoding" | "upgrade" => {
                anyhow::bail!("Unsupported transfer framing")
            }
            _ => {}
        }
    }
    let host = host.context("Missing Host")?;
    let path = req
        .path
        .filter(|p| p.starts_with('/') && !p.starts_with("//"))
        .context("Expected an origin-form request target")?;
    let length = match method {
        Method::Post => length.context("Missing body length")?,
        Method::Get => {
            ensure!(length.unwrap_or_default() == 0, "GET requires no body");
            0
        }
    };
    Ok(Head {
        method,
        path: path.to_owned(),
        host,
        authorization,
        content_type,
        origin,
        fetch_site,
        cookie,
        length,
    })
}

fn single_header(slot: &mut Option<String>, value: &[u8]) -> Result<()> {
    ensure!(
        slot.is_none() && !value.is_empty() && value.iter().all(|b| (0x20..=0x7e).contains(b)),
        "Invalid or duplicate HTTP header"
    );
    *slot = Some(std::str::from_utf8(value)?.to_owned());
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn one_bounded_fixed_length_message() {
        for (extra, ok) in [
            ("", true),
            ("Content-Length: 22\r\n", false),
            ("Host: x\r\n", false),
            ("Transfer-Encoding: chunked\r\n", false),
            ("Authorization: Bearer abc\r\n", false),
        ] {
            let head = format!(
                "POST /v1/journal HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer abc\r\nContent-Length: 2\r\n{extra}\r\n{{}}"
            );
            let mut input = head.as_bytes();
            assert_eq!(super::read_head(&mut input).is_ok(), ok);
            assert_eq!(input, b"{}");
        }
        let big = format!(
            "POST /v1/journal HTTP/1.1\r\nHost: {}\r\n\r\n",
            "a".repeat(super::MAX_HEADER)
        );
        assert!(super::read_head(&mut big.as_bytes()).is_err());
    }
}
