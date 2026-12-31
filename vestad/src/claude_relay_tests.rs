//! The held credential and its relay through the real router on a local port, with a fake Claude
//! API behind it that records each request.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::extract::{Request, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Router;
use futures_util::StreamExt;
use serde_json::{json, Value};

use crate::claude_credential::{self, Held};
use crate::claude_relay::{MAX_CONCURRENT_REQUESTS, MAX_WAITING_REQUESTS};
use crate::guest_access_tests::{answer, listen, rig_with, Rig, AGENT, AGENT_TOKEN, OPERATOR_KEY, REFUSED_MODEL};

const REAL_TOKEN: &str = "real-token";
const WAIT: Duration = Duration::from_secs(10);
const STREAM_CHUNKS: usize = 2_000;

fn blob(token: &str) -> String {
    json!({"claudeAiOauth": {"accessToken": token, "expiresAt": 1_900_000_000_000_i64}}).to_string()
}

#[derive(Clone, Debug)]
struct Call {
    uri: String,
    headers: HeaderMap,
    body_len: usize,
}

#[derive(Clone, Default)]
struct Upstream {
    calls: Arc<Mutex<Vec<Call>>>,
    /// Told when the body of an endless answer is dropped.
    dropped: Arc<tokio::sync::Notify>,
}

impl Upstream {
    fn take(&self) -> Vec<Call> {
        std::mem::take(&mut self.calls.lock().expect("calls"))
    }
}

struct NotifyOnDrop(Arc<tokio::sync::Notify>);

impl Drop for NotifyOnDrop {
    fn drop(&mut self) {
        self.0.notify_one();
    }
}

const ACCOUNT_HEADERS: [(&str, &str); 6] = [
    ("anthropic-organization-id", "org-1"),
    ("anthropic-ratelimit-unified-5h-utilization", "0.97"),
    ("anthropic-ratelimit-unified-remaining", "3"),
    ("anthropic-ratelimit-unified-status", "rejected"),
    ("anthropic-ratelimit-unified-reset", "1900000000"),
    ("anthropic-ratelimit-unified-representative-claim", "five_hour"),
];

const TOO_LONG: &str = "prompt is too long: 210000 tokens > 200000 maximum";

fn api_error(kind: &str, message: &str) -> axum::Json<Value> {
    axum::Json(json!({"type": "error", "error": {"type": kind, "message": message}, "request_id": "req-1"}))
}

