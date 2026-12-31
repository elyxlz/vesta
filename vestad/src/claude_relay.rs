//! The relay that carries an agent's Claude requests when the gateway holds the credential
//! (`claude_credential.rs`): core's loopback server sends them here, and this route adds the token
//! the container never sees. It leaves through the agent's own egress proxy, never around it.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Body;
use axum::extract::{Path, Request, State};
use axum::http::{header, HeaderMap, HeaderName, HeaderValue, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use futures_util::StreamExt;
use serde_json::Value;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use crate::egress::ProxyUrl;
use crate::state::SharedState;

const ANTHROPIC_API: &str = "https://api.anthropic.com";
/// The largest request the Messages API takes.
const MAX_BODY_BYTES: usize = 32 * 1024 * 1024;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// The longest silence inside an answer. There is no limit on the whole of one, since it streams.
const READ_TIMEOUT: Duration = Duration::from_mins(10);
const BETA_HEADER: &str = "anthropic-beta";
/// What the API asks of a request that a subscription token signs.
const OAUTH_BETA: &str = "oauth-2025-04-20";

/// Request headers that stop here: the credentials of either hop, and what describes the hop.
/// `accept-encoding` is one, since the token counts are read from the answer as it passes.
const DROPPED_REQUEST_HEADERS: [&str; 13] = [
    "authorization",
    "x-api-key",
    "x-agent-token",
    "proxy-authorization",
    "cookie",
    "host",
    "connection",
    "keep-alive",
    "te",
    "upgrade",
    "transfer-encoding",
    "content-length",
    "accept-encoding",
];
const DROPPED_RESPONSE_HEADERS: [&str; 5] =
    ["connection", "keep-alive", "transfer-encoding", "content-length", "set-cookie"];
/// The account's facts travel under this prefix: its organization, and how much of its limits is
/// used. An agent gets none, except on a 429 the ones that tell it which limit and until when.
const ACCOUNT_HEADER_PREFIX: &str = "anthropic-";
const RATE_LIMITED_HEADERS: [&str; 3] = [
    "anthropic-ratelimit-unified-status",
    "anthropic-ratelimit-unified-reset",
    "anthropic-ratelimit-unified-representative-claim",
];

/// How many requests of one agent are under way at once; the next ones wait. Each can hold a body
/// of `MAX_BODY_BYTES`. A main loop with a full set of subagents stays below it.
pub(crate) const MAX_CONCURRENT_REQUESTS: usize = 24;
/// How many of them can wait. Past it the CLI hears that the API is overloaded, and tries again.
pub(crate) const MAX_WAITING_REQUESTS: usize = 48;
const RETRY_AFTER_SECS: &str = "5";

const MAX_ID_LEN: usize = 128;
/// The longest line of an answer that is read for token counts.
const MAX_SCANNED_LINE_BYTES: usize = 256 * 1024;
const MAX_ERROR_BODY_BYTES: usize = 64 * 1024;

pub(crate) struct Relay {
    pub(crate) upstream: String,
    /// One client for each agent, with the proxy it was built for.
    clients: Mutex<HashMap<String, (Option<ProxyUrl>, reqwest::Client)>>,
    queues: Mutex<HashMap<String, Queue>>,
}

/// The requests of one agent: `places` counts all of them, `slots` the ones under way.
#[derive(Clone)]
struct Queue {
    places: Arc<Semaphore>,
    slots: Arc<Semaphore>,
}

impl Default for Queue {
    fn default() -> Self {
        Self {
            places: Arc::new(Semaphore::new(MAX_CONCURRENT_REQUESTS + MAX_WAITING_REQUESTS)),
            slots: Arc::new(Semaphore::new(MAX_CONCURRENT_REQUESTS)),
        }
    }
}

/// A request's place and slot. Both are free again when its answer has ended.
type Slot = (OwnedSemaphorePermit, OwnedSemaphorePermit);

impl Default for Relay {
    fn default() -> Self {
        Self { upstream: ANTHROPIC_API.to_string(), clients: Mutex::default(), queues: Mutex::default() }
    }
}

impl Relay {
    /// Wait for a slot among the requests of `agent`, `None` when too many wait already.
    async fn slot(&self, agent: &str) -> Option<Slot> {
        let queue = {
            let mut queues = self.queues.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            queues.entry(agent.to_string()).or_default().clone()
        };
        let place = queue.places.try_acquire_owned().ok()?;
        Some((place, queue.slots.acquire_owned().await.ok()?))
    }

    /// The client that leaves through `proxy`, built again when the agent's proxy changed.
    fn client(&self, agent: &str, proxy: Option<ProxyUrl>) -> Result<reqwest::Client, reqwest::Error> {
        let mut clients = self.clients.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some((built_for, client)) = clients.get(agent) {
            if *built_for == proxy {
                return Ok(client.clone());
            }
        }
        let mut builder = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(CONNECT_TIMEOUT)
            .read_timeout(READ_TIMEOUT);
        if let Some(proxy) = &proxy {
            builder = builder.proxy(reqwest::Proxy::all(remote_dns_url(proxy))?);
        }
        let client = builder.build()?;
        clients.insert(agent.to_string(), (proxy, client.clone()));
        Ok(client)
    }
}

/// The proxy with the names resolved on its side, so a lookup does not show the host's address.
fn remote_dns_url(proxy: &ProxyUrl) -> String {
    match proxy.raw().split_once("://") {
        Some((scheme, rest)) if scheme.eq_ignore_ascii_case("socks5") => format!("socks5h://{rest}"),
        _ => proxy.raw().to_string(),
    }
}

fn is_safe_id(id: &str) -> bool {
    (1..=MAX_ID_LEN).contains(&id.len())
        && id != "."
        && id != ".."
        && id.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
}

/// The upstream path of a request the relay carries, built from the rule that matched and never
/// from the request's own path. `None` for every other request.
fn upstream_path(method: &Method, decoded_path: &str) -> Option<String> {
    match (method.as_str(), decoded_path) {
        ("POST", "v1/messages") => Some("/v1/messages".to_string()),
        ("POST", "v1/messages/count_tokens") => Some("/v1/messages/count_tokens".to_string()),
        ("GET", "v1/models") => Some("/v1/models".to_string()),
        ("GET", path) => path
            .strip_prefix("v1/models/")
            .filter(|id| is_safe_id(id))
            .map(|id| format!("/v1/models/{id}")),
        _ => None,
    }
}

fn upstream_headers(incoming: &HeaderMap, access_token: &str) -> Option<HeaderMap> {
    let mut headers = HeaderMap::new();
    for (name, value) in incoming {
        if !DROPPED_REQUEST_HEADERS.contains(&name.as_str()) {
            headers.append(name.clone(), value.clone());
        }
    }
    let has_oauth_beta = headers.get_all(BETA_HEADER).iter().any(|value| {
        value.to_str().is_ok_and(|list| list.split(',').any(|beta| beta.trim() == OAUTH_BETA))
    });
    if !has_oauth_beta {
        headers.append(BETA_HEADER, HeaderValue::from_static(OAUTH_BETA));
    }
    let mut bearer = HeaderValue::try_from(format!("Bearer {access_token}")).ok()?;
    bearer.set_sensitive(true);
    headers.insert(header::AUTHORIZATION, bearer);
    Some(headers)
}

fn may_pass_back(status: StatusCode, name: &HeaderName) -> bool {
    let name = name.as_str();
    if name.starts_with(ACCOUNT_HEADER_PREFIX) {
        return status == StatusCode::TOO_MANY_REQUESTS && RATE_LIMITED_HEADERS.contains(&name);
    }
    !DROPPED_RESPONSE_HEADERS.contains(&name)
}

/// The relay's own refusal, in the shape the API gives one, which is what the CLI can read.
fn refusal(status: StatusCode, kind: &str, message: &str) -> Response {
    let body = serde_json::json!({"type": "error", "error": {"type": kind, "message": message}});
    (status, Json(body)).into_response()
}

fn requested_model(body: &[u8]) -> Option<String> {
    #[derive(serde::Deserialize)]
    struct Requested {
        model: String,
    }
    serde_json::from_slice::<Requested>(body)
        .ok()
        .map(|requested| requested.model)
        .filter(|model| is_safe_id(model))
}

/// One line in the gateway log for one request, written when its answer ends or is dropped.
struct RequestLog {
    agent: String,
    route: String,
    model: Option<String>,
    status: u16,
    answer: PassingAnswer,
    _slot: Slot,
}

impl Drop for RequestLog {
    fn drop(&mut self) {
        let counts = &self.answer.counts;
        tracing::info!(
            agent = %self.agent,
            route = %self.route,
            model = self.model.as_deref().unwrap_or("-"),
            status = self.status,
            input_tokens = counts.input,
            cache_read_tokens = counts.cache_read,
            cache_write_tokens = counts.cache_write,
            output_tokens = counts.output,
            "claude relay"
        );
    }
}

/// An answer on its way to the agent, one line at a time. An event of a stream is one line, and so
/// is a whole JSON answer. It reads the token counts and replaces the text of an error.
#[derive(Default)]
struct PassingAnswer {
    line: Vec<u8>,
    /// The line is longer than any that is read here, so it passes in the parts it comes in.
    line_too_long: bool,
    counts: TokenCounts,
}

impl PassingAnswer {
    /// Take in `chunk` and give what of the answer is ready to go on.
    fn read(&mut self, chunk: &[u8]) -> Vec<u8> {
        let mut ready = Vec::with_capacity(self.line.len() + chunk.len());
        for part in chunk.split_inclusive(|byte| *byte == b'\n') {
            self.line.extend_from_slice(part);
            if part.ends_with(b"\n") {
                self.end_line(&mut ready);
            } else if self.line_too_long || self.line.len() > MAX_SCANNED_LINE_BYTES {
                self.line_too_long = true;
                ready.append(&mut self.line);
            }
        }
        ready
    }

    /// The rest of the answer. A JSON one has no newline at its end.
    fn finish(&mut self) -> Vec<u8> {
        let mut ready = Vec::new();
        self.end_line(&mut ready);
        ready
    }

    fn end_line(&mut self, ready: &mut Vec<u8>) {
        let mut line = std::mem::take(&mut self.line);
        if std::mem::take(&mut self.line_too_long) {
            ready.append(&mut line);
            return;
        }
        self.counts.read_line(&line);
        match crate::claude_errors::neutral_event(&line) {
            Some(neutral) => {
                ready.extend(neutral);
                ready.push(b'\n');
            }
            None => ready.append(&mut line),
        }
    }
}

#[derive(Default)]
struct TokenCounts {
    input: u64,
    cache_read: u64,
    cache_write: u64,
    output: u64,
}

impl TokenCounts {
    fn read_line(&mut self, line: &[u8]) {
        if !line.windows(7).any(|part| part == b"\"usage\"") {
            return;
        }
        let Ok(event) = serde_json::from_slice::<Value>(line.strip_prefix(b"data:").unwrap_or(line)) else {
            return;
        };
        for usage in [&event["usage"], &event["message"]["usage"]] {
            for (count, key) in [
                (&mut self.input, "input_tokens"),
                (&mut self.cache_read, "cache_read_input_tokens"),
                (&mut self.cache_write, "cache_creation_input_tokens"),
                (&mut self.output, "output_tokens"),
            ] {
                // The counts of a stream are running totals.
                *count = usage[key].as_u64().unwrap_or(*count);
            }
        }
    }
}

/// The body of an answer to the agent. A caller that goes away drops it, which ends the upstream
/// request and writes the log line with it.
fn passing_body(answer: reqwest::Response, log: RequestLog) -> Body {
    let parts = (answer.bytes_stream(), log, false);
    Body::from_stream(futures_util::stream::unfold(parts, |(mut chunks, mut log, ended)| async move {
        if ended {
            return None;
        }
        loop {
            let (ready, ended) = match chunks.next().await {
                Some(Ok(chunk)) => (Ok(log.answer.read(&chunk)), false),
                Some(Err(err)) => (Err(err.without_url()), true),
                None => (Ok(log.answer.finish()), true),
            };
            // A line that is not complete yet waits for its end.
            if ended || !matches!(&ready, Ok(bytes) if bytes.is_empty()) {
                return Some((ready, (chunks, log, ended)));
            }
        }
    }))
}

/// The start of an error's body, which is all of it for each error the API gives.
async fn read_error_body(mut answer: reqwest::Response) -> Vec<u8> {
    let mut body = Vec::new();
    while let Ok(Some(chunk)) = answer.chunk().await {
        body.extend_from_slice(&chunk);
        if body.len() > MAX_ERROR_BODY_BYTES {
            break;
        }
    }
    body
}

/// `GET` and `POST /agents/{name}/anthropic/{*path}`, behind the agent's own token.
pub(crate) async fn relay_handler(
    State(state): State<SharedState>,
    Path((agent, path)): Path<(String, String)>,
    request: Request,
) -> Response {
    let (parts, body) = request.into_parts();
    let Some(route) = upstream_path(&parts.method, &path) else {
        return refusal(StatusCode::FORBIDDEN, "permission_error", "the gateway does not relay this request");
    };
    // Before the body, so a request that waits holds none.
    let Some(slot) = state.claude_relay.slot(&agent).await else {
        let mut busy = refusal(StatusCode::SERVICE_UNAVAILABLE, "overloaded_error", "this agent has too many claude requests at once");
        busy.headers_mut().insert(header::RETRY_AFTER, HeaderValue::from_static(RETRY_AFTER_SECS));
        return busy;
    };
    let Ok(body) = axum::body::to_bytes(body, MAX_BODY_BYTES).await else {
        return refusal(StatusCode::PAYLOAD_TOO_LARGE, "request_too_large", "the request is larger than the relay takes");
    };

    // After every wait, so that a token the operator removed or replaced meanwhile is not used.
    let agents_dir = &state.env_config.agents_dir;
    let held = crate::claude_credential::load(agents_dir, &agent).unwrap_or_else(|err| {
        tracing::error!(%agent, error = %err, "claude relay: the credential is unreadable");
        None
    });
    let headers = held.and_then(|held| upstream_headers(&parts.headers, held.access_token()));
    let Some(headers) = headers else {
        return refusal(StatusCode::UNAUTHORIZED, "authentication_error", "the gateway holds no claude credential for this agent");
    };

    let unreachable = |reason: &str| {
        tracing::warn!(%agent, reason, "claude relay: no answer");
        refusal(StatusCode::BAD_GATEWAY, "api_error", "the gateway cannot reach the claude api")
    };
    let client = match crate::egress::load_proxy(agents_dir, &agent) {
        Ok(proxy) => state.claude_relay.client(&agent, proxy),
        // Never the host's own address for an agent that has a proxy.
        Err(_) => return unreachable("the agent's proxy setting is unreadable"),
    };
    let Ok(client) = client else {
        return unreachable("the agent's proxy setting is unusable");
    };

    let mut url = format!("{}{route}", state.claude_relay.upstream);
    if let Some(query) = parts.uri.query() {
        url = format!("{url}?{query}");
    }
    let model = requested_model(&body);
    let answer = match client.request(parts.method, url).headers(headers).body(body).send().await {
        Ok(answer) => answer,
        // The error's own text can hold the proxy's password.
        Err(err) if err.is_timeout() => return unreachable("timeout"),
        Err(err) if err.is_connect() => return unreachable("connection failed"),
        Err(_) => return unreachable("the request failed"),
    };

    let status = answer.status();
    let log = RequestLog { agent, route, model, status: status.as_u16(), answer: PassingAnswer::default(), _slot: slot };
    let mut headers = HeaderMap::new();
    for (name, value) in answer.headers() {
        if may_pass_back(status, name) {
            headers.append(name.clone(), value.clone());
        }
    }
    if status.is_success() {
        return (status, headers, passing_body(answer, log)).into_response();
    }
    for described in [header::CONTENT_TYPE, header::CONTENT_ENCODING] {
        headers.remove(described);
    }
    let body = read_error_body(answer).await;
    (status, headers, Json(crate::claude_errors::neutral_body(status.as_u16(), &body))).into_response()
}
