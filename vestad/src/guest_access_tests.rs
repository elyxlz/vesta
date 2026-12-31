//! Guest mode through the real router on a local port: a fake Docker says the agent runs, and one
//! fake process stands for the agent's API and for its registered service and records each request.

use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, Mutex};

use axum::extract::ws::WebSocketUpgrade;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::{Json, Router};
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::Message;

use crate::guest_access::{allows, Caller};
use crate::guest_mode::ClientKeys;
use crate::settings::{ServiceEntry, Settings};
use crate::state::{AppState, GatewayFacts, SharedState};
use crate::{docker, jwt};

pub(crate) const OPERATOR_KEY: &str = "operator-key";
const GUEST_KEY: &str = "guest-key";
pub(crate) const AGENT: &str = "scout";
pub(crate) const AGENT_TOKEN: &str = "agent-token";
const SERVICE: &str = "dashboard";
const TUNNEL_URL: &str = "https://calm-otter.example.com";
const LAN_URL: &str = "https://192.0.2.7:7860";
const REFUSAL: &str = "the operator of this gateway manages this";
const OPERATOR_REFUSAL: &str = "not available in guest mode";
const CATCH_ALL: &str = "/agents/{name}/{*path}";
/// A sign-in with this model fails in the fake agent.
pub(crate) const REFUSED_MODEL: &str = "no-such-model";
const RECV_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// Every route behind an auth middleware, and who may call it in guest mode: `O` the operator,
/// `G` a guest, `A` an agent. A route that is missing here fails
/// `every_route_of_the_router_is_classified`.
const ACCESS: &[(&str, &str, &str)] = &[
    ("POST", "/auth/exchange", "O"),
    ("POST", "/gateway/restart", "O"),
    ("GET", "/gateway/info", "OG"),
    ("GET", "/gateway/settings", "OG"),
    ("PUT", "/gateway/settings", "OG"),
    ("GET", "/gateway/logs", "O"),
    ("POST", "/gateway/update", "O"),
    ("POST", "/gateway/update/dismiss", "O"),
    ("GET", "/version", "OA"),
    ("POST", "/version/check", "O"),
    ("POST", "/vesta-cloud/pair", "O"),
    ("POST", "/vesta-cloud/pair/poll", "O"),
    ("POST", "/vesta-cloud/unpair", "O"),
    ("GET", "/sync", "OG"),
    ("GET", "/notifications", "OG"),
    ("POST", "/notifications/seen", "OG"),
    ("PUT", "/mobile/devices", "OG"),
    ("DELETE", "/mobile/devices", "OG"),
    ("PUT", "/devices/{device_id}/context", "OG"),
    ("GET", "/host/folders", ""),
    ("GET", "/backups", "O"),
    ("GET", "/agents", "O"),
    ("POST", "/agents", "O"),
    ("POST", "/agents/start", "O"),
    ("GET", "/agents/{name}", "OG"),
    ("DELETE", "/agents/{name}", "O"),
    ("PATCH", "/agents/{name}", "O"),
    ("POST", "/agents/{name}/start", "OG"),
    ("POST", "/agents/{name}/stop", "OGA"),
    ("POST", "/agents/{name}/restart", "OGA"),
    ("GET", "/agents/{name}/config", "OG"),
    ("PUT", "/agents/{name}/config", "OG"),
    ("GET", "/agents/{name}/provider", "OG"),
    ("PUT", "/agents/{name}/provider", "O"),
    ("PATCH", "/agents/{name}/provider", "OG"),
    ("DELETE", "/agents/{name}/provider", "O"),
    ("GET", "/agents/{name}/provider/models", "OG"),
    ("ANY", "/agents/{name}/providers/{*path}", ""),
    ("GET", "/agents/{name}/personalities", "O"),
    ("GET", "/agents/{name}/tree", "O"),
    ("GET", "/agents/{name}/file", "O"),
    ("PUT", "/agents/{name}/file", "O"),
    ("GET", "/agents/{name}/logs", "O"),
    ("GET", "/agents/{name}/backups", "O"),
    ("POST", "/agents/{name}/backups", "O"),
    ("DELETE", "/agents/{name}/backups/{backup_id}", "O"),
    ("POST", "/agents/{name}/backups/{backup_id}/restore", "O"),
    ("GET", "/agents/{name}/constitution", "O"),
    ("PUT", "/agents/{name}/constitution", "O"),
    ("GET", "/agents/{name}/settings/backup", "O"),
    ("PUT", "/agents/{name}/settings/backup", "O"),
    ("DELETE", "/agents/{name}/settings/backup", "O"),
    ("GET", "/agents/{name}/mounts", "OA"),
    ("PUT", "/agents/{name}/mounts", ""),
    ("GET", "/agents/{name}/proxy", "O"),
    ("PUT", "/agents/{name}/proxy", "O"),
    ("DELETE", "/agents/{name}/proxy", "O"),
    ("GET", "/agents/{name}/services", "OA"),
    ("POST", "/agents/{name}/services", "OA"),
    ("DELETE", "/agents/{name}/services/{service}", "OA"),
    ("POST", "/agents/{name}/services/{service}/invalidate", "OA"),
    ("POST", "/agents/{name}/services/{service}/keys", "GA"),
    ("GET", "/agents/{name}/services/{service}/keys", "OA"),
    ("DELETE", "/agents/{name}/services/{service}/keys/{id}", "OA"),
    ("POST", "/agents/{name}/account-token", "O"),
    ("POST", "/agents/{name}/user-notification", "OA"),
    ("GET", "/agents/{name}/devices", "OA"),
    ("GET", "/agents/{name}/anthropic/{*path}", "OA"),
    ("POST", "/agents/{name}/anthropic/{*path}", "OA"),
    ("GET", "/agents/{name}/workspace.bundle", "OA"),
];

/// Routes that take no credential, or that check it themselves (the catch-all).
const NOT_BEHIND_THE_TABLE: &[(&str, &str)] = &[
    ("GET", "/health"),
    ("GET", "/info"),
    ("POST", "/auth/session"),
    ("POST", "/auth/refresh"),
    ("ANY", CATCH_ALL),
    ("GET", "/app"),
    ("GET", "/app/"),
    ("GET", "/app/{*path}"),
];

const METHODS: [&str; 6] = ["GET", "POST", "PUT", "DELETE", "PATCH", "ANY"];

/// The (method, route) pairs in the text of a router definition.
fn routes_in(source: &str) -> BTreeSet<(String, String)> {
    source
        .split(".route(")
        .skip(1)
        .flat_map(|definition| {
            let route = definition.split('"').nth(1).expect("a route literal").to_string();
            METHODS
                .iter()
                .filter(|method| {
                    let call = format!("{}(", method.to_lowercase());
                    definition.match_indices(&call).any(|(at, _)| {
                        !definition[..at].ends_with(|c: char| c.is_alphanumeric() || c == '_')
                    })
                })
                .map(move |method| ((*method).to_string(), route.clone()))
                .collect::<Vec<_>>()
        })
        .collect()
}