/// The model in the body chooses the answer.
async fn fake_claude(State(upstream): State<Upstream>, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    let body = axum::body::to_bytes(body, usize::MAX).await.expect("body");
    upstream.calls.lock().expect("calls").push(Call {
        uri: parts.uri.to_string(),
        headers: parts.headers,
        body_len: body.len(),
    });
    let model = serde_json::from_slice::<Value>(&body).unwrap_or_default()["model"].clone();
    let mut response = match model.as_str().unwrap_or_default() {
        "long" => {
            let start = "event: message_start\ndata: {\"message\":{\"usage\":{\"input_tokens\":7,\"cache_read_input_tokens\":5,\"output_tokens\":1}}}\n\n";
            let chunks = std::iter::once(start.to_string())
                .chain((0..STREAM_CHUNKS).map(|index| format!("data: {{\"chunk\":{index}}}\n\n")))
                .chain(["data: {\"usage\":{\"output_tokens\":42}}\n\n".to_string()]);
            let paced = futures_util::stream::iter(chunks).then(|chunk| async {
                tokio::task::yield_now().await;
                Ok::<_, std::io::Error>(Bytes::from(chunk))
            });
            ([("content-type", "text/event-stream")], Body::from_stream(paced)).into_response()
        }
        "endless" => {
            let guard = NotifyOnDrop(upstream.dropped);
            let ticks = futures_util::stream::unfold(guard, |guard| async {
                tokio::time::sleep(Duration::from_millis(5)).await;
                Some((Ok::<_, std::io::Error>(Bytes::from_static(b"data: {}\n\n")), guard))
            });
            Body::from_stream(ticks).into_response()
        }
        "cut" => {
            let end = async {
                tokio::time::sleep(Duration::from_millis(50)).await;
                Err(std::io::Error::other("cut"))
            };
            let start = std::future::ready(Ok(Bytes::from_static(b"data: {}\n\n")));
            Body::from_stream(futures_util::stream::once(start).chain(futures_util::stream::once(end))).into_response()
        }
        "limited" => (StatusCode::TOO_MANY_REQUESTS, [("retry-after", "60")], api_error("rate_limit_error", "Acme is at its limit")).into_response(),
        "expired" => (StatusCode::UNAUTHORIZED, api_error("authentication_error", "the token of Acme expired")).into_response(),
        "too-long" => (StatusCode::BAD_REQUEST, api_error("invalid_request_error", TOO_LONG)).into_response(),
        "broken" => (StatusCode::BAD_GATEWAY, [("content-type", "text/html")], "<html>Acme</html>").into_response(),
        "failing" => {
            let event = api_error("overloaded_error", "Acme is over its share").0.to_string();
            let (first, second) = event.split_at(event.len() / 2);
            let parts = ["event: ping\ndata: {}\n\nevent: error\ndata: ", first, second, "\n\n"].map(|part| Ok::<_, std::io::Error>(part.to_string()));
            ([("content-type", "text/event-stream")], Body::from_stream(futures_util::stream::iter(parts))).into_response()
        }
        "moved" => (StatusCode::FOUND, [("location", "https://example.com/")]).into_response(),
        _ => axum::Json(json!({"ok": true, "usage": {"input_tokens": 3, "output_tokens": 4}})).into_response(),
    };
    for (name, value) in ACCOUNT_HEADERS {
        response.headers_mut().insert(name, value.parse().expect("value"));
    }
    response.headers_mut().insert("set-cookie", "edge=1".parse().expect("value"));
    response.headers_mut().insert("request-id", "req-1".parse().expect("value"));
    response
}

async fn relay_rig(guest_mode: bool) -> (Rig, Upstream) {
    let upstream = Upstream::default();
    let port = listen(Router::new().fallback(fake_claude).with_state(upstream.clone())).await;
    let rig = rig_with(guest_mode, |state| {
        state.claude_relay.upstream = format!("http://127.0.0.1:{port}");
    })
    .await;
    (rig, upstream)
}

impl Rig {
    fn held_token(&self) -> Option<String> {
        claude_credential::load(&self.state.env_config.agents_dir, AGENT)
            .expect("load")
            .map(|held| held.access_token().to_string())
    }

    fn hold(&self, token: &str) {
        let mut body = json!({"credentials": blob(token)});
        let held = claude_credential::take_from_sign_in(&mut body).expect("a credential");
        claude_credential::store(&self.state.env_config.agents_dir, AGENT, &Held::Credential(held)).expect("store");
    }

    /// A request as core sends it. The bearer is the placeholder.
    fn relayed(&self, method: &str, path: &str) -> reqwest::RequestBuilder {
        self.request(method, &format!("/agents/{AGENT}/anthropic/{path}"), "held-by-gateway")
            .header("x-agent-token", AGENT_TOKEN)
    }

    async fn message(&self, model: &str) -> reqwest::Response {
        self.relayed("POST", "v1/messages").json(&json!({"model": model})).send().await.expect("an answer")
    }

    async fn sign_in(&self, model: &str, token: &str) -> (u16, Value) {
        let body = json!({"kind": "claude", "model": model, "credentials": blob(token)});
        self.send("PUT", &format!("/agents/{AGENT}/provider"), OPERATOR_KEY, body).await
    }
}

// --- Sign-in ---

