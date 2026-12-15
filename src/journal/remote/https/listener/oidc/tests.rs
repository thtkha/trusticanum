use super::*;
use openidconnect::{
    AccessToken, IdTokenClaims, JsonWebKeyId, PrivateSigningKey,
    core::{CoreEdDsaPrivateSigningKey, CoreRsaPrivateSigningKey},
};
use rustls::{
    ServerConfig, ServerConnection, StreamOwned,
    pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject},
};
use serde_json::json;
use std::{
    fs,
    io::{BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    path::Path,
    process::Command,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
};

const SECRET: &str = "synthetic-client-secret";
const CLIENT: &str = "test-rp";
const REDIRECT: &str = "https://workspace.example.invalid/v3/oidc/callback";
const AUTH_CODE: &str = "synthetic-authorization-code";
const TOKEN_VALUE: &str = "synthetic-access-token";
const CLAIM: &str = "https://profile.example.invalid/group_ids";

fn openssl(root: &Path, args: &[&str]) {
    let result = Command::new("openssl")
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .current_dir(root)
        .args(args)
        .output()
        .expect("openssl in test environment");
    assert!(
        result.status.success(),
        "Fixture key generation failed: {}",
        String::from_utf8_lossy(&result.stderr)
    );
}

fn tls(root: &Path) -> ServerConfig {
    openssl(
        root,
        &[
            "req",
            "-x509",
            "-newkey",
            "ec",
            "-pkeyopt",
            "ec_paramgen_curve:prime256v1",
            "-nodes",
            "-days",
            "1",
            "-keyout",
            "ca.key",
            "-out",
            "ca.pem",
            "-subj",
            "/CN=Disposable OIDC CA",
            "-addext",
            "basicConstraints=critical,CA:TRUE",
        ],
    );
    openssl(
        root,
        &[
            "req",
            "-newkey",
            "ec",
            "-pkeyopt",
            "ec_paramgen_curve:prime256v1",
            "-nodes",
            "-keyout",
            "server.key",
            "-out",
            "server.csr",
            "-subj",
            "/CN=localhost",
        ],
    );
    fs::write(root.join("extensions"), "basicConstraints=critical,CA:FALSE\nsubjectAltName=IP:127.0.0.1\nextendedKeyUsage=serverAuth\n").unwrap();
    openssl(
        root,
        &[
            "x509",
            "-req",
            "-in",
            "server.csr",
            "-CA",
            "ca.pem",
            "-CAkey",
            "ca.key",
            "-CAcreateserial",
            "-out",
            "server.pem",
            "-days",
            "1",
            "-extfile",
            "extensions",
        ],
    );
    let cert = CertificateDer::from_pem_file(root.join("server.pem")).unwrap();
    let key = PrivateKeyDer::from_pem_file(root.join("server.key")).unwrap();
    let mut tls = ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::aws_lc_rs::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .unwrap()
    .with_no_client_auth()
    .with_single_cert(vec![cert], key)
    .unwrap();
    tls.alpn_protocols = vec![b"http/1.1".to_vec()];
    tls
}

#[derive(Clone)]
struct Reply {
    status: &'static str,
    location: Option<String>,
    bytes: Vec<u8>,
}

impl Reply {
    fn json(value: Value) -> Self {
        Self {
            status: "200 OK",
            location: None,
            bytes: serde_json::to_vec(&value).unwrap(),
        }
    }

    fn redirect(location: String) -> Self {
        Self {
            status: "302 Found",
            location: Some(location),
            bytes: Vec::new(),
        }
    }

    fn denied() -> Self {
        let mut reply = Self::json(
            json!({"error":"invalid_grant","error_description":"test marker: secrets from provider"}),
        );
        reply.status = "400 Bad Request";
        reply
    }
}

struct State {
    replies: BTreeMap<String, Reply>,
    requests: Vec<String>,
    // Fixture-only captures: test secrets never leave the scratch endpoint.
    form: BTreeMap<String, String>,
    has_basic: bool,
}

struct Fixture {
    root: tempfile::TempDir,
    origin: String,
    issuer: String,
    state: Arc<Mutex<State>>,
    rsa: CoreRsaPrivateSigningKey,
    ed: CoreEdDsaPrivateSigningKey,
    stop: Arc<AtomicBool>,
    worker: Option<thread::JoinHandle<()>>,
}

impl Fixture {
    fn start() -> Self {
        let root = tempfile::tempdir().unwrap();
        let tls = Arc::new(tls(root.path()));
        openssl(
            root.path(),
            &["genrsa", "-traditional", "-out", "sign1.pem", "2048"],
        );
        openssl(
            root.path(),
            &["genpkey", "-algorithm", "ED25519", "-out", "sign2.pem"],
        );
        let rsa = CoreRsaPrivateSigningKey::from_pem(
            &fs::read_to_string(root.path().join("sign1.pem")).unwrap(),
            Some(JsonWebKeyId::new("first-key".into())),
        )
        .unwrap();
        let ed = CoreEdDsaPrivateSigningKey::from_ed25519_pem(
            &fs::read_to_string(root.path().join("sign2.pem")).unwrap(),
            Some(JsonWebKeyId::new("rotated-key".into())),
        )
        .unwrap();
        let socket = TcpListener::bind("127.0.0.1:0").unwrap();
        socket.set_nonblocking(true).unwrap();
        let origin = format!("https://{}", socket.local_addr().unwrap());
        let issuer = format!("{origin}/issuer/test");
        let state = Arc::new(Mutex::new(State {
            replies: BTreeMap::new(),
            requests: Vec::new(),
            form: BTreeMap::new(),
            has_basic: false,
        }));
        let stop = Arc::new(AtomicBool::new(false));
        let worker = {
            let state = state.clone();
            let stop = stop.clone();
            thread::spawn(move || {
                while !stop.load(Ordering::Acquire) {
                    match socket.accept() {
                        Ok((stream, _)) => {
                            // Disconnects are normal when the client refuses a certificate or body.
                            let _ = Self::connection(tls.clone(), stream, &state);
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(5))
                        }
                        Err(e) => panic!("Fixture TLS listener failed: {e}"),
                    }
                }
            })
        };
        let fixture = Self {
            root,
            origin,
            issuer,
            state,
            rsa,
            ed,
            stop,
            worker: Some(worker),
        };
        fixture.set(
            "/keys",
            Reply::json(json!(CoreJsonWebKeySet::new(vec![
                fixture.rsa.as_verification_key()
            ]))),
        );
        fixture.set("/token", Reply::denied());
        fixture.metadata(|_| {});
        fixture
    }

    fn connection(
        config: Arc<ServerConfig>,
        socket: TcpStream,
        shared: &Mutex<State>,
    ) -> Result<()> {
        socket.set_read_timeout(Some(Duration::from_secs(2)))?;
        socket.set_write_timeout(Some(Duration::from_secs(2)))?;
        let mut stream = StreamOwned::new(ServerConnection::new(config)?, socket);
        let mut read = BufReader::new(&mut stream);
        let head = super::super::read_head(&mut read)?;
        ensure!(head.length <= 8192, "Fixture received an oversized request");
        let mut data = Vec::new();
        read.take(head.length).read_to_end(&mut data)?;
        let reply = {
            let mut state = shared.lock().unwrap();
            state.requests.push(head.path.clone());
            if head.path == "/token" {
                state.form = url::form_urlencoded::parse(&data).into_owned().collect();
                state.has_basic = head
                    .authorization
                    .as_ref()
                    .is_some_and(|h| h.starts_with("Basic "));
            }
            state
                .replies
                .get(&head.path)
                .cloned()
                .unwrap_or_else(Reply::denied)
        };
        write!(
            &mut stream,
            "HTTP/1.1 {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n",
            reply.status,
            reply.bytes.len()
        )?;
        if let Some(location) = reply.location {
            write!(&mut stream, "Location: {location}\r\n")?;
        }
        write!(&mut stream, "\r\n")?;
        stream.write_all(&reply.bytes)?;
        stream.conn.send_close_notify();
        stream.flush()?;
        Ok(())
    }

    fn set(&self, path: &str, reply: Reply) {
        self.state
            .lock()
            .unwrap()
            .replies
            .insert(path.to_owned(), reply);
    }

    fn metadata(&self, adjust: impl FnOnce(&mut Value)) {
        let mut document = json!({
            "issuer": self.issuer,
            "authorization_endpoint": format!("{}/authorize", self.origin),
            "token_endpoint": format!("{}/token", self.origin),
            "jwks_uri": format!("{}/keys", self.origin),
            "response_types_supported": ["code"],
            "response_modes_supported": ["query"],
            "grant_types_supported": ["authorization_code"],
            "subject_types_supported": ["public"],
            "id_token_signing_alg_values_supported": ["RS256","EdDSA"],
            "token_endpoint_auth_methods_supported": ["client_secret_basic","client_secret_post","none"],
            "code_challenge_methods_supported": ["S256"],
            "scopes_supported": ["openid","profile","groups"],
        });
        adjust(&mut document);
        self.set(
            "/issuer/test/.well-known/openid-configuration",
            Reply::json(document),
        );
    }

    fn config(&self) -> Config {
        Config {
            issuer: self.issuer.clone(),
            client_id: CLIENT.to_owned(),
            redirect_url: REDIRECT.to_owned(),
            secret: Some(SECRET.to_owned()),
            ca: Some(std::fs::read(self.root.path().join("ca.pem")).unwrap()),
            groups_claim: Some(CLAIM.to_owned()),
            scopes: vec!["groups".into()],
            secret_post: false,
        }
    }

    fn token(&self, pending: &Pending, rotate: bool, adjust: impl FnOnce(&mut Value)) -> Value {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let mut payload = json!({
            "iss": self.issuer, "sub": "persistent-subject",
            "aud": [CLIENT], "azp": CLIENT, "iat": now,
            "exp": now + 60, "nonce": pending.nonce.secret(),
            "name": "Synthetic Person", "email": "renamed@example.invalid",
            (CLAIM): ["teams engineering", "research", "teams engineering"],
            "groups": ["unused group"],
        });
        adjust(&mut payload);
        let claims: IdTokenClaims<ExtraClaims, CoreGenderClaim> =
            serde_json::from_value(payload).unwrap();
        let access = AccessToken::new(TOKEN_VALUE.to_owned());
        let token = if rotate {
            ClaimsToken::new(
                claims,
                &self.ed,
                CoreJwsSigningAlgorithm::EdDsa,
                Some(&access),
                None,
            )
        } else {
            ClaimsToken::new(
                claims,
                &self.rsa,
                CoreJwsSigningAlgorithm::RsaSsaPkcs1V15Sha256,
                Some(&access),
                None,
            )
        }
        .unwrap();
        json!({"access_token":TOKEN_VALUE,"token_type":"Bearer","id_token":token.to_string()})
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        self.worker.take().unwrap().join().unwrap();
    }
}