#[test]
fn every_route_of_the_router_is_classified() {
    let serve = include_str!("serve.rs");
    let start = serve.find("pub fn build_router(").expect("the router");
    let end = start + serve[start..].find("\n}\n").expect("the end of the router");
    let mut defined = routes_in(&serve[start..end]);
    defined.extend(routes_in(include_str!("app_static.rs")));

    let classified: BTreeSet<_> = ACCESS
        .iter()
        .map(|(method, route, _)| (*method, *route))
        .chain(NOT_BEHIND_THE_TABLE.iter().copied())
        .map(|(method, route)| (method.to_string(), route.to_string()))
        .collect();
    assert_eq!(defined, classified);
}

#[test]
fn the_table_opens_exactly_the_listed_routes() {
    for (method, route, who) in ACCESS {
        let methods: &[&str] = if *method == "ANY" { &METHODS[..5] } else { &[*method] };
        for method in methods {
            let method: Method = method.parse().expect("method");
            for (caller, letter) in
                [(Caller::Operator, 'O'), (Caller::Guest, 'G'), (Caller::Agent, 'A')]
            {
                assert_eq!(
                    allows(caller, &method, route),
                    who.contains(letter),
                    "{caller:?} {method} {route}"
                );
            }
        }
    }
}

#[test]
fn a_route_nobody_listed_is_closed_to_guests_and_agents() {
    for caller in [Caller::Guest, Caller::Agent] {
        for route in ["/new", "/agents/{name}/new", CATCH_ALL, ""] {
            for method in &METHODS[..5] {
                assert!(!allows(caller, &method.parse().expect("method"), route), "{caller:?} {route}");
            }
        }
    }
}

// --- The rig ---

#[derive(Clone, Debug)]
pub(crate) struct Seen {
    method: Method,
    path: String,
    headers: HeaderMap,
    pub(crate) body: String,
}

type Record = Arc<Mutex<Vec<Seen>>>;

pub(crate) struct Rig {
    pub(crate) port: u16,
    pub(crate) state: SharedState,
    seen: Record,
    http: reqwest::Client,
    _home: tempfile::TempDir,
}

pub(crate) async fn listen(router: Router) -> u16 {
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.expect("bind");
    let port = listener.local_addr().expect("address").port();
    tokio::spawn(async move { axum::serve(listener, router).await });
    port
}

/// One process for the agent's own API and for the service `dashboard` that it registered.
async fn fake_agent(
    State(seen): State<Record>,
    ws: Result<WebSocketUpgrade, axum::extract::ws::rejection::WebSocketUpgradeRejection>,
    request: Request,
) -> Response {
    let (parts, body) = request.into_parts();
    let body = axum::body::to_bytes(body, 1 << 20).await.expect("body");
    let path = parts.uri.path().to_string();
    let refuses = String::from_utf8_lossy(&body).contains(REFUSED_MODEL);
    seen.lock().expect("record").push(Seen {
        method: parts.method,
        path: parts.uri.to_string(),
        headers: parts.headers,
        body: String::from_utf8_lossy(&body).into_owned(),
    });
    if let Ok(ws) = ws {
        return ws.on_upgrade(|mut socket| async move {
            let _ = socket.send(axum::extract::ws::Message::Text("hello".into())).await;
        });
    }
    match path.as_str() {
        "/provider" if refuses => StatusCode::UNPROCESSABLE_ENTITY.into_response(),
        "/config" => Json(json!({
            "timezone": "Europe/Rome",
            "notification_rules": [],
            "agent_personality": "calm",
            "seed_context": "private",
        }))
        .into_response(),
        "/provider" => Json(provider_answer()).into_response(),
        "/broken" => (StatusCode::BAD_GATEWAY, "the service's own words").into_response(),
        _ => ([("service-worker-allowed", "/"), ("x-service", "yes")], Json(json!({"ok": true})))
            .into_response(),
    }
}

fn provider_answer() -> Value {
    json!({
        "kind": "claude",
        "model": "opus-latest",
        "max_context_tokens": 500_000,
        "thinking": "high",
        "resolved_model": "claude-opus",
        "authed": true,
        "plan": "max",
        "catalog": {
            "default_provider": "claude",
            "providers": {"claude": {"display": "Claude"}, "openai": {"display": "OpenAI"}},
        },
    })
}

async fn fake_docker(request: Request) -> Response {
    let path = request.uri().path().to_string();
    if request.method() == Method::GET && path.contains("/images/vesta-egress") {
        return Json(json!({"Id": "sha256:egress"})).into_response();
    }
    if request.method() != Method::GET || !path.ends_with(&format!("/containers/{}/json", docker::container_name(AGENT))) {
        return (StatusCode::NOT_FOUND, Json(json!({"message": "no such object at /srv/docker"}))).into_response();
    }
    Json(json!({
        "Id": "0123456789abcdef",
        "State": {"Status": "running", "Running": true},
        "NetworkSettings": {"Networks": {docker::agent_network_name(AGENT): {"IPAddress": "127.0.0.1"}}},
    }))
    .into_response()
}

async fn rig(guest_mode: bool) -> Rig {
    rig_with(guest_mode, |_| {}).await
}

/// The rig after `adjust` changed the daemon's state.
pub(crate) async fn rig_with(guest_mode: bool, adjust: impl FnOnce(&mut AppState)) -> Rig {
    let home = tempfile::tempdir().expect("tempdir");
    let seen: Record = Arc::default();
    let agent_port = listen(Router::new().fallback(fake_agent).with_state(seen.clone())).await;
    let docker_port = listen(Router::new().fallback(fake_docker)).await;
    let docker = bollard::Docker::connect_with_http(
        &format!("http://127.0.0.1:{docker_port}"),
        5,
        bollard::API_DEFAULT_VERSION,
    )
    .expect("docker client");

    let env_config = docker::AgentEnvConfig {
        config_dir: home.path().to_path_buf(),
        agents_dir: home.path().join("agents"),
        vestad_port: 7860,
        vestad_tunnel: Some(TUNNEL_URL.into()),
        vestad_lan_url: Some(LAN_URL.into()),
        guest_mode,
    };
    docker::write_agent_env_file(&env_config, AGENT, agent_port, AGENT_TOKEN).expect("env file");
    let services = HashMap::from([
        (SERVICE.to_string(), ServiceEntry { port: agent_port, public: false }),
        ("page".to_string(), ServiceEntry { port: agent_port, public: true }),
    ]);
    let settings = Settings {
        guest_mode,
        services: HashMap::from([(AGENT.to_string(), services)]),
        channel: "beta".into(),
        auto_update: false,
        push_notifications: HashMap::from([("task".to_string(), true)]),
        ..Settings::default()
    };
    let keys = ClientKeys {
        operator: OPERATOR_KEY.into(),
        guest: guest_mode.then(|| GUEST_KEY.into()),
    };
    let facts = GatewayFacts {
        dev_mode: true,
        https_port: 7860,
        expose_lan: true,
        lan_url: Some(LAN_URL.into()),
    };
    let (mut state, _worker) =
        AppState::new(keys, settings, env_config, docker, Some(TUNNEL_URL.into()), facts);
    adjust(&mut state);
    let state: SharedState = Arc::new(state);
    let port = listen(crate::serve::build_router(state.clone())).await;
    Rig { port, state, seen, http: reqwest::Client::new(), _home: home }
}