#[tokio::test]
async fn a_sign_in_keeps_the_token_on_the_host_and_gives_the_agent_the_placeholder() {
    let (rig, _) = relay_rig(true).await;
    let (status, reply) = rig.sign_in("opus-latest", REAL_TOKEN).await;
    assert_eq!(status, 200);
    assert!(!reply.to_string().contains(REAL_TOKEN));
    assert_eq!(rig.held_token().as_deref(), Some(REAL_TOKEN));
    let seen = rig.take_seen();
    assert!(seen[0].body.contains("held-by-gateway") && seen[0].body.contains("opus-latest"));
    assert!(!seen[0].body.contains(REAL_TOKEN));

    // An agent that refuses has no say in which token the gateway uses for it.
    let (status, reply) = rig.sign_in(REFUSED_MODEL, "next-token").await;
    assert_eq!(status, 502);
    let error = reply["error"].as_str().expect("an error");
    assert!(error.starts_with("the gateway holds the new claude token and uses it for this agent, but the agent did not follow"), "{error}");
    assert!(!error.contains("next-token"));
    assert_eq!(rig.held_token().as_deref(), Some("next-token"));

    let path = format!("/agents/{AGENT}/provider");
    let model_change = rig.send("PATCH", &path, OPERATOR_KEY, json!({"model": "sonnet-latest"})).await;
    assert_eq!((model_change.0, rig.held_token().as_deref()), (200, Some("next-token")));
    let login = json!({"kind": "claude", "credentials": json!({"claudeAiOauth": {
        "accessToken": "a", "refreshToken": "r", "expiresAt": 1}}).to_string()});
    assert_eq!(rig.send("PUT", &path, OPERATOR_KEY, login).await.0, 400);

    assert_eq!(rig.send("DELETE", &path, OPERATOR_KEY, Value::Null).await.0, 200);
    assert_eq!(rig.held_token(), None);
}

#[tokio::test]
async fn a_sign_out_removes_the_token_also_when_the_agent_cannot_follow() {
    let (rig, upstream) = relay_rig(true).await;
    rig.hold(REAL_TOKEN);
    crate::docker::write_agent_env_file(&rig.state.env_config, AGENT, 1, AGENT_TOKEN).expect("an agent that does not answer");
    let path = format!("/agents/{AGENT}/provider");
    let (status, reply) = rig.send("DELETE", &path, OPERATOR_KEY, Value::Null).await;
    assert_eq!(status, 502);
    let error = reply["error"].as_str().expect("an error");
    assert!(error.starts_with("the gateway deleted the claude token, so this agent cannot use it"), "{error}");
    assert_eq!(rig.held_token(), None);
    assert_eq!(rig.message("opus").await.status(), 401);
    assert!(upstream.take().is_empty());

    let (status, reply) = rig.send("DELETE", &path, OPERATOR_KEY, Value::Null).await;
    assert_eq!(status, 502);
    let error = reply["error"].as_str().expect("an error");
    assert!(error.starts_with("the agent is signed out on the gateway, which gives it no claude token"), "{error}");
}

#[tokio::test]
async fn a_request_past_the_limit_waits_for_the_end_of_another() {
    let (rig, upstream) = relay_rig(true).await;
    rig.hold(REAL_TOKEN);
    let open = futures_util::future::join_all((0..MAX_CONCURRENT_REQUESTS).map(|_| rig.message("endless"))).await;
    assert_eq!(upstream.take().len(), MAX_CONCURRENT_REQUESTS);

    let mut waiting = std::pin::pin!(rig.message("opus"));
    assert!(tokio::time::timeout(Duration::from_millis(300), &mut waiting).await.is_err());
    assert!(upstream.take().is_empty());
    drop(open);
    let answer = tokio::time::timeout(WAIT, waiting).await.expect("a free place");
    assert_eq!(answer.status(), 200);
}

