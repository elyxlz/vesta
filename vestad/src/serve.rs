use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    middleware,
    response::{
        sse::{Event, KeepAlive},
        IntoResponse, Sse,
    },
    routing::{any, get, post, put},
    Extension, Json, Router,
};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Arc;

use crate::settings::{
    load_settings, save_settings, AgentBackupOverride, BackupGlobalSettings, ServiceEntry,
    Settings, UserDesired,
};
use crate::claude_credential::{self, Held};
use crate::guest_access::Caller;
use crate::state::{
    agent_write_guard, err_response, map_docker_err, ok_json, AppState, SharedState,
};
use crate::{
    agent_provider, agent_proxy, agent_status, auth, backup, docker, guest_access, guest_mode,
    maintenance, maintenance_window, mobile_app, operation, systemd, update, user_notifications,
};

const GATEWAY_RESTART_DELAY_MS: u64 = 200;

// Upper bound on a single control/JSON request (docker/restic handlers already carry their own
// inner timeouts; this caps the HTTP layer so a stalled handler cannot hold a connection open
// forever). Deliberately NOT applied to the WS-upgrade route or the long-lived SSE/proxy
// streams (logs tail -f, backup create/restore progress, agent proxy), which must stay open.
const CONTROL_REQUEST_TIMEOUT_SECS: u64 = 120;

// Agent create builds/pulls the image (minutes on a cold cache), which the 120s control
// deadline would 408 mid-progress. A generous deadline that still bounds a truly-hung build.
const LONGRUN_REQUEST_TIMEOUT_SECS: u64 = 1800;

const RESERVED_SERVICE_NAMES: &[&str] = &[
    "start", "stop", "restart", "destroy", "auth", "logs", "tree", "file", "backups", "settings",
    "services", "devices", "providers", "personalities", "proxy",
    "anthropic",
];
/// The one provider an agent can use in guest mode.
const GUEST_MODE_PROVIDER: &str = "claude";
const DEFAULT_LOG_TAIL_LINES: u64 = 500;
/// A log line longer than this goes to the client in parts.
const LOG_LINE_MAX_BYTES: usize = 1024 * 1024;

// --- TLS cert generation ---

pub fn ensure_tls(config_dir: &std::path::Path) -> Result<(String, String, String), String> {
    let tls_dir = config_dir.join("tls");
    let cert_path = tls_dir.join("cert.pem");
    let key_path = tls_dir.join("key.pem");
    let fingerprint_path = tls_dir.join("fingerprint");

    if cert_path.exists() && key_path.exists() && fingerprint_path.exists() {
        let cert_pem = std::fs::read_to_string(&cert_path)
            .map_err(|e| format!("failed to read {}: {e}", cert_path.display()))?;
        let key_pem = std::fs::read_to_string(&key_path)
            .map_err(|e| format!("failed to read {}: {e}", key_path.display()))?;
        let fingerprint = std::fs::read_to_string(&fingerprint_path)
            .map_err(|e| format!("failed to read {}: {e}", fingerprint_path.display()))?;
        return Ok((cert_pem, key_pem, fingerprint.trim().to_string()));
    }

    std::fs::create_dir_all(&tls_dir)
        .map_err(|e| format!("failed to create {}: {e}", tls_dir.display()))?;

    let mut params = rcgen::CertificateParams::new(vec!["localhost".into()])
        .map_err(|e| format!("failed to build cert params: {e}"))?;
    params
        .subject_alt_names
        .push(rcgen::SanType::IpAddress(std::net::IpAddr::V4(
            std::net::Ipv4Addr::LOCALHOST,
        )));
    // Add all local IP addresses as SANs for remote connections
    if let Ok(output) = std::process::Command::new("hostname").arg("-I").output() {
        let ips = String::from_utf8_lossy(&output.stdout);
        for ip_str in ips.split_whitespace() {
            if let Ok(ip) = ip_str.parse::<std::net::IpAddr>() {
                params.subject_alt_names.push(rcgen::SanType::IpAddress(ip));
            }
        }
    }
    // 10 year validity
    params.not_after = rcgen::date_time_ymd(2036, 1, 1);

    let key_pair =
        rcgen::KeyPair::generate().map_err(|e| format!("failed to generate tls key: {e}"))?;
    let cert = params
        .self_signed(&key_pair)
        .map_err(|e| format!("failed to self-sign tls cert: {e}"))?;

    let cert_pem = cert.pem();
    let key_pem = key_pair.serialize_pem();

    // Compute SHA-256 fingerprint of the DER certificate
    let der_bytes = cert.der();
    let digest = ring::digest::digest(&ring::digest::SHA256, der_bytes);
    let fingerprint = format!(
        "sha256:{}",
        digest
            .as_ref()
            .iter()
            .map(|b| format!("{b:02X}"))
            .collect::<Vec<_>>()
            .join(":")
    );

    std::fs::write(&cert_path, &cert_pem)
        .map_err(|e| format!("failed to write {}: {e}", cert_path.display()))?;
    std::fs::write(&key_path, &key_pem)
        .map_err(|e| format!("failed to write {}: {e}", key_path.display()))?;
    std::fs::write(&fingerprint_path, &fingerprint)
        .map_err(|e| format!("failed to write {}: {e}", fingerprint_path.display()))?;

    // chmod 600 on key and fingerprint
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&key_path, std::fs::Permissions::from_mode(0o600)).ok();
        std::fs::set_permissions(&fingerprint_path, std::fs::Permissions::from_mode(0o600)).ok();
    }

    Ok((cert_pem, key_pem, fingerprint))
}

// --- API key generation ---

pub fn ensure_api_key(config_dir: &std::path::Path) -> Result<String, String> {
    match guest_mode::api_key(config_dir) {
        Some(key) => Ok(key),
        None => guest_mode::write_new_api_key(config_dir),
    }
}

/// Refuse a container-mutating operation while the agent's container is mid-rebuild: the rebuild
/// (boot reconcile included, which doesn't hold the per-agent write lock) removes and recreates
/// the container, so a concurrent start/restart/destroy would race the recreate.
fn ensure_not_rebuilding(
    rebuilding: &docker::RebuildTracker,
    name: &str,
) -> Result<(), (StatusCode, Json<serde_json::Value>)> {
    if rebuilding.is_rebuilding(name) {
        return Err(err_response(
            StatusCode::CONFLICT,
            &format!(
                "agent '{name}' is updating (container rebuild in progress); wait for it to finish"
            ),
        ));
    }
    Ok(())
}

/// Run a container-mutating operation on a detached task and await its single result over a oneshot
/// channel. Load-bearing invariant for a self-restart: the request's client is the agent inside the
/// very container the operation stops, so the loopback connection drops the instant the container
/// goes down — and an inline `.await` would be cancelled mid-recreate, stranding the agent stopped.
/// Spawning runs the op to completion regardless of the client; the request only observes its result
/// (so a still-connected app caller still gets a truthful response). JSON analogue of the SSE
/// `spawn_pipeline_sse` used by backup/restore, which fixed this same drop-cancellation class.
async fn spawn_detached<T, Fut>(op: Fut) -> Result<T, (StatusCode, Json<serde_json::Value>)>
where
    T: Send + 'static,
    Fut: std::future::Future<Output = Result<T, (StatusCode, Json<serde_json::Value>)>>
        + Send
        + 'static,
{
    let (tx, rx) = tokio::sync::oneshot::channel();
    tokio::spawn(async move {
        let _ = tx.send(op.await);
    });
    rx.await.unwrap_or_else(|_| {
        Err(err_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "restart task panicked",
        ))
    })
}

// --- Handlers ---

async fn health() -> Json<serde_json::Value> {
    Json(serde_json::json!({"ok": true}))
}

// Unauthenticated: lets apps/web tell a hosted (vesta.run) VM from a self-hosted
// one, since both get `*.vesta.run` tunnels and the URL alone can't distinguish.
// Managed boxes are gated by VESTA_CLOUD_MANAGED (legacy VESTA_MANAGED still
// honored) via the control plane's cloud-init; the app uses this single bit to
// surface the hosted account/billing page.
async fn info() -> Json<serde_json::Value> {
    Json(serde_json::json!({ "managed": crate::is_cloud_managed() }))
}

/// `POST /agents/{name}/account-token`: mint a short-lived server-identity token
/// for the on-box agent (issue #20). Agent-token authenticated. The identity
/// comes from cloud-init env on a managed VM or `vesta-cloud-account.json` on a
/// paired self-hosted box (`vesta_cloud::vesta_cloud_identity`); an unpaired box
/// 404s, and the nullable `control_url` names the identity's control plane.
/// vestad makes NO network call, it only signs locally; the `api_key` never
/// enters the agent container, only this 10-minute token does.
async fn account_token_handler(State(state): State<SharedState>) -> axum::response::Response {
    let Some((server_id, control_url)) =
        crate::vesta_cloud::vesta_cloud_identity(&state.env_config.config_dir)
    else {
        return err_response(StatusCode::NOT_FOUND, "no server identity available").into_response();
    };
    let token = crate::jwt::create_server_identity_token(&state.client_keys.operator, &server_id);
    Json(serde_json::json!({
        "token": token,
        "expires_in": crate::jwt::SERVER_IDENTITY_TTL,
        "control_url": control_url,
    }))
    .into_response()
}

/// `POST /vesta-cloud/pair` (daemon-level: the apps authenticate with the api
/// key / access token, an agent with its own token): open or resume the pairing
/// that links this self-hosted box to a Vesta Cloud account. The flow itself
/// lives in `vesta_cloud::start_or_resume_pairing`; the caller only ever sees
/// the `user_code` + `verification_url` to relay to the owner (never the
/// `device_code`), with the code's REMAINING lifetime as `expires_in`.
/// Managed VMs and already-paired boxes refuse with 409.
async fn vesta_cloud_pair_handler(
    State(state): State<SharedState>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    if crate::is_cloud_managed() {
        return Err(err_response(
            StatusCode::CONFLICT,
            "this box is already managed by Vesta Cloud",
        ));
    }
    if crate::vesta_cloud::load_vesta_cloud_account(&state.env_config.config_dir).is_some() {
        return Err(err_response(
            StatusCode::CONFLICT,
            "already paired to a Vesta Cloud account (unpair first)",
        ));
    }

    let _guard = state.vesta_cloud_pairing_lock.lock().await;
    let pairing = crate::vesta_cloud::start_or_resume_pairing(
        &state.http_client,
        &state.env_config.config_dir,
        &state.client_keys.operator,
    )
    .await
    .map_err(|e| match e {
        crate::vesta_cloud::PairStartError::AlreadyPaired => err_response(
            StatusCode::CONFLICT,
            "the control plane already recognizes this box's key as a live server",
        ),
        crate::vesta_cloud::PairStartError::Control(msg)
        | crate::vesta_cloud::PairStartError::Transport(msg) => {
            err_response(StatusCode::BAD_GATEWAY, &msg)
        }
    })?;

    let now = crate::time_utils::now_epoch_secs();
    Ok(Json(serde_json::json!({
        "user_code": pairing.user_code,
        "verification_url": pairing.verification_url,
        "interval": pairing.interval,
        "expires_in": pairing.remaining_secs(now),
    })))
}

/// `POST /vesta-cloud/pair/poll` (daemon-level, same tiers as pair): forward
/// ONE control-plane poll for the in-flight pairing. Answers 200
/// `{status:"pending"}` while the owner hasn't approved (a STRUCTURED signal,
/// callers never parse error prose); on `linked` the flow core has already
/// persisted `vesta-cloud-account.json` and cleared the pairing. A terminal
/// refusal clears the pairing; a network failure keeps it (poll again).
async fn vesta_cloud_pair_poll_handler(
    State(state): State<SharedState>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    let now = crate::time_utils::now_epoch_secs();
    let _guard = state.vesta_cloud_pairing_lock.lock().await;
    let had_pairing =
        crate::vesta_cloud::load_vesta_cloud_pairing(&state.env_config.config_dir).is_some();
    let Some(pairing) =
        crate::vesta_cloud::current_vesta_cloud_pairing(&state.env_config.config_dir, now)
    else {
        if had_pairing {
            return Err(err_response(StatusCode::GONE, "pairing expired"));
        }
        return Err(err_response(StatusCode::NOT_FOUND, "no pairing in progress"));
    };

    match crate::vesta_cloud::poll_pairing(
        &state.http_client,
        &state.env_config.config_dir,
        &pairing.device_code,
    )
    .await
    {
        Err(e) => Err(err_response(
            StatusCode::BAD_GATEWAY,
            &format!("pairing poll failed: {e}"),
        )),
        Ok(crate::vesta_cloud::PollOutcome::Pending) => {
            Ok(Json(serde_json::json!({ "status": "pending" })))
        }
        Ok(crate::vesta_cloud::PollOutcome::Linked {
            server_id,
            control_url,
        }) => Ok(Json(serde_json::json!({
            "status": "linked",
            "server_id": server_id,
            "control_url": control_url,
        }))),
        Ok(crate::vesta_cloud::PollOutcome::Refused { gone, reason }) => {
            let mapped = if gone {
                StatusCode::GONE
            } else {
                StatusCode::CONFLICT
            };
            Err(err_response(mapped, &format!("pairing failed: {reason}")))
        }
    }
}

/// `POST /vesta-cloud/unpair` (daemon-level, same tiers as pair): detach this
/// box from its Vesta Cloud account via `vesta_cloud::request_unpair`. A 404
/// from the control plane means the link was already gone server-side
/// (dashboard unpair) and the local file is cleared; an identity rejection
/// keeps the file on purpose (409, the owner unpairs from the dashboard).
async fn vesta_cloud_unpair_handler(
    State(state): State<SharedState>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    if crate::is_cloud_managed() {
        return Err(err_response(
            StatusCode::CONFLICT,
            "a managed Vesta Cloud box cannot unpair",
        ));
    }
    let Some(account) =
        crate::vesta_cloud::load_vesta_cloud_account(&state.env_config.config_dir)
    else {
        return Err(err_response(
            StatusCode::NOT_FOUND,
            "not paired to a Vesta Cloud account",
        ));
    };

    match crate::vesta_cloud::request_unpair(
        &state.http_client,
        &state.env_config.config_dir,
        &state.client_keys.operator,
        &account,
    )
    .await
    {
        Err(e) => Err(err_response(StatusCode::BAD_GATEWAY, &e)),
        Ok(crate::vesta_cloud::UnpairOutcome::IdentityRejected) => Err(err_response(
            StatusCode::CONFLICT,
            "the control plane rejected this box's identity (has the api key changed since pairing?); the link was NOT cleared. remove the box from the vesta.run dashboard, then unpair again",
        )),
        Ok(crate::vesta_cloud::UnpairOutcome::Unpaired { .. }) => {
            Ok(Json(serde_json::json!({ "status": "unpaired" })))
        }
    }
}

/// `GET /agents/{name}/workspace.bundle` — the host's upstream snapshot as a bundle
/// (both branches + agent-v* tags). Agent-token authenticated; the middleware scopes the
/// token to `{name}`, so a box can only pull through its own identity (the content is
/// host-global either way).
/// LEGACY(remove-when: no agent predating the release that ships the upstream rename
/// remains and the 2026-07 workspace migrations are fleet-applied): old boxes' checked-out
/// fetch-workspace.sh curls this; converged boxes fetch from the /run/vesta-upstream mount.
async fn workspace_bundle_handler(State(state): State<SharedState>) -> axum::response::Response {
    workspace_bundle_response(&state.env_config.config_dir).await
}

async fn workspace_bundle_response(config_dir: &std::path::Path) -> axum::response::Response {
    let path = crate::upstream::bundle_path(config_dir);
    match tokio::fs::read(&path).await {
        Ok(bytes) => (
            [(axum::http::header::CONTENT_TYPE, "application/octet-stream")],
            bytes,
        )
            .into_response(),
        Err(_) => {
            err_response(StatusCode::NOT_FOUND, "workspace bundle not built yet").into_response()
        }
    }
}

async fn version(
    State(state): State<SharedState>,
    Extension(caller): Extension<Caller>,
) -> Json<serde_json::Value> {
    let mut version = version_json(&state).await;
    if state.env_config.guest_mode && caller == Caller::Agent {
        guest_access::hide_update_facts(&mut version);
    }
    Json(version)
}

// Force an immediate GitHub release check (instead of waiting for the periodic
// background task) and return the refreshed version info.
async fn version_check(State(state): State<SharedState>) -> Json<serde_json::Value> {
    if let Err(e) = update::refresh_update_info(&state).await {
        tracing::warn!("manual update check failed: {}", e);
    }
    Json(version_json(&state).await)
}

async fn version_json(state: &SharedState) -> serde_json::Value {
    let update = state.update_info.lock().await;
    let latest = update.as_ref().map(|info| info.latest.clone());
    let update_available = update.as_ref().map(|info| info.update_available);
    let auto_update = state.settings.read().await.auto_update;
    serde_json::json!({
        "version": update::running_version(),
        "api_compat": "0.2",
        "latest_version": latest,
        "update_available": update_available,
        "dev_mode": state.dev_mode,
        "channel": effective_channel(state).await.as_str(),
        "auto_update": auto_update,
    })
}

/// The channel vestad is currently following, honoring the `VESTA_CHANNEL` env
/// override over the persisted setting.
async fn effective_channel(state: &SharedState) -> crate::channel::Channel {
    crate::channel::Channel::resolve(&state.settings.read().await.channel)
}

#[derive(Deserialize)]
struct GatewayLogsQuery {
    tail: Option<u64>,
    #[serde(default)]
    follow: bool,
}

async fn gateway_logs_handler(
    Query(query): Query<GatewayLogsQuery>,
) -> Result<
    Sse<impl futures_core::Stream<Item = Result<Event, std::io::Error>>>,
    (StatusCode, Json<serde_json::Value>),
> {
    let tail = usize::try_from(query.tail.unwrap_or(DEFAULT_LOG_TAIL_LINES)).unwrap_or(usize::MAX);

    let log_dir = crate::paths::config_dir_or_relative();
    let log_file = crate::self_log::latest_log_file(&log_dir)
        .ok_or_else(|| err_response(StatusCode::NOT_FOUND, "no gateway logs available yet"))?;

    let mut child = crate::self_log::spawn_log_tail(&log_file, tail, query.follow)
        .map_err(|e| err_response(StatusCode::INTERNAL_SERVER_ERROR, &e))?;

    let stdout = child.stdout.take().ok_or_else(|| {
        err_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "log tail stdout not captured",
        )
    })?;

    let stream = async_stream::stream! {
        use tokio::io::AsyncBufReadExt;
        let reader = tokio::io::BufReader::new(stdout);
        let mut lines = reader.lines();
        loop {
            match lines.next_line().await {
                Ok(Some(line)) => yield Ok(Event::default().data(line)),
                Ok(None) => break,
                Err(e) => {
                    yield Ok(Event::default().data(format!("error: {e}")));
                    break;
                }
            }
        }
        let _ = child.wait().await;
        yield Ok(Event::default().event("gateway_stopped").data(""));
    };

    Ok(Sse::new(stream).keep_alive(KeepAlive::default()))
}

/// The 409 every mid-operation refusal answers with, naming the live phase so the client renders
/// what is running instead of a bare conflict.
fn operation_conflict(phase: &operation::UpdatePhase) -> (StatusCode, Json<serde_json::Value>) {
    (
        StatusCode::CONFLICT,
        Json(serde_json::json!({
            "error": "a gateway operation is in progress",
            "phase": phase,
        })),
    )
}

async fn restart_gateway_handler(
    State(state): State<SharedState>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    if !systemd::is_this_process() {
        return Err(err_response(
            StatusCode::PRECONDITION_FAILED,
            "vestad is not running under systemd — cannot self-restart",
        ));
    }
    // Taking the slot is the guard: an update holding it refuses this restart (that race is what
    // orphaned a backup mid-export once), and holding it refuses an update asked for during the
    // flush delay below, with no window between the check and the act. Nothing releases it: the
    // process this restarts comes back with an empty slot.
    state
        .operation
        .claim(operation::ActiveOperation::Restart)
        .map_err(|phase| operation_conflict(&phase))?;
    tracing::info!("gateway restart requested via API");
    // Delay so the HTTP response can flush before systemctl kills this process.
    tokio::spawn(async move {
        tokio::time::sleep(tokio::time::Duration::from_millis(GATEWAY_RESTART_DELAY_MS)).await;
        let Some(error) = update::restart_self(state.shutdown_tx.subscribe()).await else {
            return;
        };
        tracing::error!(%error, "gateway restart failed");
        // No new process is coming to empty the slot, so this one must, or every client would sit
        // on the restarting screen forever.
        state.operation.clear();
    });
    Ok(Json(serde_json::json!({"ok": true, "restarting": true})))
}

