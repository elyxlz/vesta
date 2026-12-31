use axum::{
    extract::{Request, State},
    http::{HeaderMap, StatusCode},
    middleware::Next,
    response::{IntoResponse, Response},
    Json,
};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

use crate::guest_access::{self, Caller};
use crate::guest_mode::{ClientKeys, Role};
use crate::jwt;
use crate::state::{persist_refresh_live, prune_expired, RefreshFamily, SharedState};

/// Run a request whose caller is proven. The caller rides in the request extensions for the
/// handlers that filter by it, and guest mode checks it against its table first.
async fn admit(state: &SharedState, caller: Caller, mut request: Request, next: Next) -> Response {
    request.extensions_mut().insert(caller);
    if state.env_config.guest_mode {
        guest_access::enforce(caller, request, next).await
    } else {
        next.run(request).await
    }
}

fn client_role(state: &SharedState, headers: &HeaderMap, request: &Request) -> Option<Role> {
    strongest_credential(headers, request.uri(), &state.client_keys).map(|credential| credential.role)
}

pub async fn auth_middleware(
    State(state): State<SharedState>,
    headers: HeaderMap,
    request: Request,
    next: Next,
) -> Response {
    if request.method() == axum::http::Method::OPTIONS {
        return next.run(request).await;
    }

    if let Some(role) = client_role(&state, &headers, &request) {
        return admit(&state, role.into(), request, next).await;
    }

    let path = request.uri().path().to_string();
    tracing::warn!(path = %path, "client auth failed");
    (
        StatusCode::UNAUTHORIZED,
        Json(serde_json::json!({"error": "unauthorized"})),
    )
        .into_response()
}

/// Requires the agent's own token via X-Agent-Token header.
/// The agent name is extracted from the path `/agents/{name}/...`.
pub async fn auth_middleware_agent_token(
    State(state): State<SharedState>,
    headers: HeaderMap,
    request: Request,
    next: Next,
) -> Response {
    if request.method() == axum::http::Method::OPTIONS {
        return next.run(request).await;
    }

    let path = request.uri().path().to_string();
    let Some(agent_name) = extract_agent_name(&path) else {
        tracing::warn!(path = %path, reason = "path-missing-agent-name", "agent token auth failed");
        return unauthorized();
    };

    if check_agent_token(&headers, &agent_name, &state, &path) {
        return admit(&state, Caller::Agent, request, next).await;
    }
    // A guest holds a valid credential, so the answer is the table's refusal, never a 401.
    if client_role(&state, &headers, &request) == Some(Role::Guest) {
        return admit(&state, Caller::Guest, request, next).await;
    }
    unauthorized()
}

/// Accepts either the API key (Authorization: Bearer / ?token=) or the agent's
/// own X-Agent-Token. Used for read-only routes the web/CLI clients and the
/// agent itself both want to call.
pub async fn auth_middleware_api_or_agent_token(
    State(state): State<SharedState>,
    headers: HeaderMap,
    request: Request,
    next: Next,
) -> Response {
    if request.method() == axum::http::Method::OPTIONS {
        return next.run(request).await;
    }

    if let Some(role) = client_role(&state, &headers, &request) {
        return admit(&state, role.into(), request, next).await;
    }

    let path = request.uri().path().to_string();
    if let Some(agent_name) = extract_agent_name(&path) {
        if check_agent_token(&headers, &agent_name, &state, &path) {
            return admit(&state, Caller::Agent, request, next).await;
        }
    }
    tracing::warn!(path = %path, "client auth failed (neither api-key nor agent-token accepted)");
    unauthorized()
}

/// Accepts either the API key or a valid `X-Agent-Token` belonging to any agent on this
/// host. Gateway-scoped routes (`/version`, `/gateway/...`) have no agent name in the
/// path to scope a token to: the token proves the caller is one of this host's agents,
/// the right tier for host-global reads and the self-update action.
pub async fn auth_middleware_api_or_any_agent_token(
    State(state): State<SharedState>,
    headers: HeaderMap,
    request: Request,
    next: Next,
) -> Response {
    if request.method() == axum::http::Method::OPTIONS {
        return next.run(request).await;
    }

    if let Some(role) = client_role(&state, &headers, &request) {
        return admit(&state, role.into(), request, next).await;
    }

    if let Some(provided) = headers.get("x-agent-token").and_then(|v| v.to_str().ok()) {
        if any_agent_token_matches(provided, &state.env_config.agents_dir) {
            return admit(&state, Caller::Agent, request, next).await;
        }
    }
    let path = request.uri().path().to_string();
    tracing::warn!(path = %path, "client auth failed (neither api-key nor any agent-token accepted)");
    unauthorized()
}

/// True when the provided token matches the `AGENT_TOKEN` of any agent env file on this host.
fn any_agent_token_matches(provided: &str, agents_dir: &std::path::Path) -> bool {
    crate::docker::env_file_names(agents_dir).iter().any(|name| {
        let (_, expected) = crate::docker::read_agent_port_and_token(name, agents_dir);
        expected.is_some_and(|expected| expected == provided)
    })
}

fn check_agent_token(
    headers: &HeaderMap,
    agent_name: &str,
    state: &SharedState,
    path: &str,
) -> bool {
    let Some(provided) = headers.get("x-agent-token").and_then(|v| v.to_str().ok()) else {
        tracing::warn!(path = %path, agent = %agent_name, reason = "header-missing", "agent token auth failed");
        return false;
    };

    let (_, expected) =
        crate::docker::read_agent_port_and_token(agent_name, &state.env_config.agents_dir);
    let Some(expected) = expected else {
        tracing::warn!(
            path = %path,
            agent = %agent_name,
            reason = "env-file-missing-or-no-token",
            agents_dir = %state.env_config.agents_dir.display(),
            "agent token auth failed",
        );
        return false;
    };

    if provided == expected {
        return true;
    }

    tracing::warn!(
        path = %path,
        agent = %agent_name,
        reason = "token-mismatch",
        provided_fp = %token_fingerprint(provided),
        expected_fp = %token_fingerprint(&expected),
        provided_len = provided.len(),
        expected_len = expected.len(),
        "agent token auth failed",
    );
    false
}