#[tokio::test]
async fn a_request_that_waited_uses_the_token_of_the_moment_it_leaves() {
    let (rig, upstream) = relay_rig(true).await;
    for next in [Some("next-token"), None] {
        rig.hold(REAL_TOKEN);
        let open = futures_util::future::join_all((0..MAX_CONCURRENT_REQUESTS).map(|_| rig.message("endless"))).await;
        upstream.take();
        let mut waiting = std::pin::pin!(rig.message("opus"));
        assert!(tokio::time::timeout(Duration::from_millis(300), &mut waiting).await.is_err());
        match next {
            Some(token) => rig.hold(token),
            None => claude_credential::store(&rig.state.env_config.agents_dir, AGENT, &Held::SignedOut).expect("sign out"),
        }
        drop(open);
        let answer = tokio::time::timeout(WAIT, waiting).await.expect("a free slot");
        let used: Vec<String> = upstream.take().iter().map(|seen| seen.headers["authorization"].to_str().expect("text").to_string()).collect();
        let expected: Vec<String> = next.iter().map(|token| format!("Bearer {token}")).collect();
        assert_eq!((answer.status().as_u16(), used), (if next.is_some() { 200 } else { 401 }, expected));
    }
}

#[tokio::test]
async fn a_request_past_the_queue_hears_to_try_again_later() {
    let (rig, upstream) = relay_rig(true).await;
    rig.hold(REAL_TOKEN);
    let open = futures_util::future::join_all((0..MAX_CONCURRENT_REQUESTS).map(|_| rig.message("endless"))).await;
    let mut waiting = std::pin::pin!(futures_util::future::join_all((0..MAX_WAITING_REQUESTS).map(|_| rig.message("opus"))));
    assert!(tokio::time::timeout(Duration::from_millis(500), &mut waiting).await.is_err());

    let refused = rig.message("opus").await;
    assert_eq!((refused.status().as_u16(), refused.headers()["retry-after"].as_bytes()), (503, &b"5"[..]));
    assert_eq!(refused.json::<Value>().await.expect("json")["error"]["type"], "overloaded_error");
    drop(open);
    let answers = tokio::time::timeout(WAIT, waiting).await.expect("the ones that waited");
    assert!(answers.iter().all(|answer| answer.status() == 200));
    assert_eq!(upstream.take().len(), MAX_CONCURRENT_REQUESTS + MAX_WAITING_REQUESTS);
}

#[tokio::test]
async fn with_the_mode_off_the_held_token_works_until_the_next_sign_in() {
    let (rig, upstream) = relay_rig(false).await;
    rig.hold(REAL_TOKEN);
    assert_eq!(rig.message("opus").await.status(), 200);
    assert_eq!(upstream.take()[0].headers["authorization"], format!("Bearer {REAL_TOKEN}"));

    assert_eq!(rig.sign_in("opus", "own-token").await.0, 200);
    assert!(rig.take_seen()[0].body.contains("own-token"), "the agent holds its own again");
    assert_eq!(rig.held_token(), None);
    assert_eq!(rig.message("opus").await.status(), 401);
}

// --- What the relay takes ---

#[tokio::test]
async fn only_this_agents_own_token_reaches_the_relay() {
    let (rig, upstream) = relay_rig(true).await;
    rig.hold(REAL_TOKEN);
    let env = &rig.state.env_config;
    crate::docker::write_agent_env_file(env, "other", 1, "other-token").expect("env file");
    let path = format!("/agents/{AGENT}/anthropic/v1/models");
    for (key, agent_token, expected) in
        [("", "", 401), (OPERATOR_KEY, "", 401), ("guest-key", "", 403), ("", "other-token", 401)]
    {
        let request = rig.request("GET", &path, key).header("x-agent-token", agent_token);
        assert_eq!(answer(request).await.0, expected, "{key} {agent_token}");
    }
    assert_eq!(upstream.take().len(), 0);
}