#[test]
fn configured_issuer_and_callback_are_not_credential_or_query_urls() {
    assert!(configured_url("https://sso.example.invalid/realm/acme/").is_some());
    for rejected in [
        "http://sso.example.invalid",
        "https://root:pass@sso.example.invalid/realm/acme",
        "https://sso.example.invalid/path?query",
        "https://sso.example.invalid/path#fragment",
        "https://sso.example.invalid:0/path",
        "https:///sso.example.invalid/",
        "https://sso.example.invalid/\r\npath",
        " https://sso.example.invalid",
    ] {
        assert!(configured_url(rejected).is_none());
    }
    for rejected in [
        "offline_access",
        "Offline_Access",
        "two scopes",
        "\"scope",
        "\\scope",
        "",
    ] {
        assert!(check_scopes(&[rejected.to_owned()]).is_err());
    }
    assert!(
        check_scopes(&[
            "https://example.invalid/permissions".to_owned(),
            "groups".to_owned()
        ])
        .is_ok()
    );
}

#[test]
fn provider_authenticates_with_pkce_and_rotates_public_signing_keys() {
    fn assert_send_and_sync<T: Send + Sync>() {}
    assert_send_and_sync::<Provider>();
    let lab = Fixture::start();
    let mut config = lab.config();
    config
        .scopes
        .extend(["groups".into(), "openid".into(), "profile".into()]);
    let provider = Provider::discover(config).unwrap();
    let start = provider.begin().unwrap();
    let start2 = provider.begin().unwrap();
    assert_ne!(start.state, start2.state);
    assert_ne!(start.pending.nonce.secret(), start2.pending.nonce.secret());
    let params: BTreeMap<_, _> = Url::parse(&start.url)
        .unwrap()
        .query_pairs()
        .into_owned()
        .collect();
    assert_eq!(params["state"], start.state);
    assert_eq!(params["nonce"], *start.pending.nonce.secret());
    assert_eq!(params["client_id"], CLIENT);
    assert_eq!(params["response_type"], "code");
    assert_eq!(params["response_mode"], "query");
    assert_eq!(params["code_challenge_method"], "S256");
    assert_eq!(params["redirect_uri"], REDIRECT);
    assert_eq!(params["scope"], "openid groups profile");
    let expected = PkceCodeChallenge::from_code_verifier_sha256(&start.pending.verifier);
    assert_eq!(&params["code_challenge"], expected.as_str());
    assert!(!start.url.contains(SECRET));
    assert!(!start.url.contains(start.pending.verifier.secret()));
    assert!(!start.url.contains("offline_access"));
    let expected_verifier = start.pending.verifier.secret().clone();
    lab.set(
        "/token",
        Reply::json(lab.token(&start.pending, false, |_| {})),
    );
    let who = provider
        .finish(AUTH_CODE.to_owned(), start.pending)
        .unwrap();
    assert_eq!(who.issuer, lab.issuer);
    assert_eq!(who.subject, "persistent-subject");
    assert_eq!(who.name, "Synthetic Person");
    assert_eq!(who.groups, ["research", "teams engineering"]);
    {
        let state = lab.state.lock().unwrap();
        assert!(state.has_basic);
        assert!(!state.form.contains_key("client_secret"));
        assert_eq!(state.form["code_verifier"], expected_verifier);
        assert_eq!(state.form["code"], AUTH_CODE);
        assert_eq!(state.form["redirect_uri"], REDIRECT);
    }

    lab.set(
        "/keys",
        Reply::json(json!(CoreJsonWebKeySet::new(vec![
            lab.ed.as_verification_key()
        ]))),
    );
    lab.set(
        "/token",
        Reply::json(lab.token(&start2.pending, true, |b| {
            b["email"] = json!("new-address@example.invalid")
        })),
    );
    let after_rotation = provider
        .finish(AUTH_CODE.to_owned(), start2.pending)
        .unwrap();
    assert_eq!(after_rotation.subject, who.subject);
    let retired = provider.begin().unwrap();
    lab.set(
        "/token",
        Reply::json(lab.token(&retired.pending, false, |_| {})),
    );
    assert!(
        provider
            .finish(AUTH_CODE.to_owned(), retired.pending)
            .is_err()
    );
    assert!(
        !lab.state
            .lock()
            .unwrap()
            .requests
            .contains(&"/authorize".to_owned())
    );
}