fn unauthorized() -> Response {
    (StatusCode::UNAUTHORIZED, Json(serde_json::json!({
        "error": "unauthorized — pass X-Agent-Token header with the AGENT_TOKEN from the agent's environment"
    }))).into_response()
}

/// Short, non-reversible fingerprint of a token for diagnostic logs.
/// Returns the first 6 hex chars of its SHA-256 — enough to tell two tokens
/// apart without leaking the secret itself.
fn token_fingerprint(token: &str) -> String {
    let digest = ring::digest::digest(&ring::digest::SHA256, token.as_bytes());
    hex::encode(&digest.as_ref()[..3])
}

/// The two carriers a client credential rides in (`presented_tokens` reads them, the agent
/// proxy removes the values that are the gateway's own before forwarding): the
/// `Authorization` header and the `?token=` pair.
pub(crate) const CLIENT_CREDENTIAL_HEADER: &str = "authorization";
pub(crate) const CLIENT_CREDENTIAL_QUERY_PREFIX: &str = "token=";

/// The bearer value of the `Authorization` header, when it carries one.
pub(crate) fn presented_bearer(headers: &HeaderMap) -> Option<&str> {
    headers
        .get(CLIENT_CREDENTIAL_HEADER)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
}

/// Every credential the request presents: the Bearer header and each `?token=` query pair.
/// One place enumerates them so each carrier is checked identically.
pub(crate) fn presented_tokens<'req>(
    headers: &'req HeaderMap,
    uri: &'req axum::http::Uri,
) -> impl Iterator<Item = &'req str> {
    let query = uri.query().into_iter().flat_map(|query| {
        query
            .split('&')
            .filter_map(|pair| pair.strip_prefix(CLIENT_CREDENTIAL_QUERY_PREFIX))
    });
    presented_bearer(headers).into_iter().chain(query)
}

/// A client credential that verifies: what it proves, and the key that proved it.
pub(crate) struct Credential<'a> {
    pub(crate) role: Role,
    pub(crate) token: &'a str,
    pub(crate) key: &'a str,
}

/// The strongest credential the request presents, the first one of equals.
pub(crate) fn strongest_credential<'a>(
    headers: &'a HeaderMap,
    uri: &'a axum::http::Uri,
    keys: &'a ClientKeys,
) -> Option<Credential<'a>> {
    presented_tokens(headers, uri)
        .filter_map(|token| verify_credential(token, keys))
        .min_by_key(|credential| std::cmp::Reverse(credential.role))
}

/// The role of a token is the key that verifies it, never a claim inside it.
fn verify_credential<'a>(token: &'a str, keys: &'a ClientKeys) -> Option<Credential<'a>> {
    keys.by_role()
        .find(|(_, key)| verify_token(token, key))
        .map(|(role, key)| Credential { role, token, key })
}

/// The presented tokens that are the gateway's own: the client keys and access tokens minted
/// from them, the user's tier that opens every agent. The proxy removes exactly these before
/// forwarding, so that tier never lands in a container, and forwards every other value
/// untouched: a service key is the agent's own, minted for that service, and a third party's
/// bearer is the service's to verify. Owned, so the caller can drop the request's borrow
/// and rewrite it.
pub(crate) fn gateway_credentials(
    headers: &HeaderMap,
    uri: &axum::http::Uri,
    client_keys: &ClientKeys,
) -> Vec<String> {
    presented_tokens(headers, uri)
        .filter(|token| verify_credential(token, client_keys).is_some())
        .map(str::to_owned)
        .collect()
}

/// The agent proxy's authorization decision, in one place. A public service is open; the
/// client key or an access token opens anything; otherwise the request needs a live service
/// key for exactly this agent and service. A key is never accepted on the raw-agent-port
/// fallback (`service` is `None`), which is the only path carrying the injected agent
/// token to the agent's own API. Pure and total, so the whole table is unit-testable.
fn authorizes(
    presented: &[&str],
    client_keys: &ClientKeys,
    agent: &str,
    service_name: &str,
    service: Option<&crate::settings::ServiceEntry>,
    keys: &crate::service_keys::ServiceKeyStore,
    now: u64,
) -> bool {
    if service.is_some_and(|entry| entry.public) {
        return true;
    }
    if presented
        .iter()
        .any(|&token| verify_credential(token, client_keys).is_some())
    {
        return true;
    }
    if service.is_none() {
        return false;
    }
    presented
        .iter()
        .any(|&token| keys.accepts(agent, service_name, token, now))
}

/// Read the key store and the clock, then apply `authorizes`.
pub(crate) async fn proxy_authorized(
    state: &SharedState,
    headers: &HeaderMap,
    uri: &axum::http::Uri,
    agent: &str,
    service_name: &str,
    service: Option<&crate::settings::ServiceEntry>,
) -> bool {
    let presented: Vec<&str> = presented_tokens(headers, uri).collect();
    let now = crate::time_utils::now_epoch_secs();
    let keys = state.service_keys.read().await;
    authorizes(
        &presented,
        &state.client_keys,
        agent,
        service_name,
        service,
        &keys,
        now,
    )
}

/// The segment must pass `validate_name`, so a malformed one never names an env file to read.
fn extract_agent_name(path: &str) -> Option<String> {
    let parts: Vec<&str> = path.trim_start_matches('/').split('/').collect();
    if parts.len() >= 2 && parts[0] == "agents" && crate::docker::validate_name(parts[1]).is_ok() {
        Some(parts[1].to_string())
    } else {
        None
    }
}