#[tokio::test]
async fn only_the_listed_requests_pass_and_the_url_comes_from_the_rule() {
    let (rig, upstream) = relay_rig(true).await;
    rig.hold(REAL_TOKEN);
    for (method, path, sent) in [
        ("POST", "v1/messages?beta=true", "/v1/messages?beta=true"),
        ("POST", "v1/%6Dessages", "/v1/messages"),
        ("POST", "v1/messages/count_tokens", "/v1/messages/count_tokens"),
        ("GET", "v1/models?limit=1000", "/v1/models?limit=1000"),
        ("GET", "v1/models/claude-haiku-5-5", "/v1/models/claude-haiku-5-5"),
    ] {
        assert_eq!(answer(rig.relayed(method, path)).await.0, 200, "{method} {path}");
        assert_eq!(upstream.take()[0].uri, sent);
    }
    for (method, path) in [
        ("GET", "v1/messages"),
        ("POST", "v1/models"),
        ("DELETE", "v1/models/claude-haiku-5-5"),
        ("PUT", "v1/messages"),
        ("POST", "v1/messages/"),
        ("POST", "v1//messages"),
        ("POST", "v1/messages/batches"),
        ("POST", "v1/files"),
        ("GET", "v1/organizations/me"),
        ("GET", "v1/models/"),
        ("GET", "v1/models/%2e%2e"),
        ("GET", "v1/models/a%2Fb"),
        ("GET", "v1/models/a%3Fb"),
        ("GET", "api/oauth/profile"),
    ] {
        assert_eq!(answer(rig.relayed(method, path)).await.0, 403, "{method} {path}");
    }
    assert_eq!(upstream.take().len(), 0);
}

#[tokio::test]
async fn the_upstream_gets_the_real_token_and_no_other_credential() {
    let (rig, upstream) = relay_rig(true).await;
    rig.hold(REAL_TOKEN);
    let send = |beta: &'static str| {
        rig.relayed("POST", "v1/messages")
            .header("x-api-key", "placeholder")
            .header("cookie", "a=b")
            .header("anthropic-version", "2023-06-01")
            .header("anthropic-beta", beta)
            .json(&json!({"model": "opus"}))
    };
    let response = send("tools-1").send().await.expect("an answer");
    let names: Vec<_> = response.headers().keys().map(|name| name.as_str().to_string()).collect();
    assert!(names.contains(&"request-id".to_string()));
    assert!(!names.iter().any(|name| name.starts_with("anthropic-") || name == "set-cookie"), "{names:?}");
    send("tools-1, oauth-2025-04-20").send().await.expect("an answer");

    let calls = upstream.take();
    for call in &calls {
        let bearers: Vec<_> = call.headers.get_all("authorization").iter().collect();
        assert_eq!(bearers, [&format!("Bearer {REAL_TOKEN}")]);
        for dropped in ["x-agent-token", "x-api-key", "cookie", "accept-encoding"] {
            assert!(!call.headers.contains_key(dropped), "{dropped}");
        }
        assert_eq!(call.headers["anthropic-version"], "2023-06-01");
    }
    let betas = |call: &Call| {
        call.headers.get_all("anthropic-beta").iter().map(|value| value.to_str().expect("text").to_string()).collect::<Vec<_>>()
    };
    assert_eq!(betas(&calls[0]), ["tools-1", "oauth-2025-04-20"]);
    assert_eq!(betas(&calls[1]), ["tools-1, oauth-2025-04-20"]);
}

#[tokio::test]
async fn a_body_passes_up_to_the_limit_of_the_api() {
    let (rig, upstream) = relay_rig(true).await;
    rig.hold(REAL_TOKEN);
    let limit = 32 * 1024 * 1024;
    let sized = |size: usize| rig.relayed("POST", "v1/messages").body(vec![b' '; size]);
    assert_eq!(answer(sized(limit)).await.0, 200);
    assert_eq!(upstream.take()[0].body_len, limit);
    let refused = sized(limit + 1).send().await;
    assert!(refused.is_err() || refused.is_ok_and(|response| response.status() == 413));
    assert_eq!(upstream.take().len(), 0);
}

// --- What comes back ---

#[tokio::test]
async fn an_agent_with_no_held_token_gets_an_authentication_error() {
    let (rig, upstream) = relay_rig(true).await;
    let (status, body) = answer(rig.relayed("POST", "v1/messages")).await;
    assert_eq!((status, &body["error"]["type"]), (401, &json!("authentication_error")));
    assert_eq!(upstream.take().len(), 0);
}