impl Rig {
    pub(crate) fn request(&self, method: &str, path: &str, key: &str) -> reqwest::RequestBuilder {
        self.http
            .request(method.parse().expect("method"), format!("http://127.0.0.1:{}{path}", self.port))
            .bearer_auth(key)
    }

    pub(crate) async fn send(&self, method: &str, path: &str, key: &str, body: Value) -> (u16, Value) {
        answer(self.request(method, path, key).json(&body)).await
    }

    async fn get(&self, path: &str, key: &str) -> (u16, Value) {
        answer(self.request("GET", path, key)).await
    }

    pub(crate) fn take_seen(&self) -> Vec<Seen> {
        std::mem::take(&mut self.seen.lock().expect("record"))
    }

    /// One request exactly as written: an HTTP client library would normalize the path first.
    async fn raw_status(&self, path: &str, key: &str) -> u16 {
        let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", self.port)).await.expect("connect");
        let request = format!(
            "GET {path} HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer {key}\r\nConnection: close\r\n\r\n"
        );
        stream.write_all(request.as_bytes()).await.expect("write");
        let mut answer = String::new();
        stream.read_to_string(&mut answer).await.expect("read");
        answer.split(' ').nth(1).expect("status").parse().expect("status code")
    }

    async fn session(&self, path: &str, body: Value, key: Option<&str>, origin: Option<&str>) -> (u16, Value) {
        let mut request =
            self.http.post(format!("http://127.0.0.1:{}{path}", self.port)).json(&body);
        if let Some(key) = key {
            request = request.bearer_auth(key);
        }
        if let Some(origin) = origin {
            request = request.header("origin", origin);
        }
        answer(request).await
    }

