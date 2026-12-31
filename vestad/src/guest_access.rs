//! What each caller may do and see while guest mode is on (see `guest_mode`): the one table that
//! owns it. A route that the table does not name is refused, so a new route stays closed to guests
//! and agents until someone lists it here. With the mode off nothing in this module runs.

use axum::body::{Body, Bytes};
use axum::extract::{MatchedPath, Request};
use axum::http::{HeaderMap, Method, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::{Map, Value};

use crate::guest_mode::Role;
use crate::state::err_response;

const REFUSAL: &str = "the operator of this gateway manages this";
const OPERATOR_REFUSAL: &str = "not available in guest mode";
const OPERATOR_SIGN_IN_REFUSAL: &str =
    "not available in guest mode; sign in from the host with a token from `claude setup-token`";
const OPERATOR_PAGE_REFUSAL: &str =
    "in guest mode the operator connects with the desktop or mobile app, not a browser";
const GUEST_FAILURE: &str = "the gateway could not do this, try again later";
/// A guest body is read whole to check its keys; the size axum's own `Json` extractor accepts.
const GUEST_BODY_MAX_BYTES: usize = 2 * 1024 * 1024;

/// The agent's own sign-in flows, which leave a credential in the container.
const PROVIDER_SETUP_ROUTE: &str = "/agents/{name}/providers/{*path}";

/// Who sent an authenticated request. The auth middlewares put it in the request extensions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Caller {
    Operator,
    Guest,
    Agent,
}

impl From<Role> for Caller {
    fn from(role: Role) -> Self {
        match role {
            Role::Operator => Self::Operator,
            Role::Guest => Self::Guest,
        }
    }
}

type Refusal = (StatusCode, Json<Value>);

/// A 403, never a 401: a client answers a 401 by refreshing its session, and the credential here
/// is valid.
pub(crate) fn refusal(caller: Caller) -> Refusal {
    let text = match caller {
        Caller::Operator => OPERATOR_REFUSAL,
        Caller::Guest | Caller::Agent => REFUSAL,
    };
    err_response(StatusCode::FORBIDDEN, text)
}

fn route_refusal(caller: Caller, route: Option<&str>) -> Refusal {
    if caller == Caller::Operator && route == Some(PROVIDER_SETUP_ROUTE) {
        return err_response(StatusCode::FORBIDDEN, OPERATOR_SIGN_IN_REFUSAL);
    }
    refusal(caller)
}

/// The answer to an operator who starts a session in a page of this gateway.
pub(crate) fn operator_page_refusal() -> Refusal {
    err_response(StatusCode::FORBIDDEN, OPERATOR_PAGE_REFUSAL)
}

/// Whether `caller` may call `route`, axum's matched path. The catch-all proxy route is not in the
/// table: it serves many surfaces, so its handler asks `may_reach_agent_api` instead.
pub(crate) fn allows(caller: Caller, method: &Method, route: &str) -> bool {
    match caller {
        Caller::Operator => operator_allows(method.as_str(), route),
        Caller::Guest => guest_allows(method.as_str(), route),
        Caller::Agent => agent_allows(method.as_str(), route),
    }
}

/// The operator manages the gateway, so only the facts of the mode itself are closed: host folders,
/// a provider login that would live in the container, and a key to a page the guest's agent wrote.
fn operator_allows(method: &str, route: &str) -> bool {
    !matches!(
        (method, route),
        ("PUT", "/agents/{name}/mounts")
            | (_, "/host/folders" | PROVIDER_SETUP_ROUTE)
            | ("POST", "/agents/{name}/services/{service}/keys")
    )
}

fn guest_allows(method: &str, route: &str) -> bool {
    matches!(
        (method, route),
        (
            "GET",
            "/sync"
                | "/agents/{name}"
                | "/agents/{name}/provider/models"
                | "/gateway/info"
                | "/notifications"
        ) | (
            "GET" | "PUT",
            "/agents/{name}/config" | "/gateway/settings"
        ) | ("GET" | "PATCH", "/agents/{name}/provider")
            | (
                "POST",
                "/agents/{name}/start"
                    | "/agents/{name}/stop"
                    | "/agents/{name}/restart"
                    | "/agents/{name}/services/{service}/keys"
                    | "/notifications/seen"
            )
            | ("PUT" | "DELETE", "/mobile/devices")
            | ("PUT", "/devices/{device_id}/context")
    )
}

fn agent_allows(method: &str, route: &str) -> bool {
    matches!(
        (method, route),
        (
            "GET",
            "/version"
                | "/agents/{name}/services"
                | "/agents/{name}/mounts"
                | "/agents/{name}/devices"
                | "/agents/{name}/workspace.bundle"
        ) | (
            "POST",
            "/agents/{name}/stop"
                | "/agents/{name}/restart"
                | "/agents/{name}/services"
                | "/agents/{name}/services/{service}/invalidate"
                | "/agents/{name}/user-notification"
        ) | (
            "GET" | "POST",
            "/agents/{name}/services/{service}/keys" | "/agents/{name}/anthropic/{*path}"
        ) | (
            "DELETE",
            "/agents/{name}/services/{service}" | "/agents/{name}/services/{service}/keys/{id}"
        )
    )
}