async fn gateway_update_handler(
    State(state): State<SharedState>,
) -> Result<(StatusCode, Json<serde_json::Value>), (StatusCode, Json<serde_json::Value>)> {
    if state.dev_mode {
        return Err(err_response(
            StatusCode::BAD_REQUEST,
            "self-update disabled in dev mode",
        ));
    }
    tracing::info!("gateway update requested via API");
    // Accepted, not finished: the update runs on its own task (pre-update snapshots, the binary
    // swap, the restart) and every client watches its phases on /sync. A retry of a failed update
    // is this same call, which is why a terminal operation yields the slot.
    match update::start_update(state).await {
        Ok(update::UpdateStart::Started { target_version }) => Ok((
            StatusCode::ACCEPTED,
            Json(serde_json::json!({"started": true, "target_version": target_version})),
        )),
        // Nothing to do rather than a failure: say which "nothing" it was, so a caller never has to
        // guess whether the gateway is current or the check could not answer.
        Ok(update::UpdateStart::AlreadyCurrent { version }) => Ok((
            StatusCode::OK,
            Json(serde_json::json!({
                "started": false,
                "reason": "already_current",
                "version": version,
            })),
        )),
        Ok(update::UpdateStart::ReleaseCheckFailed { error }) => Err(err_response(
            StatusCode::SERVICE_UNAVAILABLE,
            &format!("cannot check for a new release: {error}"),
        )),
        Err(phase) => Err(operation_conflict(&phase)),
    }
}

/// Drop a failed update the user has acknowledged, releasing the client from the update screen.
/// Only a terminal operation is dismissable; a running one is a conflict.
async fn dismiss_gateway_update_handler(
    State(state): State<SharedState>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    if let Some(phase) = state.operation.running_phase() {
        return Err(operation_conflict(&phase));
    }
    Ok(Json(
        serde_json::json!({"dismissed": state.operation.dismiss()}),
    ))
}

async fn list_agents_handler(State(state): State<SharedState>) -> impl IntoResponse {
    let agents = agent_status::list_agents(
        &state.docker,
        &state.http_client,
        &state.agent_status_cache,
        &state.env_config.agents_dir,
        &state.rebuilding,
    )
    .await;
    Json(agents)
}

#[derive(Deserialize)]
struct CreateBody {
    name: Option<String>,
}

async fn create_agent_handler(
    State(state): State<SharedState>,
    Json(body): Json<CreateBody>,
) -> Result<impl IntoResponse, (StatusCode, Json<serde_json::Value>)> {
    let raw_name = body.name.clone().unwrap_or_else(|| "default".to_string());
    let name = docker::normalize_name(&raw_name);
    if name.is_empty() {
        return Err(err_response(StatusCode::BAD_REQUEST, "invalid agent name"));
    }
    tracing::info!(name = %name, "creating agent");

    let _guard = agent_write_guard(&state, &name).await;

    // Create + start an empty agent. Credentials and preferences arrive via a separate
    // PUT /agents/{name}/config once the agent is up — the agent owns its own credential
    // files now, vestad only orchestrates. `create_agent` reports coarse phases into shared
    // state so the roster (and the replica tree it feeds) shows honest onboarding status while
    // this synchronous call is in flight.
    let phases = state.agent_status_cache.clone();
    let progress_name = name.clone();
    let progress = docker::BuildProgress::new(Arc::new(move |phase| {
        phases.set_build_phase(&progress_name, phase);
    }));

    let result = create_and_start(&state, &name, &progress).await;
    // On success, retire the bridging build phase only once the poll lists the new container, so the
    // synthetic mid-build roster row is replaced in place. Clearing it while the container is not yet
    // listed drops the row entirely for a poll, emitting a spurious `agent_removed` that flaps the
    // agent out of the roster before it materializes.
    if result.is_ok() {
        wait_for_agent_listed(&state, &name).await;
    }
    state.agent_status_cache.clear_build_phase(&name);
    let name = result?;

    Ok((StatusCode::CREATED, Json(serde_json::json!({"name": name}))))
}

/// Block until `name` appears in the agent-status roster, bounded so a container that never lists
/// (a create racing a destroy) still returns and lets the caller clear the phase as a fail-safe.
async fn wait_for_agent_listed(state: &SharedState, name: &str) {
    const LISTED_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);
    let mut agents_rx = state.agent_status_cache.subscribe_agents();
    let deadline = tokio::time::Instant::now() + LISTED_TIMEOUT;
    loop {
        if agents_rx
            .borrow_and_update()
            .iter()
            .any(|entry| crate::docker::normalize_name(&entry.name) == name)
        {
            return;
        }
        if tokio::time::timeout_at(deadline, agents_rx.changed()).await.is_err() {
            return;
        }
    }
}

/// Run the create then the start, reporting `Starting` between them. Split out so
/// the caller can clear the build-phase entry on either outcome before returning.
async fn create_and_start(
    state: &SharedState,
    name: &str,
    progress: &docker::BuildProgress,
) -> Result<String, (StatusCode, Json<serde_json::Value>)> {
    let name = docker::create_agent(&state.docker, name, &state.env_config, progress)
        .await
        .map_err(map_docker_err)?;

    progress.set(docker::BuildPhase::Starting);
    docker::start_agent(&state.docker, &name, None)
        .await
        .map_err(map_docker_err)?;

    Ok(name)
}

async fn agent_status_handler(
    State(state): State<SharedState>,
    Extension(caller): Extension<Caller>,
    Path(name): Path<String>,
) -> Result<Json<docker::StatusJson>, (StatusCode, Json<serde_json::Value>)> {
    let mut status = agent_status::get_status(
        &state.docker,
        &state.http_client,
        &state.agent_status_cache,
        &name,
        &state.env_config.agents_dir,
        &state.rebuilding,
    )
    .await
    .map_err(map_docker_err)?;
    if caller == Caller::Guest {
        status.id = None;
        status.ws_port = 0;
    }
    Ok(Json(status))
}

/// The write guard of an agent that exists, so a request that names no agent stores nothing.
async fn known_agent_guard(
    state: &SharedState,
    name: &str,
) -> Result<tokio::sync::OwnedRwLockWriteGuard<()>, (StatusCode, Json<serde_json::Value>)> {
    docker::validate_name(name).map_err(map_docker_err)?;
    let guard = agent_write_guard(state, name).await;
    docker::ensure_exists(&state.docker, &docker::container_name(name))
        .await
        .map_err(map_docker_err)?;
    Ok(guard)
}

async fn start_agent_handler(
    State(state): State<SharedState>,
    Path(name): Path<String>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    tracing::info!(name = %name, "starting agent");
    ensure_not_rebuilding(&state.rebuilding, &name)?;
    let _guard = known_agent_guard(&state, &name).await?;

    {
        let mut settings = state.settings.write().await;
        settings
            .agents
            .entry(name.clone())
            .or_default()
            .user_desired = UserDesired::Running;
        save_settings(&settings);
    }
    docker::start_agent(&state.docker, &name, Some(&crate::lifecycle::MANUAL_START))
        .await
        .map_err(map_docker_err)?;
    Ok(ok_json())
}

async fn start_all_handler(State(state): State<SharedState>) -> impl IntoResponse {
    let results = docker::start_all_agents(&state.docker).await;

    // Starting all agents is an explicit "everything should run" — record it so boot-start agrees
    // (otherwise an agent the user had stopped comes up now but goes back down on the next reboot).
    {
        let mut settings = state.settings.write().await;
        for result in &results {
            settings
                .agents
                .entry(result.name.clone())
                .or_default()
                .user_desired = UserDesired::Running;
        }
        save_settings(&settings);
    }

    let has_error = results.iter().any(|r| !r.ok);
    let status = if has_error {
        StatusCode::MULTI_STATUS
    } else {
        StatusCode::OK
    };

    (status, Json(serde_json::json!({"results": results})))
}

async fn stop_agent_handler(
    State(state): State<SharedState>,
    Path(name): Path<String>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    tracing::info!(name = %name, "stopping agent");
    ensure_not_rebuilding(&state.rebuilding, &name)?;
    let _guard = known_agent_guard(&state, &name).await?;
    // The agent exits before Docker reports the container stopped; for that window the roster
    // projects Stopped instead of the container reading's Starting, and the lifecycle push treats
    // the transition as the planned work it is.
    let _operation =
        agent_status::PublishedOperation::new(state.agent_status_cache.clone(), &name, docker::AgentOperation::Stopping);

    {
        let mut settings = state.settings.write().await;
        settings
            .agents
            .entry(name.clone())
            .or_default()
            .user_desired = UserDesired::Stopped;
        settings.services.remove(&name);
        save_settings(&settings);
    }
    docker::stop_agent(&state.docker, &name)
        .await
        .map_err(map_docker_err)?;
    // Uncached, a proxied request to this stopped agent fails its address resolve immediately
    // and diagnoses "not running" at once, instead of dialing the stale address through the
    // full bind-grace window first.
    state.agent_status_cache.clear_bridge_ip(&name);
    Ok(ok_json())
}

#[derive(Deserialize, Default)]
struct RestartBody {
    /// Names a transition only the client can name (`crate::lifecycle::CLIENT_TOKENS`). vestad owns
    /// the copy it resolves to, so the agent's words have one author.
    #[serde(default)]
    reason_token: Option<String>,
    /// LEGACY(remove-when: no released client predating the token still posts a restart): a client
    /// older than the token sends the copy itself.
    #[serde(default)]
    reason: Option<String>,
    /// LEGACY(remove-when: same condition as `reason`).
    #[serde(default)]
    agent_message: Option<String>,
}

/// Lenient body parse for POST /restart: the endpoint predates the body, so bodyless requests
/// (the CLI, the agent's self-restart, curl with a stray JSON Content-Type) must keep working.
/// An Option<Json<...>> extractor would 400 an empty body sent with a JSON header and 415 any
/// other Content-Type; raw bytes sidestep the header entirely.
fn parse_restart_reason(
    body: &[u8],
) -> Result<Option<crate::lifecycle::LifecycleReason>, String> {
    if body.is_empty() {
        return Ok(None);
    }
    serde_json::from_slice::<RestartBody>(body)
        .map(|restart_body| {
            let RestartBody {
                reason_token,
                reason,
                agent_message,
            } = restart_body;
            reason_token
                .as_deref()
                .and_then(crate::lifecycle::from_token)
                .or_else(|| {
                    reason.map(|reason| {
                        crate::lifecycle::LifecycleReason::from_request(reason, agent_message)
                    })
                })
        })
        .map_err(|e| format!("invalid restart body: {e}"))
}

async fn restart_agent_handler(
    State(state): State<SharedState>,
    Path(name): Path<String>,
    body: axum::body::Bytes,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    tracing::info!(name = %name, "restarting agent");
    ensure_not_rebuilding(&state.rebuilding, &name)?;
    let reason =
        parse_restart_reason(&body).map_err(|msg| err_response(StatusCode::BAD_REQUEST, &msg))?;
    // Detached from this request's connection: a self-restart's client is the agent inside the very
    // container this stops, so the loopback drops the instant rebuild_agent stops it. An inline await
    // would be cancelled before the recreate finishes, leaving the agent down (see spawn_detached).
    Box::pin(spawn_detached(async move {
        let _guard = known_agent_guard(&state, &name).await?;
        // A vestad-performed restart (often the agent restarting itself, e.g. after the nightly
        // dream) is planned work: registering it keeps the stop/start cycle out of the lifecycle push.
        let _operation =
            agent_status::PublishedOperation::new(state.agent_status_cache.clone(), &name, docker::AgentOperation::Restarting);

        // A restart implies the agent should be running — record it so boot-start agrees with intent.
        {
            let mut settings = state.settings.write().await;
            settings
                .agents
                .entry(name.clone())
                .or_default()
                .user_desired = UserDesired::Running;
            save_settings(&settings);
        }
        let user_mounts = {
            let settings = state.settings.read().await;
            settings.agent_mounts(&name)
        };
        Box::pin(docker::restart_agent(
            &state.docker,
            &name,
            &state.env_config,
            &user_mounts,
            reason,
            &state.rebuilding,
        ))
        .await
        .map_err(map_docker_err)?;
        Ok(ok_json())
    }))
    .await
}

async fn destroy_agent_handler(
    State(state): State<SharedState>,
    Path(name): Path<String>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    tracing::info!(name = %name, "destroying agent");
    ensure_not_rebuilding(&state.rebuilding, &name)?;
    let _guard = agent_write_guard(&state, &name).await;

    docker::destroy_agent(&state.docker, &name, &state.env_config.agents_dir)
        .await
        .map_err(map_docker_err)?;
    // The boot sweep finds leftovers by agent name, and this agent is about to have none, so its
    // throwaway backup artifacts go now or never.
    backup::remove_agent_temp_artifacts(&state.docker, &name).await;
    crate::restic::remove_repo(&name);
    state.agent_status_cache.clear_bridge_ip(&name);
    // Forget the destroyed agent's lifecycle-observation state, so an agent later created under
    // the same name seeds fresh instead of diffing against its predecessor.
    state.agent_status_cache.forget_agent(&name);
    {
        let mut settings = state.settings.write().await;
        settings.services.remove(&name);
        settings.agents.remove(&name);
        save_settings(&settings);
    }

    Ok(ok_json())
}

#[derive(Deserialize)]
struct RenameBody {
    new_name: String,
}

async fn rename_agent_handler(
    State(state): State<SharedState>,
    Path(name): Path<String>,
    Json(body): Json<RenameBody>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    let new_name = docker::normalize_name(&body.new_name);
    if new_name.is_empty() {
        return Err(err_response(
            StatusCode::BAD_REQUEST,
            "invalid new agent name",
        ));
    }
    if new_name == name {
        return Err(err_response(
            StatusCode::BAD_REQUEST,
            "new name must differ from old name",
        ));
    }
    tracing::info!(old = %name, new = %new_name, "renaming agent");

    // Lock both names in lex order to avoid deadlock between concurrent renames.
    let (first, second) = if name < new_name {
        (&name, &new_name)
    } else {
        (&new_name, &name)
    };
    let lock_first = state.agent_lock(first).await;
    let lock_second = state.agent_lock(second).await;
    let _g1 = lock_first.write().await;
    let _g2 = lock_second.write().await;

    let user_mounts = {
        let settings = state.settings.read().await;
        settings.agent_mounts(&name)
    };
    docker::rename_agent(
        &state.docker,
        &name,
        &new_name,
        &state.env_config,
        &user_mounts,
    )
    .await
    .map_err(map_docker_err)?;

    // Repos are keyed by agent name, so carry the backup history across the rename.
    crate::restic::rename_repo(&name, &new_name).map_err(map_docker_err)?;
    // The old name's network is gone with the rename; drop its cached address so nothing keeps
    // dialing it (the new name's fills in when it starts, below).
    state.agent_status_cache.clear_bridge_ip(&name);

    {
        let mut settings = state.settings.write().await;
        if let Some(v) = settings.agents.remove(&name) {
            settings.agents.insert(new_name.clone(), v);
        }
        if let Some(v) = settings.services.remove(&name) {
            settings.services.insert(new_name.clone(), v);
        }
        if let Some(v) = settings.backup.agents.remove(&name) {
            settings.backup.agents.insert(new_name.clone(), v);
        }
        save_settings(&settings);
    }

    if let Err(e) = crate::agent_notification::drop(&state.docker, &new_name, &crate::agent_notification::rename(&name, &new_name)).await {
        tracing::warn!(old = %name, new = %new_name, error = %e, "failed to drop rename notification");
    }

    docker::start_agent(&state.docker, &new_name, None)
        .await
        .map_err(map_docker_err)?;

    Ok(Json(serde_json::json!({"name": new_name})))
}

/// Which write to forward to the agent's own HTTP API. Dispatched inside `write_to_agent` so the
/// borrowing `AgentProvider` never crosses a closure boundary.
enum AgentWrite {
    /// The agent's `PUT /config` — a sparse preferences diff.
    Config(serde_json::Value),
    /// The agent's `PUT /provider`: sign in / switch provider. `held` is the credential the
    /// gateway keeps while `body` carries its placeholder.
    Provider { body: serde_json::Value, held: Held },
    /// The agent's `PATCH /provider` — change model / context / thinking.
    PatchProvider(serde_json::Value),
    /// The agent's `DELETE /provider` — clear credentials (sign out).
    ClearProvider,
}

/// Forward a write to the agent's own HTTP API. Writes only set desired state — they do NOT restart;
/// the caller applies them with one `POST /agents/{name}/restart` after its writes (so provisioning
/// is several writes + a single restart, with nothing racing a restarting agent). Ensures the agent
/// exists, takes the per-agent write lock, and auto-starts a stopped agent so it can receive the
/// proxied call. The agent owns the file writes, format, and validation; a forward failure is `BAD_GATEWAY`.
async fn write_to_agent(
    state: &SharedState,
    name: &str,
    write: AgentWrite,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    docker::validate_name(name).map_err(map_docker_err)?;
    let _guard = agent_write_guard(state, name).await;
    let agents_dir = &state.env_config.agents_dir;
    let unstored = |e: claude_credential::CredentialError| err_response(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string());
    let forward = Box::pin(forward_to_agent(state, name, &write));
    let forwarded = match &write {
        AgentWrite::Provider { held: credential @ Held::Credential(_), .. } => {
            ensure_agent_exists(state, name).await?;
            claude_credential::swap(agents_dir, name, credential, forward)
                .await
                .map_err(unstored)?
                .map_err(|refusal| partly_done("the gateway holds the new claude token and uses it for this agent", refusal))
        }
        AgentWrite::ClearProvider => {
            let guest_mode = state.env_config.guest_mode;
            let held_one = !matches!(claude_credential::load(agents_dir, name), Ok(None));
            let after = if guest_mode { Held::SignedOut } else { Held::Nothing };
            claude_credential::swap(agents_dir, name, &after, forward)
                .await
                .map_err(unstored)?
                .map_err(|refusal| {
                    if held_one {
                        partly_done("the gateway deleted the claude token, so this agent cannot use it", refusal)
                    } else if guest_mode {
                        partly_done("the agent is signed out on the gateway, which gives it no claude token", refusal)
                    } else {
                        refusal
                    }
                })
        }
        // The agent keeps this sign-in itself, so one that the gateway held is of no more use.
        AgentWrite::Provider { .. } => {
            forward.await?;
            claude_credential::store(agents_dir, name, &Held::Nothing).map_err(unstored)
        }
        AgentWrite::Config(_) | AgentWrite::PatchProvider(_) => forward.await,
    };
    forwarded?;
    Ok(Json(
        serde_json::json!({"ok": true, "restart_required": true}),
    ))
}

/// The answer when the gateway did its part of a sign-in or a sign-out and the agent did not.
fn partly_done(
    done: &str,
    (status, Json(refusal)): (StatusCode, Json<serde_json::Value>),
) -> (StatusCode, Json<serde_json::Value>) {
    let reason = refusal["error"].as_str().unwrap_or("no reason given");
    err_response(status, &format!("{done}, but the agent did not follow: {reason}. Try again when the agent runs"))
}

async fn ensure_agent_exists(state: &SharedState, name: &str) -> Result<(), (StatusCode, Json<serde_json::Value>)> {
    docker::ensure_exists(&state.docker, &docker::container_name(name))
        .await
        .map_err(map_docker_err)
}

async fn forward_to_agent(
    state: &SharedState,
    name: &str,
    write: &AgentWrite,
) -> Result<(), (StatusCode, Json<serde_json::Value>)> {
    ensure_agent_exists(state, name).await?;
    // The agent must run to receive the call.
    let cname = docker::container_name(name);
    if docker::container_status(&state.docker, &cname).await != docker::ContainerStatus::Running {
        docker::start_agent(
            &state.docker,
            name,
            Some(&crate::lifecycle::CONFIG_WRITE_START),
        )
        .await
        .map_err(map_docker_err)?;
    }

    let provider = agent_provider_for(state, name).await?;
    match write {
        AgentWrite::Config(body) => provider.put_config(body).await,
        AgentWrite::Provider { body, .. } => provider.put_provider(body).await,
        AgentWrite::PatchProvider(body) => provider.patch_provider(body).await,
        AgentWrite::ClearProvider => provider.delete_provider().await,
    }
    .map_err(|e| err_response(StatusCode::BAD_GATEWAY, &e))
}