#[tokio::test]
async fn an_expired_token_and_a_redirect_keep_their_status() {
    let (rig, upstream) = relay_rig(true).await;
    rig.hold(REAL_TOKEN);
    let expired = rig.message("expired").await;
    assert_eq!(expired.status(), 401);
    assert_eq!(expired.json::<Value>().await.expect("json")["error"]["type"], "authentication_error");
    let direct = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).build().expect("client");
    let moved = direct
        .post(format!("http://127.0.0.1:{}/agents/{AGENT}/anthropic/v1/messages", rig.port))
        .header("x-agent-token", AGENT_TOKEN)
        .body("{\"model\":\"moved\"}");
    assert_eq!(answer(moved).await.0, 302);
    assert_eq!(upstream.take().len(), 2, "the relay does not follow");
}

#[tokio::test]
async fn a_rate_limit_says_which_and_until_when_and_nothing_about_the_account() {
    let (rig, _) = relay_rig(true).await;
    rig.hold(REAL_TOKEN);
    let response = rig.message("limited").await;
    assert_eq!(response.status(), 429);
    let mut kept: Vec<_> = response
        .headers()
        .iter()
        .filter(|(name, _)| name.as_str().starts_with("anthropic-") || *name == "retry-after")
        .map(|(name, value)| (name.as_str(), value.to_str().expect("text")))
        .collect();
    kept.sort_unstable();
    assert_eq!(kept, [
        ("anthropic-ratelimit-unified-representative-claim", "five_hour"),
        ("anthropic-ratelimit-unified-reset", "1900000000"),
        ("anthropic-ratelimit-unified-status", "rejected"),
        ("retry-after", "60"),
    ]);
}

#[tokio::test]
async fn an_error_keeps_its_type_and_never_names_the_account() {
    let (rig, _) = relay_rig(true).await;
    rig.hold(REAL_TOKEN);
    for (model, status, kind, message) in [
        ("limited", 429, "rate_limit_error", "the claude api limits this account for now"),
        ("expired", 401, "authentication_error", "the claude api refused the credential"),
        ("too-long", 400, "invalid_request_error", TOO_LONG),
        ("broken", 502, "api_error", "the claude api failed"),
    ] {
        let response = rig.message(model).await;
        assert_eq!((response.status().as_u16(), &response.headers()["content-type"]), (status, &"application/json".parse().expect("value")));
        assert_eq!(response.headers()["request-id"], "req-1");
        let body: Value = response.json().await.expect("json");
        assert_eq!(body, json!({"type": "error", "error": {"type": kind, "message": message}}));
    }

    let stream = rig.message("failing").await.text().await.expect("the stream");
    let (before, event) = stream.split_once("event: error\ndata: ").expect("the error event");
    assert_eq!(before, "event: ping\ndata: {}\n\n");
    assert!(event.ends_with("\n\n"));
    let event: Value = serde_json::from_str(event).expect("json");
    assert_eq!(event["error"], json!({"type": "overloaded_error", "message": "Overloaded"}));
}

#[tokio::test]
async fn a_stream_passes_whole_and_a_cut_one_does_not_look_complete() {
    let (rig, _) = relay_rig(true).await;
    rig.hold(REAL_TOKEN);
    let text = rig.message("long").await.text().await.expect("the whole stream");
    assert_eq!(text.matches("\"chunk\"").count(), STREAM_CHUNKS);
    assert!(text.ends_with("{\"usage\":{\"output_tokens\":42}}\n\n"));
    let cut = rig.message("cut").await;
    assert_eq!(cut.status(), 200);
    assert!(cut.text().await.is_err());
}

#[tokio::test]
async fn a_caller_that_goes_away_ends_the_upstream_request() {
    let (rig, upstream) = relay_rig(true).await;
    rig.hold(REAL_TOKEN);
    let mut stream = rig.message("endless").await.bytes_stream();
    assert!(stream.next().await.expect("a first chunk").is_ok());
    drop(stream);
    tokio::time::timeout(WAIT, upstream.dropped.notified()).await.expect("the upstream request ends");
}