#[test]
fn rejects_wrong_audience_issuer_nonce_time_and_access_token_hash() {
    let lab = Fixture::start();
    let provider = Provider::discover(lab.config()).unwrap();
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    for (field, invalid) in [
        ("iss", json!("https://unrelated.example.invalid")),
        ("aud", json!(["different-client"])),
        ("aud", json!([CLIENT, "different-client"])),
        ("azp", json!("different-client")),
        ("nonce", json!("different-transaction")),
        ("exp", json!(now - 3)),
        ("iat", json!(now + 7200)),
        ("nbf", json!(now + 7200)),
        (CLAIM, json!("administrators")),
    ] {
        let start = provider.begin().unwrap();
        lab.set(
            "/token",
            Reply::json(lab.token(&start.pending, false, |b| b[field] = invalid)),
        );
        assert!(
            provider
                .finish(AUTH_CODE.to_owned(), start.pending)
                .is_err(),
            "Accepted invalid {field}"
        );
    }
    let start = provider.begin().unwrap();
    let mut reply = lab.token(&start.pending, false, |_| {});
    reply["access_token"] = json!("wrong-access-token");
    lab.set("/token", Reply::json(reply));
    assert!(
        provider
            .finish(AUTH_CODE.to_owned(), start.pending)
            .is_err()
    );
    let start = provider.begin().unwrap();
    let before = lab.state.lock().unwrap().requests.len();
    assert!(
        provider
            .finish("bad\ncode".to_owned(), start.pending)
            .is_err()
    );
    assert_eq!(lab.state.lock().unwrap().requests.len(), before);
}

