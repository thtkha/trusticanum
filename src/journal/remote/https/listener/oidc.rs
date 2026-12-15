//! A single, operator-configured OIDC relying party. This authenticates people;
//! it makes no decisions about workspace access, membership, or device grants.
use std::{
    collections::BTreeMap,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, ensure};
use openidconnect::{
    AccessTokenHash, AdditionalClaims, AdditionalProviderMetadata, AuthType, AuthorizationCode,
    ClientId, ClientSecret, CsrfToken, EndpointMaybeSet, EndpointNotSet, EndpointSet, HttpRequest,
    HttpResponse, IdToken, IssuerUrl, JsonWebKeySetUrl, JwsSigningAlgorithm, Nonce,
    OAuth2TokenResponse, PkceCodeChallenge, PkceCodeVerifier, ProviderMetadata, RedirectUrl, Scope,
    SyncHttpClient, TokenResponse,
    core::{
        CoreAuthDisplay, CoreAuthenticationFlow, CoreClaimName, CoreClaimType, CoreClient,
        CoreClientAuthMethod, CoreGenderClaim, CoreGrantType, CoreIdTokenVerifier, CoreJsonWebKey,
        CoreJsonWebKeySet, CoreJweContentEncryptionAlgorithm, CoreJweKeyManagementAlgorithm,
        CoreJwsSigningAlgorithm, CoreResponseMode, CoreResponseType, CoreSubjectIdentifierType,
    },
    http::{Method, header::ACCEPT_ENCODING},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use url::Url;

use super::super::client;

const CALLBACK: &str = "/v3/oidc/callback";
const TRANSACTION_LIMIT: Duration = Duration::from_secs(600);
const MAX_REPLY: u64 = 512 * 1024;
const MAX_KEYS: usize = 128;
const MAX_GROUPS: usize = 256;
const MAX_GROUP_SIZE: usize = 256;

type Client = CoreClient<
    EndpointSet,
    EndpointNotSet,
    EndpointNotSet,
    EndpointNotSet,
    EndpointMaybeSet,
    EndpointMaybeSet,
>;

#[derive(Clone)]
pub(super) struct Config {
    pub issuer: String,
    pub client_id: String,
    pub secret: Option<String>,
    pub redirect_url: String,
    pub ca: Option<Vec<u8>>,
    pub groups_claim: Option<String>,
    pub scopes: Vec<String>,
    pub secret_post: bool,
}

pub(super) struct Provider {
    client: Client,
    http: Http,
    issuer: IssuerUrl,
    client_id: ClientId,
    jwks_url: JsonWebKeySetUrl,
    signing_algorithms: Vec<CoreJwsSigningAlgorithm>,
    scopes: Vec<Scope>,
    groups_claim: Option<String>,
}

pub(super) struct Start {
    pub url: String,
    pub state: String,
    pub pending: Pending,
}

// Keep transaction secrets server-side. This isn't serializable, Clone or Debug.
pub(super) struct Pending {
    nonce: Nonce,
    verifier: PkceCodeVerifier,
    started: Instant,
}

pub(super) struct Identity {
    pub issuer: String,
    pub subject: String,
    pub name: String,
    pub groups: Vec<String>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(transparent)]
struct ExtraClaims(BTreeMap<String, Value>);
impl AdditionalClaims for ExtraClaims {}
#[derive(Clone, Debug, Deserialize, Serialize)]
struct DiscoveryFields {
    code_challenge_methods_supported: Option<Vec<String>>,
}
impl AdditionalProviderMetadata for DiscoveryFields {}
type Metadata = ProviderMetadata<
    DiscoveryFields,
    CoreAuthDisplay,
    CoreClientAuthMethod,
    CoreClaimName,
    CoreClaimType,
    CoreGrantType,
    CoreJweContentEncryptionAlgorithm,
    CoreJweKeyManagementAlgorithm,
    CoreJsonWebKey,
    CoreResponseMode,
    CoreResponseType,
    CoreSubjectIdentifierType,
>;
type ClaimsToken = IdToken<
    ExtraClaims,
    CoreGenderClaim,
    CoreJweContentEncryptionAlgorithm,
    CoreJwsSigningAlgorithm,
>;

struct Http(ureq::Agent);

impl SyncHttpClient for Http {
    // Error messages are static, never arbitrary provider JSON, URIs or headers.
    type Error = std::io::Error;

    fn call(&self, mut req: HttpRequest) -> std::io::Result<HttpResponse> {
        let safe = Url::parse(&req.uri().to_string())
            .ok()
            .is_some_and(|url| safe_https(&url));
        if !safe || !matches!(*req.method(), Method::GET | Method::POST) {
            return Err(std::io::Error::other("Invalid OIDC endpoint"));
        }
        req.headers_mut()
            .insert(ACCEPT_ENCODING, "identity".parse().unwrap());
        let req = self
            .0
            .configure_request(req)
            .timeout_connect(Some(Duration::from_secs(5)))
            .timeout_global(Some(Duration::from_secs(10)))
            .build();
        let (head, mut body) = self
            .0
            .run(req)
            .map_err(|_| std::io::Error::other("OIDC endpoint unavailable"))?
            .into_parts();
        if head.status.is_redirection() {
            return Err(std::io::Error::other("OIDC endpoint redirected"));
        }
        let bytes = body
            .with_config()
            .limit(MAX_REPLY)
            .read_to_vec()
            .map_err(|_| std::io::Error::other("OIDC response is unavailable or too large"))?;
        Ok(HttpResponse::from_parts(head, bytes))
    }
}

fn safe_https(url: &Url) -> bool {
    url.scheme() == "https"
        && url.has_host()
        && url.port() != Some(0)
        && url.username().is_empty()
        && url.password().is_none()
        && url.fragment().is_none()
        && url.as_str().len() <= 2048
}

fn configured_url(input: &str) -> Option<Url> {
    if input.len() > 2048
        || !input.starts_with("https://")
        || input.starts_with("https:///")
        || input
            .bytes()
            .any(|b| b.is_ascii_control() || b.is_ascii_whitespace() || b == b'\\')
    {
        return None;
    }
    let url = Url::parse(input).ok()?;
    (safe_https(&url) && url.query().is_none()).then_some(url)
}

fn client_auth(
    has_secret: bool,
    force_post: bool,
    methods: Option<&[CoreClientAuthMethod]>,
) -> Result<AuthType> {
    use CoreClientAuthMethod::{ClientSecretBasic, ClientSecretPost};
    if force_post {
        ensure!(
            has_secret && methods.is_some_and(|m| m.contains(&ClientSecretPost)),
            "OIDC client secret POST requires a secret and advertised client_secret_post"
        );
        return Ok(AuthType::RequestBody);
    }
    match (has_secret, methods) {
        (true, None) => Ok(AuthType::BasicAuth),
        (true, Some(m)) if m.contains(&ClientSecretBasic) => Ok(AuthType::BasicAuth),
        (true, Some(m)) if m.contains(&ClientSecretPost) => Ok(AuthType::RequestBody),
        (false, None) => Ok(AuthType::RequestBody),
        (false, Some(m)) if m.contains(&CoreClientAuthMethod::None) => Ok(AuthType::RequestBody),
        _ => anyhow::bail!(
            "OIDC provider does not advertise a supported client authentication method"
        ),
    }
}

fn clean_label(text: &str, max: usize) -> bool {
    !text.trim().is_empty() && text.len() <= max && !text.chars().any(char::is_control)
}

fn check_scopes(scopes: &[String]) -> Result<()> {
    // RFC 6749 Appendix A.4: space separates scope tokens; quote and backslash
    // are not permitted. This client does not accept or persist refresh tokens.
    ensure!(
        scopes.len() <= 16
            && scopes.iter().all(|scope| !scope.is_empty()
                && scope.len() <= 128
                && !scope.eq_ignore_ascii_case("offline_access")
                && scope
                    .bytes()
                    .all(|b| matches!(b, b'!' | b'#'..=b'[' | b']'..=b'~'))),
        "Invalid OIDC scope: use up to 16 scope tokens and do not request offline_access"
    );
    Ok(())
}

impl Provider {
    pub(super) fn validate(config: &Config) -> Result<Url> {
        ensure!(
            configured_url(&config.issuer).is_some(),
            "Use a clean HTTPS OIDC issuer URL"
        );
        let redirect = configured_url(&config.redirect_url)
            .filter(|url| url.path() == CALLBACK)
            .context("OIDC callback must be HTTPS and use /v3/oidc/callback")?;
        ensure!(
            clean_label(&config.client_id, 1024)
                && config
                    .secret
                    .as_deref()
                    .is_none_or(|s| clean_label(s, 4096)),
            "Invalid OIDC client credentials"
        );
        ensure!(
            config
                .groups_claim
                .as_deref()
                .is_none_or(|s| clean_label(s, 256) && s.trim() == s && s != "nbf"),
            "Invalid OIDC groups claim name"
        );
        check_scopes(&config.scopes)?;
        ensure!(
            !config.secret_post || config.secret.is_some(),
            "OIDC client secret POST requires a secret"
        );

        Ok(redirect)
    }

    pub(super) fn discover(config: Config) -> Result<Self> {
        let redirect = Self::validate(&config)?;
        let issuer =
            IssuerUrl::new(config.issuer).map_err(|_| anyhow::anyhow!("Invalid OIDC issuer"))?;
        let ca = config.ca;
        // Existing HTTPS transport enforces public or explicitly pinned CA trust,
        // no proxy, no redirect, TLS-only requests and a bounded header size.
        let http = Http(client::client(ca.as_deref())?);
        let metadata = Metadata::discover(&issuer, &http)
            .map_err(|_| anyhow::anyhow!("OIDC discovery or signing key retrieval failed"))?;

        let authorization = metadata.authorization_endpoint().url();
        ensure!(
            safe_https(authorization)
                && !authorization.query_pairs().any(|(key, _)| matches!(
                    key.as_ref(),
                    "client_id"
                        | "redirect_uri"
                        | "response_type"
                        | "scope"
                        | "state"
                        | "nonce"
                        | "code_challenge"
                        | "code_challenge_method"
                        | "response_mode"
                ))
                && metadata
                    .token_endpoint()
                    .is_some_and(|x| safe_https(x.url()))
                && safe_https(metadata.jwks_uri().url()),
            "OIDC discovery did not provide safe HTTPS endpoints"
        );
        ensure!(
            metadata
                .response_types_supported()
                .iter()
                .any(|types| types.as_slice() == [CoreResponseType::Code])
                && metadata
                    .response_modes_supported()
                    .is_none_or(|m| m.contains(&CoreResponseMode::Query))
                && metadata
                    .grant_types_supported()
                    .is_none_or(|g| g.contains(&CoreGrantType::AuthorizationCode)),
            "OIDC provider must support the authorization code flow with a query callback"
        );
        ensure!(
            metadata
                .additional_metadata()
                .code_challenge_methods_supported
                .as_ref()
                .is_none_or(|m| m.iter().any(|mode| mode == "S256")),
            "OIDC provider must support S256 PKCE"
        );
        let signing_algorithms: Vec<_> = metadata
            .id_token_signing_alg_values_supported()
            .iter()
            .filter(|alg| alg.key_type().is_some() && !alg.uses_shared_secret())
            .cloned()
            .collect();
        ensure!(
            !signing_algorithms.is_empty()
                && !metadata.jwks().keys().is_empty()
                && metadata.jwks().keys().len() <= MAX_KEYS,
            "OIDC provider must publish asymmetric ID-token signing keys"
        );
        let auth_type = client_auth(
            config.secret.is_some(),
            config.secret_post,
            metadata
                .token_endpoint_auth_methods_supported()
                .map(Vec::as_slice),
        )?;
        let mut scopes = config.scopes;
        if metadata
            .scopes_supported()
            .is_none_or(|scopes| scopes.iter().any(|scope| scope.as_str() == "profile"))
        {
            scopes.push("profile".to_owned());
        }
        scopes.retain(|scope| scope != "openid");
        scopes.sort_unstable();
        scopes.dedup();
        let scopes = scopes.into_iter().map(Scope::new).collect();
        let jwks_url = metadata.jwks_uri().clone();
        let client_id = ClientId::new(config.client_id);
        let client = CoreClient::from_provider_metadata(
            metadata,
            client_id.clone(),
            config.secret.map(ClientSecret::new),
        )
        .set_auth_type(auth_type)
        .set_redirect_uri(RedirectUrl::from_url(redirect));
        Ok(Self {
            client,
            http,
            issuer,
            client_id,
            jwks_url,
            signing_algorithms,
            scopes,
            groups_claim: config.groups_claim,
        })
    }

    pub(super) fn begin(&self) -> Result<Start> {
        let (challenge, verifier) = PkceCodeChallenge::new_random_sha256();
        let mut request = self
            .client
            .authorize_url(
                CoreAuthenticationFlow::AuthorizationCode,
                CsrfToken::new_random,
                Nonce::new_random,
            )
            .set_pkce_challenge(challenge)
            .add_extra_param("response_mode", "query");
        for scope in &self.scopes {
            request = request.add_scope(scope.clone());
        }
        let (url, state, nonce) = request.url();
        Ok(Start {
            url: url.into(),
            state: state.into_secret(),
            pending: Pending {
                nonce,
                verifier,
                started: Instant::now(),
            },
        })
    }

    pub(super) fn finish(&self, code: String, pending: Pending) -> Result<Identity> {
        ensure!(
            pending.started.elapsed() < TRANSACTION_LIMIT
                && !code.is_empty()
                && code.len() <= 4096
                && !code
                    .bytes()
                    .any(|b| b.is_ascii_control() || b.is_ascii_whitespace()),
            "OIDC login expired or the response is invalid. Start again."
        );
        let reply = self
            .client
            .exchange_code(AuthorizationCode::new(code))
            .map_err(|_| anyhow::anyhow!("OIDC token endpoint not configured"))?
            .set_pkce_verifier(pending.verifier)
            .request(&self.http)
            .map_err(|_| anyhow::anyhow!("OIDC token exchange did not succeed"))?;
        let id_token: ClaimsToken = reply
            .id_token()
            .context("OIDC token exchange did not provide an ID token")?
            .to_string()
            .parse()
            .map_err(|_| anyhow::anyhow!("Invalid OIDC ID token"))?;
        ensure!(
            id_token
                .signing_alg()
                .is_ok_and(|alg| self.signing_algorithms.contains(alg)),
            "Invalid OIDC ID token signing algorithm"
        );

        // Refresh the provider's pinned JWKS URL after each successful token
        // exchange. No token-supplied key URL, restart, or stale-key fallback.
        let keys = CoreJsonWebKeySet::fetch(&self.jwks_url, &self.http)
            .map_err(|_| anyhow::anyhow!("OIDC signing keys are unavailable"))?;
        ensure!(
            !keys.keys().is_empty() && keys.keys().len() <= MAX_KEYS,
            "Invalid OIDC signing key set"
        );
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .context("Clock is unavailable for OIDC validation")?
            .as_secs();
        let max_start = now.saturating_add(60) as i64;
        // The verifier's public-key path is appropriate even when the code
        // exchange uses a client secret; HS* and unsigned tokens are forbidden.
        let verifier = CoreIdTokenVerifier::new_public_client(
            self.client_id.clone(),
            self.issuer.clone(),
            keys,
        )
        .set_allowed_algs(self.signing_algorithms.clone())
        .set_issue_time_verifier_fn(move |iat| {
            if iat.timestamp() <= max_start {
                Ok(())
            } else {
                Err("Invalid issue time".to_owned())
            }
        });
        let claims = id_token
            .claims(&verifier, &pending.nonce)
            .map_err(|_| anyhow::anyhow!("OIDC ID token verification failed"))?;
        // The upstream verifier deliberately leaves azp policy to the relying
        // party. Only this application may be the authorized party.
        ensure!(
            claims
                .authorized_party()
                .is_none_or(|party| party == &self.client_id),
            "OIDC ID token has an unexpected authorized party"
        );
        let extra = &claims.additional_claims().0;
        ensure!(
            extra
                .get("nbf")
                .is_none_or(|v| v.as_f64().is_some_and(|time| time <= now as f64)),
            "OIDC ID token is not yet valid"
        );
        if let Some(expected) = claims.access_token_hash() {
            let actual = id_token
                .signing_alg()
                .ok()
                .zip(id_token.signing_key(&verifier).ok())
                .and_then(|(algorithm, key)| {
                    AccessTokenHash::from_token(reply.access_token(), algorithm, key).ok()
                });
            ensure!(
                actual.as_ref() == Some(expected),
                "OIDC access token hash verification failed"
            );
        }
        let sub = claims.subject().as_str();
        ensure!(
            sub.is_ascii() && clean_label(sub, 255),
            "Invalid OIDC subject"
        );
        let mut groups = Vec::new();
        if let Some(value) = self
            .groups_claim
            .as_ref()
            .and_then(|claim| extra.get(claim))
        {
            let values = value
                .as_array()
                .filter(|v| v.len() <= MAX_GROUPS)
                .context("Invalid OIDC groups claim")?;
            for value in values {
                let group = value
                    .as_str()
                    .filter(|s| clean_label(s, MAX_GROUP_SIZE))
                    .context("Invalid OIDC group name")?;
                groups.push(group.to_owned());
            }
            groups.sort_unstable();
            groups.dedup();
        }
        let name = claims
            .name()
            .and_then(|localized| localized.get(None))
            .map(|s| s.as_str())
            .filter(|s| clean_label(s, 256))
            .or_else(|| {
                claims
                    .preferred_username()
                    .map(|s| s.as_str())
                    .filter(|s| clean_label(s, 256))
            })
            .unwrap_or("Signed-in user");
        Ok(Identity {
            issuer: claims.issuer().as_str().to_owned(),
            subject: sub.to_owned(),
            name: name.to_owned(),
            groups,
        })
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests;