/// `AgentProvider` for `name`, or `SERVICE_UNAVAILABLE` if its bridge IP hasn't resolved yet
/// (races a just-issued start/create; see `AgentStatusCache::bridge_ip_or_resolve`).
async fn agent_provider_for<'a>(
    state: &'a SharedState,
    name: &'a str,
) -> Result<agent_provider::AgentProvider<'a>, (StatusCode, Json<serde_json::Value>)> {
    let host = state
        .agent_status_cache
        .bridge_ip_or_resolve(&state.docker, &docker::container_name(name), name)
        .await
        .ok_or_else(|| {
            err_response(
                StatusCode::SERVICE_UNAVAILABLE,
                "agent's network address not yet resolved -- retry shortly",
            )
        })?;
    Ok(agent_provider::AgentProvider::new(
        &state.http_client,
        &state.env_config.agents_dir,
        name,
        host,
    ))
}

/// Relay the agent's `GET /config` (prefs; the agent owns it, vestad proxies it to the app).
async fn get_config_handler(
    State(state): State<SharedState>,
    Extension(caller): Extension<Caller>,
    Path(name): Path<String>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    docker::validate_name(&name).map_err(map_docker_err)?;
    let provider = agent_provider_for(&state, &name).await?;
    let config = provider
        .get_config()
        .await
        .map_err(|e| err_response(StatusCode::BAD_GATEWAY, &e))?;
    Ok(Json(match caller {
        Caller::Guest => guest_access::guest_config(config),
        Caller::Operator | Caller::Agent => config,
    }))
}

/// Forward a preferences diff to the agent's `PUT /config`. Write only — caller restarts to apply.
async fn set_config_handler(
    State(state): State<SharedState>,
    Path(name): Path<String>,
    Json(body): Json<serde_json::Value>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    write_to_agent(&state, &name, AgentWrite::Config(body)).await
}

/// Relay the agent's `GET /provider` (active provider + derived auth state; vestad proxies it).
async fn get_provider_handler(
    State(state): State<SharedState>,
    Extension(caller): Extension<Caller>,
    Path(name): Path<String>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    docker::validate_name(&name).map_err(map_docker_err)?;
    let provider = agent_provider_for(&state, &name).await?;
    let provider = provider
        .get_provider()
        .await
        .map_err(|e| err_response(StatusCode::BAD_GATEWAY, &e))?;
    Ok(Json(match caller {
        Caller::Guest => guest_access::guest_provider(provider),
        Caller::Operator | Caller::Agent => provider,
    }))
}

/// Relay the agent's `GET /provider/models` (live Claude catalog; vestad proxies it).
async fn provider_models_handler(
    State(state): State<SharedState>,
    Path(name): Path<String>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    docker::validate_name(&name).map_err(map_docker_err)?;
    let provider = agent_provider_for(&state, &name).await?;
    provider
        .get_provider_models()
        .await
        .map(Json)
        .map_err(|e| err_response(StatusCode::BAD_GATEWAY, &e))
}

/// Sign in / switch: forward the provider body to the agent's `PUT /provider`. Write only — caller restarts.
async fn set_provider_handler(
    State(state): State<SharedState>,
    Path(name): Path<String>,
    Json(mut body): Json<serde_json::Value>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    // Any other provider keeps its credential in the container, where the agent can read it.
    if state.env_config.guest_mode && body["kind"] != GUEST_MODE_PROVIDER {
        return Err(err_response(
            StatusCode::BAD_REQUEST,
            "guest mode supports only the claude provider",
        ));
    }
    let held = if state.env_config.guest_mode {
        let taken = claude_credential::take_from_sign_in(&mut body)
            .map_err(|e| err_response(StatusCode::BAD_REQUEST, &e.to_string()))?;
        Held::Credential(taken)
    } else {
        Held::Nothing
    };
    // Detached, so a client that goes away cannot leave the gateway and the agent apart.
    spawn_detached(async move {
        write_to_agent(&state, &name, AgentWrite::Provider { body, held }).await
    })
    .await
}

/// Change model / context / thinking: forward to the agent's `PATCH /provider`. Write only — caller restarts.
async fn patch_provider_handler(
    State(state): State<SharedState>,
    Path(name): Path<String>,
    Json(body): Json<serde_json::Value>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    write_to_agent(&state, &name, AgentWrite::PatchProvider(body)).await
}

/// Sign out: forward to the agent's `DELETE /provider`. Write only — caller restarts to apply.
async fn clear_provider_handler(
    State(state): State<SharedState>,
    Path(name): Path<String>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    spawn_detached(async move { write_to_agent(&state, &name, AgentWrite::ClearProvider).await }).await
}

// --- SSE Logs ---

#[derive(Deserialize)]
struct LogsQuery {
    tail: Option<u64>,
}

async fn logs_handler(
    State(state): State<SharedState>,
    Path(name): Path<String>,
    Query(query): Query<LogsQuery>,
) -> Result<
    Sse<impl futures_core::Stream<Item = Result<Event, std::io::Error>>>,
    (StatusCode, Json<serde_json::Value>),
> {
    docker::validate_name(&name).map_err(map_docker_err)?;
    let cname = docker::container_name(&name);
    let status = docker::container_status(&state.docker, &cname).await;
    if status == docker::ContainerStatus::NotFound {
        return Err(err_response(
            StatusCode::BAD_REQUEST,
            &format!("agent '{name}' not found"),
        ));
    }

    let tail_lines =
        usize::try_from(query.tail.unwrap_or(DEFAULT_LOG_TAIL_LINES)).unwrap_or(usize::MAX);
    let docker = state.docker.clone();
    let stream = async_stream::stream! {
        if status != docker::ContainerStatus::Running {
            match docker::download_from_container(&docker, &cname, docker::VESTA_LOG_PATH).await {
                Some(content) => {
                    let lines: Vec<&str> = content.lines().collect();
                    let start = lines.len().saturating_sub(tail_lines);
                    for line in &lines[start..] {
                        yield Ok(Event::default().data(*line));
                    }
                }
                None => {
                    yield Ok(Event::default().data("(no logs available)"));
                }
            }
            yield Ok(Event::default().event("agent_stopped").data(""));
            return;
        }

        let tail_arg = tail_lines.to_string();
        let exec = match docker.create_exec(&cname, bollard::exec::CreateExecOptions {
            cmd: Some(vec!["tail".to_string(), "-n".to_string(), tail_arg, "-f".to_string(), docker::VESTA_LOG_PATH.to_string()]),
            attach_stdout: Some(true),
            attach_stderr: Some(false),
            ..Default::default()
        }).await {
            Ok(e) => e,
            Err(e) => {
                yield Ok(Event::default().data(format!("error: {e}")));
                return;
            }
        };

        let mut output = match docker.start_exec(&exec.id, None).await {
            Ok(bollard::exec::StartExecResults::Attached { output, .. }) => output,
            Ok(_) => {
                yield Ok(Event::default().data("error: exec started in detached mode"));
                return;
            }
            Err(e) => {
                yield Ok(Event::default().data(format!("error: {e}")));
                return;
            }
        };

        use futures_util::StreamExt;
        let mut partial_line = String::new();
        while let Some(chunk) = output.next().await {
            match chunk {
                Ok(log_output) => {
                    let text = log_output.to_string();
                    partial_line.push_str(&text);
                    while let Some(newline_pos) = partial_line.find('\n') {
                        let line = partial_line[..newline_pos].trim_end().to_string();
                        partial_line = partial_line[newline_pos + 1..].to_string();
                        yield Ok(Event::default().data(line));
                    }
                    if partial_line.len() > LOG_LINE_MAX_BYTES {
                        yield Ok(Event::default().data(std::mem::take(&mut partial_line)));
                    }
                }
                Err(e) => {
                    yield Ok(Event::default().data(format!("error: {e}")));
                    break;
                }
            }
        }
        if !partial_line.trim().is_empty() {
            yield Ok(Event::default().data(partial_line.trim_end()));
        }
        yield Ok(Event::default().event("agent_stopped").data(""));
    };

    Ok(Sse::new(stream).keep_alive(KeepAlive::default()))
}

// --- File tree ---

#[derive(Serialize)]
struct TreeEntry {
    path: String,
    is_dir: bool,
    mode: u32,
}

async fn tree_handler(
    State(state): State<SharedState>,
    Path(name): Path<String>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    docker::validate_name(&name).map_err(map_docker_err)?;
    let cname = docker::container_name(&name);
    docker::ensure_running(&state.docker, &cname)
        .await
        .map_err(|e| err_response(StatusCode::BAD_REQUEST, &e.to_string()))?;

    let find = vec![
        "find".into(),
        "/root".into(),
        "-not".into(),
        "-path".into(),
        "*/.venv/*".into(),
        "-not".into(),
        "-path".into(),
        "*/__pycache__/*".into(),
        "-not".into(),
        "-path".into(),
        "*/.cache/*".into(),
        "-not".into(),
        "-path".into(),
        "*/node_modules/*".into(),
        "-printf".into(),
        "%y\t%m\t%p\n".into(),
    ];
    let result = docker_exec_capture(&state.docker, &cname, find, None)
        .await
        .map_err(|e| err_response(StatusCode::INTERNAL_SERVER_ERROR, &e))?;
    let buffer = String::from_utf8_lossy(&result.stdout);

    let mut entries: Vec<TreeEntry> = Vec::new();
    for line in buffer.lines() {
        let line = line.trim_end();
        if line.is_empty() {
            continue;
        }
        let parts: Vec<&str> = line.splitn(3, '\t').collect();
        if parts.len() != 3 {
            continue;
        }
        let is_dir = parts[0] == "d";
        let mode = u32::from_str_radix(parts[1], 8).unwrap_or(0o644);
        entries.push(TreeEntry {
            path: parts[2].to_string(),
            is_dir,
            mode,
        });
    }
    entries.sort_by(|a, b| a.path.cmp(&b.path));

    let paths: Vec<String> = entries.iter().map(|e| e.path.clone()).collect();
    Ok(Json(
        serde_json::json!({ "tree": paths, "entries": entries }),
    ))
}

// --- File read / write ---

const FILE_SIZE_LIMIT: u64 = 2 * 1024 * 1024; // 2 MiB

const SENSITIVE_PATHS: &[&str] = &[
    "/root/agent/data/events.db",
    "/root/agent/data/session_id",
    "/root/agent/data/config.json",
    "/root/.claude/.credentials.json",
    "/run/vestad-env",
];
const SENSITIVE_PATH_PREFIXES: &[&str] = &["/root/agent/data/claude-code-proxy"];

fn is_sensitive_path(p: &str) -> bool {
    SENSITIVE_PATHS.contains(&p)
        || SENSITIVE_PATH_PREFIXES
            .iter()
            .any(|prefix| p == *prefix || p.starts_with(&format!("{prefix}/")))
}

fn validate_file_path(p: &str) -> Result<(), (StatusCode, Json<serde_json::Value>)> {
    if !p.starts_with("/root/")
        || p.contains("/../")
        || p.contains('\0')
        || p.ends_with("/..")
        || p == "/root"
    {
        return Err(err_response(StatusCode::BAD_REQUEST, "invalid path"));
    }
    Ok(())
}

fn is_readonly_path(p: &str) -> bool {
    for &prefix in docker::MOUNT_DESTS {
        if p == prefix || p.starts_with(&format!("{prefix}/")) {
            return true;
        }
    }
    is_sensitive_path(p)
}

fn shell_escape(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

struct ExecResult {
    stdout: Vec<u8>,
    stderr: String,
    exit_code: i64,
}

/// The most output vestad reads whole from a command in a container; the largest real one lists
/// the files of an agent's home.
const EXEC_OUTPUT_MAX_BYTES: usize = 64 * 1024 * 1024;

async fn docker_exec_capture(
    docker: &bollard::Docker,
    cname: &str,
    cmd: Vec<String>,
    stdin: Option<Vec<u8>>,
) -> Result<ExecResult, String> {
    use futures_util::StreamExt;

    let attach_stdin = stdin.is_some();
    let exec = docker
        .create_exec(
            cname,
            bollard::exec::CreateExecOptions {
                cmd: Some(cmd),
                attach_stdout: Some(true),
                attach_stderr: Some(true),
                attach_stdin: Some(attach_stdin),
                ..Default::default()
            },
        )
        .await
        .map_err(|e| e.to_string())?;

    let result = docker
        .start_exec(&exec.id, None)
        .await
        .map_err(|e| e.to_string())?;

    let mut stdout: Vec<u8> = Vec::new();
    let mut stderr = String::new();
    let mut received = 0;

    if let bollard::exec::StartExecResults::Attached {
        mut output,
        mut input,
    } = result
    {
        if let Some(data) = stdin {
            use tokio::io::AsyncWriteExt;
            input.write_all(&data).await.map_err(|e| e.to_string())?;
            input.shutdown().await.map_err(|e| e.to_string())?;
        }
        drop(input);

        while let Some(chunk) = output.next().await {
            let chunk = chunk.map_err(|e| e.to_string())?;
            received += chunk.as_ref().len();
            if received > EXEC_OUTPUT_MAX_BYTES {
                return Err(format!("the command printed more than {EXEC_OUTPUT_MAX_BYTES} bytes"));
            }
            match chunk {
                bollard::container::LogOutput::StdOut { message } => {
                    stdout.extend_from_slice(&message);
                }
                bollard::container::LogOutput::StdErr { message } => {
                    stderr.push_str(&String::from_utf8_lossy(&message));
                }
                _ => {}
            }
        }
    }

    let inspect = docker
        .inspect_exec(&exec.id)
        .await
        .map_err(|e| e.to_string())?;
    let exit_code = inspect.exit_code.unwrap_or(-1);
    Ok(ExecResult {
        stdout,
        stderr,
        exit_code,
    })
}

#[derive(Deserialize)]
struct ReadFileQuery {
    path: String,
}

async fn read_file_handler(
    State(state): State<SharedState>,
    Path(name): Path<String>,
    Query(q): Query<ReadFileQuery>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    docker::validate_name(&name).map_err(map_docker_err)?;
    validate_file_path(&q.path)?;

    if is_sensitive_path(&q.path) {
        return Err(err_response(StatusCode::FORBIDDEN, "file is not readable"));
    }

    let cname = docker::container_name(&name);
    docker::ensure_running(&state.docker, &cname)
        .await
        .map_err(|e| err_response(StatusCode::SERVICE_UNAVAILABLE, &e.to_string()))?;

    // The constitution is bind-mounted read-only inside the container (the agent reads but
    // cannot edit it), so the file API serves it from the host file and reports it editable —
    // user writes route to the host (see write_file_handler), keeping the agent unable to edit.
    if q.path == docker::CONSTITUTION_MOUNT_DEST {
        let content = docker::read_constitution(&state.env_config.agents_dir, &name)
            .map_err(|e| err_response(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()))?;
        let size = content.len() as u64;
        return Ok(Json(file_read_json(&q.path, &content, "utf-8", false, 0o644, size)));
    }

    // Refuse symlinks anywhere in the path. Without this, an agent-controlled
    // symlink under /root/agent (e.g. /root/agent/data/leak -> /etc/shadow)
    // would slip past validate_file_path's string checks and expose the target.
    let stat_cmd = format!(
        "real=$(realpath -e -- {p} 2>/dev/null) && [ \"$real\" = {p} ] && stat -c '%a %s %F' {p}",
        p = shell_escape(&q.path)
    );
    let stat = docker_exec_capture(
        &state.docker,
        &cname,
        vec!["sh".into(), "-c".into(), stat_cmd],
        None,
    )
    .await
    .map_err(|e| err_response(StatusCode::INTERNAL_SERVER_ERROR, &e))?;

    if stat.exit_code != 0 {
        let detail = stat.stderr.trim();
        if detail.is_empty() {
            return Err(err_response(
                StatusCode::NOT_FOUND,
                "file not found or resolves through a symlink",
            ));
        }
        return Err(err_response(
            StatusCode::NOT_FOUND,
            &format!("stat failed: {detail}"),
        ));
    }

    let stat_line = String::from_utf8_lossy(&stat.stdout);
    let stat_line = stat_line.trim();
    let mut iter = stat_line.splitn(3, ' ');
    let mode_str = iter.next().unwrap_or("0");
    let size_str = iter.next().unwrap_or("0");
    let kind = iter.next().unwrap_or("");
    let mode = u32::from_str_radix(mode_str, 8).unwrap_or(0);
    let size: u64 = size_str.parse().unwrap_or(0);
    let is_dir = kind.contains("directory");

    if is_dir {
        return Err(err_response(StatusCode::BAD_REQUEST, "path is a directory"));
    }
    if size > FILE_SIZE_LIMIT {
        return Err((
            StatusCode::PAYLOAD_TOO_LARGE,
            Json(serde_json::json!({
                "error": "file too large",
                "size": size,
                "limit": FILE_SIZE_LIMIT,
            })),
        ));
    }

    let cat_cmd = format!("cat {}", shell_escape(&q.path));
    let cat = docker_exec_capture(
        &state.docker,
        &cname,
        vec!["sh".into(), "-c".into(), cat_cmd],
        None,
    )
    .await
    .map_err(|e| err_response(StatusCode::INTERNAL_SERVER_ERROR, &e))?;

    if cat.exit_code != 0 {
        return Err(err_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            &format!("read failed: {}", cat.stderr.trim()),
        ));
    }

    let readonly = is_readonly_path(&q.path) || (mode & 0o200) == 0;
    let (content, encoding) = if let Ok(s) = std::str::from_utf8(&cat.stdout) {
        (s.to_string(), "utf-8")
    } else {
        use base64::Engine;
        (
            base64::engine::general_purpose::STANDARD.encode(&cat.stdout),
            "base64",
        )
    };

    Ok(Json(file_read_json(&q.path, &content, encoding, readonly, mode, size)))
}

/// The GET /agents/{name}/file response body, the one owner of its shape.
fn file_read_json(
    path: &str,
    content: &str,
    encoding: &str,
    readonly: bool,
    mode: u32,
    size: u64,
) -> serde_json::Value {
    serde_json::json!({
        "path": path,
        "content": content,
        "encoding": encoding,
        "readonly": readonly,
        "mode": mode,
        "size": size,
        "is_dir": false,
    })
}

#[derive(Deserialize)]
struct WriteFileBody {
    path: String,
    content: String,
}

async fn write_file_handler(
    State(state): State<SharedState>,
    Path(name): Path<String>,
    Json(body): Json<WriteFileBody>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    docker::validate_name(&name).map_err(map_docker_err)?;
    validate_file_path(&body.path)?;

    let cname = docker::container_name(&name);
    docker::ensure_running(&state.docker, &cname)
        .await
        .map_err(|e| err_response(StatusCode::SERVICE_UNAVAILABLE, &e.to_string()))?;

    // The constitution is bind-mounted read-only (the agent cannot edit it), so a user edit
    // from the file API writes the host file in place — the same single writer the dedicated
    // constitution endpoint uses. This keeps the agent unable to edit while the user can.
    if body.path == docker::CONSTITUTION_MOUNT_DEST {
        let _guard = agent_write_guard(&state, &name).await;
        docker::write_constitution(&state.env_config.agents_dir, &name, &body.content)
            .map_err(|e| err_response(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()))?;
        return Ok(ok_json());
    }

    if is_readonly_path(&body.path) {
        return Err(err_response(StatusCode::FORBIDDEN, "file is read-only"));
    }

    // Same anti-symlink guard as read_file_handler: realpath must equal the
    // requested path. New-file writes (path does not yet exist) are rejected
    // here, which is fine — the FilesTab only writes through previously-read
    // files.
    let write_cmd = format!(
        "real=$(realpath -e -- {p} 2>/dev/null) && [ \"$real\" = {p} ] && \
         tmp=$(mktemp /tmp/.vesta-edit.XXXXXX) && cat > \"$tmp\" && mv -f \"$tmp\" {p}",
        p = shell_escape(&body.path)
    );

    let result = docker_exec_capture(
        &state.docker,
        &cname,
        vec!["sh".into(), "-c".into(), write_cmd],
        Some(body.content.into_bytes()),
    )
    .await
    .map_err(|e| err_response(StatusCode::INTERNAL_SERVER_ERROR, &e))?;

    if result.exit_code != 0 {
        let err = result.stderr.trim();
        if err.contains("Read-only file system") {
            return Err(err_response(
                StatusCode::FORBIDDEN,
                "file is on a read-only filesystem",
            ));
        }
        return Err(err_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            &format!("write failed: {err}"),
        ));
    }

    Ok(ok_json())
}

#[cfg(test)]
mod file_path_tests {
    use super::*;

    #[test]
    fn validate_file_path_accepts_inside_root_rejects_escape() {
        let cases = [
            ("/root/agent/data/foo", true),
            ("/root/agent/prompts/x.md", true),
            ("/etc/passwd", false),
            ("/run/vestad-env", false),
            ("/root", false),
            ("/root/../etc/passwd", false),
            ("/root/agent/..", false),
            ("/root/agent/../../etc", false),
            ("/root/foo\0bar", false),
        ];
        for (path, ok) in cases {
            assert_eq!(validate_file_path(path).is_ok(), ok, "path: {path:?}");
        }
    }