#[test]
fn discovery_does_not_follow_redirects_accept_oversized_data_or_weaken_https() {
    let lab = Fixture::start();
    let start_path = "/issuer/test/.well-known/openid-configuration";
    let mut without_pin = lab.config();
    without_pin.ca = None;
    assert!(Provider::discover(without_pin).is_err());
    lab.set(
        start_path,
        Reply::redirect(format!("{}/redirect-target", lab.origin)),
    );
    assert!(Provider::discover(lab.config()).is_err());
    assert!(
        !lab.state
            .lock()
            .unwrap()
            .requests
            .iter()
            .any(|r| r == "/redirect-target")
    );

    let mut oversized = Reply::json(json!({"description": "x".repeat(MAX_REPLY as usize)}));
    oversized.bytes.resize(MAX_REPLY as usize + 100, b'x');
    lab.set(start_path, oversized);
    assert!(Provider::discover(lab.config()).is_err());
    for (field, invalid) in [
        ("issuer", json!("https://wrong-issuer.example.invalid")),
        (
            "authorization_endpoint",
            json!("http://wrong.example.invalid/authorize"),
        ),
        (
            "token_endpoint",
            json!("http://wrong.example.invalid/token"),
        ),
        ("jwks_uri", json!("http://wrong.example.invalid/jwks")),
        (
            "authorization_endpoint",
            json!(format!("{}/authorize?state=bad", lab.origin)),
        ),
        ("code_challenge_methods_supported", json!(["plain"])),
        ("response_modes_supported", json!(["form_post"])),
        ("response_types_supported", json!(["id_token"])),
        (
            "id_token_signing_alg_values_supported",
            json!(["none", "HS256"]),
        ),
    ] {
        lab.metadata(|d| d[field] = invalid);
        assert!(
            Provider::discover(lab.config()).is_err(),
            "Accepted invalid {field}"
        );
    }
}