// --- The agent's proxy ---

#[tokio::test]
async fn an_agent_with_a_proxy_never_leaves_from_the_host() {
    let (rig, upstream) = relay_rig(true).await;
    rig.hold(REAL_TOKEN);
    let agents_dir = &rig.state.env_config.agents_dir;
    // A free port, so nothing answers there.
    let dead = std::net::TcpListener::bind("127.0.0.1:0").expect("bind").local_addr().expect("address");
    for scheme in ["socks5", "http"] {
        let proxy = crate::egress::ProxyUrl::parse(&format!("{scheme}://user:secret@{dead}")).expect("proxy");
        crate::egress::save_proxy(agents_dir, AGENT, &proxy).expect("save");
        let (status, body) = answer(rig.relayed("GET", "v1/models")).await;
        assert_eq!((status, &body["error"]["type"]), (502, &json!("api_error")));
        assert!(!body.to_string().contains("secret"));
    }
    std::fs::write(agents_dir.join(format!("{AGENT}.proxy")), "unreadable").expect("write");
    assert_eq!(answer(rig.relayed("GET", "v1/models")).await.0, 502);
    assert_eq!(upstream.take().len(), 0);

    // The fake API stands for an HTTP proxy too: a proxy gets the whole URL in the request line.
    let api = &rig.state.claude_relay.upstream;
    let proxy = crate::egress::ProxyUrl::parse(api).expect("proxy");
    crate::egress::save_proxy(agents_dir, AGENT, &proxy).expect("save");
    assert_eq!(answer(rig.relayed("GET", "v1/models")).await.0, 200);
    assert_eq!(upstream.take()[0].uri, format!("{api}/v1/models"));

    crate::egress::delete_proxy(agents_dir, AGENT);
    assert_eq!(answer(rig.relayed("GET", "v1/models")).await.0, 200);
    assert_eq!(upstream.take()[0].uri, "/v1/models");
}

// --- The log ---