/// Constant-time byte comparison so a mismatched raw API key can't be brute-forced
/// via response-timing (the key never rotates and gates the tunnel-exposed listener).
fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |diff, (x, y)| diff | (x ^ y)) == 0
}

/// Accept the raw key or a JWT access token signed with it.
pub(crate) fn verify_token(token: &str, api_key: &str) -> bool {
    if constant_time_eq(token.as_bytes(), api_key.as_bytes()) {
        return true;
    }
    if token.contains('.') {
        return jwt::validate_token(api_key, token, "access").is_ok();
    }
    false
}

// --- Session endpoints ---

/// The most logins one role keeps; each app install holds one.
const SESSIONS_PER_ROLE_MAX: usize = 1000;

#[derive(Deserialize)]
pub struct SessionRequest {
    api_key: String,
}

#[derive(Serialize)]
pub struct SessionResponse {
    access_token: String,
    refresh_token: String,
    expires_in: u64,
}

#[derive(Deserialize)]
pub struct RefreshRequest {
    refresh_token: String,
}

/// 16 random bytes as hex — a refresh-token id or family id.
fn rand_id() -> String {
    hex::encode(rand::random::<[u8; 16]>())
}

/// Start a new family; returns `(jti, fam)` to mint the first refresh token with.
/// Pure (no I/O/lock) so it's unit-testable; the async wrapper locks + persists.
///
/// Past the limit the role's least recently used family goes, so no guest can end a session of the
/// operator.
fn register_family(map: &mut HashMap<String, RefreshFamily>, now: u64, role: Role) -> (String, String) {
    prune_expired(map, now);
    let guest = role == Role::Guest;
    let same_role = map.iter().filter(|(_, family)| family.guest == guest);
    if same_role.clone().count() >= SESSIONS_PER_ROLE_MAX {
        let oldest = same_role.min_by_key(|(_, family)| family.exp).map(|(id, _)| id.clone());
        oldest.and_then(|id| map.remove(&id));
    }
    let (jti, fam) = (rand_id(), rand_id());
    map.insert(
        fam.clone(),
        RefreshFamily {
            live: jti.clone(),
            prev: None,
            exp: now + jwt::REFRESH_TOKEN_TTL,
            guest,
        },
    );
    (jti, fam)
}

/// Rotate a presented refresh token (RFC 9700 §2.2.2/§4.14). Returns the `(jti, fam)`
/// to mint the next token with, or None to reject. Pure (testable):
///   - jti == family.live: advance (prev := old live, live := new), return the new jti.
///   - jti == family.prev: a retry of the just-superseded token — return the CURRENT
///     live jti again WITHOUT advancing (idempotent, no revoke).
///   - anything else for a known family: reuse/replay → REVOKE the whole family.
///   - unknown/expired/legacy (no jti/fam): None (nothing to revoke).
fn rotate(
    map: &mut HashMap<String, RefreshFamily>,
    claims: &jwt::Claims,
    now: u64,
) -> Option<(String, String)> {
    prune_expired(map, now);
    let jti = claims.jti.as_deref()?;
    let fam = claims.fam.as_deref()?;
    // Snapshot the small strings so we don't hold a borrow across the mutation.
    let (live, prev) = map.get(fam).map(|f| (f.live.clone(), f.prev.clone()))?;
    if live == jti {
        let new_jti = rand_id();
        let f = map.get_mut(fam).expect("family present");
        f.prev = Some(std::mem::replace(&mut f.live, new_jti.clone()));
        f.exp = now + jwt::REFRESH_TOKEN_TTL; // slide the idle window
        Some((new_jti, fam.to_string()))
    } else if prev.as_deref() == Some(jti) {
        // Retry grace: re-mint current, don't advance. Slide too — the re-minted
        // token's own exp is now + TTL, so the family must outlive it.
        map.get_mut(fam).expect("family present").exp = now + jwt::REFRESH_TOKEN_TTL;
        Some((live, fam.to_string()))
    } else {
        map.remove(fam); // reuse/replay → revoke the family
        None
    }
}

/// Lock + register a new family, then persist. Returns `(jti, fam)`.
async fn register_refresh_family(state: &SharedState, role: Role) -> (String, String) {
    let now = crate::time_utils::now_epoch_secs();
    let mut map = state.refresh_live.lock().await;
    let res = register_family(&mut map, now, role);
    persist_refresh_live(&state.env_config.config_dir, &map).await;
    res
}

/// Lock + rotate, then persist. None → reject the refresh.
async fn rotate_refresh(state: &SharedState, claims: &jwt::Claims) -> Option<(String, String)> {
    let now = crate::time_utils::now_epoch_secs();
    let mut map = state.refresh_live.lock().await;
    let res = rotate(&mut map, claims, now);
    persist_refresh_live(&state.env_config.config_dir, &map).await;
    res
}

/// Build a session response minting a fresh access token + the next rotating
/// refresh token for `(jti, fam)`.
fn session_response(api_key: &str, jti: &str, fam: &str) -> SessionResponse {
    SessionResponse {
        access_token: jwt::create_token(api_key, "access", jwt::ACCESS_TOKEN_TTL),
        refresh_token: jwt::create_refresh_token(api_key, jti, fam),
        expires_in: jwt::ACCESS_TOKEN_TTL,
    }
}

type SessionError = (StatusCode, Json<serde_json::Value>);

/// The host of a `host[:port]`, normalized so that two spellings of one host compare equal.
pub(crate) fn host_of(authority: &str) -> String {
    let host = match authority.rsplit_once(':') {
        Some((host, port)) if port.bytes().all(|byte| byte.is_ascii_digit()) => host,
        _ => authority,
    };
    host.trim_end_matches('.').to_ascii_lowercase()
}

fn url_host(url: &str) -> Option<String> {
    let uri = url.parse::<axum::http::Uri>().ok()?;
    uri.authority().map(|authority| host_of(authority.host()))
}