#[test]
fn token_post_override_and_group_opt_in_are_explicit() {
    let lab = Fixture::start();
    lab.metadata(|d| d["token_endpoint_auth_methods_supported"] = json!(["client_secret_basic"]));
    let mut config = lab.config();
    config.secret_post = true;
    assert!(Provider::discover(config).is_err());
    lab.metadata(|_| {});
    let mut config = lab.config();
    config.secret_post = true;
    config.groups_claim = None;
    let provider = Provider::discover(config).unwrap();
    let start = provider.begin().unwrap();
    lab.set(
        "/token",
        Reply::json(lab.token(&start.pending, false, |_| {})),
    );
    let who = provider
        .finish(AUTH_CODE.to_owned(), start.pending)
        .unwrap();
    assert!(who.groups.is_empty());
    {
        let state = lab.state.lock().unwrap();
        assert!(!state.has_basic);
        assert_eq!(state.form["client_secret"], SECRET);
    }
    let mut config = lab.config();
    config.secret = None;
    config.scopes.clear();
    let public = Provider::discover(config).unwrap();
    let start = public.begin().unwrap();
    lab.set("/token", Reply::denied());
    let err = public
        .finish(AUTH_CODE.to_owned(), start.pending)
        .err()
        .unwrap()
        .to_string();
    assert_eq!(err, "OIDC token exchange did not succeed");
    let state = lab.state.lock().unwrap();
    assert!(!state.has_basic);
    assert!(!state.form.contains_key("client_secret"));
}