    #[test]
    fn is_readonly_path_protects_bind_mounts_and_sensitive_files() {
        let cases = [
            ("/root/agent/core/main.py", true),
            ("/root/agent/core", true),
            // Engine metadata moved into core/ — the old root-level paths are no longer mounts.
            ("/root/agent/core/pyproject.toml", true),
            ("/root/agent/pyproject.toml", false),
            ("/root/agent/uv.lock", false),
            ("/run/vestad-env", true),
            ("/root/agent/data/events.db", true),
            ("/root/agent/data/session_id", true),
            ("/root/agent/data/config.json", true),
            ("/root/agent/data/claude-code-proxy/codex/auth.json", true),
            ("/root/agent/data/claude-code-proxy/other.json", true),
            ("/root/.claude/.credentials.json", true),
            ("/root/agent/data/foo.json", false),
            ("/root/agent/prompts/x.md", false),
            ("/root/.claude/settings.json", false),
        ];
        for (path, readonly) in cases {
            assert_eq!(is_readonly_path(path), readonly, "path: {path:?}");
        }
    }
}

const SERVICE_PORT_MIN: u16 = 49152;
const SERVICE_PORT_MAX: u16 = 65535;

#[derive(Deserialize)]
struct RegisterServiceBody {
    name: String,
    #[serde(default)]
    public: Option<bool>,
}

/// Upper bound of the kernel's ephemeral source-port range
/// (`net.ipv4.ip_local_port_range`). Service ports are allocated above this so
/// the kernel never reuses a just-allocated service port as a transient
/// outbound source port (which would make a later `bind()` of that port fail).
fn ephemeral_port_high() -> u16 {
    std::fs::read_to_string("/proc/sys/net/ipv4/ip_local_port_range")
        .ok()
        .and_then(|s| {
            s.split_whitespace()
                .nth(1)
                .and_then(|h| h.parse::<u16>().ok())
        })
        .unwrap_or(60999)
}

fn no_free_ports_err() -> (StatusCode, Json<serde_json::Value>) {
    err_response(
        StatusCode::SERVICE_UNAVAILABLE,
        "no free ports available in range 49152-65535 — too many services registered, or all ports are in use",
    )
}

/// Find a free port for `agent`'s own services, scanning only that agent's currently
/// registered set. Each agent has its own network namespace (see `ensure_agent_network`), so
/// vestad cannot test bindability inside one: this is pure bookkeeping over a small in-memory
/// set, and the caller's own `bind()` is the real check.
/// Prefers ports above the kernel's ephemeral range, since the kernel can reuse one as an
/// outbound source port between allocation and the caller's bind, producing a spurious
/// `EADDRINUSE` -- a single-host risk, unrelated to multi-tenancy.
fn allocate_service_port(registry: &HashMap<String, HashMap<String, ServiceEntry>>, agent: &str) -> Option<u16> {
    let used: std::collections::HashSet<u16> = registry
        .get(agent)
        .map_or_default(|services| services.values().map(|entry| entry.port).collect());
    let scan = |lo: u16| (lo..=SERVICE_PORT_MAX).find(|p| !used.contains(p));
    // Preferred: above the ephemeral range, where the port can't be reused as a
    // transient outbound source port between allocation and the caller binding it.
    let safe_min = ephemeral_port_high()
        .saturating_add(1)
        .max(SERVICE_PORT_MIN);
    // Fallback: the full service range (exhausting the safe band before this agent's
    // own handful of ports run out is not a realistic scenario, but cheap to keep).
    scan(safe_min).or_else(|| scan(SERVICE_PORT_MIN))
}

/// The port a (re)registration binds. A cached port is reused only when it sits in the safe band
/// above the kernel's ephemeral range; a cached port at or below it can be handed out as a
/// transient outbound source port and fail the caller's `bind()`, so it is dropped and a fresh
/// safe port allocated. Every daemon re-registers on start, so a service still on a low port
/// relocates itself the next time its daemon starts.
// LEGACY(remove-when: no fleet service is registered on a port <= ephemeral_port_high): once no
// agent carries a sub-ephemeral registration, the relocation arm never fires and this folds back
// into "reuse cached, else allocate".
fn port_for_registration(cached_port: Option<u16>, registry: &HashMap<String, HashMap<String, ServiceEntry>>, agent: &str) -> Option<u16> {
    match cached_port {
        Some(port) if port > ephemeral_port_high() => Some(port),
        _ => allocate_service_port(registry, agent),
    }
}

/// `public` is intrinsic to a registration, like the port: an absent field inherits
/// the cached entry's value, so a re-register that only wants the port (whatsapp's
/// `resolveVoiceBaseURL`, voice's own status/stop/restart) cannot silently revoke a
/// deliberate publish. An explicit value always wins, including `false`; a first
/// registration with nothing cached defaults private.
fn resolve_public(requested: Option<bool>, cached: Option<ServiceEntry>) -> bool {
    requested.unwrap_or_else(|| cached.is_some_and(|entry| entry.public))
}

/// Longest title/body carried in an agent-injected user notification; longer text is truncated with an ellipsis.
const USER_NOTIFICATION_TITLE_MAX_CHARS: usize = 120;
const USER_NOTIFICATION_BODY_MAX_CHARS: usize = 180;

/// What one agent may register, far above what any agent runs.
const SERVICE_NAME_MAX_BYTES: usize = 128;
const SERVICES_PER_AGENT_MAX: usize = 1000;
/// The longest label of a service key.
const SERVICE_KEY_LABEL_MAX_BYTES: usize = 1024;

#[derive(Deserialize)]
struct UserNotificationBody {
    kind: String,
    title: String,
    body: String,
}

/// Truncate to at most `max` chars on a char boundary, appending an ellipsis when it cut. Counting by
/// `char` keeps multibyte text from being split mid-codepoint.
fn truncate_chars(value: &str, max: usize) -> String {
    if value.chars().count() <= max {
        return value.to_string();
    }
    let mut out: String = value.chars().take(max).collect();
    out.push('…');
    out
}

/// `POST /agents/{name}/user-notification`: an agent-injected user-facing notification. Agent-token
/// authed and self-scoped by the middleware, so an agent can only notify as itself. Fans a
/// `user_notification` delta to connected `/sync` sessions and an Expo push to backgrounded mobile.
/// Kinds are a closed set.
async fn user_notification_handler(
    State(state): State<SharedState>,
    Path(name): Path<String>,
    Json(body): Json<UserNotificationBody>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    if !user_notifications::agent_injectable_kind(&body.kind) {
        return Err(err_response(StatusCode::BAD_REQUEST, "unknown user notification kind"));
    }
    let title = truncate_chars(&body.title, USER_NOTIFICATION_TITLE_MAX_CHARS);
    let preview = truncate_chars(&body.body, USER_NOTIFICATION_BODY_MAX_CHARS);
    state.user_notifier().await.notify(&name, &body.kind, title, preview);
    Ok(ok_json())
}

/// Whether an agent with `registered` services may register `service_name` beside them.
fn check_new_service(
    service_name: &str,
    registered: usize,
) -> Result<(), (StatusCode, Json<serde_json::Value>)> {
    if service_name.len() > SERVICE_NAME_MAX_BYTES {
        return Err(err_response(
            StatusCode::BAD_REQUEST,
            &format!("a service name has at most {SERVICE_NAME_MAX_BYTES} bytes"),
        ));
    }
    if registered >= SERVICES_PER_AGENT_MAX {
        return Err(err_response(
            StatusCode::CONFLICT,
            &format!("this agent already has {registered} services; unregister some first"),
        ));
    }
    Ok(())
}

async fn register_service_handler(
    State(state): State<SharedState>,
    Path(name): Path<String>,
    Json(body): Json<RegisterServiceBody>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    let service_name = body.name.trim().to_string();

    if service_name.is_empty() {
        return Err(err_response(StatusCode::BAD_REQUEST, "name is required"));
    }
    if RESERVED_SERVICE_NAMES.contains(&service_name.as_str()) {
        return Err(err_response(StatusCode::BAD_REQUEST, &format!(
            "'{}' is a reserved name (conflicts with vestad routes: {}) — pick a different service name",
            service_name, RESERVED_SERVICE_NAMES.join(", ")
        )));
    }

    let docker_name = docker::container_name(&name);
    let exists = docker::container_status(&state.docker, &docker_name).await
        != docker::ContainerStatus::NotFound;
    if !exists {
        return Err(err_response(StatusCode::NOT_FOUND, &format!("agent '{name}' not found — is the container running? check with: docker ps | grep vesta")));
    }

    let mut settings = state.settings.write().await;

    let cached_entry = settings
        .services
        .get(&name)
        .and_then(|services| services.get(&service_name))
        .copied();
    if cached_entry.is_none() {
        let registered = settings.services.get(&name).map_or(0, HashMap::len);
        check_new_service(&service_name, registered)?;
    }
    let port = port_for_registration(cached_entry.map(|entry| entry.port), &settings.services, &name)
        .ok_or_else(no_free_ports_err)?;
    let public = resolve_public(body.public, cached_entry);

    let entry = ServiceEntry { port, public };
    settings
        .services
        .entry(name.clone())
        .or_default()
        .insert(service_name.clone(), entry);
    save_settings(&settings);
    state.agent_status_cache.update_services(&settings.services);
    tracing::info!(agent = %name, service = %service_name, port, public, "service registered");
    Ok(Json(
        serde_json::json!({"ok": true, "port": port, "public": public}),
    ))
}

async fn unregister_service_handler(
    State(state): State<SharedState>,
    Path((name, service_name)): Path<(String, String)>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    let mut settings = state.settings.write().await;
    if let Some(agent_services) = settings.services.get_mut(&name) {
        agent_services.remove(&service_name);
        if agent_services.is_empty() {
            settings.services.remove(&name);
        }
    }
    save_settings(&settings);
    state.agent_status_cache.update_services(&settings.services);
    tracing::info!(agent = %name, service = %service_name, "service unregistered");
    Ok(ok_json())
}

async fn list_services_handler(
    State(state): State<SharedState>,
    Path(name): Path<String>,
) -> Json<serde_json::Value> {
    let settings = state.settings.read().await;
    let services = settings.services.get(&name).cloned().unwrap_or_default();
    Json(serde_json::json!({"services": services}))
}

// --- Service keys ---

#[derive(Deserialize)]
struct MintServiceKeyBody {
    #[serde(default)]
    label: Option<String>,
    /// Seconds until expiry. Omitted uses `DEFAULT_KEY_TTL_SECS`.
    #[serde(default)]
    ttl_secs: Option<u64>,
    /// Deliberate opt-out of expiry, for a key handed to a long-lived consumer.
    #[serde(default)]
    never_expires: bool,
}

#[derive(Serialize)]
struct MintServiceKeyResponse {
    id: String,
    /// The secret, returned exactly once: the store keeps only its hash.
    key: String,
    expires_at: Option<u64>,
}

/// When the key stops working. `never_expires` overrides any requested ttl.
fn mint_expiry(body: &MintServiceKeyBody, now: u64) -> Option<u64> {
    if body.never_expires {
        return None;
    }
    // Saturating: an absurd caller-supplied ttl must not panic in debug or wrap in release.
    Some(now.saturating_add(body.ttl_secs.unwrap_or(crate::service_keys::DEFAULT_KEY_TTL_SECS)))
}

/// A minted key must outlive `now`: the store counts `expires_at == now` as already expired, so
/// minting one hands the caller a secret its own prune drops on the spot.
fn expiry_is_already_dead(expires_at: Option<u64>, now: u64) -> bool {
    expires_at.is_some_and(|expires_at| expires_at <= now)
}

/// Refuse to mint for a service that was never registered, so a typo does not silently
/// produce a key that opens nothing. Registration truth is the proxy's own lookup.
async fn require_registered_service(
    state: &SharedState,
    name: &str,
    service: &str,
) -> Result<(), (StatusCode, Json<serde_json::Value>)> {
    if agent_proxy::resolve_service(state, name, service).await.is_some() {
        return Ok(());
    }
    Err(err_response(
        StatusCode::NOT_FOUND,
        &format!("service '{service}' is not registered for agent '{name}'"),
    ))
}

async fn mint_service_key_handler(
    State(state): State<SharedState>,
    Path((name, service)): Path<(String, String)>,
    Json(body): Json<MintServiceKeyBody>,
) -> Result<Json<MintServiceKeyResponse>, (StatusCode, Json<serde_json::Value>)> {
    docker::validate_name(&name).map_err(map_docker_err)?;
    let now = crate::time_utils::now_epoch_secs();
    let expires_at = mint_expiry(&body, now);
    if expiry_is_already_dead(expires_at, now) {
        return Err(err_response(
            StatusCode::BAD_REQUEST,
            "ttl_secs must be greater than 0; omit it for the default, or pass never_expires",
        ));
    }
    if body.label.as_ref().is_some_and(|label| label.len() > SERVICE_KEY_LABEL_MAX_BYTES) {
        return Err(err_response(
            StatusCode::BAD_REQUEST,
            &format!("a label has at most {SERVICE_KEY_LABEL_MAX_BYTES} bytes"),
        ));
    }
    require_registered_service(&state, &name, &service).await?;

    let mut store = state.service_keys.write().await;
    store.prune_expired(now);
    if store.count(&name) >= crate::service_keys::KEYS_PER_AGENT_MAX {
        return Err(err_response(
            StatusCode::CONFLICT,
            &format!("agent '{name}' has too many service keys; revoke some first"),
        ));
    }
    let (info, secret) = store.mint(&name, &service, body.label, expires_at, now);
    crate::service_keys::save_store(&state.env_config.config_dir, &store);
    tracing::info!(agent = %name, service = %service, id = %info.id, expires_at = ?info.expires_at, "service key minted");
    Ok(Json(MintServiceKeyResponse {
        id: info.id,
        key: secret,
        expires_at: info.expires_at,
    }))
}

async fn list_service_keys_handler(
    State(state): State<SharedState>,
    Path((name, service)): Path<(String, String)>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    docker::validate_name(&name).map_err(map_docker_err)?;
    let store = state.service_keys.read().await;
    let keys = store.list(&name, &service, crate::time_utils::now_epoch_secs());
    Ok(Json(serde_json::json!({"keys": keys})))
}

async fn revoke_service_key_handler(
    State(state): State<SharedState>,
    Path((name, service, id)): Path<(String, String, String)>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    docker::validate_name(&name).map_err(map_docker_err)?;
    let mut store = state.service_keys.write().await;
    if !store.revoke(&name, &service, &id) {
        return Err(err_response(
            StatusCode::NOT_FOUND,
            &format!("no service key '{id}' for '{service}'"),
        ));
    }
    crate::service_keys::save_store(&state.env_config.config_dir, &store);
    tracing::info!(agent = %name, service = %service, id = %id, "service key revoked");
    Ok(ok_json())
}

// --- Backup/Restore ---

/// Build the SSE `error` event a backup/restore stream emits when its pipeline fails,
/// carrying the same `{status, error}` shape clients parse from both endpoints.
fn sse_error_event(e: docker::DockerError) -> Event {
    let (status, body) = map_docker_err(e);
    let err = serde_json::json!({"status": status.as_u16(), "error": body.0});
    Event::default().event("error").data(err.to_string())
}

/// Run a destructive backup/restore pipeline on a spawned task and surface its single
/// terminal result as the `done`/`error` SSE both endpoints share. Spawning (rather than
/// awaiting inline in the stream body) is the load-bearing invariant: if the SSE client
/// disconnects mid-pipeline, hyper drops the stream future, but the spawned task keeps
/// running to completion so a half-applied destructive step can't strand the agent. On
/// success the pipeline returns the `done` event's data payload.
fn spawn_pipeline_sse<Fut>(
    pipeline: Fut,
) -> Sse<impl futures_core::Stream<Item = Result<Event, std::convert::Infallible>>>
where
    Fut: std::future::Future<Output = Result<String, docker::DockerError>> + Send + 'static,
{
    let (tx, rx) = tokio::sync::oneshot::channel();
    tokio::spawn(async move {
        let _ = tx.send(pipeline.await);
    });

    let stream = async_stream::stream! {
        match rx.await {
            Ok(Ok(done_data)) => yield Ok(Event::default().event("done").data(done_data)),
            Ok(Err(e)) => yield Ok(sse_error_event(e)),
            Err(_) => {} // pipeline task panicked; nothing to forward
        }
    };

    Sse::new(stream).keep_alive(KeepAlive::default())
}

async fn create_backup_handler(
    State(state): State<SharedState>,
    Path(name): Path<String>,
) -> Sse<impl futures_core::Stream<Item = Result<Event, std::convert::Infallible>>> {
    tracing::info!(agent = %name, "creating manual backup");
    // Inline, a disconnect could drop the future mid-pipeline, stranding the temp commit
    // container/image that create_backup only removes after the snapshot returns.
    spawn_pipeline_sse(async move {
        let _guard = agent_write_guard(&state, &name).await;
        let _file_lock = backup::agent_file_lock(&name)?;
        let _operation =
            agent_status::PublishedOperation::new(state.agent_status_cache.clone(), &name, crate::docker::AgentOperation::BackingUp);
        let info =
            backup::create_backup(&state.docker, &name, crate::types::BackupType::Manual, None).await?;
        tracing::info!(backup_id = %info.id, size = info.size, "backup created");
        Ok(serde_json::to_string(&info).unwrap_or_default())
    })
}

async fn list_backups_handler(
    State(state): State<SharedState>,
    Path(name): Path<String>,
) -> Result<Json<Vec<crate::types::BackupInfo>>, (StatusCode, Json<serde_json::Value>)> {
    let lock = state.agent_lock(&name).await;
    let _guard = lock.read().await;

    let backups = backup::list_backups(&state.env_config.agents_dir, &name)
        .await
        .map_err(map_docker_err)?;

    Ok(Json(backups))
}

async fn list_all_backups_handler(
    State(state): State<SharedState>,
) -> Json<Vec<crate::types::BackupInfo>> {
    let backups = backup::list_all_backups(&state.docker).await;
    Json(backups)
}

#[derive(Deserialize)]
struct RestoreBackupPath {
    name: String,
    backup_id: String,
}