pub(crate) fn public_urls(env_config: &crate::docker::AgentEnvConfig) -> [Option<&str>; 2] {
    [env_config.vestad_tunnel.as_deref(), env_config.vestad_lan_url.as_deref()]
}

/// Every host this gateway is known by for one request: the one the client named and the public ones.
pub(crate) fn own_hosts(headers: &HeaderMap, uri: &axum::http::Uri, public_urls: &[Option<&str>]) -> Vec<String> {
    let request_host = headers
        .get(axum::http::header::HOST)
        .and_then(|host| host.to_str().ok())
        .map(host_of);
    request_host
        .into_iter()
        .chain(uri.authority().map(|authority| host_of(authority.host())))
        .chain(public_urls.iter().flatten().filter_map(|url| url_host(url)))
        .collect()
}

/// Whether a page this gateway serves sent the request, read from the `Origin` that a browser
/// always sends with a POST and a page cannot change. One that names no host counts as such a page.
fn from_own_page(headers: &HeaderMap, uri: &axum::http::Uri, public_urls: &[Option<&str>]) -> bool {
    let own_hosts = own_hosts(headers, uri, public_urls);
    headers
        .get_all(axum::http::header::ORIGIN)
        .iter()
        .any(|origin| match origin.to_str().ok().and_then(origin_host) {
            Some(host) => own_hosts.contains(&host),
            None => true,
        })
}

/// The host an `Origin` names, `None` for `null` and for text that is no origin.
fn origin_host(origin: &str) -> Option<String> {
    let (_, authority) = origin.split_once("://")?;
    Some(host_of(authority)).filter(|host| !host.is_empty())
}

/// The check every mint route makes before it issues a token. In guest mode an operator session
/// never starts in a page of this gateway: other pages of that origin are written by agents, and
/// they can read what the web app stores.
fn check_session_origin(
    state: &SharedState,
    role: Role,
    headers: &HeaderMap,
    uri: &axum::http::Uri,
) -> Result<(), SessionError> {
    if state.env_config.guest_mode
        && role == Role::Operator
        && from_own_page(headers, uri, &public_urls(&state.env_config))
    {
        tracing::warn!("refused an operator session in a page of this gateway");
        return Err(guest_access::operator_page_refusal());
    }
    Ok(())
}

pub async fn create_session_handler(
    State(state): State<SharedState>,
    headers: HeaderMap,
    uri: axum::http::Uri,
    Json(body): Json<SessionRequest>,
) -> Result<Json<SessionResponse>, SessionError> {
    let Some((role, key)) = state
        .client_keys
        .by_role()
        .find(|(_, key)| constant_time_eq(body.api_key.as_bytes(), key.as_bytes()))
    else {
        tracing::warn!("client session auth failed: invalid API key");
        return Err(crate::state::err_response(StatusCode::UNAUTHORIZED, "invalid API key"));
    };
    check_session_origin(&state, role, &headers, &uri)?;

    tracing::info!("client connected (new session)");
    let (jti, fam) = register_refresh_family(&state, role).await;
    Ok(Json(session_response(key, &jti, &fam)))
}

/// `POST /auth/exchange` — runs behind `auth_middleware`, so the caller already
/// proved a valid access token (or `api_key`). Used by the hosted (vesta.run) native
/// apps: after the OAuth handoff they hold a control-plane-minted access token, and
/// exchange it here for a REGISTERED rotating refresh token. vestad never mints a
/// refresh token for an unauthenticated caller, and the control plane never mints a
/// (non-rotating) refresh token at all.
pub async fn exchange_session_handler(
    State(state): State<SharedState>,
    headers: HeaderMap,
    uri: axum::http::Uri,
) -> Result<Json<SessionResponse>, SessionError> {
    let Some(credential) = strongest_credential(&headers, &uri, &state.client_keys) else {
        return Err(crate::state::err_response(StatusCode::UNAUTHORIZED, "unauthorized"));
    };
    check_session_origin(&state, credential.role, &headers, &uri)?;
    tracing::info!("issued a rotating refresh token (hosted exchange)");
    let (jti, fam) = register_refresh_family(&state, credential.role).await;
    Ok(Json(session_response(credential.key, &jti, &fam)))
}

/// The claims of a refresh token with the key that signed it, or the operator key's answer when
/// neither did.
fn verify_refresh<'a>(
    token: &str,
    keys: &'a ClientKeys,
) -> Result<(Role, &'a str, jwt::Claims), String> {
    let mut first_error = None;
    for (role, key) in keys.by_role() {
        match jwt::validate_token(key, token, "refresh") {
            Ok(claims) => return Ok((role, key, claims)),
            Err(error) => {
                first_error.get_or_insert(error.to_string());
            }
        }
    }
    Err(first_error.unwrap_or_default())
}

/// Mints with the key that signed the presented token, so a session keeps its role for life.
pub async fn refresh_session_handler(
    State(state): State<SharedState>,
    headers: HeaderMap,
    uri: axum::http::Uri,
    Json(body): Json<RefreshRequest>,
) -> Result<Json<SessionResponse>, SessionError> {
    let (role, key, claims) = verify_refresh(&body.refresh_token, &state.client_keys)
        .map_err(|error| crate::state::err_response(StatusCode::UNAUTHORIZED, &error))?;
    // Before the rotation: a refused request must not use up the token.
    check_session_origin(&state, role, &headers, &uri)?;

    match rotate_refresh(&state, &claims).await {
        Some((jti, fam)) => Ok(Json(session_response(key, &jti, &fam))),
        None => Err(crate::state::err_response(
            StatusCode::UNAUTHORIZED,
            "refresh token revoked or reused",
        )),
    }
}

#[cfg(test)]
mod agent_name_extraction {
    use super::extract_agent_name;