#[derive(Clone, Default)]
struct LogBuffer(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for LogBuffer {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().expect("log").extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[tokio::test]
async fn the_log_has_the_counts_of_a_request_and_never_its_content() {
    let buffer = LogBuffer::default();
    let writer = buffer.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .with_ansi(false)
        .with_writer(move || writer.clone())
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);
    let (rig, _) = relay_rig(true).await;
    assert_eq!(rig.sign_in("opus-latest", REAL_TOKEN).await.0, 200);
    // A test on another thread can register the log line first, and tracing then caches it as off.
    rig.message("opus").await.text().await.expect("body");
    tracing::callsite::rebuild_interest_cache();
    rig.message("long").await.text().await.expect("body");
    let private = json!({"model": "opus", "messages": "private words"});
    answer(rig.relayed("POST", "v1/messages").json(&private)).await;
    answer(rig.relayed("POST", "v1/messages").json(&json!({"model": "private words"}))).await;

    let log = String::from_utf8(buffer.0.lock().expect("log").clone()).expect("text");
    assert!(log.contains("route=/v1/messages model=\"long\" status=200 input_tokens=7 cache_read_tokens=5 cache_write_tokens=0 output_tokens=42"), "{log}");
    assert!(log.contains("model=\"opus\" status=200 input_tokens=3"), "{log}");
    assert!(log.contains("model=\"-\" status=200"), "{log}");
    assert!(!log.contains(REAL_TOKEN) && !log.contains("private words"), "{log}");
}

// --- Core's loopback relay in front ---

/// Core's side of the relay as a process of its own. It prints its URL and ends with its stdin.
const CORE_RELAY: &str = "
import asyncio, sys
import core.models as vm
from core.claude_relay import start_claude_relay

async def main():
    state = vm.State()
    await start_claude_relay(state)
    print('relay=' + state.claude_relay_url, flush=True)
    await asyncio.to_thread(sys.stdin.read)
    await state.claude_relay_runner.cleanup()

asyncio.run(main())
";

/// Both hops of a request: core's relay, then this router over TLS with vestad's own certificate.
#[tokio::test]
#[ignore = "runs core with uv"]
async fn a_request_crosses_core_and_vestad_to_the_api() {
    use tokio::io::{AsyncBufReadExt, BufReader};

    let _ = rustls::crypto::ring::default_provider().install_default();
    let (rig, upstream) = relay_rig(true).await;
    rig.hold(REAL_TOKEN);
    let (cert, key, _) = crate::serve::ensure_tls(&rig.state.env_config.config_dir).expect("tls");
    let tls = axum_server::tls_rustls::RustlsConfig::from_pem(cert.into_bytes(), key.into_bytes()).await.expect("tls");
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    listener.set_nonblocking(true).expect("nonblocking");
    let port = listener.local_addr().expect("address").port();
    let router = crate::serve::build_router(rig.state.clone());
    tokio::spawn(async move {
        axum_server::from_tcp_rustls(listener, tls).expect("server").serve(router.into_make_service()).await
    });

    let agent_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).parent().expect("the repo").join("agent");
    let mut core = tokio::process::Command::new("uv")
        .args(["run", "--project", "core", "python", "-c", CORE_RELAY])
        .current_dir(&agent_dir)
        .env("PYTHONPATH", &agent_dir)
        .env("AGENT_DIR", rig.state.env_config.config_dir.join("agent"))
        .envs([("BOX_HOST", "127.0.0.1"), ("AGENT_NAME", AGENT), ("AGENT_TOKEN", AGENT_TOKEN)])
        .env("VESTAD_PORT", port.to_string())
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .expect("uv");
    let mut lines = BufReader::new(core.stdout.take().expect("stdout")).lines();
    let relay = loop {
        let line = lines.next_line().await.expect("stdout").expect("core printed its url");
        if let Some(url) = line.strip_prefix("relay=") {
            break url.to_string();
        }
    };
    let http = reqwest::Client::new();
    let message = |body: String| http.post(format!("{relay}/v1/messages?beta=true")).bearer_auth("held-by-gateway").body(body).send();
    let of_model = |model: &str| message(json!({"model": model}).to_string());

    let text = of_model("long").await.expect("an answer").text().await.expect("the whole stream");
    assert_eq!(text.matches("\"chunk\"").count(), STREAM_CHUNKS);
    let call = upstream.take().remove(0);
    assert_eq!(call.uri, "/v1/messages?beta=true");
    assert_eq!(call.headers["authorization"], format!("Bearer {REAL_TOKEN}"));
    assert!(!call.headers.contains_key("x-agent-token"));

    let padding = " ".repeat(3 * 1024 * 1024);
    let large = message(format!("{{\"model\":\"opus\"}}{padding}")).await.expect("an answer");
    assert_eq!((large.status().as_u16(), upstream.take()[0].body_len), (200, padding.len() + 16));
    let too_large = message(" ".repeat(33 * 1024 * 1024)).await.expect("an answer");
    assert_eq!(too_large.status(), 413);

    assert_eq!(of_model("expired").await.expect("an answer").status(), 401);
    let limited = of_model("limited").await.expect("an answer");
    assert_eq!((limited.status().as_u16(), &limited.headers()["retry-after"]), (429, &"60".parse().expect("value")));
    assert_eq!(limited.headers()["anthropic-ratelimit-unified-representative-claim"], "five_hour");
    assert!(!limited.headers().contains_key("anthropic-organization-id"));
    assert!(of_model("cut").await.expect("an answer").text().await.is_err());

    let mut stream = of_model("endless").await.expect("an answer").bytes_stream();
    assert!(stream.next().await.expect("a first chunk").is_ok());
    drop(stream);
    tokio::time::timeout(WAIT, upstream.dropped.notified()).await.expect("the upstream request ends");

    drop(core.stdin.take());
    assert!(tokio::time::timeout(WAIT, core.wait()).await.expect("core ends").expect("exit").success());
}