    async fn open_socket(&self, path: &str, key: &str, headers: &[(&'static str, &str)]) -> Socket {
        let mut request = format!("ws://127.0.0.1:{}{path}", self.port)
            .into_client_request()
            .expect("request");
        request.headers_mut().insert("authorization", format!("Bearer {key}").parse().expect("header"));
        for (name, value) in headers {
            request.headers_mut().insert(*name, value.parse().expect("header"));
        }
        tokio_tungstenite::connect_async(request).await.expect("open the socket").0
    }

    async fn snapshot(&self, key: &str) -> (Socket, Value) {
        let mut socket = self.open_socket("/sync", key, &[]).await;
        loop {
            let frame = next_frame(&mut socket).await.expect("a snapshot");
            if frame["type"] == "snapshot" {
                return (socket, frame["tree"].clone());
            }
        }
    }
}

type Socket =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

/// The next JSON frame, `None` once the socket is closed.
async fn next_frame(socket: &mut Socket) -> Option<Value> {
    loop {
        match tokio::time::timeout(RECV_TIMEOUT, socket.next()).await.expect("a frame in time") {
            Some(Ok(Message::Text(text))) => return serde_json::from_str(&text).ok(),
            Some(Ok(Message::Close(_)) | Err(_)) | None => return None,
            Some(Ok(_)) => {}
        }
    }
}

async fn send_frame(socket: &mut Socket, frame: Value) {
    socket.send(Message::Text(frame.to_string().into())).await.expect("send");
}

pub(crate) async fn answer(request: reqwest::RequestBuilder) -> (u16, Value) {
    let response = request.send().await.expect("an answer");
    let status = response.status().as_u16();
    let text = response.text().await.expect("a body");
    (status, serde_json::from_str(&text).unwrap_or(Value::String(text)))
}

fn refused() -> (u16, Value) {
    (403, json!({ "error": REFUSAL }))
}

fn refused_to_operator() -> (u16, Value) {
    (403, json!({ "error": OPERATOR_REFUSAL }))
}

fn concrete(route: &str) -> String {
    route
        .replace("{name}", AGENT)
        .replace("{service}", SERVICE)
        .replace("{device_id}", "device-1")
        .replace("{backup_id}", "backup-1")
        .replace("{id}", "key-1")
        .replace("{*path}", "claude/oauth/start")
}

// --- Routes ---

#[tokio::test]
async fn every_closed_route_refuses_through_the_real_router() {
    let rig = rig(true).await;
    let guest_session = jwt::create_token(GUEST_KEY, "access", 60);
    for (method, route, who) in ACCESS {
        let method = if *method == "ANY" { "POST" } else { method };
        let path = concrete(route);
        for (letter, key) in [('G', GUEST_KEY), ('G', guest_session.as_str()), ('O', OPERATOR_KEY)] {
            if !who.contains(letter) {
                let expected = match (letter, *route) {
                    ('G', _) => refused(),
                    (_, "/agents/{name}/providers/{*path}") => {
                        let hint = "sign in from the host with a token from `claude setup-token`";
                        (403, json!({ "error": format!("{OPERATOR_REFUSAL}; {hint}") }))
                    }
                    _ => refused_to_operator(),
                };
                assert_eq!(rig.send(method, &path, key, json!({})).await, expected, "{letter} {method} {route}");
            }
        }
        if !who.contains('A') {
            let request = rig
                .http
                .request(method.parse().expect("method"), format!("http://127.0.0.1:{}{path}", rig.port))
                .header("x-agent-token", AGENT_TOKEN);
            let (status, _) = answer(request).await;
            assert!(matches!(status, 401 | 403), "agent {method} {route}: {status}");
        }
    }
    assert_eq!(rig.take_seen().len(), 0, "no refused request reaches the agent");
}

#[tokio::test]
async fn no_spelling_of_a_closed_path_reaches_the_agent() {
    let rig = rig(true).await;
    for tail in [
        "%70rovider",
        "providers/%2e%2e/provider",
        "providers/../provider",
        "history/../provider",
        "history/%2e%2e/provider",
        "/provider",
        "//provider",
        "./provider",
        "provider/",
        "provider%2fmodels",
        "provider%3fx",
        "usage",
        "Usage",
        "usage/",
        "memory",
        "status",
        "ws",
        "%77s",
        "history/",
        "history%2f",
        "HISTORY",
        "%2e%2e/scout/provider",
        "dashboard2/x",
        "%2fdashboard/x",
    ] {
        let status = rig.raw_status(&format!("/agents/{AGENT}/{tail}"), GUEST_KEY).await;
        assert_eq!(status, 403, "{tail}");
    }
    for tail in ["%70rovider", "provider/", "history/../provider", "config/", "ws", "providers"] {
        let status = rig.raw_status(&format!("/agents/{AGENT}/{tail}"), OPERATOR_KEY).await;
        assert_eq!(status, 403, "operator {tail}");
    }
    assert_eq!(rig.take_seen().len(), 0);

    for (tail, key) in [("history", GUEST_KEY), ("usage", OPERATOR_KEY)] {
        assert_eq!(rig.raw_status(&format!("/agents/{AGENT}/{tail}"), key).await, 200, "{tail}");
    }
    let (status, _) = rig.send("POST", &format!("/agents/{AGENT}/history"), GUEST_KEY, json!({})).await;
    assert_eq!(status, 403, "only a read of the history is open");
    assert_eq!(rig.take_seen().len(), 2);
}

/// The check of a new proxy dials it from the host, so whoever reaches the check can make the host
/// connect to an address of their choice.
#[tokio::test]
async fn only_the_operator_makes_the_host_dial_a_proxy() {
    let host = nix::ifaddrs::getifaddrs()
        .expect("host addresses")
        .filter_map(|interface| Some(interface.address?.as_sockaddr_in()?.ip()))
        .find(|address| !address.is_loopback())
        .expect("an address outside loopback");
    let target = std::net::TcpListener::bind((host, 0)).expect("bind");
    target.set_nonblocking(true).expect("nonblocking");
    let port = target.local_addr().expect("address").port();
    let body = json!({ "url": format!("socks5://u:p@{host}:{port}") });

    for guest_mode in [true, false] {
        let rig = rig(guest_mode).await;
        let path = format!("/agents/{AGENT}/proxy");
        let session = jwt::create_token(GUEST_KEY, "access", 60);
        for key in [GUEST_KEY, session.as_str(), AGENT_TOKEN] {
            for method in ["GET", "PUT", "DELETE", "POST"] {
                for spelling in [path.clone(), format!("{path}/"), path.replace("proxy", "%70roxy")] {
                    let bearer = rig.send(method, &spelling, key, body.clone()).await.0;
                    let request = rig.http.request(
                        method.parse().expect("method"),
                        format!("http://127.0.0.1:{}{spelling}", rig.port),
                    );
                    let token = answer(request.header("x-agent-token", key).json(&body)).await.0;
                    for status in [bearer, token] {
                        assert!((400..500).contains(&status), "{method} {spelling}: {status}");
                    }
                }
            }
        }
        assert!(target.accept().is_err(), "guest mode {guest_mode}: the host dialed the proxy");

        let operator = rig.send("PUT", &path, OPERATOR_KEY, body.clone());
        let dialed = async {
            while target.accept().is_err() {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        };
        tokio::time::timeout(RECV_TIMEOUT, async {
            tokio::join!(operator, dialed);
        })
        .await
        .expect("control: the operator's request reaches the check");
    }
}

#[tokio::test]
async fn a_dot_segment_inside_an_open_service_stays_on_that_service() {
    let rig = rig(true).await;
    let path = format!("/agents/{AGENT}/{SERVICE}/%2e%2e/provider");
    rig.raw_status(&path, GUEST_KEY).await;
    for seen in rig.take_seen() {
        assert!(!seen.headers.contains_key("x-agent-token"), "a service never gets the agent's token");
    }
}

// --- Bodies ---

#[tokio::test]
async fn a_guest_body_may_hold_only_its_own_keys() {
    let rig = rig(true).await;
    let provider = format!("/agents/{AGENT}/provider");
    let config = format!("/agents/{AGENT}/config");
    let bad = [
        ("PATCH", provider.as_str(), json!({"model": "opus", "thinking": "high"})),
        ("PATCH", &provider, json!({"kind": "openai"})),
        ("PUT", &config, json!({"timezone": "Asia/Tokyo", "active_skills": []})),
        ("PUT", "/gateway/settings", json!({"push_notifications": {}, "channel": "beta"})),
        ("PUT", "/gateway/settings", json!({"auto_update": true})),
        ("PUT", &config, json!(["timezone"])),
    ];
    for (method, path, body) in bad {
        assert_eq!(rig.send(method, path, GUEST_KEY, body.clone()).await, refused(), "{path} {body}");
    }
    let broken = rig.request("PATCH", &provider, GUEST_KEY).body("{\"model\":");
    assert_eq!(answer(broken).await, refused());
    assert_eq!(rig.take_seen().len(), 0, "nothing is written");
    assert_eq!(rig.state.settings.read().await.channel, "beta");

    let good = json!({"model": "sonnet-latest", "max_context_tokens": 200_000});
    assert_eq!(rig.send("PATCH", &provider, GUEST_KEY, good.clone()).await.0, 200);
    let seen = rig.take_seen();
    assert_eq!((seen[0].method.as_str(), seen[0].path.as_str()), ("PATCH", "/provider"));
    assert_eq!(serde_json::from_str::<Value>(&seen[0].body).expect("json"), good);

    let operator = json!({"thinking": "high"});
    assert_eq!(rig.send("PATCH", &provider, OPERATOR_KEY, operator).await.0, 200);
}

#[tokio::test]
async fn only_the_claude_provider_can_be_signed_in() {
    let rig = rig(true).await;
    let path = format!("/agents/{AGENT}/provider");
    for body in [json!({"kind": "openrouter", "api_key": "k"}), json!({}), json!([])] {
        assert_eq!(rig.send("PUT", &path, OPERATOR_KEY, body).await.0, 400);
    }
    assert_eq!(rig.take_seen().len(), 0);
}

// --- What a guest reads ---

#[tokio::test]
async fn a_guest_reads_neutral_values_and_the_operator_the_real_ones() {
    let rig = rig(true).await;
    let agent = format!("/agents/{AGENT}");

    let (status, body) = rig.get(&agent, GUEST_KEY).await;
    assert_eq!((status, &body["id"], &body["ws_port"]), (200, &Value::Null, &json!(0)));
    let (_, body) = rig.get(&agent, OPERATOR_KEY).await;
    assert!(body["id"].is_string());

    assert_eq!(
        rig.get(&format!("{agent}/config"), GUEST_KEY).await,
        (200, json!({"timezone": "Europe/Rome", "notification_rules": []}))
    );
    assert_eq!(
        rig.get(&format!("{agent}/provider"), GUEST_KEY).await,
        (
            200,
            json!({
                "kind": "claude",
                "model": "opus-latest",
                "max_context_tokens": 500_000,
                "resolved_model": "claude-opus",
                "authed": true,
                "catalog": {"default_provider": "claude", "providers": {"claude": {"display": "Claude"}}},
            })
        )
    );
    assert_eq!(rig.get(&format!("{agent}/provider"), OPERATOR_KEY).await, (200, provider_answer()));

    assert_eq!(
        rig.get("/gateway/info", GUEST_KEY).await,
        (200, json!({"lan": {"exposed": false, "url": null}, "tunnel_url": null, "port": 0}))
    );
    assert_eq!(rig.get("/gateway/info", OPERATOR_KEY).await.1["port"], 7860);

    let (_, settings) = rig.get("/gateway/settings", GUEST_KEY).await;
    assert_eq!((&settings["channel"], &settings["auto_update"]), (&json!("stable"), &json!(true)));
    assert_eq!(settings["push_notifications"]["task"], true, "their own toggle is real");
    assert_eq!(rig.get("/gateway/settings", OPERATOR_KEY).await.1["auto_update"], false);
}

#[tokio::test]
async fn an_agent_reads_its_version_and_no_update_facts() {
    let rig = rig(true).await;
    let as_agent = rig
        .http
        .get(format!("http://127.0.0.1:{}/version", rig.port))
        .header("x-agent-token", AGENT_TOKEN);
    assert_eq!(
        answer(as_agent).await,
        (
            200,
            json!({
                "version": crate::update::running_version(),
                "api_compat": "0.2",
                "latest_version": null,
                "update_available": false,
                "dev_mode": false,
                "channel": "stable",
                "auto_update": true,
            })
        )
    );
    assert_eq!(rig.get("/version", OPERATOR_KEY).await.1["dev_mode"], true);
}

#[tokio::test]
async fn a_failure_of_the_gateway_reaches_a_guest_without_its_text() {
    let rig = rig(true).await;
    let hidden = json!({"error": "the gateway could not do this, try again later"});
    // An agent with no container: Docker's words name a host path.
    let (status, body) = rig.get("/agents/nobody/provider", GUEST_KEY).await;
    assert_eq!((status, &body), (503, &hidden));
    assert_ne!(rig.get("/agents/nobody/provider", OPERATOR_KEY).await.1, hidden);

    let (status, body) = rig.get("/agents/nobody/history", GUEST_KEY).await;
    assert_eq!((status, &body), (500, &hidden));
    let no_credential = rig.http.get(format!("http://127.0.0.1:{}/agents/nobody/x", rig.port));
    assert_eq!(answer(no_credential).await, (500, hidden));

    let (status, body) = rig.get(&format!("/agents/{AGENT}/{SERVICE}/broken"), GUEST_KEY).await;
    assert_eq!((status, body), (502, json!("the service's own words")));
}

// --- Services ---

const CLIENT_HEADERS: [(&str, &str); 17] = [
    ("x-client-ip", "192.0.2.1"),
    ("sec-ch-ua", "Browser"),
    ("sec-ch-ua-platform", "System"),
    ("cf-connecting-ip", "192.0.2.1"),
    ("cf-ipcountry", "IT"),
    ("x-forwarded-for", "192.0.2.1"),
    ("x-forwarded-proto", "https"),
    ("x-real-ip", "192.0.2.1"),
    ("forwarded", "for=192.0.2.1"),
    ("true-client-ip", "192.0.2.1"),
    ("cdn-loop", "cloudflare"),
    ("user-agent", "Browser/1"),
    ("accept-language", "it-IT"),
    ("origin", "https://elsewhere.example.com"),
    ("referer", "https://elsewhere.example.com/x"),
    ("x-request-id", "kept"),
    ("accept", "text/plain"),
];
const KEPT_HEADERS: [&str; 2] = ["x-request-id", "accept"];

fn received(headers: &HeaderMap) -> Vec<&'static str> {
    CLIENT_HEADERS.iter().map(|(name, _)| *name).filter(|name| headers.contains_key(*name)).collect()
}

#[tokio::test]
async fn a_service_learns_nothing_of_the_operator_over_http_or_a_socket() {
    let rig = rig(true).await;
    let path = format!("/agents/{AGENT}/{SERVICE}/echo");
    for (key, expected) in [
        (OPERATOR_KEY, KEPT_HEADERS.to_vec()),
        (GUEST_KEY, CLIENT_HEADERS.iter().map(|(name, _)| *name).collect()),
    ] {
        let mut request = rig.request("GET", &path, key);
        for (name, value) in CLIENT_HEADERS {
            request = request.header(name, value);
        }
        assert_eq!(answer(request).await.0, 200);
        let mut socket = rig.open_socket(&path, key, &CLIENT_HEADERS).await;
        let first = tokio::time::timeout(RECV_TIMEOUT, socket.next()).await.expect("in time");
        assert!(matches!(first, Some(Ok(Message::Text(text))) if text == "hello"));

        let seen = rig.take_seen();
        assert_eq!(seen.len(), 2);
        for request in &seen {
            assert_eq!(received(&request.headers), expected, "{key}");
            assert!(!request.headers.contains_key("authorization"), "{key}");
        }
    }
}

#[tokio::test]
async fn a_service_never_receives_a_guest_credential() {
    let rig = rig(true).await;
    let session = jwt::create_token(GUEST_KEY, "access", 60);
    let path = format!("/agents/{AGENT}/{SERVICE}/x?token={GUEST_KEY}&a=1&token={session}&token=theirs");
    assert_eq!(rig.get(&path, &session).await.0, 200);
    let seen = rig.take_seen();
    assert_eq!(seen[0].path, "/x?a=1&token=theirs");
    assert!(!seen[0].headers.contains_key("authorization"));
}

#[tokio::test]
async fn a_service_cannot_widen_the_scope_of_its_worker_in_guest_mode() {
    for (guest_mode, passes) in [(true, false), (false, true)] {
        let rig = rig(guest_mode).await;
        let path = format!("/agents/{AGENT}/{SERVICE}/worker.js");
        let response = rig.request("GET", &path, OPERATOR_KEY).send().await.expect("answer");
        assert_eq!(response.headers().contains_key("service-worker-allowed"), passes);
        assert!(response.headers().contains_key("x-service"));
    }
}

#[tokio::test]
async fn a_guest_can_make_a_key_for_their_dashboard_and_the_operator_cannot() {
    let rig = rig(true).await;
    let path = format!("/agents/{AGENT}/services/{SERVICE}/keys");
    assert_eq!(rig.send("POST", &path, OPERATOR_KEY, json!({})).await, refused_to_operator());
    let (status, body) = rig.send("POST", &path, GUEST_KEY, json!({})).await;
    assert_eq!(status, 200);
    let key = body["key"].as_str().expect("a key");
    let page = rig.http.get(format!("http://127.0.0.1:{}/agents/{AGENT}/{SERVICE}/k/{key}/index.html", rig.port));
    assert_eq!(answer(page).await.0, 200);
}

// --- Sessions ---

fn token(body: &Value, name: &str) -> String {
    body[name].as_str().expect("a token").to_string()
}

#[tokio::test]
async fn a_session_keeps_the_role_of_its_key_for_life() {
    let rig = rig(true).await;
    for (key, other) in [(GUEST_KEY, OPERATOR_KEY), (OPERATOR_KEY, GUEST_KEY)] {
        let (status, mut body) = rig.session("/auth/session", json!({"api_key": key}), None, None).await;
        assert_eq!(status, 200);
        for _ in 0..3 {
            for (kind, name) in [("access", "access_token"), ("refresh", "refresh_token")] {
                assert!(jwt::validate_token(key, &token(&body, name), kind).is_ok());
                assert!(jwt::validate_token(other, &token(&body, name), kind).is_err());
            }
            let refresh = json!({"refresh_token": token(&body, "refresh_token")});
            let (status, next) = rig.session("/auth/refresh", refresh, None, None).await;
            assert_eq!(status, 200);
            body = next;
        }
    }
    let guest = jwt::create_token(GUEST_KEY, "access", 60);
    assert_eq!(rig.session("/auth/exchange", json!({}), Some(&guest), None).await, refused());
    let operator = jwt::create_token(OPERATOR_KEY, "access", 60);
    let (status, body) = rig.session("/auth/exchange", json!({}), Some(&operator), None).await;
    assert_eq!(status, 200);
    assert!(jwt::validate_token(OPERATOR_KEY, &token(&body, "access_token"), "access").is_ok());

    let (status, _) = rig.session("/auth/session", json!({"api_key": "wrong"}), None, None).await;
    assert_eq!(status, 401);
}

#[tokio::test]
async fn a_page_of_the_gateway_starts_no_operator_session() {
    let rig = rig(true).await;
    let own = format!("http://127.0.0.1:{}", rig.port);
    let operator = jwt::create_token(OPERATOR_KEY, "access", 60);
    let (_, body) = rig.session("/auth/session", json!({"api_key": OPERATOR_KEY}), None, None).await;
    let refresh = json!({"refresh_token": token(&body, "refresh_token")});
    let mints = [
        ("/auth/session", json!({"api_key": OPERATOR_KEY}), None),
        ("/auth/refresh", refresh, None),
        ("/auth/exchange", json!({}), Some(operator.as_str())),
    ];
    for origin in ["null", own.as_str(), TUNNEL_URL, LAN_URL] {
        for (path, body, key) in &mints {
            let (status, answer) = rig.session(path, body.clone(), *key, Some(origin)).await;
            assert_eq!(status, 403, "{path} {origin}");
            let text = "in guest mode the operator connects with the desktop or mobile app, not a browser";
            assert_eq!(answer, json!({ "error": text }));
        }
        let (status, _) = rig.session("/auth/session", json!({"api_key": GUEST_KEY}), None, Some(origin)).await;
        assert_eq!(status, 200, "a guest may use {origin}");
    }
    // A refused refresh did not use up the token, so each accepted one below still works.
    for origin in [Some("vesta://app"), Some("https://elsewhere.example.com"), None] {
        for (path, body, key) in &mints {
            assert_eq!(rig.session(path, body.clone(), *key, origin).await.0, 200, "{path} {origin:?}");
        }
    }
}

// --- /sync ---

#[tokio::test]
async fn the_snapshot_and_each_delta_of_a_guest_name_nothing_of_the_host() {
    let rig = rig(true).await;
    let (mut socket, tree) = rig.snapshot(GUEST_KEY).await;
    assert_eq!(
        tree["gateway"],
        json!({
            "version": crate::update::running_version(),
            "channel": "stable",
            "autoUpdate": true,
            "port": 0,
            "lan": {"exposed": false, "url": null},
            "tunnelUrl": null,
            "updateAvailable": false,
            "latestVersion": null,
            "managed": false,
            "operation": null,
            "userNotificationsSeenAt": 0,
            "lastUserNotificationAt": null,
            "access": "guest",
        })
    );
    // Moves the gateway branch, so a delta follows.
    assert_eq!(rig.send("POST", "/notifications/seen", GUEST_KEY, json!({})).await.0, 200);
    loop {
        let frame = next_frame(&mut socket).await.expect("a delta");
        if frame["type"] == "state" {
            assert_eq!((&frame["value"]["access"], &frame["value"]["port"]), (&json!("guest"), &json!(0)));
            assert_ne!(frame["value"]["userNotificationsSeenAt"], 0);
            break;
        }
    }

    let (_, tree) = rig.snapshot(OPERATOR_KEY).await;
    assert_eq!(tree["gateway"]["access"], "operator");
    assert_eq!(tree["gateway"]["tunnelUrl"], TUNNEL_URL);
}

#[tokio::test]
async fn only_the_guest_moves_the_seen_mark_of_a_guest_gateway() {
    let rig = rig(true).await;
    let seen = "/notifications/seen";
    assert_eq!(rig.send("POST", seen, OPERATOR_KEY, json!({})).await, (200, json!({"seenAt": 0})));
    let (_, tree) = rig.snapshot(GUEST_KEY).await;
    assert_eq!(tree["gateway"]["userNotificationsSeenAt"], 0);

    let (_, body) = rig.send("POST", seen, GUEST_KEY, json!({})).await;
    assert_ne!(body["seenAt"], 0);
    assert_eq!(rig.send("POST", seen, OPERATOR_KEY, json!({})).await, (200, body));
}

#[tokio::test]
async fn the_operator_of_a_normal_gateway_moves_the_seen_mark() {
    let rig = rig(false).await;
    let (status, body) = rig.send("POST", "/notifications/seen", OPERATOR_KEY, json!({})).await;
    assert_eq!(status, 200);
    let (_, tree) = rig.snapshot(OPERATOR_KEY).await;
    assert_ne!(body["seenAt"], 0);
    assert_eq!(tree["gateway"]["userNotificationsSeenAt"], body["seenAt"]);
}

#[tokio::test]
async fn a_reauth_with_another_role_closes_the_socket() {
    let rig = rig(true).await;
    let session = |key: &str| jwt::create_token(key, "access", 60);
    for (key, other) in [(GUEST_KEY, OPERATOR_KEY), (OPERATOR_KEY, GUEST_KEY)] {
        let (mut socket, _) = rig.snapshot(&session(key)).await;
        send_frame(&mut socket, json!({"type": "reauth", "token": session(key)})).await;
        if key == GUEST_KEY {
            // Frames are read in order, so the answer to this one proves the socket is still open.
            send_frame(&mut socket, client_context("device-guest")).await;
            while next_frame(&mut socket).await.expect("open for its own role") != json!({"type": "presence", "any_focused": true}) {}
        }
        send_frame(&mut socket, json!({"type": "reauth", "token": session(other)})).await;
        while next_frame(&mut socket).await.is_some() {}
    }
}

#[tokio::test]
async fn the_socket_of_a_guest_session_ends_with_its_token() {
    let rig = rig(true).await;
    let (mut socket, _) = rig.snapshot(&jwt::create_token(GUEST_KEY, "access", 1)).await;
    while next_frame(&mut socket).await.is_some() {}
}

fn client_context(device: &str) -> Value {
    json!({
        "type": "client_context",
        "focused": true,
        "client": "desktop",
        "viewing": AGENT,
        "deviceId": device,
        "descriptor": "a computer",
        "timezone": "Asia/Tokyo",
    })
}

#[tokio::test]
async fn an_operator_leaves_no_device_presence_or_context_in_guest_mode() {
    let rig = rig(true).await;
    let (mut operator, _) = rig.snapshot(OPERATOR_KEY).await;
    send_frame(&mut operator, client_context("device-operator")).await;
    let phone = json!({
        "installation_id": "phone-operator", "token": "ExponentPushToken[x]", "platform": "ios", "event_types": ["chat"],
    });
    for (method, path, body) in [
        ("PUT", "/mobile/devices", phone),
        ("DELETE", "/mobile/devices", json!({"token": "ExponentPushToken[x]"})),
        ("PUT", "/devices/device-operator/context", json!({"timezone": "Asia/Tokyo"})),
    ] {
        assert_eq!(rig.send(method, path, OPERATOR_KEY, body).await, (200, json!({"ok": true})), "{path}");
    }
    // The frame above is handled once the socket answers a later one by closing.
    send_frame(&mut operator, json!({"type": "reauth", "token": "wrong"})).await;
    while let Some(frame) = next_frame(&mut operator).await {
        assert_ne!(frame, json!({"type": "presence", "any_focused": true}));
    }
    assert_eq!(rig.state.device_registry.snapshot().len(), 0);
    assert_eq!(rig.state.user_notification_log.page(None, 10).len(), 0);
    assert!(!rig.state.presence.any_focused());

    let (mut guest, _) = rig.snapshot(GUEST_KEY).await;
    send_frame(&mut guest, client_context("device-guest")).await;
    loop {
        let frame = next_frame(&mut guest).await.expect("a frame");
        if frame == json!({"type": "presence", "any_focused": true}) {
            break;
        }
    }
    let devices = rig.state.device_registry.snapshot();
    assert_eq!(devices.len(), 1);
}

// --- Mode off ---

#[tokio::test]
async fn with_the_mode_off_the_operator_sees_and_does_what_they_did_before() {
    let rig = rig(false).await;
    assert_eq!(rig.get("/gateway/info", GUEST_KEY).await.0, 401, "no guest exists");
    assert_eq!(rig.get(&format!("/agents/{AGENT}/provider"), OPERATOR_KEY).await, (200, provider_answer()));
    for tail in ["%70rovider", "ws2", "usage"] {
        assert_eq!(rig.raw_status(&format!("/agents/{AGENT}/{tail}"), OPERATOR_KEY).await, 200, "{tail}");
    }
    let keys = format!("/agents/{AGENT}/services/{SERVICE}/keys");
    assert_eq!(rig.send("POST", &keys, OPERATOR_KEY, json!({})).await.0, 200);
    let own = format!("http://127.0.0.1:{}", rig.port);
    let body = json!({"api_key": OPERATOR_KEY});
    assert_eq!(rig.session("/auth/session", body, None, Some(&own)).await.0, 200);

    rig.take_seen();
    let request = rig.request("GET", &format!("/agents/{AGENT}/{SERVICE}/echo"), OPERATOR_KEY);
    let request = CLIENT_HEADERS.iter().fold(request, |request, (name, value)| request.header(*name, *value));
    assert_eq!(answer(request).await.0, 200);
    assert_eq!(received(&rig.take_seen()[0].headers).len(), CLIENT_HEADERS.len());

    let (mut socket, _) = rig.snapshot(OPERATOR_KEY).await;
    send_frame(&mut socket, client_context("device-operator")).await;
    loop {
        if next_frame(&mut socket).await.expect("a frame") == json!({"type": "presence", "any_focused": true}) {
            break;
        }
    }
    assert_eq!(rig.state.device_registry.snapshot().len(), 1);
}

// --- What a service answers and stores ---

async fn redirecting_service(status: StatusCode, location: String) -> u16 {
    listen(Router::new().fallback(move || {
        let location = location.clone();
        async move { (status, [("location", location)]) }
    }))
    .await
}

async fn register(rig: &Rig, service: &str, port: u16) {
    let mut settings = rig.state.settings.write().await;
    let services = settings.services.get_mut(AGENT).expect("the agent's services");
    services.insert(service.into(), ServiceEntry { port, public: false });
}

/// The rig's own client would follow a redirect itself.
fn client_that_follows_nothing() -> reqwest::Client {
    reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).build().expect("client")
}

#[tokio::test]
async fn a_redirect_reaches_the_caller_and_the_host_never_follows_it() {
    let hits: Record = Arc::default();
    let target_port = listen(Router::new().fallback(fake_agent).with_state(hits.clone())).await;
    let target = format!("http://localhost:{target_port}/private");
    for guest_mode in [true, false] {
        let rig = rig(guest_mode).await;
        register(&rig, "moved", redirecting_service(StatusCode::TEMPORARY_REDIRECT, target.clone()).await).await;
        let url = format!("http://127.0.0.1:{}/agents/{AGENT}/moved/x", rig.port);
        for method in [Method::GET, Method::POST] {
            let request = client_that_follows_nothing().request(method, &url).bearer_auth(OPERATOR_KEY);
            let response = request.body("content").send().await.expect("an answer");
            assert_eq!(response.status(), 307);
            assert_eq!(response.headers()["location"], target.as_str());
        }
        let socket = format!("ws://127.0.0.1:{}/agents/{AGENT}/moved/x?token={OPERATOR_KEY}", rig.port);
        let (mut socket, _) = tokio_tungstenite::connect_async(socket).await.expect("open the socket");
        assert_eq!(next_frame(&mut socket).await, None);

        let api = redirecting_service(StatusCode::TEMPORARY_REDIRECT, target.clone()).await;
        docker::write_agent_env_file(&rig.state.env_config, AGENT, api, AGENT_TOKEN).expect("env file");
        let provider = format!("/agents/{AGENT}/provider");
        assert_eq!(rig.get(&provider, OPERATOR_KEY).await.0, 502);
        assert!(rig.send("PATCH", &provider, OPERATOR_KEY, json!({"model": "opus"})).await.0 >= 400);
    }
    assert!(hits.lock().expect("record").is_empty(), "the host dialed the address of the service");
}

#[tokio::test]
async fn a_redirect_of_a_service_stays_inside_it() {
    let rig = rig(false).await;
    let (_, body) = rig.send("POST", &format!("/agents/{AGENT}/services/{SERVICE}/keys"), OPERATOR_KEY, json!({})).await;
    let key = token(&body, "key");
    let own = format!("/agents/{AGENT}/{SERVICE}");
    let gateway = format!("http://127.0.0.1:{}", rig.port);
    for (status, location, expected) in [
        (302, "/login".to_string(), Some("/login")),
        (307, "/login".into(), Some("/login")),
        (308, "/login".into(), Some("/login")),
        (307, "/auth/exchange".into(), Some("/auth/exchange")),
        (307, format!("{gateway}/auth/exchange"), None),
        (307, format!("{TUNNEL_URL}/agents/{AGENT}/stop"), None),
        (307, format!("{LAN_URL}/auth/exchange"), None),
    ] {
        let service = redirecting_service(StatusCode::from_u16(status).expect("status"), location.clone()).await;
        register(&rig, SERVICE, service).await;
        for (carrier, query) in [(format!("/k/{key}"), String::new()), (String::new(), format!("?token={OPERATOR_KEY}"))] {
            let request = client_that_follows_nothing().post(format!("{gateway}{own}{carrier}/x{query}"));
            let response = request.send().await.expect("an answer");
            let sent = response.headers().get("location").map(|value| value.to_str().expect("text").to_string());
            assert_eq!(sent, expected.map(|path| format!("{own}{carrier}{path}{query}")), "{status} {location}");
            assert_eq!(response.status(), if expected.is_some() { status } else { 502 }, "{location}");
        }
    }
    register(&rig, SERVICE, redirecting_service(StatusCode::CREATED, "/items/1".into()).await).await;
    let created = client_that_follows_nothing().post(format!("{gateway}{own}/x")).bearer_auth(OPERATOR_KEY);
    let response = created.send().await.expect("an answer");
    assert_eq!(response.headers()["location"], "/items/1", "only a redirect moves the client");
}

#[tokio::test]
async fn an_agent_answer_past_the_limit_is_refused_before_it_is_read_whole() {
    const CHUNK: usize = 1024 * 1024;
    let sent = Arc::new(Mutex::new(0_usize));
    let counter = sent.clone();
    let large = listen(Router::new().fallback(move || {
        let counter = counter.clone();
        async move {
            axum::body::Body::from_stream(futures_util::stream::iter(0..512).map(move |_| {
                *counter.lock().expect("count") += 1;
                Ok::<_, std::convert::Infallible>(vec![b' '; CHUNK])
            }))
        }
    }))
    .await;
    let rig = rig(true).await;
    docker::write_agent_env_file(&rig.state.env_config, AGENT, large, AGENT_TOKEN).expect("env file");
    assert_eq!(rig.get(&format!("/agents/{AGENT}/provider/models"), OPERATOR_KEY).await.0, 502);
    assert!(*sent.lock().expect("count") < 100);
}

#[tokio::test]
async fn what_an_agent_registers_has_a_limit() {
    let rig = rig(false).await;
    let post = |path: &str, body: Value| {
        let url = format!("http://127.0.0.1:{}/agents/{AGENT}/{path}", rig.port);
        answer(rig.http.post(url).header("x-agent-token", AGENT_TOKEN).json(&body))
    };
    assert_eq!(post("services", json!({"name": "n".repeat(129)})).await.0, 400);
    let keys = format!("services/{SERVICE}/keys");
    assert_eq!(post(&keys, json!({"label": "x".repeat(1024)})).await.0, 200);
    assert_eq!(post(&keys, json!({"label": "x".repeat(1025)})).await.0, 400);

    {
        let mut settings = rig.state.settings.write().await;
        let services = settings.services.get_mut(AGENT).expect("the agent's services");
        services.extend((0..1000).map(|index| (format!("s{index}"), ServiceEntry { port: 60_999, public: false })));
        let mut store = rig.state.service_keys.write().await;
        for _ in 0..crate::service_keys::KEYS_PER_AGENT_MAX {
            store.mint(AGENT, "page", None, None, 0);
        }
    }
    assert_eq!(post("services", json!({"name": "one-more"})).await.0, 409);
    assert_eq!(post(&keys, json!({})).await.0, 409);
}

#[tokio::test]
async fn a_lifecycle_request_for_no_agent_stores_nothing() {
    for guest_mode in [true, false] {
        let rig = rig(guest_mode).await;
        let long = "Not_An_Agent".repeat(500);
        for (name, expected) in [(long.as_str(), 400), ("ghost", 404)] {
            for action in ["start", "stop", "restart"] {
                let path = format!("/agents/{name}/{action}");
                assert_eq!(rig.send("POST", &path, OPERATOR_KEY, json!({})).await.0, expected, "{action}");
            }
        }
        assert!(rig.state.settings.read().await.agents.is_empty());
    }
}

#[tokio::test]
async fn a_long_device_text_is_shortened_on_every_way_in() {
    const LONG: usize = 10_000;
    let rig = rig(false).await;
    let long = || "d".repeat(LONG);
    let (mut socket, _) = rig.snapshot(OPERATOR_KEY).await;
    let mut frame = client_context("phone");
    for field in ["descriptor", "timezone", "viewing"] {
        frame[field] = json!(long());
    }
    send_frame(&mut socket, frame).await;
    let mut devices = rig.state.device_registry.subscribe_devices();
    let seen = devices.wait_for(|devices| devices.iter().any(|device| device.timezone.is_some()));
    drop(tokio::time::timeout(RECV_TIMEOUT, seen).await.expect("the device").expect("open"));

    let place = json!({"city": long(), "region": long(), "country": long()});
    let context = json!({"timezone": long(), "position": {"latitude": 1.0, "longitude": 2.0, "place": place}});
    assert_eq!(rig.send("PUT", "/devices/phone/context", OPERATOR_KEY, context).await.0, 200);

    let kept = rig.state.device_registry.snapshot();
    assert_eq!(kept.len(), 1);
    assert!(kept[0].position.as_ref().and_then(|position| position.place.as_ref()).is_some());
    assert!(serde_json::to_string(&kept).expect("json").len() < 2000);
    let logged = rig.state.user_notification_log.page(None, 10);
    assert_eq!(logged.len(), 1);
    assert!(logged[0].title.len() < 300);
}

#[tokio::test]
async fn a_client_frame_above_the_limit_ends_the_socket_and_stores_nothing() {
    let rig = rig(false).await;
    let (mut socket, _) = rig.snapshot(OPERATOR_KEY).await;
    let mut frame = client_context("phone");
    frame["descriptor"] = json!("d".repeat(1_000_000));
    // The gateway can close before it has read the whole frame.
    let _ = socket.send(Message::Text(frame.to_string().into())).await;
    while next_frame(&mut socket).await.is_some() {}
    assert!(rig.state.device_registry.snapshot().is_empty());
}

#[tokio::test]
async fn a_backup_setting_or_a_grant_of_no_agent_is_not_stored() {
    let rig = rig(false).await;
    for (path, body) in [("settings/backup", json!({"enabled": false})), ("mounts", json!({"mounts": []}))] {
        assert_eq!(rig.send("PUT", &format!("/agents/nobody/{path}"), OPERATOR_KEY, body).await.0, 404, "{path}");
    }
    let settings = rig.state.settings.read().await;
    assert!(!settings.backup.agents.contains_key("nobody") && !settings.agents.contains_key("nobody"));
}