    #[test]
    fn agent_paths_self_scope_and_daemon_paths_do_not() {
        assert_eq!(
            extract_agent_name("/agents/alpha/account-token").as_deref(),
            Some("alpha")
        );
        // Daemon-level Vesta Cloud pairing paths carry no agent name; they ride
        // the any-agent-token tier instead of the self-scoped one.
        assert_eq!(extract_agent_name("/vesta-cloud/pair"), None);
        assert_eq!(extract_agent_name("/health"), None);
        assert_eq!(extract_agent_name("/agents"), None);
    }

    #[test]
    fn malformed_segments_name_no_agent_and_so_no_env_file() {
        for segment in ["..", "Alpha", "a%2Fb", "-bad", "alpha.env", ""] {
            assert_eq!(
                extract_agent_name(&format!("/agents/{segment}/status")),
                None,
                "segment: {segment:?}"
            );
        }
    }
}

#[cfg(test)]
mod refresh_rotation_tests {
    use super::*;

    const NOW: u64 = 1_000_000;

    fn refresh_claims(jti: &str, fam: &str) -> jwt::Claims {
        jwt::Claims {
            sub: "vesta-app".into(),
            typ: "refresh".into(),
            iat: NOW,
            exp: NOW + jwt::REFRESH_TOKEN_TTL,
            jti: Some(jti.into()),
            fam: Some(fam.into()),
        }
    }

    #[test]
    fn a_role_at_its_limit_loses_its_oldest_login_and_never_one_of_the_other() {
        let mut map = HashMap::new();
        let (_, operator) = register_family(&mut map, NOW, Role::Operator);
        let (_, first) = register_family(&mut map, NOW + 1, Role::Guest);
        let (_, second) = register_family(&mut map, NOW + 2, Role::Guest);
        for _ in 0..SESSIONS_PER_ROLE_MAX - 1 {
            register_family(&mut map, NOW + 3, Role::Guest);
        }
        assert_eq!(map.len(), SESSIONS_PER_ROLE_MAX + 1);
        assert!(map.contains_key(&operator) && map.contains_key(&second) && !map.contains_key(&first));
    }

    #[test]
    fn happy_path_chains_indefinitely() {
        let mut map = HashMap::new();
        let (mut jti, fam) = register_family(&mut map, NOW, Role::Operator);
        for _ in 0..5 {
            let (next, f) =
                rotate(&mut map, &refresh_claims(&jti, &fam), NOW).expect("live rotates");
            assert_eq!(f, fam);
            assert_ne!(next, jti);
            jti = next;
        }
        // One family, updated in place — the map does not grow per rotation.
        assert_eq!(map.len(), 1);
    }

    #[test]
    fn retry_of_the_prev_token_is_idempotent_grace() {
        let mut map = HashMap::new();
        let (jti0, fam) = register_family(&mut map, NOW, Role::Operator);
        let (jti1, _) = rotate(&mut map, &refresh_claims(&jti0, &fam), NOW).expect("0->1");
        // A retry presenting the just-superseded jti0 returns the CURRENT live (jti1)
        // WITHOUT advancing or revoking — a dropped-response retry isn't a logout.
        let (again, _) = rotate(&mut map, &refresh_claims(&jti0, &fam), NOW).expect("grace");
        assert_eq!(again, jti1);
        assert_eq!(map.len(), 1);
        // jti1 still rotates normally afterward.
        assert!(rotate(&mut map, &refresh_claims(&jti1, &fam), NOW).is_some());
    }

    #[test]
    fn reuse_of_a_two_step_old_token_revokes_the_family() {
        let mut map = HashMap::new();
        let (jti0, fam) = register_family(&mut map, NOW, Role::Operator);
        let (jti1, _) = rotate(&mut map, &refresh_claims(&jti0, &fam), NOW).expect("0->1");
        let (jti2, _) = rotate(&mut map, &refresh_claims(&jti1, &fam), NOW).expect("1->2");
        // jti0 is now two steps back (neither live=jti2 nor prev=jti1) → reuse → revoke.
        assert!(rotate(&mut map, &refresh_claims(&jti0, &fam), NOW).is_none());
        assert!(map.is_empty());
        // The whole chain is dead, including what was live.
        assert!(rotate(&mut map, &refresh_claims(&jti2, &fam), NOW).is_none());
    }

    #[test]
    fn legacy_token_without_jti_is_rejected() {
        let mut map = HashMap::new();
        let claims = jwt::Claims {
            sub: "vesta-app".into(),
            typ: "refresh".into(),
            iat: NOW,
            exp: NOW + 1,
            jti: None,
            fam: None,
        };
        assert!(rotate(&mut map, &claims, NOW).is_none());
    }

    #[test]
    fn unknown_family_is_rejected_without_panicking() {
        let mut map = HashMap::new();
        assert!(rotate(&mut map, &refresh_claims("nope", "nofam"), NOW).is_none());
    }

    #[test]
    fn rotation_slides_the_family_expiry() {
        let mut map = HashMap::new();
        let (jti0, fam) = register_family(&mut map, NOW, Role::Operator);
        // Rotate just before the original expiry...
        let almost_expired = NOW + jwt::REFRESH_TOKEN_TTL - 1;
        let (jti1, _) =
            rotate(&mut map, &refresh_claims(&jti0, &fam), almost_expired).expect("live rotates");
        // ...and the family survives past it: the expiry is an idle window, not
        // an absolute clock started at login.
        let past_original_expiry = NOW + jwt::REFRESH_TOKEN_TTL + 1;
        assert!(rotate(&mut map, &refresh_claims(&jti1, &fam), past_original_expiry).is_some());
    }