async fn restore_backup_handler(
    State(state): State<SharedState>,
    Path(path): Path<RestoreBackupPath>,
) -> Sse<impl futures_core::Stream<Item = Result<Event, std::convert::Infallible>>> {
    tracing::info!(agent = %path.name, backup_id = %path.backup_id, "restoring backup");
    // Inline, a disconnect could cancel the future after remove_container_force but before
    // create_container, leaving the agent with no container and unrecoverable via the API
    // (restore_backup's NotFound guard rejects any retry because the container is gone).
    spawn_pipeline_sse(async move {
        let _guard = agent_write_guard(&state, &path.name).await;
        let _file_lock = backup::agent_file_lock(&path.name)?;
        let _operation =
            agent_status::PublishedOperation::new(state.agent_status_cache.clone(), &path.name, crate::docker::AgentOperation::Restoring);
        let user_mounts = {
            let settings = state.settings.read().await;
            settings.agent_mounts(&path.name)
        };
        backup::restore_backup(
            &state.docker,
            &path.name,
            &path.backup_id,
            &state.env_config,
            &user_mounts,
        )
        .await?;
        tracing::info!(agent = %path.name, backup_id = %path.backup_id, "backup restored");
        Ok(r#"{"ok":true}"#.to_string())
    })
}

#[derive(Deserialize)]
struct DeleteBackupPath {
    name: String,
    backup_id: String,
}

async fn delete_backup_handler(
    State(state): State<SharedState>,
    Path(path): Path<DeleteBackupPath>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    let _guard = agent_write_guard(&state, &path.name).await;

    tracing::info!(agent = %path.name, backup_id = %path.backup_id, "deleting backup");
    backup::delete_backup(&state.docker, &path.name, &path.backup_id)
        .await
        .map_err(map_docker_err)?;

    tracing::info!(agent = %path.name, backup_id = %path.backup_id, "backup deleted");
    Ok(Json(serde_json::json!({"ok": true})))
}

// --- Auto-backup settings ---

/// The unified settings view returned by GET/PUT /gateway/settings. Single owner of
/// the daemon-settings wire shape, shared by both handlers.
fn gateway_settings_json(settings: &Settings, channel: &str) -> serde_json::Value {
    let push_notifications: serde_json::Map<String, serde_json::Value> =
        user_notifications::effective_push_kinds(&settings.push_notifications)
            .into_iter()
            .map(|(kind, enabled)| (kind.to_string(), serde_json::Value::Bool(enabled)))
            .collect();
    serde_json::json!({
        "auto_update": settings.auto_update,
        "channel": channel,
        "auto_backup": {
            "enabled": settings.backup.enabled,
            "every_n_days": settings.backup.every_n_days,
            "retention": settings.backup.retention,
        },
        "push_notifications": push_notifications,
    })
}

/// Apply a sparse backup update in place. Validation (retention floor, cadence range)
/// runs in the handler before this is called.
fn apply_backup_update(backup: &mut BackupGlobalSettings, body: &SetBackupSettingsBody) {
    if let Some(enabled) = body.enabled {
        backup.enabled = enabled;
    }
    if let Some(days) = body.every_n_days {
        backup.every_n_days = days;
    }
    if let Some(ref ret) = body.retention {
        if let Some(p) = ret.periodic {
            backup.retention.periodic = p;
        }
        if let Some(v) = ret.pre_update_versions {
            backup.retention.pre_update_versions = v;
        }
    }
}

/// The `{enabled, retention, has_override}` body the per-agent backup GET/PUT/DELETE all return.
fn agent_backup_json(
    enabled: bool,
    retention: crate::types::RetentionPolicy,
    has_override: bool,
) -> Json<serde_json::Value> {
    Json(
        serde_json::json!({ "enabled": enabled, "retention": retention, "has_override": has_override }),
    )
}

#[derive(Deserialize)]
struct SetBackupSettingsBody {
    enabled: Option<bool>,
    every_n_days: Option<u8>,
    retention: Option<RetentionUpdate>,
}

#[derive(Deserialize)]
struct RetentionUpdate {
    periodic: Option<usize>,
    pre_update_versions: Option<usize>,
}

const MIN_RETENTION: usize = 1;

fn validate_retention(
    update: &RetentionUpdate,
) -> Result<(), (StatusCode, Json<serde_json::Value>)> {
    for (name, val) in [
        ("periodic", update.periodic),
        ("pre_update_versions", update.pre_update_versions),
    ] {
        if let Some(v) = val {
            if v < MIN_RETENTION {
                return Err(err_response(
                    StatusCode::BAD_REQUEST,
                    &format!("retention.{name} must be at least {MIN_RETENTION}"),
                ));
            }
        }
    }
    Ok(())
}

// --- Unified gateway settings ---

#[derive(Deserialize)]
struct UpdateSettingsBody {
    auto_update: Option<bool>,
    channel: Option<String>,
    auto_backup: Option<SetBackupSettingsBody>,
    /// Sparse per-kind push toggles, merged into the stored overrides.
    push_notifications: Option<std::collections::HashMap<String, bool>>,
}

#[derive(Deserialize)]
struct UserNotificationsQuery {
    /// Return entries with ids below this (a page cursor); absent means newest.
    before: Option<u64>,
    limit: Option<usize>,
}

const USER_NOTIFICATIONS_DEFAULT_LIMIT: usize = 50;
const USER_NOTIFICATIONS_MAX_LIMIT: usize = 200;

/// `GET /notifications`: a newest-first, id-cursored page of the durable user-notification log
/// (the history behind the ephemeral `user_notification` delta; a feed joins the two by id).
async fn list_user_notifications_handler(
    State(state): State<SharedState>,
    Query(query): Query<UserNotificationsQuery>,
) -> Json<serde_json::Value> {
    let limit = query
        .limit
        .unwrap_or(USER_NOTIFICATIONS_DEFAULT_LIMIT)
        .min(USER_NOTIFICATIONS_MAX_LIMIT);
    let notifications = state.user_notification_log.page(query.before, limit);
    Json(serde_json::json!({ "notifications": notifications }))
}

/// `POST /notifications/seen`: the user caught up on the feed (closed a history surface having
/// been shown everything unseen). Advances the synced watermark to the server's now, so client
/// clocks never decide what was seen, and wakes `/sync` sessions to carry it on the gateway branch.
/// In guest mode the mark is the guest's, so an operator reads it back unchanged.
async fn mark_user_notifications_seen_handler(
    State(state): State<SharedState>,
    Extension(caller): Extension<Caller>,
) -> Json<serde_json::Value> {
    if guest_access::leaves_no_trace(state.env_config.guest_mode, caller) {
        return Json(serde_json::json!({ "seenAt": state.user_notification_log.seen_at() }));
    }
    let seen_at = state.user_notification_log.mark_seen_now();
    state.sync_hub.bump_user_feed();
    Json(serde_json::json!({ "seenAt": seen_at }))
}

/// The settings as `caller` sees them: a guest reads only their own push toggles, beside neutral
/// values for the rest of the shape.
async fn gateway_settings_view(state: &SharedState, caller: Caller) -> Json<serde_json::Value> {
    let settings = state.settings.read().await;
    Json(match caller {
        Caller::Guest => guest_settings_json(&settings),
        Caller::Operator | Caller::Agent => {
            let channel = crate::channel::Channel::resolve(&settings.channel);
            gateway_settings_json(&settings, channel.as_str())
        }
    })
}

fn guest_settings_json(settings: &Settings) -> serde_json::Value {
    let neutral = Settings {
        push_notifications: settings.push_notifications.clone(),
        ..Settings::default()
    };
    gateway_settings_json(&neutral, crate::channel::Channel::Stable.as_str())
}

async fn get_gateway_settings_handler(
    State(state): State<SharedState>,
    Extension(caller): Extension<Caller>,
) -> Json<serde_json::Value> {
    gateway_settings_view(&state, caller).await
}

async fn put_gateway_settings_handler(
    State(state): State<SharedState>,
    Extension(caller): Extension<Caller>,
    Json(body): Json<UpdateSettingsBody>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    if let Some(ref backup) = body.auto_backup {
        if let Some(ref ret) = backup.retention {
            validate_retention(ret)?;
        }
        if let Some(days) = backup.every_n_days {
            if !(1..=30).contains(&days) {
                return Err(err_response(StatusCode::BAD_REQUEST, "every_n_days must be 1-30"));
            }
        }
    }
    let parsed_channel = match body.channel {
        Some(ref c) => Some(crate::channel::Channel::parse(c).ok_or_else(|| {
            err_response(
                StatusCode::BAD_REQUEST,
                "channel must be 'stable' or 'beta'",
            )
        })?),
        None => None,
    };
    if let Some(ref push) = body.push_notifications {
        if let Some(unknown) = push.keys().find(|kind| !user_notifications::known_push_kind(kind)) {
            return Err(err_response(
                StatusCode::BAD_REQUEST,
                &format!("unknown notification kind '{unknown}'"),
            ));
        }
    }

    {
        let mut settings = state.settings.write().await;
        if let Some(auto_update) = body.auto_update {
            settings.auto_update = auto_update;
            tracing::info!(auto_update, "auto-update setting updated");
        }
        if let Some(channel) = parsed_channel {
            settings.channel = channel.as_str().to_string();
            tracing::info!(channel = channel.as_str(), "release channel updated");
        }
        if let Some(ref backup) = body.auto_backup {
            apply_backup_update(&mut settings.backup, backup);
            tracing::info!("auto-backup settings updated");
        }
        if let Some(push) = body.push_notifications {
            settings.push_notifications.extend(push);
            tracing::info!("push-notification settings updated");
        }
        save_settings(&settings);
    }

    // A channel switch must refresh the cached update info so /version reflects the new
    // channel without waiting for the next periodic poll (mirrors the old channel handler).
    if parsed_channel.is_some() {
        if let Err(e) = update::refresh_update_info(&state).await {
            tracing::warn!("update check after channel switch failed: {}", e);
        }
    }

    Ok(gateway_settings_view(&state, caller).await)
}

// --- Read-only gateway info ---

/// Read-only daemon reachability facts surfaced by GET /gateway/info. Pure so the
/// wire shape is unit-testable without constructing `AppState`.
fn gateway_info_json(
    expose_lan: bool,
    lan_url: Option<&str>,
    tunnel_url: Option<&str>,
    port: u16,
) -> serde_json::Value {
    serde_json::json!({
        "lan": { "exposed": expose_lan, "url": lan_url },
        "tunnel_url": tunnel_url,
        "port": port,
    })
}

/// `gateway_info_json` with nothing in it that names the host.
fn guest_info_json() -> serde_json::Value {
    gateway_info_json(false, None, None, 0)
}

async fn gateway_info_handler(
    State(state): State<SharedState>,
    Extension(caller): Extension<Caller>,
) -> Json<serde_json::Value> {
    if caller == Caller::Guest {
        return Json(guest_info_json());
    }
    let tunnel_url = state.tunnel_url.lock().await.clone();
    Json(gateway_info_json(
        state.expose_lan,
        state.lan_url.as_deref(),
        tunnel_url.as_deref(),
        state.https_port,
    ))
}

// --- Per-agent settings ---

async fn get_agent_backup_settings_handler(
    State(state): State<SharedState>,
    Path(name): Path<String>,
) -> Json<serde_json::Value> {
    let settings = state.settings.read().await;
    let has_override = settings.backup.agents.contains_key(&name);
    let (enabled, retention) = settings.backup.effective_for(&name);
    agent_backup_json(enabled, retention, has_override)
}

async fn set_agent_backup_settings_handler(
    State(state): State<SharedState>,
    Path(name): Path<String>,
    Json(body): Json<SetBackupSettingsBody>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    if let Some(ref ret) = body.retention {
        validate_retention(ret)?;
    }

    let mut settings = state.settings.write().await;
    let global_retention = settings.backup.retention;
    let global_enabled = settings.backup.enabled;

    let entry = settings
        .backup
        .agents
        .entry(name.clone())
        .or_insert(AgentBackupOverride {
            enabled: None,
            retention: None,
        });

    if let Some(enabled) = body.enabled {
        entry.enabled = Some(enabled);
    }
    if let Some(ret) = body.retention {
        let mut r = entry.retention.unwrap_or(global_retention);
        if let Some(p) = ret.periodic {
            r.periodic = p;
        }
        if let Some(v) = ret.pre_update_versions {
            r.pre_update_versions = v;
        }
        entry.retention = Some(r);
    }

    let effective_enabled = entry.enabled.unwrap_or(global_enabled);
    let effective_retention = entry.retention.unwrap_or(global_retention);

    save_settings(&settings);
    tracing::info!(agent = %name, "agent backup settings updated");

    Ok(agent_backup_json(
        effective_enabled,
        effective_retention,
        true,
    ))
}

async fn delete_agent_backup_settings_handler(
    State(state): State<SharedState>,
    Path(name): Path<String>,
) -> Json<serde_json::Value> {
    let mut settings = state.settings.write().await;
    settings.backup.agents.remove(&name);
    save_settings(&settings);
    tracing::info!(agent = %name, "agent backup override removed, using global settings");
    agent_backup_json(settings.backup.enabled, settings.backup.retention, false)
}

// --- Host filesystem grants ---
//
// A grant is a decision only the user makes: PUT sits behind the API-key-only middleware
// (never the agent token), so an agent can never mount itself extra host access. GET is
// dual-auth (API key or the agent's own token) so a skill can list its own grants.

#[derive(Deserialize)]
struct MountInput {
    host_path: String,
    #[serde(default)]
    container_path: Option<String>,
    #[serde(default)]
    writable: bool,
}

#[derive(Deserialize)]
struct SetMountsBody {
    mounts: Vec<MountInput>,
}

async fn list_mounts_handler(
    State(state): State<SharedState>,
    Path(name): Path<String>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    let settings = state.settings.read().await;
    let mounts = settings.agent_mounts(&name);
    Ok(Json(serde_json::json!({ "mounts": mounts })))
}

async fn set_mounts_handler(
    State(state): State<SharedState>,
    Path(name): Path<String>,
    Json(body): Json<SetMountsBody>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    let inputs: Vec<(String, Option<String>, bool)> = body
        .mounts
        .into_iter()
        .map(|m| (m.host_path, m.container_path, m.writable))
        .collect();
    // The agent's already-accepted grant paths grandfather a temporarily-offline existing grant so
    // one missing drive can't reject the whole edit (see mounts::validate_mount).
    let known_host_paths: std::collections::HashSet<String> = {
        let settings = state.settings.read().await;
        settings
            .agent_mounts(&name)
            .into_iter()
            .map(|m| m.host_path)
            .collect()
    };
    // validate_mounts canonicalizes each host path (blocking std::fs, and a hung network mount can
    // stall for a long time), so run it off the async worker.
    let validated = tokio::task::spawn_blocking(move || {
        crate::mounts::validate_mounts(&inputs, &known_host_paths)
    })
    .await
    .map_err(|_| {
        err_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "mount validation task failed",
        )
    })?
    .map_err(|e| {
        (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
    })?;
    {
        let mut settings = state.settings.write().await;
        settings
            .agents
            .entry(name.clone())
            .or_default()
            .mounts
            .clone_from(&validated);
        save_settings(&settings);
    }
    tracing::info!(agent = %name, "agent mounts updated");
    Ok(Json(
        serde_json::json!({ "mounts": validated, "restart_required": true }),
    ))
}

#[derive(Deserialize)]
struct SetProxyBody {
    url: String,
}

async fn get_proxy_handler(
    State(state): State<SharedState>,
    Path(name): Path<String>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    docker::validate_name(&name).map_err(map_docker_err)?;
    let proxy = crate::egress::load_proxy(&state.env_config.agents_dir, &name)
        .map_err(|e| err_response(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()))?;
    Ok(Json(
        serde_json::json!({ "url": proxy.map(|p| p.masked()) }),
    ))
}

async fn set_proxy_handler(
    State(state): State<SharedState>,
    Path(name): Path<String>,
    Json(body): Json<SetProxyBody>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    let proxy = crate::egress::ProxyUrl::parse(&body.url)
        .map_err(|e| err_response(StatusCode::BAD_REQUEST, &e.to_string()))?;
    // The preflight runs from the host, where a loopback proxy answers; the sidecar would not.
    if proxy.is_loopback() {
        return Err(err_response(
            StatusCode::UNPROCESSABLE_ENTITY,
            "a loopback proxy is unreachable from the agent's sidecar; use an address the Docker network can reach",
        ));
    }
    docker::guard_alive(
        docker::container_status(&state.docker, &docker::container_name(&name)).await,
        &name,
    )
    .map_err(map_docker_err)?;
    ensure_not_rebuilding(&state.rebuilding, &name)?;
    if !std::path::Path::new(docker::TUN_DEVICE).exists() {
        return Err(err_response(
            StatusCode::UNPROCESSABLE_ENTITY,
            &format!(
                "this host has no {}, so it cannot run an egress proxy",
                docker::TUN_DEVICE
            ),
        ));
    }
    docker::ensure_egress_image(&state.docker)
        .await
        .map_err(|e| err_response(StatusCode::SERVICE_UNAVAILABLE, &e.to_string()))?;
    crate::egress_net::preflight(&proxy)
        .await
        .map_err(|e| err_response(StatusCode::UNPROCESSABLE_ENTITY, &e.to_string()))?;
    tracing::info!(agent = %name, proxy = %proxy.masked(), "setting egress proxy");
    let masked = proxy.masked();
    Box::pin(apply_proxy_change(state, name, docker::EgressChange::Set(proxy))).await?;
    Ok(Json(serde_json::json!({ "url": masked })))
}

async fn clear_proxy_handler(
    State(state): State<SharedState>,
    Path(name): Path<String>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    docker::guard_alive(
        docker::container_status(&state.docker, &docker::container_name(&name)).await,
        &name,
    )
    .map_err(map_docker_err)?;
    ensure_not_rebuilding(&state.rebuilding, &name)?;
    tracing::info!(agent = %name, "clearing egress proxy");
    Box::pin(apply_proxy_change(state, name, docker::EgressChange::Clear)).await?;
    Ok(ok_json())
}

/// Apply a proxy change as planned work, detached from the request like a restart, and drop the
/// cached address: the agent's address moves between its own network and its sidecar's.
async fn apply_proxy_change(
    state: SharedState,
    name: String,
    change: docker::EgressChange,
) -> Result<(), (StatusCode, Json<serde_json::Value>)> {
    spawn_detached(async move {
        let _guard = agent_write_guard(&state, &name).await;
        let _operation = agent_status::PublishedOperation::new(
            state.agent_status_cache.clone(),
            &name,
            docker::AgentOperation::Restarting,
        );
        let user_mounts = state.settings.read().await.agent_mounts(&name);
        let applied = docker::apply_egress_change(
            &state.docker,
            &name,
            &state.env_config,
            &user_mounts,
            &change,
            &state.rebuilding,
        )
        .await;
        state.agent_status_cache.clear_bridge_ip(&name);
        applied.map_err(map_docker_err)?;
        Ok(())
    })
    .await
}

/// Suggest existing host folders the user might share, so they don't hand-type a path. Reads the
/// host filesystem (common mount roots + home media folders), so it is API-key only — never the
/// agent token; an agent must not enumerate the host. The scan is blocking `std::fs` (and a hung
/// network mount under one of the roots can stall it), so it runs off the async worker.
async fn host_folder_suggestions_handler(
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    let folders = tokio::task::spawn_blocking(crate::mounts::suggest_host_folders)
        .await
        .map_err(|_| err_response(StatusCode::INTERNAL_SERVER_ERROR, "folder scan task failed"))?;
    Ok(Json(serde_json::json!({ "folders": folders })))
}

// --- Constitution ---
//
// A user-authored charter prepended to the agent's system prompt ahead of MEMORY.md.
// It lives in host config and is bind-mounted read-only into the container, so the agent
// reads it but cannot edit it. These endpoints sit behind the API-key middleware only
// (never the agent token), so the agent itself cannot reach them. Like the memory editor,
// PUT only persists; the client restarts the agent so the new system prompt loads.

#[derive(Deserialize)]
struct SetConstitutionBody {
    content: String,
}

async fn get_constitution_handler(
    State(state): State<SharedState>,
    Path(name): Path<String>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    docker::validate_name(&name).map_err(map_docker_err)?;
    let content = docker::read_constitution(&state.env_config.agents_dir, &name)
        .map_err(|e| err_response(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()))?;
    Ok(Json(serde_json::json!({ "content": content })))
}

async fn set_constitution_handler(
    State(state): State<SharedState>,
    Path(name): Path<String>,
    Json(body): Json<SetConstitutionBody>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    docker::validate_name(&name).map_err(map_docker_err)?;
    let _guard = agent_write_guard(&state, &name).await;

    docker::write_constitution(&state.env_config.agents_dir, &name, &body.content)
        .map_err(|e| err_response(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()))?;
    tracing::info!(agent = %name, "constitution updated");
    Ok(ok_json())
}

// --- Port file ---

pub fn write_port_file(config_dir: &std::path::Path, port: u16) {
    let port_path = config_dir.join("port");
    std::fs::write(&port_path, port.to_string()).ok();
}

// --- PID file ---

pub fn acquire_pid_lock(config_dir: &std::path::Path) -> Result<std::fs::File, String> {
    let pid_path = config_dir.join("vestad.pid");
    std::fs::create_dir_all(config_dir).map_err(|e| format!("failed to create config dir: {e}"))?;

    let file = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(&pid_path)
        .map_err(|e| format!("failed to open pid file: {e}"))?;

    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::io::AsRawFd;
        let fd = file.as_raw_fd();
        // SAFETY: fd comes from file.as_raw_fd() and file is kept alive past this call, so the
        // descriptor is valid for the duration of flock. flock with these flags has no other
        // preconditions.
        let ret = unsafe { libc::flock(fd, libc::LOCK_EX | libc::LOCK_NB) };
        if ret != 0 {
            return Err("vestad already running".into());
        }
        let mut f = &file;
        write!(f, "{}", std::process::id()).ok();
    }

    Ok(file)
}

// --- Router ---

// The request-timeout layer applied to the control/JSON sub-router only. Returns 408 Request
// Timeout when a handler exceeds the deadline. Kept as one helper so the timed routes and the
// tests that lock this behavior share a single 408-producing mechanism.
fn request_timeout_layer(deadline: std::time::Duration) -> tower_http::timeout::TimeoutLayer {
    tower_http::timeout::TimeoutLayer::with_status_code(StatusCode::REQUEST_TIMEOUT, deadline)
}

fn control_timeout_layer() -> tower_http::timeout::TimeoutLayer {
    request_timeout_layer(std::time::Duration::from_secs(CONTROL_REQUEST_TIMEOUT_SECS))
}

fn longrun_timeout_layer() -> tower_http::timeout::TimeoutLayer {
    request_timeout_layer(std::time::Duration::from_secs(LONGRUN_REQUEST_TIMEOUT_SECS))
}