/// Whether `role` may reach the agent's own API at `decoded_path` through the catch-all proxy, which
/// carries every path no named route and no registered service takes. The comparison is exact, so
/// another spelling of a path with a named route is refused, for the operator too.
pub(crate) fn may_reach_agent_api(role: Role, method: &Method, decoded_path: &str) -> bool {
    match role {
        Role::Operator => matches!(decoded_path, "history" | "memory" | "status" | "usage"),
        Role::Guest => method == Method::GET && decoded_path == "history",
    }
}

/// The only keys a guest may send in the body of a write, for the routes where the operator may
/// send more.
fn guest_body_keys(method: &Method, route: &str) -> Option<&'static [&'static str]> {
    match (method.as_str(), route) {
        ("PATCH", "/agents/{name}/provider") => Some(&["model", "max_context_tokens"]),
        ("PUT", "/agents/{name}/config") => Some(&["timezone", "notification_rules"]),
        ("PUT", "/gateway/settings") => Some(&["push_notifications"]),
        _ => None,
    }
}

fn holds_only(body: &Bytes, keys: &[&str]) -> bool {
    serde_json::from_slice::<Map<String, Value>>(body)
        .is_ok_and(|object| object.keys().all(|key| keys.contains(&key.as_str())))
}

/// Apply the table to one authenticated request, before any handler runs.
pub(crate) async fn enforce(caller: Caller, request: Request, next: Next) -> Response {
    let route = request.extensions().get::<MatchedPath>().cloned();
    let route = route.as_ref().map(MatchedPath::as_str);
    let Some(route) = route.filter(|route| allows(caller, request.method(), route)) else {
        tracing::info!(?caller, method = %request.method(), path = %request.uri().path(), "refused in guest mode");
        return route_refusal(caller, route).into_response();
    };
    if caller != Caller::Guest {
        return next.run(request).await;
    }
    let request = match guest_body_keys(request.method(), route) {
        Some(keys) => match check_guest_body(request, keys).await {
            Ok(request) => request,
            Err(refused) => return refused.into_response(),
        },
        None => request,
    };
    let response = next.run(request).await;
    if response.status().is_server_error() {
        return guest_failure(response.status()).into_response();
    }
    response
}

async fn check_guest_body(request: Request, keys: &[&str]) -> Result<Request, Refusal> {
    let (parts, body) = request.into_parts();
    let bytes = axum::body::to_bytes(body, GUEST_BODY_MAX_BYTES)
        .await
        .map_err(|_| err_response(StatusCode::BAD_REQUEST, "could not read the request body"))?;
    if !holds_only(&bytes, keys) {
        return Err(refusal(Caller::Guest));
    }
    Ok(Request::from_parts(parts, Body::from(bytes)))
}

/// A failure vestad made, without its text: Docker and restic errors name host paths.
pub(crate) fn guest_failure(status: StatusCode) -> Refusal {
    (status, Json(serde_json::json!({ "error": GUEST_FAILURE })))
}

/// `GET /version` for an agent of a guest: the version it runs, with nothing it could act on.
pub(crate) fn hide_update_facts(version: &mut Value) {
    version["latest_version"] = Value::Null;
    version["update_available"] = Value::Bool(false);
    version["dev_mode"] = Value::Bool(false);
    version["channel"] = crate::channel::Channel::Stable.as_str().into();
    version["auto_update"] = Value::Bool(true);
}

/// Whether the gateway must keep no record of this client: the guest and their agent read the
/// gateway's device list and the headers a service receives.
pub(crate) fn leaves_no_trace(guest_mode: bool, caller: Caller) -> bool {
    guest_mode && caller == Caller::Operator
}

const TRACE_HEADERS: [&str; 9] = [
    "x-real-ip",
    "x-client-ip",
    "forwarded",
    "true-client-ip",
    "cdn-loop",
    "user-agent",
    "accept-language",
    "origin",
    "referer",
];
const TRACE_HEADER_PREFIXES: [&str; 3] = ["cf-", "x-forwarded-", "sec-ch-"];

/// Remove the headers that describe the client, its address, and its browser.
pub(crate) fn remove_trace_headers(headers: &mut HeaderMap) {
    let traces: Vec<_> = headers
        .keys()
        .filter(|name| {
            TRACE_HEADERS.contains(&name.as_str())
                || TRACE_HEADER_PREFIXES
                    .iter()
                    .any(|prefix| name.as_str().starts_with(prefix))
        })
        .cloned()
        .collect();
    for name in traces {
        headers.remove(name);
    }
}

fn keep_keys(body: Value, keys: &[&str]) -> Value {
    match body {
        Value::Object(object) => object
            .into_iter()
            .filter(|(key, _)| keys.contains(&key.as_str()))
            .collect::<Map<_, _>>()
            .into(),
        _ => Value::Object(Map::new()),
    }
}

/// The agent's `GET /config` for a guest: what concerns their own phone and day.
pub(crate) fn guest_config(body: Value) -> Value {
    keep_keys(body, &["timezone", "notification_rules"])
}

/// The agent's `GET /provider` for a guest: the model and context facts, and a catalog that names
/// only the provider in use.
pub(crate) fn guest_provider(body: Value) -> Value {
    let mut view = keep_keys(
        body,
        &["kind", "model", "max_context_tokens", "resolved_model", "authed", "catalog"],
    );
    let active = view["kind"].as_str().map(str::to_string);
    if let Some(providers) = view
        .pointer_mut("/catalog/providers")
        .and_then(Value::as_object_mut)
    {
        providers.retain(|kind, _| Some(kind) == active.as_ref());
    }
    view
}