    #[test]
    fn retry_grace_slides_the_family_expiry() {
        let mut map = HashMap::new();
        let (jti0, fam) = register_family(&mut map, NOW, Role::Operator);
        let _ = rotate(&mut map, &refresh_claims(&jti0, &fam), NOW).expect("0->1");
        // A grace retry of jti0 just before expiry re-mints the live token, whose
        // own exp is now + TTL — the family must slide to outlive it.
        let almost_expired = NOW + jwt::REFRESH_TOKEN_TTL - 1;
        let (live, _) =
            rotate(&mut map, &refresh_claims(&jti0, &fam), almost_expired).expect("grace");
        let past_original_expiry = NOW + jwt::REFRESH_TOKEN_TTL + 1;
        assert!(rotate(&mut map, &refresh_claims(&live, &fam), past_original_expiry).is_some());
    }

    #[test]
    fn expired_family_is_pruned_and_rejected() {
        let mut map = HashMap::new();
        let (jti, fam) = register_family(&mut map, NOW, Role::Operator);
        let later = NOW + jwt::REFRESH_TOKEN_TTL + 1; // past the family exp
        assert!(rotate(&mut map, &refresh_claims(&jti, &fam), later).is_none());
        assert!(map.is_empty()); // pruned
    }

    #[test]
    fn two_families_are_independent() {
        let mut map = HashMap::new();
        let (a0, fam_a) = register_family(&mut map, NOW, Role::Operator);
        let (b0, fam_b) = register_family(&mut map, NOW, Role::Operator);
        let (a1, _) = rotate(&mut map, &refresh_claims(&a0, &fam_a), NOW).unwrap();
        let _ = rotate(&mut map, &refresh_claims(&a1, &fam_a), NOW).unwrap();
        // Reuse a two-steps-old A token → revokes family A only.
        assert!(rotate(&mut map, &refresh_claims(&a0, &fam_a), NOW).is_none());
        assert!(rotate(&mut map, &refresh_claims(&b0, &fam_b), NOW).is_some());
    }
}

#[cfg(test)]
mod verify_token_tests {
    use super::verify_token;

    #[test]
    fn matching_key_verifies() {
        assert!(verify_token("the-api-key", "the-api-key"));
    }

    #[test]
    fn same_length_non_matching_key_does_not_verify() {
        assert!(!verify_token("the-api-kex", "the-api-key"));
    }
}

#[cfg(test)]
mod any_agent_token_tests {
    use super::any_agent_token_matches;

    #[test]
    fn matches_the_token_of_any_agent_env_file() {
        let tmp = tempfile::tempdir().expect("tempdir");
        std::fs::write(
            tmp.path().join("alpha.env"),
            "WS_PORT=4001\nAGENT_TOKEN=tok-alpha\n",
        )
        .expect("write alpha env");
        std::fs::write(
            tmp.path().join("beta.env"),
            "export WS_PORT=4002\nexport AGENT_TOKEN=tok-beta\n",
        )
        .expect("write beta env");
        assert!(any_agent_token_matches("tok-alpha", tmp.path()));
        assert!(any_agent_token_matches("tok-beta", tmp.path()));
    }

    #[test]
    fn rejects_an_unknown_token() {
        let tmp = tempfile::tempdir().expect("tempdir");
        std::fs::write(
            tmp.path().join("alpha.env"),
            "WS_PORT=4001\nAGENT_TOKEN=tok-alpha\n",
        )
        .expect("write alpha env");
        assert!(!any_agent_token_matches("tok-other", tmp.path()));
    }

    #[test]
    fn rejects_when_no_agents_exist() {
        let tmp = tempfile::tempdir().expect("tempdir");
        assert!(!any_agent_token_matches("tok-alpha", tmp.path()));
    }
}

#[cfg(test)]
mod presented_tokens_tests {
    use super::presented_tokens;
    use axum::http::{HeaderMap, HeaderValue, Uri};

    fn bearer(token: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        let value = HeaderValue::from_str(&format!("Bearer {token}")).expect("ascii header");
        headers.insert("authorization", value);
        headers
    }

    #[test]
    fn enumerates_the_bearer_header_and_every_token_query_pair() {
        let uri = Uri::from_static("/agents/alpha/tasks/tasks?token=first&lang=en&token=second");
        let headers = bearer("from-header");
        let found: Vec<&str> = presented_tokens(&headers, &uri).collect();
        assert_eq!(found, vec!["from-header", "first", "second"]);
    }

    #[test]
    fn yields_nothing_when_no_credential_is_presented() {
        let uri = Uri::from_static("/agents/alpha/tasks/tasks");
        assert_eq!(presented_tokens(&HeaderMap::new(), &uri).count(), 0);
    }
}

/// One row per security claim `authorizes` makes. Each `assert` is a claim that would be an
/// escalation if it flipped, so the rows are deliberately not collapsed into a loop.
#[cfg(test)]
mod authorization_table {
    use super::{authorizes, gateway_credentials, presented_tokens};
    use crate::guest_mode::ClientKeys;
    use crate::jwt;
    use crate::service_keys::ServiceKeyStore;
    use crate::settings::ServiceEntry;
    use axum::http::{HeaderMap, HeaderValue, Uri};

    const API_KEY: &str = "the-api-key";
    const NOW: u64 = 1_800_000_000;
    const AGENT: &str = "alpha";
    const SERVICE: &str = "dashboard";
    const PRIVATE: ServiceEntry = ServiceEntry {
        port: 9000,
        public: false,
    };
    const PUBLIC: ServiceEntry = ServiceEntry {
        port: 9001,
        public: true,
    };

    fn client_keys() -> ClientKeys {
        ClientKeys { operator: API_KEY.into(), guest: None }
    }

    /// A store holding one live key for `(alpha, dashboard)`, plus that key's secret.
    fn store_with_live_key() -> (ServiceKeyStore, String) {
        let mut store = ServiceKeyStore::default();
        let (_, secret) = store.mint(AGENT, SERVICE, None, Some(NOW + 600), NOW);
        (store, secret)
    }

    /// The decision for a request to the private `(alpha, dashboard)` service.
    fn opens_private(presented: &[&str], keys: &ServiceKeyStore) -> bool {
        authorizes(presented, &client_keys(), AGENT, SERVICE, Some(&PRIVATE), keys, NOW)
    }