pub fn build_router(state: SharedState) -> Router {
    let vestad_public = Router::new()
        .route("/health", get(health))
        .route("/info", get(info))
        .route("/auth/session", post(auth::create_session_handler))
        .route("/auth/refresh", post(auth::refresh_session_handler));

    // Control/JSON routes: bounded request/response handlers. A finite TimeoutLayer caps each
    // request so a stalled docker/restic call cannot hold a connection open indefinitely.
    let vestad_protected_timed = Router::new()
        // Hosted (vesta.run) login upgrade: the native app arrives with a control-
        // plane-minted ACCESS token (verified by auth_middleware) and exchanges it
        // for a registered, rotating refresh token — so the box never mints a
        // refresh token for an unauthenticated caller.
        .route("/auth/exchange", post(auth::exchange_session_handler))
        .route("/gateway/restart", post(restart_gateway_handler))
        .route("/gateway/info", get(gateway_info_handler))
        .route("/agents", get(list_agents_handler))
        .route("/agents/start", post(start_all_handler))
        .route(
            "/agents/{name}",
            get(agent_status_handler).delete(destroy_agent_handler),
        )
        .route("/agents/{name}/start", post(start_agent_handler))
        .route(
            "/agents/{name}/config",
            put(set_config_handler).get(get_config_handler),
        )
        .route(
            "/agents/{name}/provider",
            get(get_provider_handler)
                .put(set_provider_handler)
                .patch(patch_provider_handler)
                .delete(clear_provider_handler),
        )
        .route("/agents/{name}/provider/models", get(provider_models_handler))
        .route(
            "/agents/{name}/providers/{*path}",
            any(agent_proxy::provider_setup_proxy_handler),
        )
        .route(
            "/agents/{name}/personalities",
            get(agent_proxy::personalities_proxy_handler),
        )
        .route("/agents/{name}/tree", get(tree_handler))
        .route("/agents/{name}/file", get(read_file_handler))
        .route(
            "/agents/{name}/file",
            axum::routing::put(write_file_handler),
        )
        .route("/backups", get(list_all_backups_handler))
        .route("/agents/{name}/backups", get(list_backups_handler))
        .route(
            "/agents/{name}/backups/{backup_id}",
            axum::routing::delete(delete_backup_handler),
        )
        .route("/agents/{name}/constitution", get(get_constitution_handler))
        .route(
            "/agents/{name}/constitution",
            axum::routing::put(set_constitution_handler),
        )
        .route(
            "/agents/{name}/settings/backup",
            get(get_agent_backup_settings_handler),
        )
        .route(
            "/agents/{name}/settings/backup",
            axum::routing::put(set_agent_backup_settings_handler),
        )
        .route(
            "/agents/{name}/settings/backup",
            axum::routing::delete(delete_agent_backup_settings_handler),
        )
        .route("/agents/{name}/mounts", put(set_mounts_handler))
        .route("/agents/{name}/proxy", get(get_proxy_handler))
        .route("/host/folders", get(host_folder_suggestions_handler))
        .route(
            "/mobile/devices",
            put(mobile_app::register_device_handler).delete(mobile_app::delete_device_handler),
        )
        .route(
            "/devices/{device_id}/context",
            put(crate::user_context::report_context_handler),
        )
        .route(
            "/gateway/settings",
            get(get_gateway_settings_handler).put(put_gateway_settings_handler),
        )
        .route("/notifications", get(list_user_notifications_handler))
        .route("/notifications/seen", post(mark_user_notifications_seen_handler))
        .layer(control_timeout_layer())
        .layer(middleware::from_fn_with_state(
            state.clone(),
            auth::auth_middleware,
        ));

    // Create runs an image build and rename snapshots and recreates the container (plus its egress
    // sidecar); the longrun deadline keeps either from 408ing mid-operation (see the const).
    let vestad_protected_longrun = Router::new()
        .route("/agents", post(create_agent_handler))
        .route("/agents/{name}", axum::routing::patch(rename_agent_handler))
        .route(
            "/agents/{name}/proxy",
            put(set_proxy_handler).delete(clear_proxy_handler),
        )
        .layer(longrun_timeout_layer())
        .layer(middleware::from_fn_with_state(
            state.clone(),
            auth::auth_middleware,
        ));

    // Streaming and WS routes: long-lived connections (logs `tail -f`, backup create/restore
    // progress SSE, control WS upgrade). These are deliberately EXEMPT from the request timeout
    // so a finite deadline cannot truncate a legitimate live stream or break a WS upgrade.
    let vestad_protected_streaming = Router::new()
        .route("/agents/{name}/logs", get(logs_handler))
        .route("/agents/{name}/backups", post(create_backup_handler))
        .route(
            "/agents/{name}/backups/{backup_id}/restore",
            post(restore_backup_handler),
        )
        .route("/sync", get(crate::sync::sync_ws_handler))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            auth::auth_middleware,
        ));

    // Agent proxy: auth is checked inside the handler — service requests
    // (dashboard, voice, etc.) are unauthenticated so assets load in iframes.
    let agents_proxy = Router::new()
        .route(
            "/agents/{name}/{*path}",
            any(agent_proxy::agent_proxy_handler),
        )
        .with_state(state.clone());

    // Service registry: mutating endpoints require agent token. The
    // account-token mint (issue #20) rides the same agent-token tier: the agent
    // proves itself, vestad signs a server-identity token locally and returns it.
    let agents_services = Router::new()
        .route("/agents/{name}/services", post(register_service_handler))
        .route(
            "/agents/{name}/services/{service}",
            axum::routing::delete(unregister_service_handler),
        )
        .route(
            "/agents/{name}/services/{service}/invalidate",
            post(agent_status::invalidate_service_handler),
        )
        .route("/agents/{name}/account-token", post(account_token_handler))
        .route("/agents/{name}/user-notification", post(user_notification_handler))
        .route("/agents/{name}/devices", get(crate::user_context::agent_devices_handler))
        // No deadline: an answer streams for as long as the model writes.
        .route(
            "/agents/{name}/anthropic/{*path}",
            get(crate::claude_relay::relay_handler).post(crate::claude_relay::relay_handler),
        )
        .route(
            "/agents/{name}/workspace.bundle",
            get(workspace_bundle_handler),
        )
        .layer(middleware::from_fn_with_state(
            state.clone(),
            auth::auth_middleware_agent_token,
        ))
        .with_state(state.clone());

    // Self-lifecycle: stop/restart accept either the API key (app/CLI) or the agent's own
    // X-Agent-Token. The agent-token branch is inherently self-scoped — the middleware checks the
    // token against the agent name in the path — so an agent can stop/restart only itself. This is
    // how the agent's restart_vesta/stop_vesta tools reach vestad (it then does the docker action).
    // Stop is quick (control tier); restart can trigger a full snapshot+recreate when host-folder
    // grants drifted (docker export|import), which for a multi-GB agent exceeds the control deadline —
    // so it rides the longrun timeout like the create route, not the control tier.
    let agents_self_stop = Router::new()
        .route("/agents/{name}/stop", post(stop_agent_handler))
        .layer(control_timeout_layer())
        .layer(middleware::from_fn_with_state(
            state.clone(),
            auth::auth_middleware_api_or_agent_token,
        ))
        .with_state(state.clone());
    let agents_self_restart = Router::new()
        .route("/agents/{name}/restart", post(restart_agent_handler))
        .layer(longrun_timeout_layer())
        .layer(middleware::from_fn_with_state(
            state.clone(),
            auth::auth_middleware_api_or_agent_token,
        ))
        .with_state(state.clone());

    // Service keys: the api key (app) or the agent's own token (self-scoped), so an agent
    // can mint a key for a service it runs and revoke it later, and never for another agent.
    let agents_service_keys = Router::new()
        .route(
            "/agents/{name}/services/{service}/keys",
            post(mint_service_key_handler).get(list_service_keys_handler),
        )
        .route(
            "/agents/{name}/services/{service}/keys/{id}",
            axum::routing::delete(revoke_service_key_handler),
        )
        .layer(control_timeout_layer())
        .layer(middleware::from_fn_with_state(
            state.clone(),
            auth::auth_middleware_api_or_agent_token,
        ))
        .with_state(state.clone());

    // Service listing: read-only, accepts either API key or the agent's token
    let agents_services_read = Router::new()
        .route("/agents/{name}/services", get(list_services_handler))
        .route("/agents/{name}/mounts", get(list_mounts_handler))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            auth::auth_middleware_api_or_agent_token,
        ))
        .with_state(state.clone());

    // Gateway self-update surface, shared with agents: the agent reads /version to see
    // whether an update exists and POSTs /gateway/update to apply it (the vestad skill's
    // flow). These paths carry no agent name, so the middleware accepts any of this
    // host's agent tokens. Update is host-global: it restarts vestad, which stops and
    // restarts every agent on the host, the caller included.
    // The update routes belong here too: both return immediately (the update runs on its own task
    // and reports its phases through /sync), so they need no deadline of their own.
    let gateway_agent_shared = Router::new()
        .route("/version", get(version))
        .route("/version/check", post(version_check))
        .route("/gateway/update", post(gateway_update_handler))
        .route("/gateway/update/dismiss", post(dismiss_gateway_update_handler))
        // Vesta Cloud pairing is host-global like the update surface: the apps
        // drive it with the api key / access token, an agent with its own
        // token, and `vestad vesta-cloud login` runs the same core directly.
        .route("/vesta-cloud/pair", post(vesta_cloud_pair_handler))
        .route("/vesta-cloud/pair/poll", post(vesta_cloud_pair_poll_handler))
        .route("/vesta-cloud/unpair", post(vesta_cloud_unpair_handler))
        .layer(control_timeout_layer())
        .layer(middleware::from_fn_with_state(
            state.clone(),
            auth::auth_middleware_api_or_any_agent_token,
        ));

    // Gateway logs: accepts either API key or any agent's token (agent self-diagnosis;
    // no agent name in the path, so the self-scoped middleware cannot apply here)
    let gateway_logs = Router::new()
        .route("/gateway/logs", get(gateway_logs_handler))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            auth::auth_middleware_api_or_any_agent_token,
        ))
        .with_state(state.clone());

    Router::new()
        .merge(vestad_public)
        .merge(gateway_agent_shared)
        .merge(vestad_protected_timed)
        .merge(vestad_protected_longrun)
        .merge(vestad_protected_streaming)
        .merge(agents_self_stop)
        .merge(agents_self_restart)
        .merge(agents_services)
        .merge(agents_service_keys)
        .merge(agents_services_read)
        .merge(gateway_logs)
        .merge(agents_proxy)
        .merge(crate::app_static::router())
        .layer(
            tower_http::cors::CorsLayer::new()
                .allow_origin(tower_http::cors::Any)
                .allow_methods(tower_http::cors::Any)
                .allow_headers(tower_http::cors::Any),
        )
        .layer(
            tower_http::trace::TraceLayer::new_for_http()
                // Custom span: DefaultMakeSpan records the full URI, and ?token= carries the live
                // API key on browser WS connects; the span prefix lands in persisted logs.
                .make_span_with(|request: &axum::http::Request<_>| {
                    tracing::info_span!("request", method = %request.method(), path = %request.uri().path())
                })
                // Successful request starts are high-volume access-log noise. Handler
                // events still carry this span's method/path, and failures remain ERROR.
                .on_request(tower_http::trace::DefaultOnRequest::new().level(tracing::Level::DEBUG))
                .on_response(tower_http::trace::DefaultOnResponse::new().level(tracing::Level::DEBUG))
                .on_failure(tower_http::trace::DefaultOnFailure::new().level(tracing::Level::DEBUG)),
        )
        .with_state(state)
}

// --- Server start ---

// --- Update-check background task (detection only; the maintenance task applies) ---

fn spawn_update_check_task(state: SharedState) {
    tokio::spawn(async move {
        loop {
            if let Err(e) = update::refresh_update_info(&state).await {
                tracing::warn!("update check failed: {}", e);
            }
            tokio::time::sleep(tokio::time::Duration::from_secs(update::CHECK_INTERVAL_SECS))
                .await;
        }
    });
}

// --- Maintenance cycle ---

// Poll cadence while waiting for the fleet's 4-5am window and, inside it, between idle checks.
const WINDOW_POLL: jiff::SignedDuration = jiff::SignedDuration::from_secs(15 * 60);

// Give the agent WS snapshots that carry each agent's timezone time to arrive before the first
// maintenance decision, so a pass pending at startup targets the fleet's real windows instead of
// resolving a still-empty cache to host-local.
const STARTUP_SETTLE_SECS: u64 = 60;
const STARTUP_SETTLE_ENV: &str = "VESTAD_MAINTENANCE_SETTLE_SECS";

/// The boot settle before the first maintenance decision. `VESTAD_MAINTENANCE_SETTLE_SECS` shortens
/// it for the maintenance-update test, exactly as `VESTAD_UPDATE_ANNOUNCE_GRACE_SECS` shortens the
/// announce window; unset in every published build, so nothing branches in production.
fn startup_settle() -> tokio::time::Duration {
    let seconds = std::env::var(STARTUP_SETTLE_ENV)
        .ok()
        .and_then(|value| value.trim().parse().ok())
        .unwrap_or(STARTUP_SETTLE_SECS);
    tokio::time::Duration::from_secs(seconds)
}

/// The local timezone of every alive agent, falling back to host-local for any agent that hasn't
/// reported one (pre-upstream-sync fleet). Drives which 4-5am window maintenance targets.
fn running_agent_zones(state: &SharedState) -> Vec<jiff::tz::TimeZone> {
    let timezones = state.agent_status_cache.timezones();
    state
        .agent_status_cache
        .agents()
        .iter()
        .filter(|entry| entry.status == docker::AgentStatus::Alive)
        .map(|entry| maintenance_window::resolve_zone(timezones.get(&entry.name).map(String::as_str)))
        .collect()
}

/// One maintenance cycle owns all scheduled disk and restart work: it fires in the fleet's
/// best-coverage 4-5am agent-local window, at a poll where every agent is idle (or at the
/// window's last poll), and either applies a pending update or runs the restart-free snapshot
/// pass.
fn spawn_maintenance_task(state: SharedState) {
    tokio::spawn(async move {
        // Settle first so the timezone cache is populated before the first window decision.
        tokio::time::sleep(startup_settle()).await;
        let mut last_pass_epoch: u64 = 0;
        loop {
            let now_epoch = crate::time_utils::now_epoch_secs();
            if now_epoch.saturating_sub(last_pass_epoch) >= maintenance::PASS_DEDUP_SECS {
                let zones = running_agent_zones(&state);
                let now = jiff::Timestamp::now();
                let in_window =
                    maintenance_window::wait_until_best_window(&zones, now).is_zero();
                let all_idle = state.agent_status_cache.all_alive_idle();
                // The lookahead scan only matters when an in-window pass would otherwise defer.
                let window_closing = in_window
                    && !all_idle
                    && !maintenance_window::wait_until_best_window(&zones, now + WINDOW_POLL).is_zero();
                if maintenance::should_fire(in_window, window_closing, all_idle) {
                    last_pass_epoch = now_epoch;
                    run_maintenance(&state).await;
                }
            }
            tokio::time::sleep(WINDOW_POLL.unsigned_abs()).await;
        }
    });
}

/// One fired maintenance cycle: a pending update (which owns the pre-update snapshot pass itself),
/// or the routine snapshot pass. The update restarts this process on success, so control usually
/// never returns from the update branch.
async fn run_maintenance(state: &SharedState) {
    let auto_update = state.settings.read().await.auto_update;
    // Resolve the release freshly here rather than reading the periodic poll's cache: that poll
    // runs every CHECK_INTERVAL_SECS and can straddle a release published the same night, leaving
    // the cache stale for the one daily moment this window reads it. start_update runs its own
    // fresh check and is the single owner of the pending-release decision.
    if auto_update && !state.dev_mode {
        match update::start_update(state.clone()).await {
            Ok(update::UpdateStart::Started { .. }) => {
                state.operation.wait_until_settled().await;
                return;
            }
            Ok(outcome) => tracing::info!(?outcome, "maintenance: no update to apply"),
            Err(phase) => {
                tracing::warn!(?phase, "maintenance: an update is already running");
                return;
            }
        }
    }
    run_snapshot_pass(state, maintenance::PassKind::Routine).await;
}

/// Snapshot every agent the pass selects, restart-free and concurrently (bounded). After a
/// successful pre-update snapshot the agent's periodic snapshots are superseded and deleted;
/// an agent whose snapshot failed keeps them as its fallback rollback point. A routine pass then
/// compacts the bloated agents one at a time, so two imports never race for the same free space.
async fn run_snapshot_pass(state: &SharedState, kind: maintenance::PassKind) {
    use futures_util::StreamExt;

    let backup_settings = {
        let settings = state.settings.read().await;
        settings.backup.clone()
    };
    if !backup_settings.enabled && matches!(kind, maintenance::PassKind::Routine) {
        tracing::debug!("maintenance: backups disabled, skipping routine pass");
        return;
    }

    let agents = backup::list_agent_names(&state.docker).await;
    if agents.is_empty() {
        return;
    }
    let now_epoch = crate::time_utils::now_epoch_secs();
    tracing::info!(agent_count = agents.len(), kind = ?kind, "maintenance: snapshot pass starting");

    let kind = &kind;
    let backup_settings = &backup_settings;
    let taken: Vec<(String, crate::types::BackupInfo)> = futures_util::stream::iter(agents)
        .map(|name| async move {
            // Each failure already logged itself; a routine pass has no caller to report to.
            let taken = maintenance::snapshot_agent(state, &name, kind, backup_settings, now_epoch).await;
            taken.ok().flatten().map(|snapshot| (name, snapshot))
        })
        .buffer_unordered(maintenance::SNAPSHOT_CONCURRENCY)
        .filter_map(std::future::ready)
        .collect()
        .await;
    tracing::info!(kind = ?kind, "maintenance: snapshot pass complete");
    if *kind == maintenance::PassKind::Routine {
        for (name, snapshot) in &taken {
            maintenance::compact_if_bloated(state, name, snapshot).await;
        }
    }
}

/// Settle whatever the previous vestad left behind, once, before anything serves: an update that
/// landed announces itself to whoever missed it, while one that died projects as a failure the user
/// can retry.
fn recover_interrupted_update(state: &SharedState) {
    let recovery = update::recover_at_boot(&state.env_config.config_dir, update::running_version());
    let announcement = update::announcement(&recovery);
    match recovery {
        update::BootRecovery::Normal => {}
        update::BootRecovery::Updated { version, warnings } => {
            tracing::info!(version = %version, "gateway updated");
            for warning in warnings {
                tracing::warn!(%warning, "the update finished with a warning");
            }
        }
        update::BootRecovery::Interrupted {
            target_version,
            during,
        } => {
            tracing::error!(%target_version, %during, "the previous update never finished");
            state.operation.set_interrupted(target_version, during);
        }
    }
    // The restart the update performed left zero clients connected, so the announcement runs on its
    // own task: it waits out a reconnect window before speaking, and serving must not wait for it.
    if let Some((title, body)) = announcement {
        tokio::spawn(update::announce(state.clone(), title, body));
    }
}

// --- Server start ---

pub struct ServerConfig {
    pub port: u16,
    pub http_listener: tokio::net::TcpListener,
    pub api_key: String,
    pub cert_pem: String,
    pub key_pem: String,
    pub tunnel_url: Option<String>,
    pub config_dir: std::path::PathBuf,
    pub docker: bollard::Docker,
    pub dev_mode: bool,
    pub expose_lan: bool,
    pub lan_url: Option<String>,
    pub on_agents_changed: agent_status::OnAgentsChanged,
    pub force_update: bool,
}

pub async fn run_server(cfg: ServerConfig) {
    let ServerConfig {
        port,
        http_listener,
        api_key,
        cert_pem,
        key_pem,
        tunnel_url,
        config_dir,
        docker,
        dev_mode,
        expose_lan,
        lan_url,
        on_agents_changed,
        force_update,
    } = cfg;
    let agents_dir = config_dir.join("agents");
    let settings = crate::settings::load_settings();
    let env_config = docker::AgentEnvConfig {
        config_dir,
        agents_dir,
        vestad_port: port,
        vestad_tunnel: tunnel_url.clone(),
        vestad_lan_url: lan_url.clone(),
        guest_mode: settings.guest_mode,
    };
    if let Err(e) = docker::validate_config_dir(&env_config) {
        tracing::error!(error = %e, "config directory validation failed — aborting startup");
        std::process::exit(1);
    }
    tracing::info!(
        version = env!("CARGO_PKG_VERSION"),
        mode = if cfg!(debug_assertions) {
            "dev"
        } else {
            "prod"
        },
        "agent code embedded in binary",
    );
    // Capture whether this boot will deliver new agent code BEFORE extracting it: a re-extract
    // replaces the code dir, so reconcile must restart running agents to reload the new core (and
    // re-bind their now-detached core mount). `--force-update` forces the same restart when the
    // fingerprint is unchanged, so a dev iterating on one version bounces every running agent into
    // an upstream-sync + pending-migration pass without a version bump.
    let agent_code_changed =
        force_update || crate::agent_code::agent_code_is_stale(&env_config.config_dir);
    let code_dir = match crate::agent_code::ensure_agent_code(&env_config.config_dir) {
        Ok(dir) => dir,
        Err(e) => {
            tracing::error!(error = %e, "failed to extract embedded agent code — aborting startup");
            std::process::exit(1);
        }
    };
    // The upstream repo is how every box attaches, syncs, and installs skills (bind-mounted
    // at /run/vesta-upstream), so a vestad that can't build it is not serviceable. A build
    // failure (git missing, disk error) aborts startup with a clear error rather than serving
    // a half-broken daemon whose boxes silently fail to sync.
    if let Err(e) = crate::upstream::ensure_upstream(&env_config.config_dir, &code_dir) {
        tracing::error!(error = %e, "upstream repo build failed — aborting startup");
        std::process::exit(1);
    }
    let client_keys =
        guest_mode::ClientKeys::load(&env_config.config_dir, api_key, env_config.guest_mode);
    let (app_state, mobile_app_worker) = AppState::new(
        client_keys,
        settings,
        env_config,
        docker.clone(),
        tunnel_url,
        crate::state::GatewayFacts {
            dev_mode,
            https_port: port,
            expose_lan,
            lan_url,
        },
    );
    let state = Arc::new(app_state);
    recover_interrupted_update(&state);
    // Every boot, not only after an interrupted update: a backup killed with its process (a crash,
    // a reboot mid-export) leaves the same throwaway container behind and nothing else collects it.
    // A url import killed the same way leaves its partial download, on disk rather than in docker.
    let sweep_docker = docker.clone();
    tokio::spawn(async move { backup::sweep_backup_temp_artifacts(&sweep_docker).await });
    crate::agent_bundle::sweep_import_downloads(&state.env_config.config_dir);
    // The device registry persists on a background flush task: every mutation (a /sync connect or a
    // mobile push registration) marks it dirty and this task writes devices.json off the hot path.
    let flush_registry = state.device_registry.clone();
    tokio::spawn(async move { flush_registry.run_flusher().await });
    // Mobile delivery is a background worker: losing it costs TestFlight builds, not serving. A
    // supervisor reports its exit so run_server's select never waits on it, because a branch that
    // resolved would end the select and stop the shutdown handler from stopping the agents.
    let mobile_app_task = tokio::spawn(mobile_app_worker.run());
    tokio::spawn(async move {
        match mobile_app_task.await {
            Ok(()) => tracing::error!("mobile app delivery worker exited unexpectedly"),
            Err(error) => tracing::error!(%error, "mobile app delivery worker failed"),
        }
    });
    // Reconcile in the background so the API serves immediately: a rebuild (command/mount change)
    // snapshots each container's filesystem (minutes), and awaiting it would leave vestad unreachable.
    let reconcile_docker = docker.clone();
    let reconcile_env = state.env_config.clone();
    let reconcile_rebuilding = state.rebuilding.clone();
    let reconcile_state = state.clone();
    tokio::spawn(async move {
        let outstanding = Box::pin(docker::reconcile_containers(
            &reconcile_docker,
            &reconcile_env,
            agent_code_changed,
            // Desired-run state is read LIVE (not a boot snapshot): a stop/start the user issues
            // during the slow reconcile window would otherwise be reverted by the start/stop step.
            &|name| {
                load_settings()
                    .agents
                    .get(name)
                    .is_none_or(|s| s.user_desired == UserDesired::Running)
            },
            // Mount grants are also read LIVE so a grant added/removed during the reconcile window
            // (or via a later agent restart) is reflected without needing a fresh vestad boot.
            &|name| load_settings().agent_mounts(name),
            &reconcile_rebuilding,
        ))
        .await;
        // Only now is a stable observation the agent's own news, not the tail of the reconcile.
        reconcile_state.agent_status_cache.begin_observing();
        crate::claude_guard::run(reconcile_state, outstanding).await;
    });
    // Each agent has its own bridge network, so its calls into vestad (register-service,
    // user-notification, health) cannot reach the loopback bind below; they dial `BOX_HOST`
    // (host.docker.internal), which resolves to the docker bridge gateway. Bind there too so
    // agent containers always have a reachable address for vestad, independent of
    // `--expose-lan` (which stays scoped to real LAN devices reaching vestad, a separate
    // concern). Skipped when `expose_lan` is set: the wildcard bind below already covers the
    // gateway address too, so binding it a second time on the same port would conflict.
    // Resolved here, before `docker` moves into spawn_agent_status_task below.
    let agent_addr = if expose_lan {
        None
    } else {
        let gateway = docker::resolve_docker_bridge_gateway(&docker)
            .await
            .unwrap_or_else(|e| {
                tracing::error!(error = %e, "failed to resolve the docker bridge gateway — aborting startup");
                std::process::exit(1);
            });
        Some(std::net::SocketAddr::from((gateway, port)))
    };
    // Keep a docker handle for the shutdown hook: vestad stops every agent when it exits, so a
    // vestad update/restart hands off with nothing running on a stale container.
    let shutdown_docker = docker.clone();
    let shutdown_state = state.clone();
    agent_status::spawn_agent_status_task(agent_status::AgentStatusTaskDeps {
        cache: state.agent_status_cache.clone(),
        docker,
        http_client: state.http_client.clone(),
        agents_dir: state.env_config.agents_dir.clone(),
        on_agents_changed,
        rebuilding: state.rebuilding.clone(),
        state: state.clone(),
        gateway_operation: state.operation.clone(),
    });
    let app = build_router(state.clone());
    spawn_maintenance_task(state.clone());
    if dev_mode {
        tracing::info!("dev mode: auto-update disabled");
    } else {
        spawn_update_check_task(state);
    }

    let rustls_config = axum_server::tls_rustls::RustlsConfig::from_pem(
        cert_pem.into_bytes(),
        key_pem.into_bytes(),
    )
    .await
    .expect("failed to configure TLS");

    // The HTTP listener was bound atomically in main.rs before the runtime entered the
    // async block, closing the TOCTOU race on the HTTP port; HTTPS binds inside
    // axum_server::bind_rustls below, whose window is short and a loss is loud (the task
    // panics). HTTPS binds loopback by default: every normal path reaches vestad via
    // localhost (cloudflared dials https://localhost:{port}), keeping the API off the LAN
    // and the public internet. `--expose-lan` opts into all interfaces so LAN devices can
    // connect (0.0.0.0 still includes loopback, so the tunnel keeps working), guarded by
    // the API key + fingerprint-pinned TLS; plain HTTP stays loopback-only (see main.rs).
    let https_bind_addr = if expose_lan {
        std::net::Ipv4Addr::UNSPECIFIED
    } else {
        std::net::Ipv4Addr::LOCALHOST
    };
    let https_addr = std::net::SocketAddr::from((https_bind_addr, port));

    tracing::info!(port, %https_bind_addr, "https listening");
    tracing::info!(http_port = port + 1, "http listening on 127.0.0.1");
    if let Some(addr) = agent_addr {
        tracing::info!(%addr, "https listening for agent-initiated calls");
    }

    let http_app = app.clone();
    let http_handle = tokio::spawn(async move {
        axum::serve(
            http_listener,
            http_app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await
        .expect("http server failed");
    });

    let agent_app = app.clone();
    let agent_rustls_config = rustls_config.clone();
    let agent_handle = tokio::spawn(async move {
        match agent_addr {
            Some(addr) => axum_server::bind_rustls(addr, agent_rustls_config)
                .serve(agent_app.into_make_service_with_connect_info::<std::net::SocketAddr>())
                .await
                .expect("agent-gateway https server failed"),
            // `--expose-lan` already binds the wildcard address, which covers agent traffic too.
            None => std::future::pending().await,
        }
    });

    let tls_handle = tokio::spawn(async move {
        axum_server::bind_rustls(https_addr, rustls_config)
            .serve(app.into_make_service_with_connect_info::<std::net::SocketAddr>())
            .await
            .expect("https server failed");
    });

    tokio::select! {
        r = http_handle => r.expect("http task panicked"),
        r = tls_handle => r.expect("https task panicked"),
        r = agent_handle => r.expect("agent-gateway https task panicked"),
        () = shutdown_signal() => {
            tracing::info!("shutdown signal received, stopping all agents before exit");
            shutdown_state.shutdown_tx.send_replace(true);
            // The stops below are vestad's own work, exactly as the boot reconcile's starts are.
            shutdown_state.agent_status_cache.stop_observing();
            docker::stop_all_agents(&shutdown_docker).await;
        }
    }
}

/// Resolve when vestad should shut down: SIGTERM (systemd stop/restart) or Ctrl-C. Lets vestad
/// stop its agents before exiting so the next boot owns the clean rebuild-then-start handoff.
async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut sig) => {
                sig.recv().await;
            }
            Err(e) => {
                tracing::warn!(error = %e, "failed to install SIGTERM handler; relying on Ctrl-C only");
                std::future::pending::<()>().await;
            }
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        () = ctrl_c => {},
        () = terminate => {},
    }
}

#[cfg(test)]
mod tests {
    use super::{
        allocate_service_port, check_new_service, ensure_not_rebuilding, ephemeral_port_high, port_for_registration,
        resolve_public, spawn_pipeline_sse, truncate_chars, RegisterServiceBody, SERVICE_PORT_MAX,
        SERVICE_PORT_MIN,
    };

    #[test]
    fn a_new_service_needs_a_short_name_and_a_free_place() {
        let status = |name: &str, registered| check_new_service(name, registered).map_err(|(status, _)| status.as_u16());
        assert_eq!(status(&"n".repeat(128), 999), Ok(()));
        assert_eq!(status(&"n".repeat(129), 0), Err(400));
        assert_eq!(status("page", 1000), Err(409));
    }

    #[test]
    fn truncate_chars_cuts_on_char_boundaries_with_an_ellipsis() {
        // Under the cap: unchanged, no ellipsis.
        assert_eq!(truncate_chars("hello", 10), "hello");
        assert_eq!(truncate_chars("hello", 5), "hello");
        // Over the cap: multibyte text is counted and cut by char, never mid-codepoint.
        let multibyte = "éé😀é"; // 4 chars, each multiple bytes
        assert_eq!(truncate_chars(multibyte, 2), "éé…");
        assert_eq!(truncate_chars(multibyte, 3), "éé😀…");
        assert_eq!(truncate_chars(multibyte, 4), "éé😀é");
    }

    #[test]
    fn a_refused_claim_answers_409_with_the_live_phase() {
        use crate::operation::{ActiveOperation, ActiveUpdate, OperationSlot, UpdatePhase, UpdateStage};

        let slot = OperationSlot::new();
        let snapshotting = UpdatePhase::Snapshotting { agent: Some("axel".into()), done: 1, total: 4 };
        slot.claim(ActiveOperation::Update(ActiveUpdate {
            target_version: "0.1.190".into(),
            phase: snapshotting,
            warnings: Vec::new(),
        }))
        .expect("the free slot takes the update");

        // What the restart handler does with the claim it is refused: a 409 naming the live phase,
        // so the client renders what is running instead of a bare conflict.
        let phase = slot
            .claim(ActiveOperation::Restart)
            .expect_err("a running update refuses the restart");
        let err = super::operation_conflict(&phase);
        assert_eq!(err.0, axum::http::StatusCode::CONFLICT);
        let body = serde_json::to_value(&err.1.0).expect("serialize the conflict body");
        assert_eq!(body["phase"]["phase"], serde_json::json!("snapshotting"));
        assert_eq!(body["phase"]["agent"], serde_json::json!("axel"));

        // A failure the user has not dismissed still projects, but never blocks: the dismiss
        // handler's guard reads `running_phase`, which filters it out.
        let slot = OperationSlot::new();
        slot.set_interrupted("0.1.190".into(), UpdateStage::Applying);
        assert_eq!(slot.running_phase(), None);
    }

    #[test]
    fn mutating_agent_ops_conflict_while_rebuilding() {
        let rebuilding = crate::docker::RebuildTracker::default();
        assert!(ensure_not_rebuilding(&rebuilding, "apollo").is_ok());
        let _mark = rebuilding.mark("apollo");
        let err = ensure_not_rebuilding(&rebuilding, "apollo")
            .expect_err("expected 409 while rebuilding");
        assert_eq!(err.0, axum::http::StatusCode::CONFLICT);
    }

    // ── SSE cancellation safety ───────────────────────────────────
    //
    // Drives the real spawn_pipeline_sse (what create_backup_handler and
    // restore_backup_handler both hand their pipeline future to), not a copy of it,
    // so a regression to the non-spawned form fails this test.

    #[tokio::test]
    async fn sse_stream_drop_does_not_cancel_the_spawned_pipeline() {
        use std::sync::{
            atomic::{AtomicBool, Ordering},
            Arc,
        };
        use tokio::sync::Notify;

        let started = Arc::new(AtomicBool::new(false));
        let gate = Arc::new(Notify::new());
        let started_c = started.clone();
        let gate_c = gate.clone();

        let sse = spawn_pipeline_sse(async move {
            gate_c.notified().await;
            started_c.store(true, Ordering::SeqCst);
            Ok("done".to_string())
        });

        // Simulate an SSE client disconnecting before the response is ever polled:
        // hyper drops the response body the same way when a client goes away.
        drop(sse);

        gate.notify_one();
        tokio::task::yield_now().await;

        assert!(
            started.load(Ordering::SeqCst),
            "the pipeline spawned by spawn_pipeline_sse must run to completion regardless of SSE client disconnect"
        );
    }

    // --- Legacy workspace.bundle endpoint: 404 before first build, bytes after ---

    #[tokio::test]
    async fn workspace_bundle_404s_before_first_build_and_serves_bytes_after() {
        let tmp = tempfile::tempdir().expect("tempdir");

        let missing = super::workspace_bundle_response(tmp.path()).await;
        assert_eq!(missing.status(), super::StatusCode::NOT_FOUND);

        let bundle = crate::upstream::bundle_path(tmp.path());
        std::fs::create_dir_all(bundle.parent().expect("bundle has a parent")).expect("mkdir");
        std::fs::write(&bundle, b"BUNDLEBYTES").expect("write bundle");
        let served = super::workspace_bundle_response(tmp.path()).await;
        assert_eq!(served.status(), super::StatusCode::OK);
        let body = axum::body::to_bytes(served.into_body(), usize::MAX)
            .await
            .expect("body");
        assert_eq!(&body[..], b"BUNDLEBYTES");
    }

    // --- Request-timeout layer: control routes time out, streaming/WS routes are exempt (#639) ---

    // The same layering decision build_router makes: a TimeoutLayer on the control/JSON class and
    // no timeout on the streaming/WS class. A short deadline keeps the test fast while exercising
    // the real tower-http TimeoutLayer (the production 408-producing mechanism).
    async fn serve_router(router: axum::Router) -> (u16, tokio::task::JoinHandle<()>) {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = tokio::spawn(async move {
            axum::serve(listener, router).await.unwrap();
        });
        (port, handle)
    }

    #[tokio::test]
    async fn control_route_times_out_when_handler_exceeds_deadline() {
        let deadline = std::time::Duration::from_millis(100);
        let slow = || async {
            tokio::time::sleep(std::time::Duration::from_secs(5)).await;
            "done"
        };
        let timed = axum::Router::new()
            .route("/control", axum::routing::get(slow))
            .layer(super::request_timeout_layer(deadline));
        let (port, handle) = serve_router(timed).await;

        let response = reqwest::Client::new()
            .get(format!("http://127.0.0.1:{}/control", port))
            .send()
            .await
            .unwrap();

        assert_eq!(response.status(), reqwest::StatusCode::REQUEST_TIMEOUT);
        handle.abort();
    }

    #[tokio::test]
    async fn streaming_route_is_exempt_from_the_deadline() {
        // The streaming class carries no timeout layer, so a handler that runs longer than the
        // control deadline must still complete (mirrors logs `tail -f` / backup-progress SSE).
        let slow = || async {
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
            "stream"
        };
        let streaming = axum::Router::new().route("/stream", axum::routing::get(slow));
        let (port, handle) = serve_router(streaming).await;

        let response = reqwest::Client::new()
            .get(format!("http://127.0.0.1:{}/stream", port))
            .send()
            .await
            .unwrap();

        assert_eq!(response.status(), reqwest::StatusCode::OK);
        assert_eq!(response.text().await.unwrap(), "stream");
        handle.abort();
    }

    #[tokio::test]
    async fn control_route_under_deadline_succeeds() {
        let fast = || async { "ok" };
        let timed = axum::Router::new()
            .route("/control", axum::routing::get(fast))
            .layer(super::request_timeout_layer(
                std::time::Duration::from_secs(5),
            ));
        let (port, handle) = serve_router(timed).await;

        let response = reqwest::Client::new()
            .get(format!("http://127.0.0.1:{}/control", port))
            .send()
            .await
            .unwrap();

        assert_eq!(response.status(), reqwest::StatusCode::OK);
        handle.abort();
    }

    #[tokio::test]
    async fn longrun_layer_allows_a_request_past_the_control_deadline() {
        // A handler slower than a control-class deadline must survive under the longrun layer —
        // the mechanism that keeps agent create (a multi-minute image build) from 408ing.
        let slow = || async {
            tokio::time::sleep(std::time::Duration::from_millis(250)).await;
            "ok"
        };
        let control_deadline = std::time::Duration::from_millis(100);
        let longrun_deadline = std::time::Duration::from_millis(2000);
        let router = axum::Router::new()
            .route("/control", axum::routing::post(slow))
            .layer(super::request_timeout_layer(control_deadline))
            .merge(
                axum::Router::new()
                    .route("/longrun", axum::routing::post(slow))
                    .layer(super::request_timeout_layer(longrun_deadline)),
            );
        let (port, handle) = serve_router(router).await;
        let client = reqwest::Client::new();

        let timed = client
            .post(format!("http://127.0.0.1:{}/control", port))
            .send()
            .await
            .unwrap();
        assert_eq!(timed.status(), reqwest::StatusCode::REQUEST_TIMEOUT);
        let long = client
            .post(format!("http://127.0.0.1:{}/longrun", port))
            .send()
            .await
            .unwrap();
        assert_eq!(long.status(), reqwest::StatusCode::OK);

        const { assert!(super::LONGRUN_REQUEST_TIMEOUT_SECS > super::CONTROL_REQUEST_TIMEOUT_SECS) };
        handle.abort();
    }

    #[test]
    fn allocate_service_port_ignores_other_agents_ports() {
        // Learn this machine's first-choice port with an empty registry (the exact number
        // depends on /proc/sys/net/ipv4/ip_local_port_range, so it isn't hardcoded here).
        let empty: HashMap<String, HashMap<String, ServiceEntry>> = HashMap::new();
        let first_choice = allocate_service_port(&empty, "agent-b").expect("allocate");

        // Each agent gets its own network namespace, so two agents share no port space:
        // agent-a registering that exact port must not exclude it for agent-b.
        let mut registry: HashMap<String, HashMap<String, ServiceEntry>> = HashMap::new();
        registry.entry("agent-a".into()).or_default().insert(
            "tasks".into(),
            ServiceEntry {
                port: first_choice,
                public: false,
            },
        );
        registry.insert("agent-b".into(), HashMap::new());

        let port = allocate_service_port(&registry, "agent-b").expect("allocate");
        assert_eq!(
            port, first_choice,
            "agent-b has nothing registered, so agent-a's port is free for it too"
        );
    }

    #[test]
    fn allocate_service_port_avoids_the_same_agents_own_ports() {
        let empty: HashMap<String, HashMap<String, ServiceEntry>> = HashMap::new();
        let first_choice = allocate_service_port(&empty, "agent-a").expect("allocate");

        let mut registry: HashMap<String, HashMap<String, ServiceEntry>> = HashMap::new();
        registry.entry("agent-a".into()).or_default().insert(
            "tasks".into(),
            ServiceEntry {
                port: first_choice,
                public: false,
            },
        );

        let port = allocate_service_port(&registry, "agent-a").expect("allocate");
        assert_ne!(
            port, first_choice,
            "must not hand back a port agent-a already has registered"
        );
    }

    #[test]
    fn port_for_registration_keeps_a_safe_cached_port() {
        // A port above the ephemeral range cannot be stolen as an outbound source port, so a
        // re-registration reuses it unchanged (sticky, no churn on the common path).
        let safe = SERVICE_PORT_MAX;
        assert!(safe > ephemeral_port_high(), "test assumes a normal ephemeral range");
        let empty: HashMap<String, HashMap<String, ServiceEntry>> = HashMap::new();
        assert_eq!(port_for_registration(Some(safe), &empty, "agent"), Some(safe));
    }