    /// The proxy removes the gateway's own credentials and forwards every other value, so the
    /// selection must be exactly the api key and an access token: a service key is the
    /// agent's own and a third party's token is the service's to verify.
    #[test]
    fn only_the_api_key_and_an_access_token_are_gateway_credentials() {
        let (_, secret) = store_with_live_key();
        let access = jwt::create_token(API_KEY, "access", jwt::ACCESS_TOKEN_TTL);
        let uri =
            format!("/agents/alpha/dashboard/?token={API_KEY}&token=third-party&token={access}")
                .parse::<Uri>()
                .expect("uri");
        let mut headers = HeaderMap::new();
        headers.insert(
            "authorization",
            HeaderValue::from_str(&format!("Bearer {secret}")).expect("ascii header"),
        );
        assert_eq!(
            gateway_credentials(&headers, &uri, &client_keys()),
            vec![API_KEY.to_string(), access]
        );
    }

    #[test]
    fn a_public_service_opens_with_no_credential_at_all() {
        let keys = ServiceKeyStore::default();
        assert!(authorizes(
            &[],
            &client_keys(),
            AGENT,
            SERVICE,
            Some(&PUBLIC),
            &keys,
            NOW
        ));
    }

    #[test]
    fn the_raw_api_key_opens_a_private_registered_service() {
        let keys = ServiceKeyStore::default();
        assert!(opens_private(&[API_KEY], &keys));
    }

    #[test]
    fn an_access_jwt_opens_a_private_registered_service() {
        let keys = ServiceKeyStore::default();
        let access = jwt::create_token(API_KEY, "access", jwt::ACCESS_TOKEN_TTL);
        assert!(opens_private(&[access.as_str()], &keys));
    }

    #[test]
    fn a_live_key_opens_its_own_service_through_the_bearer_header() {
        let (keys, secret) = store_with_live_key();
        let mut headers = HeaderMap::new();
        let value = HeaderValue::from_str(&format!("Bearer {secret}")).expect("ascii header");
        headers.insert("authorization", value);
        let uri = Uri::from_static("/agents/alpha/dashboard/");
        let presented: Vec<&str> = presented_tokens(&headers, &uri).collect();
        assert!(opens_private(&presented, &keys));
    }

    #[test]
    fn a_live_key_opens_its_own_service_through_the_token_query_param() {
        let (keys, secret) = store_with_live_key();
        let uri: Uri = format!("/agents/alpha/dashboard/?token={secret}")
            .parse()
            .expect("valid uri");
        let headers = HeaderMap::new();
        let presented: Vec<&str> = presented_tokens(&headers, &uri).collect();
        assert!(opens_private(&presented, &keys));
    }

    #[test]
    fn a_key_for_another_agent_is_refused() {
        let (keys, secret) = store_with_live_key();
        assert!(!authorizes(
            &[secret.as_str()],
            &client_keys(),
            "beta",
            SERVICE,
            Some(&PRIVATE),
            &keys,
            NOW
        ));
    }

    #[test]
    fn a_key_for_another_service_on_the_same_agent_is_refused() {
        let (keys, secret) = store_with_live_key();
        assert!(!authorizes(
            &[secret.as_str()],
            &client_keys(),
            AGENT,
            "voice",
            Some(&PRIVATE),
            &keys,
            NOW
        ));
    }

    /// No registered service matched, so this is the raw-agent-port fallback, the one path
    /// that injects `X-Agent-Token` for the agent's own privileged API. A key must not reach
    /// it, while the api key still must.
    #[test]
    fn a_key_is_refused_when_no_registered_service_matched() {
        let (keys, secret) = store_with_live_key();
        assert!(!authorizes(
            &[secret.as_str()],
            &client_keys(),
            AGENT,
            SERVICE,
            None,
            &keys,
            NOW
        ));
        assert!(authorizes(&[API_KEY], &client_keys(), AGENT, SERVICE, None, &keys, NOW));
    }

    #[test]
    fn an_expired_key_is_refused() {
        let mut keys = ServiceKeyStore::default();
        let (_, secret) = keys.mint(AGENT, SERVICE, None, Some(NOW - 1), NOW);
        assert!(!opens_private(&[secret.as_str()], &keys));
    }

    #[test]
    fn a_bare_request_is_refused_on_a_private_registered_service() {
        let (keys, _) = store_with_live_key();
        assert!(!opens_private(&[], &keys));
        assert!(!opens_private(&["not-a-credential"], &keys));
    }
}

#[cfg(test)]
mod api_auth_tests {
    use super::strongest_credential;
    use crate::guest_mode::ClientKeys;
    use crate::service_keys::ServiceKeyStore;
    use axum::http::{HeaderMap, HeaderValue, Uri};

    const API_KEY: &str = "the-api-key";
    const NOW: u64 = 1_800_000_000;
    const NO_QUERY: &str = "/agents/alpha/dashboard/";

    fn has_valid_api_auth(headers: &HeaderMap, uri: &Uri, api_key: &str) -> bool {
        let keys = ClientKeys { operator: api_key.into(), guest: None };
        strongest_credential(headers, uri, &keys).is_some()
    }

    fn bearer(token: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        let value = HeaderValue::from_str(&format!("Bearer {token}")).expect("ascii header");
        headers.insert("authorization", value);
        headers
    }

    fn query_uri(token: &str) -> Uri {
        format!("{NO_QUERY}?token={token}")
            .parse()
            .expect("valid uri")
    }

    #[test]
    fn the_api_key_opens_a_route_through_either_carrier() {
        assert!(has_valid_api_auth(
            &bearer(API_KEY),
            &Uri::from_static(NO_QUERY),
            API_KEY
        ));
        assert!(has_valid_api_auth(
            &HeaderMap::new(),
            &query_uri(API_KEY),
            API_KEY
        ));
    }