    #[test]
    fn port_for_registration_relocates_a_sub_ephemeral_cached_port() {
        // A cached port the kernel can reuse as a transient outbound source port is dropped and a
        // fresh safe one allocated, so the daemon's next re-register moves it out of harm's way.
        let low = SERVICE_PORT_MIN;
        assert!(low <= ephemeral_port_high(), "test assumes SERVICE_PORT_MIN is sub-ephemeral");
        let mut registry: HashMap<String, HashMap<String, ServiceEntry>> = HashMap::new();
        registry.entry("agent".into()).or_default().insert(
            "tasks".into(),
            ServiceEntry { port: low, public: false },
        );
        let port = port_for_registration(Some(low), &registry, "agent").expect("allocate");
        assert!(port > ephemeral_port_high(), "a sub-ephemeral cached port must relocate above the range");
        assert_ne!(port, low);
    }

    #[test]
    fn port_for_registration_allocates_a_safe_port_when_uncached() {
        let empty: HashMap<String, HashMap<String, ServiceEntry>> = HashMap::new();
        let port = port_for_registration(None, &empty, "agent").expect("allocate");
        assert!(port > ephemeral_port_high(), "a first registration lands in the safe band");
    }

    // Reproduction of vesta#1323: the caller re-registering is often a resolver that never
    // chose the flag, so an omitted one must inherit the cached value instead of revoking a
    // publish. Drives the real `resolve_public` that `register_service_handler` calls.
    #[test]
    fn public_flag_survives_a_reregistration_that_omits_it() {
        let published = Some(ServiceEntry {
            port: 50000,
            public: true,
        });
        let private = Some(ServiceEntry {
            port: 50001,
            public: false,
        });
        let cases = [
            (
                None,
                published,
                true,
                "omitting public keeps a published service public",
            ),
            (
                Some(false),
                published,
                false,
                "an explicit false still demotes a published service",
            ),
            (
                None,
                private,
                false,
                "omitting public keeps a private service private",
            ),
            (
                Some(true),
                private,
                true,
                "an explicit true still publishes a private service",
            ),
            (
                None,
                None,
                false,
                "a first registration with no flag defaults private",
            ),
            (
                Some(true),
                None,
                true,
                "a first registration honors an explicit true",
            ),
        ];
        for (requested, cached, expected, reason) in cases {
            assert_eq!(resolve_public(requested, cached), expected, "{reason}");
        }
    }

    // The fleet-compat crux of #1323: a pre-fix client sends "public":false explicitly
    // while a post-fix one omits the field, so the body must tell absent from false.
    // A null reads as absent, so a client serializing the field as JSON null inherits.
    #[test]
    fn register_body_tells_an_absent_public_from_an_explicit_false() {
        let parse = |body: &str| {
            serde_json::from_str::<RegisterServiceBody>(body)
                .expect("a well-formed body should deserialize")
                .public
        };
        assert_eq!(parse(r#"{"name":"dashboard"}"#), None);
        assert_eq!(parse(r#"{"name":"dashboard","public":null}"#), None);
        assert_eq!(parse(r#"{"name":"dashboard","public":false}"#), Some(false));
        assert_eq!(parse(r#"{"name":"dashboard","public":true}"#), Some(true));
    }

    // ── API contract fixtures ──────────────────────────────────────────────
    //
    // Serializes sample values of every vestad-owned wire type the clients read into
    // apps/core/fixtures/vestad-api-fixtures.ts with the production serialization code;
    // @vesta/core's api-contract.test.ts `satisfies`-checks them against its types, so a
    // wire change on either side fails CI. Shapes the agent owns and vestad relays (usage,
    // notification rules, personalities, provider catalogs, voice) have no entry here.

    use super::{ServiceEntry, TreeEntry};
    use crate::docker::{AgentStatus, ListEntry, StartAllResult, StatusJson};
    use crate::types::{BackupInfo, BackupType};
    use std::collections::HashMap;

    fn contract_fixtures() -> serde_json::Value {
        let agent_statuses: Vec<serde_json::Value> = [
            AgentStatus::Alive,
            AgentStatus::SettingUp,
            AgentStatus::Starting,
            AgentStatus::NotAuthenticated,
            AgentStatus::Unprovisioned,
            AgentStatus::Rebuilding,
            AgentStatus::Stopped,
            AgentStatus::Dead,
            AgentStatus::NotFound,
        ]
        .iter()
        .map(|status| serde_json::to_value(status).expect("serialize AgentStatus"))
        .collect();

        // The plain GET /agents response (Vec<ListEntry>).
        let agents = vec![
            ListEntry {
                name: "sample-agent".into(),
                status: AgentStatus::Alive,
                ws_port: 4200,
                booting: false,
                rate_limited: None,
                started_at: Some("2026-01-01T00:00:00Z".into()),
            },
            ListEntry {
                name: "stopped-agent".into(),
                status: AgentStatus::Stopped,
                ws_port: 4201,
                booting: false,
                rate_limited: None,
                started_at: None,
            },
        ];
        let agents_json = serde_json::to_value(&agents).expect("serialize ListEntry list");

        // `created_at` is restic's compact stamp, the shape the clients sort and format. The two
        // optional version fields appear both ways: stamped on the kinds that carry them and absent
        // on a pre-stamp snapshot, so the fixture pins the omitted shape too.
        let backups: Vec<serde_json::Value> = [
            (BackupType::Manual, None, None),
            (BackupType::Periodic, None, Some("0.1.0")),
            (BackupType::PreUpdate, Some("v0.1.0"), Some("0.1.0")),
            (BackupType::PreRestore, None, Some("0.1.0")),
        ]
        .into_iter()
        .map(|(backup_type, from_version, vestad_version)| {
            serde_json::to_value(BackupInfo {
                id: "1a2b3c4d".into(),
                agent_name: "sample-agent".into(),
                backup_type,
                created_at: "20260101-000000".into(),
                size: 1234567890,
                from_version: from_version.map(str::to_string),
                vestad_version: vestad_version.map(str::to_string),
            })
            .expect("serialize BackupInfo")
        })
        .collect();

        let agent_status_json = serde_json::to_value(StatusJson {
            name: "sample-agent".into(),
            status: AgentStatus::Alive,
            booting: false,
            id: Some("c0ffee".into()),
            ws_port: 4200,
        })
        .expect("serialize StatusJson");

        // The POST /agents/start-all response body.
        let start_all = serde_json::json!({
            "results": [
                StartAllResult { name: "sample-agent".into(), ok: true, error: None },
                StartAllResult { name: "broken-agent".into(), ok: false, error: Some("failed to start".into()) },
            ],
        });

        let tree_entry = serde_json::to_value(TreeEntry {
            path: "notes/todo.md".into(),
            is_dir: false,
            mode: 0o644,
        })
        .expect("serialize TreeEntry");

        // Mirrors version_json() above; that response is an inline json! so it cannot be
        // serialized from a struct here. Keep this in sync with version_json().
        let version = serde_json::json!({
            "version": "0.1.0",
            "api_compat": "0.2",
            "latest_version": "0.1.1",
            "update_available": true,
            "dev_mode": false,
            "channel": "stable",
            "auto_update": true,
        });

        let gateway_info = super::gateway_info_json(
            true,
            Some("https://192.168.1.20:4111"),
            Some("https://sample.vesta.run"),
            4111,
        );
        let gateway_settings =
            super::gateway_settings_json(&crate::settings::Settings::default(), "stable");
        let agent_backup_settings = super::agent_backup_json(
            true,
            crate::types::RetentionPolicy { periodic: 1, pre_update_versions: 5 },
            false,
        )
        .0;
        let host_mount = serde_json::to_value(crate::mounts::HostMount {
            host_path: "/home/sample/notes".into(),
            container_path: "/mnt/notes".into(),
            writable: false,
        })
        .expect("serialize HostMount");
        let mounts = serde_json::json!({ "mounts": [host_mount] });
        let mounts_updated = serde_json::json!({ "mounts": [host_mount], "restart_required": true });
        let file_read = super::file_read_json("notes/todo.md", "hello", "utf-8", false, 0o644, 5);
        let renamed = serde_json::json!({ "name": "sample-agent-2" });
        let host_folders = serde_json::json!({ "folders": ["/home/sample/Documents"] });

        serde_json::json!({
            "agent_statuses": agent_statuses,
            "agents": agents_json,
            "agent_status_json": agent_status_json,
            "backups": backups,
            "start_all": start_all,
            "tree_entry": tree_entry,
            "version": version,
            "gateway_info": gateway_info,
            "gateway_settings": gateway_settings,
            "agent_backup_settings": agent_backup_settings,
            "mounts": mounts,
            "mounts_updated": mounts_updated,
            "file_read": file_read,
            "renamed": renamed,
            "host_folders": host_folders,
        })
    }

    // Writes (or checks) one generated fixture file, skipping it when its parent directory
    // doesn't exist (a standalone vestad checkout without that sibling crate/app, e.g. a
    // release tarball).
    fn sync_fixture_file(path: &std::path::Path, content: &str, regen: bool) {
        if !path.parent().is_some_and(|dir| dir.exists()) {
            return;
        }

        if regen {
            std::fs::write(path, content).expect("write fixtures");
            return;
        }

        let committed = std::fs::read_to_string(path).unwrap_or_default();
        assert_eq!(
            committed,
            content,
            "\n\nAPI contract fixtures are stale.\nRegenerate with:\n  cd vestad && REGEN_API_FIXTURES=1 cargo test -p vestad api_contract\nthen commit {}\n",
            path.display()
        );
    }

    #[test]
    fn api_contract_fixtures_up_to_date() {
        let fixtures = contract_fixtures();
        let json = serde_json::to_string_pretty(&fixtures).expect("serialize fixtures");
        let regen = std::env::var("REGEN_API_FIXTURES").is_ok();

        let ts_content = format!(
            "// AUTO-GENERATED by vestad's API contract test. Do not edit by hand.\n\
             // Regenerate: cd vestad && REGEN_API_FIXTURES=1 cargo test -p vestad api_contract\n\
             // Checked by apps/core/src/api/api-contract.test.ts against @vesta/core's TypeScript types.\n\
             export const vestadApiFixtures = {json} as const;\n"
        );
        let ts_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../apps/core/fixtures/vestad-api-fixtures.ts");
        sync_fixture_file(&ts_path, &ts_content, regen);

        // Sync-protocol fixtures: the /sync frames the @vesta/core contract test parses and
        // `satisfies`-checks against its tree types.
        let sync_json = serde_json::to_string_pretty(&crate::sync::protocol::protocol_fixtures())
            .expect("serialize sync fixtures");
        let sync_content = format!(
            "// AUTO-GENERATED by vestad's API contract test. Do not edit by hand.\n\
             // Regenerate: cd vestad && REGEN_API_FIXTURES=1 cargo test -p vestad api_contract\n\
             // Checked by apps/core/src/protocol/sync-contract.test.ts against @vesta/core's frame types.\n\
             export const syncProtocolFixtures = {sync_json} as const;\n"
        );
        let sync_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../apps/core/fixtures/sync-protocol.ts");
        sync_fixture_file(&sync_path, &sync_content, regen);

        // The restart tokens a client may send. vestad owns the copy each resolves to, so this list
        // is the whole contract; @vesta/core's test asserts its token table matches it exactly.
        let tokens: Vec<&str> = crate::lifecycle::CLIENT_TOKENS
            .iter()
            .map(|(token, _)| *token)
            .collect();
        let tokens_json = serde_json::to_string_pretty(&tokens).expect("serialize tokens");
        let tokens_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../apps/core/fixtures/restart-reason-tokens.json");
        sync_fixture_file(&tokens_path, &format!("{tokens_json}\n"), regen);
    }

    #[test]
    fn mint_response_carries_the_secret_and_never_a_hash() {
        let response = super::MintServiceKeyResponse {
            id: "abcd1234".into(),
            key: "f".repeat(64),
            expires_at: Some(1_800_000_600),
        };
        let json = serde_json::to_value(&response).expect("serialize mint response");
        assert_eq!(json["key"], "f".repeat(64));
        assert_eq!(json["id"], "abcd1234");
        assert_eq!(json["expires_at"], 1_800_000_600);
        assert!(json.get("hash").is_none(), "the hash is never returned");
    }

    const MINT_NOW: u64 = 1_800_000_000;

    fn mint_body(ttl_secs: Option<u64>, never_expires: bool) -> super::MintServiceKeyBody {
        super::MintServiceKeyBody {
            label: None,
            ttl_secs,
            never_expires,
        }
    }

    #[test]
    fn omitting_ttl_uses_the_default_and_never_expires_wins() {
        // An absurd ttl saturates instead of panicking in debug or wrapping into the past.
        let cases: [(Option<u64>, bool, Option<u64>); 4] = [
            (
                None,
                false,
                Some(MINT_NOW + crate::service_keys::DEFAULT_KEY_TTL_SECS),
            ),
            (Some(600), false, Some(MINT_NOW + 600)),
            (Some(600), true, None),
            (Some(u64::MAX), false, Some(u64::MAX)),
        ];
        for (ttl_secs, never_expires, expected) in cases {
            assert_eq!(
                super::mint_expiry(&mint_body(ttl_secs, never_expires), MINT_NOW),
                expected,
                "ttl_secs {ttl_secs:?}, never_expires {never_expires}"
            );
        }
    }

    #[test]
    fn a_zero_ttl_is_refused_rather_than_minting_a_dead_key() {
        // Why the guard exists: the store counts a key expiring at `now` as already expired, so
        // minting one hands the caller a secret that never authenticates.
        let mut store = crate::service_keys::ServiceKeyStore::default();
        let (_, born_dead) = store.mint("alpha", "dashboard", None, Some(MINT_NOW), MINT_NOW);
        assert!(!store.accepts("alpha", "dashboard", &born_dead, MINT_NOW));

        // never_expires overrides the ttl, so that combination still mints.
        let cases: [(Option<u64>, bool, bool); 3] = [
            (Some(0), false, true),
            (Some(0), true, false),
            (Some(600), false, false),
        ];
        for (ttl_secs, never_expires, expected) in cases {
            let expiry = super::mint_expiry(&mint_body(ttl_secs, never_expires), MINT_NOW);
            assert_eq!(
                super::expiry_is_already_dead(expiry, MINT_NOW),
                expected,
                "ttl_secs {ttl_secs:?}, never_expires {never_expires}"
            );
        }
    }
}

#[cfg(test)]
mod gateway_settings_tests {
    use super::*;
    use crate::settings::{default_retention, DEFAULT_EVERY_N_DAYS};

    #[test]
    fn settings_json_has_unified_shape() {
        let settings = Settings::default();
        let value = gateway_settings_json(&settings, "beta");
        assert_eq!(value["auto_update"], serde_json::json!(true));
        assert_eq!(value["channel"], serde_json::json!("beta"));
        assert_eq!(value["auto_backup"]["enabled"], serde_json::json!(true));
        assert_eq!(
            value["auto_backup"]["every_n_days"],
            serde_json::json!(DEFAULT_EVERY_N_DAYS)
        );
        assert_eq!(
            value["auto_backup"]["retention"]["periodic"],
            serde_json::json!(backup::DEFAULT_RETENTION_PERIODIC)
        );
    }

    #[test]
    fn backup_update_applies_only_present_fields() {
        let mut backup = BackupGlobalSettings::default();
        let original_every_n_days = backup.every_n_days;
        let body = SetBackupSettingsBody {
            enabled: Some(false),
            every_n_days: None,
            retention: Some(RetentionUpdate {
                periodic: Some(9),
                pre_update_versions: None,
            }),
        };
        apply_backup_update(&mut backup, &body);
        assert!(!backup.enabled, "enabled should be updated");
        assert_eq!(
            backup.every_n_days, original_every_n_days,
            "every_n_days absent in body must be unchanged"
        );
        assert_eq!(backup.retention.periodic, 9, "periodic should be updated");
        assert_eq!(
            backup.retention.pre_update_versions,
            default_retention().pre_update_versions,
            "pre_update_versions absent must be unchanged"
        );
    }

    #[test]
    fn info_json_reports_lan_tunnel_and_port() {
        let exposed = gateway_info_json(
            true,
            Some("https://192.168.1.4:7777"),
            Some("https://x.trycloudflare.com"),
            7777,
        );
        assert_eq!(exposed["lan"]["exposed"], serde_json::json!(true));
        assert_eq!(
            exposed["lan"]["url"],
            serde_json::json!("https://192.168.1.4:7777")
        );
        assert_eq!(
            exposed["tunnel_url"],
            serde_json::json!("https://x.trycloudflare.com")
        );
        assert_eq!(exposed["port"], serde_json::json!(7777));

        let off = gateway_info_json(false, None, None, 7777);
        assert_eq!(off["lan"]["exposed"], serde_json::json!(false));
        assert_eq!(off["lan"]["url"], serde_json::Value::Null);
        assert_eq!(off["tunnel_url"], serde_json::Value::Null);
    }
}

#[cfg(test)]
mod restart_body_tests {
    use super::parse_restart_reason;

    #[test]
    fn tolerates_empty_bodies_and_parses_reason() {
        // Bodyless POSTs (the CLI, the agent's self-restart, curl with a stray JSON header)
        // must keep working — the pre-reason handler accepted them all.
        assert_eq!(parse_restart_reason(b"").unwrap(), None);
        assert_eq!(parse_restart_reason(b"{}").unwrap(), None);
        assert_eq!(parse_restart_reason(br#"{"reason": null}"#).unwrap(), None);
        // A client that sends no agent copy leaves it empty: the agent derives its own from the
        // log reason, so the derivation has exactly one owner.
        let legacy = parse_restart_reason(br#"{"reason": "manual: switching to Claude Opus 4.8"}"#)
            .unwrap()
            .unwrap();
        assert_eq!(legacy.log_reason, "manual: switching to Claude Opus 4.8");
        assert!(legacy.agent_message.is_empty());

        let structured = parse_restart_reason(
            br#"{"reason":"provider: model changed","agent_message":"Your configured model changed."}"#,
        )
        .unwrap()
        .unwrap();
        assert_eq!(structured.log_reason, "provider: model changed");
        assert_eq!(structured.agent_message, "Your configured model changed.");
        assert!(parse_restart_reason(b"not json").is_err());
    }

    #[test]
    fn a_token_resolves_to_vestad_owned_copy() {
        let reason = parse_restart_reason(br#"{"reason_token":"provider.model"}"#)
            .unwrap()
            .unwrap();
        assert_eq!(reason, crate::lifecycle::PROVIDER_MODEL);
    }

    #[test]
    fn an_unknown_token_falls_back_rather_than_inventing_copy() {
        // A client newer than this vestad names a transition it has no copy for. Better a generic
        // manual restart (the None default) than a sentence vestad made up.
        assert_eq!(
            parse_restart_reason(br#"{"reason_token":"provider.telepathy"}"#).unwrap(),
            None
        );
        // ...and a client sending both prefers the token, so the copy has one author.
        let both = parse_restart_reason(
            br#"{"reason_token":"provider.model","reason":"provider: something else"}"#,
        )
        .unwrap()
        .unwrap();
        assert_eq!(both, crate::lifecycle::PROVIDER_MODEL);
    }
}

#[cfg(test)]
mod restart_detach_tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use std::time::Duration;
    use tokio::sync::Notify;

    /// Regression for the nightly-dream restart that stranded the agent: a self-restart's client is
    /// the agent inside the container being stopped, so the request future is dropped mid-operation.
    /// spawn_detached must run the operation to completion regardless — mirroring the drop-cancellation
    /// fix already covered for backup/restore in backup.rs::sse_stream_drop_cancels_container_restart.
    #[tokio::test]
    async fn detached_op_completes_after_request_future_dropped() {
        let completed = Arc::new(AtomicBool::new(false));
        let op_started = Arc::new(Notify::new());
        let op_gate = Arc::new(Notify::new());

        let completed_c = completed.clone();
        let op_started_c = op_started.clone();
        let op_gate_c = op_gate.clone();

        // The request side: spawn_detached spawns the op, then awaits its oneshot result. Drive it on
        // its own task so we can drop it (client disconnect) once the op is in flight.
        let request = tokio::spawn(spawn_detached(async move {
            op_started_c.notify_one();
            // Mirrors the multi-step rebuild in progress (stop -> snapshot -> recreate -> start).
            op_gate_c.notified().await;
            completed_c.store(true, Ordering::SeqCst);
            Ok(ok_json())
        }));

        // Once the op is running, drop the request future — as hyper does when the loopback client dies.
        op_started.notified().await;
        assert!(
            !completed.load(Ordering::SeqCst),
            "op should still be in flight"
        );
        request.abort();

        // The detached op must still finish despite the dropped request.
        op_gate.notify_one();
        for _ in 0..200 {
            if completed.load(Ordering::SeqCst) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert!(
            completed.load(Ordering::SeqCst),
            "detached op must run to completion after request dropped"
        );
    }
}