    #[test]
    fn a_wrong_or_absent_token_is_refused_in_either_carrier() {
        let plain = Uri::from_static(NO_QUERY);
        assert!(!has_valid_api_auth(&bearer("not-the-key"), &plain, API_KEY));
        assert!(!has_valid_api_auth(
            &HeaderMap::new(),
            &query_uri("not-the-key"),
            API_KEY
        ));
        assert!(!has_valid_api_auth(&HeaderMap::new(), &plain, API_KEY));
    }

    /// Every api-key middleware (gateway admin, agent admin, `/sync`, the mint route
    /// itself) runs on `strongest_credential`. A service key opening none of them is what
    /// keeps a key scoped to its one service instead of becoming a gateway credential,
    /// so it must be refused in both carriers the proxy also reads it from.
    #[test]
    fn a_service_key_is_not_an_api_credential() {
        let mut store = ServiceKeyStore::default();
        let (_, secret) = store.mint("alpha", "dashboard", None, Some(NOW + 600), NOW);
        assert!(!has_valid_api_auth(
            &bearer(&secret),
            &Uri::from_static(NO_QUERY),
            API_KEY
        ));
        assert!(!has_valid_api_auth(
            &HeaderMap::new(),
            &query_uri(&secret),
            API_KEY
        ));
    }
}

#[cfg(test)]
mod role_tests {
    use super::*;
    use axum::http::Uri;

    fn keys() -> ClientKeys {
        ClientKeys { operator: "operator-key".into(), guest: Some("guest-key".into()) }
    }

    fn role_of(token: &str, keys: &ClientKeys) -> Option<Role> {
        verify_credential(token, keys).map(|credential| credential.role)
    }

    #[test]
    fn the_key_that_verifies_a_token_is_its_role() {
        let (operator, guest) = (
            jwt::create_token("operator-key", "access", 60),
            jwt::create_token("guest-key", "access", 60),
        );
        assert_eq!(role_of("operator-key", &keys()), Some(Role::Operator));
        assert_eq!(role_of(&operator, &keys()), Some(Role::Operator));
        assert_eq!(role_of("guest-key", &keys()), Some(Role::Guest));
        assert_eq!(role_of(&guest, &keys()), Some(Role::Guest));
        assert_eq!(role_of("other", &keys()), None);
        assert_eq!(role_of("", &keys()), None);
        assert_eq!(role_of(&jwt::create_refresh_token("guest-key", "a", "b"), &keys()), None);

        let mode_off = ClientKeys { guest: None, ..keys() };
        assert_eq!(role_of("guest-key", &mode_off), None);
        assert_eq!(role_of(&guest, &mode_off), None);
    }

    #[test]
    fn the_strongest_of_several_credentials_wins_and_the_first_of_equals() {
        let mut headers = HeaderMap::new();
        headers.insert("authorization", "Bearer guest-key".parse().expect("header"));
        let keys = keys();
        let strongest = |uri: &'static str| {
            let uri = Uri::from_static(uri);
            strongest_credential(&headers, &uri, &keys)
                .map(|credential| (credential.role, credential.token.to_string()))
        };
        assert_eq!(strongest("/sync"), Some((Role::Guest, "guest-key".into())));
        assert_eq!(strongest("/sync?token=operator-key"), Some((Role::Operator, "operator-key".into())));

        let access = jwt::create_token("guest-key", "access", 60);
        let uri: Uri = format!("/sync?token={access}").parse().expect("uri");
        let first = strongest_credential(&headers, &uri, &keys).expect("a credential");
        assert_eq!(first.token, "guest-key");
    }

    #[test]
    fn both_kinds_of_client_credential_are_removed_before_a_service_sees_the_request() {
        let guest = jwt::create_token("guest-key", "access", 60);
        let uri: Uri = format!("/agents/a/s/?token={guest}&token=theirs&token=operator-key")
            .parse()
            .expect("uri");
        let mut headers = HeaderMap::new();
        headers.insert("authorization", "Bearer guest-key".parse().expect("header"));
        assert_eq!(
            gateway_credentials(&headers, &uri, &keys()),
            vec!["guest-key".to_string(), guest, "operator-key".to_string()]
        );
    }

    #[test]
    fn a_page_of_this_gateway_is_known_by_its_origin() {
        const TUNNEL: Option<&str> = Some("https://calm-otter.example.com");
        const LAN: Option<&str> = Some("https://192.168.1.9:7860");
        let from = |origins: &[&'static str]| {
            let mut headers = HeaderMap::new();
            headers.insert("host", "Gate.example.com:7860".parse().expect("host"));
            for origin in origins {
                headers.append("origin", origin.parse().expect("origin"));
            }
            from_own_page(&headers, &Uri::from_static("/auth/session"), &[TUNNEL, LAN, None])
        };
        for own in [
            "null",
            "",
            "https://",
            "https://gate.example.com:7860",
            "https://GATE.example.com.",
            "http://gate.example.com",
            "https://calm-otter.example.com",
            "https://192.168.1.9:7860",
        ] {
            assert!(from(&[own]), "{own:?}");
        }
        for other in ["vesta://app", "https://elsewhere.example.com", "https://localhost:5173"] {
            assert!(!from(&[other]), "{other:?}");
        }
        assert!(!from(&[]), "a client that is no browser sends none");
        assert!(from(&["vesta://app", "null"]), "every value counts");
    }

    #[test]
    fn a_request_line_that_names_the_host_counts_as_the_host_header_does() {
        let mut headers = HeaderMap::new();
        headers.insert("origin", "https://[::1]:7860".parse().expect("origin"));
        assert!(from_own_page(&headers, &Uri::from_static("https://[::1]:7860/auth/session"), &[]));
        assert!(!from_own_page(&headers, &Uri::from_static("https://a.example/auth/session"), &[]));
    }
}
