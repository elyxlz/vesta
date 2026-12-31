use std::collections::{BTreeMap, HashMap};
use std::ops::ControlFlow;
use std::time::Duration;

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use futures_util::{SinkExt, StreamExt};
use tokio::sync::broadcast;

use crate::auth::{presented_tokens, strongest_credential};
use crate::docker::{AgentOperation, AgentStatus, BuildPhase, ListEntry};
use crate::guest_access;
use crate::guest_mode::{ClientKeys, Role};
use crate::settings::ServiceEntry;
use crate::device_registry::{DeviceInfo, DeviceRegistry};
use crate::state::{SharedState, WS_KEEPALIVE_INTERVAL_SECS};
use crate::time_utils::now_epoch_secs;
use crate::types::ClientKind;
use crate::user_context::UserPresence;

use super::hub::UserNotification;
use super::presence::PRESENCE_NOTIFY_DELAY;
use super::protocol::{
    AgentInfo, AgentNode, ClientFrame, Frame, GatewayAccess, GatewayInfo, GatewayLan, GatewayScope,
    NotificationsBranch, RateLimitedInfo, ServiceInfo, Tree,
};
use super::MIN_SUPPORTED_CLIENT_VERSION;

/// The largest frame a client sends: a token, or a context whose texts are all short.
const CLIENT_FRAME_MAX_BYTES: usize = 64 * 1024;

type Tx = futures_util::stream::SplitSink<WebSocket, Message>;

pub(crate) async fn sync_ws_handler(
    State(state): State<SharedState>,
    headers: HeaderMap,
    uri: Uri,
    ws: WebSocketUpgrade,
) -> Response {
    // auth_middleware already validated the credential; it fixes what this socket is for its life.
    let Some(connection) = Connection::new(&headers, &uri, &state.client_keys) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    ws.max_message_size(CLIENT_FRAME_MAX_BYTES)
        .max_frame_size(CLIENT_FRAME_MAX_BYTES)
        .on_upgrade(move |socket| sync_session(state, socket, connection))
}

/// What the connect credential made of this socket. `key` is the one that signed it, so a `reauth`
/// token of another role does not verify.
struct Connection {
    role: Role,
    key: String,
    deadline: Option<tokio::time::Instant>,
}

impl Connection {
    /// The first presented token sets the deadline, valid or not. A guest gateway reads it from the
    /// credential that gave the role, so no other token beside it can extend that role.
    fn new(headers: &HeaderMap, uri: &Uri, keys: &ClientKeys) -> Option<Self> {
        let credential = strongest_credential(headers, uri, keys)?;
        let timed = match keys.guest {
            Some(_) => credential.token,
            None => presented_tokens(headers, uri).next()?,
        };
        Some(Self {
            role: credential.role,
            key: credential.key.to_string(),
            deadline: token_deadline(timed, credential.key),
        })
    }
}

/// The instant a connection's auth token expires, or None for the non-expiring raw API key. A JWT
/// access token carries `exp`; `/sync` closes the socket at the deadline unless a `reauth` extends
/// it. `auth_middleware` already gated the upgrade, so a token that does not validate here (only the
/// raw-key path) simply yields no deadline.
fn token_deadline(token: &str, api_key: &str) -> Option<tokio::time::Instant> {
    if !token.contains('.') {
        return None;
    }
    let claims = crate::jwt::validate_token(api_key, token, "access").ok()?;
    let remaining = claims.exp.saturating_sub(crate::time_utils::now_epoch_secs());
    Some(tokio::time::Instant::now() + Duration::from_secs(remaining))
}

/// Wait the settle window, then drop the presence notification into the one agent whose page was
/// opened, unless `confirm_return` reports the user navigated away (a glance) or the agent has
/// opted out of presence notifications. Runs detached so the sleep never stalls the session loop's
/// keepalive and deltas.
async fn settle_and_notify(state: SharedState, agent: String) {
    tokio::time::sleep(PRESENCE_NOTIFY_DELAY).await;
    let Some(client) = state.presence.confirm_return(&agent, tokio::time::Instant::now()) else {
        return;
    };
    if !state.agent_status_cache.presence_notification_target(&agent) {
        return;
    }
    // Best-effort: a stopped agent or write failure logs itself, never fatal.
    let notification = crate::agent_notification::user_presence(client);
    if let Err(error) = crate::agent_notification::drop(&state.docker, &agent, &notification).await {
        tracing::warn!(%agent, %error, "could not drop presence notification");
    }
}

async fn sync_session(state: SharedState, socket: WebSocket, connection: Connection) {
    let Connection { role, key, mut deadline } = connection;
    let leaves_no_trace = guest_access::leaves_no_trace(state.env_config.guest_mode, role.into());
    let (mut tx, mut rx) = socket.split();

    // Register this connection's presence and a RAII guard that clears it on every break path, then
    // subscribe to the aggregate-focus watch before the snapshot so no flip is missed in the gap.
    let conn = state.presence.connect();
    let _presence_guard = PresenceGuard { presence: state.presence.clone(), conn };
    let mut device_guard = DeviceGuard { registry: state.device_registry.clone(), device: None };
    let mut presence_rx = state.presence.subscribe_any_focused();

    // 1. hello: the served compatibility window (this gateway's version + the oldest client it accepts)
    let hello = Frame::Hello {
        version: crate::update::running_version().to_string(),
        min_supported: MIN_SUPPORTED_CLIENT_VERSION.to_string(),
    };
    if send_frame(&mut tx, &hello).await.is_err() {
        return;
    }

    // Subscribe every delta source before reading the snapshot, so an update landing in the gap
    // between the snapshot read and the subscribe still fires changed() (notifications have no
    // keepalive re-emit to self-heal a missed one). borrow_and_update marks the current values seen,
    // making the snapshot the baseline the deltas build on.
    let mut agents_rx = state.agent_status_cache.subscribe_agents();
    let mut activity_rx = state.agent_status_cache.subscribe_activity();
    let mut services_rx = state.agent_status_cache.subscribe_services();
    let mut invalidations_rx = state.agent_status_cache.subscribe_invalidations();
    let mut notifications_rx = state.sync_hub.subscribe_notifications();
    // The user-notification feed's scalars ride the gateway branch, so its wake re-runs the
    // gateway diff exactly as a roster wake does.
    let mut user_feed_rx = state.sync_hub.subscribe_user_feed();
    // User notifications are live-only (no snapshot backlog), so subscribing before the snapshot send
    // just avoids missing one that lands during setup; a broadcast receiver needs no borrow_and_update baseline.
    let mut user_notifications_rx = state.sync_hub.subscribe_user_notifications();
    let mut devices_rx = state.device_registry.subscribe_devices();
    // Update phases move on their own clock, so they get their own wake: without it a "backing up
    // axel 2/4" would sit unsent until the next roster poll or keepalive.
    let mut operation_rx = state.operation.subscribe();
    operation_rx.borrow_and_update();
    agents_rx.borrow_and_update();
    activity_rx.borrow_and_update();
    services_rx.borrow_and_update();
    invalidations_rx.borrow_and_update();
    notifications_rx.borrow_and_update();
    user_feed_rx.borrow_and_update();
    devices_rx.borrow_and_update();

    // 2. immediate snapshot: gateway + agents (info + pending sets) + known devices, no tails.
    let mut last_roster = current_roster(&state, role);
    let mut last_gateway = build_gateway_info(&state, role).await;
    let mut last_pending = state.sync_hub.pending_all();
    let tree = build_tree(&last_gateway, &last_roster, &last_pending, state.device_registry.snapshot());
    if send_frame(&mut tx, &Frame::Snapshot { tree }).await.is_err() {
        return;
    }

    // Presence baseline: mark the current aggregate-focus seen and send it as the opening delta.
    let any_focused = *presence_rx.borrow_and_update();
    if send_frame(&mut tx, &Frame::Presence { any_focused }).await.is_err() {
        return;
    }

    // The ping keeps an idle socket alive through the Cloudflare tunnel (reaps ~100s silence), same
    // as the control WS.
    let mut keepalive = tokio::time::interval(Duration::from_secs(WS_KEEPALIVE_INTERVAL_SECS));
    keepalive.tick().await;

    loop {
        // Branch futures borrow only the receivers, never `tx`; the mutable send work happens after
        // the select resolves (tokio::select! constructs every branch future up front).
        let wake = tokio::select! {
            r = agents_rx.changed() => { if r.is_err() { break } Wake::Roster }
            r = activity_rx.changed() => { if r.is_err() { break } Wake::Roster }
            r = services_rx.changed() => { if r.is_err() { break } Wake::Roster }
            r = invalidations_rx.changed() => { if r.is_err() { break } Wake::Roster }
            r = notifications_rx.changed() => { if r.is_err() { break } Wake::Notifications }
            r = user_feed_rx.changed() => { if r.is_err() { break } Wake::Roster }
            r = presence_rx.changed() => { if r.is_err() { break } Wake::Presence }
            r = devices_rx.changed() => { if r.is_err() { break } Wake::Devices }
            r = operation_rx.changed() => { if r.is_err() { break } Wake::Roster }
            user_notification = user_notifications_rx.recv() => Wake::UserNotification(user_notification),
            client = rx.next() => Wake::Client(client),
            _ = keepalive.tick() => Wake::Keepalive,
            () = expire(deadline) => Wake::Expire,
        };

        match wake {
            Wake::Keepalive => {
                if tx.send(Message::Ping(bytes::Bytes::new())).await.is_err() {
                    break;
                }
                if emit_roster_and_gateway(&state, role, &mut tx, &mut last_roster, &mut last_gateway).await.is_err() {
                    break;
                }
            }
            Wake::Roster => {
                if emit_roster_and_gateway(&state, role, &mut tx, &mut last_roster, &mut last_gateway).await.is_err() {
                    break;
                }
            }
            Wake::Notifications => {
                if emit_notifications(&state, &mut tx, &mut last_pending, &last_roster).await.is_err() {
                    break;
                }
            }
            Wake::Presence => {
                let any_focused = *presence_rx.borrow();
                if send_frame(&mut tx, &Frame::Presence { any_focused }).await.is_err() {
                    break;
                }
            }
            Wake::Devices => {
                let devices = devices_rx.borrow_and_update().clone();
                if send_frame(&mut tx, &Frame::Devices { devices }).await.is_err() {
                    break;
                }
            }
            Wake::UserNotification(Ok(user_notification)) => {
                let frame = Frame::UserNotification {
                    id: user_notification.id,
                    at: user_notification.at,
                    agent: user_notification.agent.clone(),
                    kind: user_notification.kind.clone(),
                    title: user_notification.title.clone(),
                    body: user_notification.body.clone(),
                };
                if send_frame(&mut tx, &frame).await.is_err() {
                    break;
                }
            }
            Wake::Client(Some(Ok(Message::Text(text)))) => {
                match serde_json::from_str::<ClientFrame>(text.as_str()) {
                    Ok(ClientFrame::ClientContext(_)) if leaves_no_trace => {}
                    Ok(ClientFrame::ClientContext(mut ctx)) => {
                        if let Some(device_id) = ctx.device_id.clone() {
                            let first_sighting =
                                device_guard.attach(&device_id, ctx.client, ctx.descriptor.clone());
                            if first_sighting {
                                state
                                    .user_notifier()
                                    .await
                                    .notify_device_connected(ctx.descriptor.clone());
                            }
                            let context = std::mem::take(&mut ctx.context);
                            if !context.is_empty() {
                                // The user is at a focused device; an unfocused frame or a resync
                                // replay (context the gateway already had) only stores.
                                let presence = if ctx.focused && !ctx.resync { UserPresence::AtDevice } else { UserPresence::StoreOnly };
                                let state = state.clone();
                                tokio::spawn(async move {
                                    crate::user_context::report_device_context(&state, &device_id, context, presence).await;
                                });
                            }
                        }
                        if let Some(agent) = state.presence.record(conn, ctx, tokio::time::Instant::now()) {
                            tokio::spawn(settle_and_notify(state.clone(), agent));
                        }
                    }
                    Ok(ClientFrame::Reauth { token }) => {
                        if let ControlFlow::Break(()) = apply_reauth(&token, &key, &mut deadline) {
                            break;
                        }
                    }
                    // Unknown/malformed frames are ignored by rule.
                    Err(_) => {}
                }
            }
            // End the session: the peer closed, the stream ended, a transport error, the deadline, or
            // the process-lifetime user-notification hub going away (Closed, which cannot happen in practice).
            Wake::Expire
            | Wake::Client(None | Some(Ok(Message::Close(_)) | Err(_)))
            | Wake::UserNotification(Err(broadcast::error::RecvError::Closed)) => break,
            // Ignore: any non-text control frame (ping/pong/binary) and a lagged user notification
            // (ephemeral, dropped by design).
            Wake::Client(Some(Ok(_)))
            | Wake::UserNotification(Err(broadcast::error::RecvError::Lagged(_))) => {}
        }
    }
}

/// What woke the session loop. Kept small and owned so no branch future borrows the socket writer.
enum Wake {
    Roster,
    Notifications,
    Presence,
    Devices,
    UserNotification(Result<std::sync::Arc<UserNotification>, broadcast::error::RecvError>),
    Client(Option<Result<Message, axum::Error>>),
    Keepalive,
    Expire,
}

/// Sleep until the token deadline, or forever when there is none (the raw API key).
async fn expire(deadline: Option<tokio::time::Instant>) {
    match deadline {
        Some(instant) => tokio::time::sleep_until(instant).await,
        None => std::future::pending::<()>().await,
    }
}

async fn send_frame(tx: &mut Tx, frame: &Frame) -> Result<(), ()> {
    let encoded = match frame.encode() {
        Ok(text) => text,
        Err(error) => {
            tracing::error!(%error, "failed to encode sync frame; dropping it");
            return Ok(());
        }
    };
    tx.send(Message::Text(encoded.into())).await.map_err(|_| ())
}

/// Diff the roster against last-sent and emit `agent`/`agent_removed`, then the gateway `state`
/// delta if the host branch changed.
async fn emit_roster_and_gateway(
    state: &SharedState,
    role: Role,
    tx: &mut Tx,
    last_roster: &mut BTreeMap<String, AgentInfo>,
    last_gateway: &mut GatewayInfo,
) -> Result<(), ()> {
    let current = current_roster(state, role);
    for delta in roster_deltas(last_roster, &current) {
        send_frame(tx, &delta).await?;
    }
    *last_roster = current;

    let gateway = build_gateway_info(state, role).await;
    if gateway != *last_gateway {
        send_frame(tx, &Frame::State { scope: GatewayScope::Gateway, value: gateway.clone() }).await?;
        *last_gateway = gateway;
    }
    Ok(())
}

async fn emit_notifications(
    state: &SharedState,
    tx: &mut Tx,
    last: &mut HashMap<String, Vec<serde_json::Value>>,
    last_roster: &BTreeMap<String, AgentInfo>,
) -> Result<(), ()> {
    let (deltas, recorded) = notifications_deltas(last, state.sync_hub.pending_all(), last_roster);
    for delta in &deltas {
        send_frame(tx, delta).await?;
    }
    *last = recorded;
    Ok(())
}

/// Changed pending sets -> `notifications` deltas, plus the map to record as sent. An agent absent
/// from the last-sent roster is skipped AND left unrecorded: the client's reducer drops a delta with
/// no node to attach it to, so leaving it unrecorded lets the next notifications wake retry once the
/// roster catches up. Agents dropped from `current` (forgotten) fall out of the record; `agent_removed`
/// covers them.
fn notifications_deltas(
    last: &HashMap<String, Vec<serde_json::Value>>,
    current: HashMap<String, Vec<serde_json::Value>>,
    last_roster: &BTreeMap<String, AgentInfo>,
) -> (Vec<Frame>, HashMap<String, Vec<serde_json::Value>>) {
    let mut deltas = Vec::new();
    let mut recorded = HashMap::new();
    for (agent, pending) in current {
        if !last_roster.contains_key(&agent) {
            continue;
        }
        if last.get(&agent) != Some(&pending) {
            deltas.push(Frame::AgentNotifications { agent: agent.clone(), pending: pending.clone() });
        }
        recorded.insert(agent, pending);
    }
    (deltas, recorded)
}

/// Apply a reauth token: on a valid token extend the deadline, else Break so the loop closes the
/// socket. The caller parses the frame once and dispatches on the typed variant.
fn apply_reauth(token: &str, api_key: &str, deadline: &mut Option<tokio::time::Instant>) -> ControlFlow<()> {
    if crate::auth::verify_token(token, api_key) {
        *deadline = token_deadline(token, api_key);
        ControlFlow::Continue(())
    } else {
        tracing::warn!("sync reauth failed; closing socket");
        ControlFlow::Break(())
    }
}

/// Clears a `/sync` connection's presence when the session task ends, on every break path. Sync Drop
/// runs inside the runtime during teardown, so `disconnect` needs no await.
struct PresenceGuard {
    presence: std::sync::Arc<crate::sync::Presence>,
    conn: crate::sync::ConnId,
}

impl Drop for PresenceGuard {
    fn drop(&mut self) {
        self.presence.disconnect(self.conn, tokio::time::Instant::now());
    }
}

/// Tracks which device this `/sync` connection belongs to, feeding the registry's live-connection
/// refcount: one `mark_connected` when the connection first reports a device id, `mark_disconnected`
/// on drop (every break path, including the socket dying). A device id that changes mid-connection
/// detaches the old device and attaches the new one.
struct DeviceGuard {
    registry: std::sync::Arc<DeviceRegistry>,
    device: Option<String>,
}

impl DeviceGuard {
    /// Returns whether this attach was the device id's first sighting ever (see
    /// `DeviceRegistry::mark_connected`), which keys the new-device notification.
    fn attach(&mut self, device_id: &str, kind: ClientKind, descriptor: Option<String>) -> bool {
        if self.device.as_deref() == Some(device_id) {
            return false;
        }
        if let Some(previous) = self.device.take() {
            self.registry.mark_disconnected(&previous, now_epoch_secs());
        }
        let first_sighting =
            self.registry.mark_connected(device_id, kind, descriptor, now_epoch_secs());
        self.device = Some(device_id.to_string());
        first_sighting
    }
}

impl Drop for DeviceGuard {
    fn drop(&mut self) {
        if let Some(device) = self.device.take() {
            self.registry.mark_disconnected(&device, now_epoch_secs());
        }
    }
}

/// The roster as `role` sees it, projected where it is built so no snapshot, delta, or comparison
/// with the last one ever holds the rest.
fn current_roster(state: &SharedState, role: Role) -> BTreeMap<String, AgentInfo> {
    let cache = &state.agent_status_cache;
    build_roster(
        &cache.agents(),
        &cache.subscribe_activity().borrow(),
        &cache.subscribe_services().borrow(),
        &cache.service_revs(),
        cache.build_phases(),
        &cache.operations(),
    )
    .into_iter()
    .map(|(name, info)| (name, info.project_for(role)))
    .collect()
}

/// Join the docker-derived roster with the in-flight build phases. A creating agent has no
/// container yet during Pulling/Building/Preparing, so its phase would otherwise reach no one;
/// synthesize a `setting_up` row keyed by the same normalized name the container will take, so it
/// is replaced in place once the real entry appears.
fn build_roster(
    agents: &[ListEntry],
    activity: &HashMap<String, String>,
    services: &HashMap<String, HashMap<String, ServiceEntry>>,
    revs: &HashMap<String, HashMap<String, u64>>,
    mut build_phases: HashMap<String, BuildPhase>,
    operations: &HashMap<String, AgentOperation>,
) -> BTreeMap<String, AgentInfo> {
    let mut roster: BTreeMap<String, AgentInfo> = agents
        .iter()
        .map(|entry| {
            let normalized = crate::docker::normalize_name(&entry.name);
            let build_phase = build_phases.remove(&normalized);
            // Only operations shipped clients know reach the wire; internal ones (a planned
            // restart) exist for the lifecycle push alone.
            let operation = operations.get(&normalized).copied().filter(|op| op.on_wire());
            (entry.name.clone(), agent_info(entry, activity, services, revs, build_phase, operation))
        })
        .collect();
    for (name, phase) in build_phases {
        roster.entry(name).or_insert_with(|| synthetic_building_info(phase));
    }
    roster
}

/// A stand-in roster row for an agent still being created, before its container exists.
fn synthetic_building_info(phase: BuildPhase) -> AgentInfo {
    AgentInfo {
        status: AgentStatus::SettingUp,
        activity_state: "idle".into(),
        build_phase: Some(phase),
        operation: None,
        booting: false,
        rate_limited: None,
        started_at: None,
        services: BTreeMap::new(),
    }
}

fn agent_info(
    entry: &ListEntry,
    activity: &HashMap<String, String>,
    services: &HashMap<String, HashMap<String, ServiceEntry>>,
    revs: &HashMap<String, HashMap<String, u64>>,
    build_phase: Option<crate::docker::BuildPhase>,
    operation: Option<AgentOperation>,
) -> AgentInfo {
    let activity_state = activity.get(&entry.name).cloned().unwrap_or_else(|| "idle".to_string());
    let agent_revs = revs.get(&entry.name);
    let services = services
        .get(&entry.name)
        .map_or_default(|svc| {
            svc.iter()
                .map(|(svc_name, e)| {
                    let rev = agent_revs.and_then(|m| m.get(svc_name)).copied().unwrap_or(0);
                    (svc_name.clone(), ServiceInfo { port: e.port, rev, public: e.public })
                })
                .collect()
        });
    AgentInfo {
        status: entry.status,
        activity_state,
        build_phase,
        operation,
        booting: entry.booting,
        rate_limited: entry.rate_limited.as_ref().map(|window| RateLimitedInfo {
            window: window.window.clone(),
            resets_at: window.resets_at,
        }),
        started_at: entry.started_at.clone(),
        services,
    }
}

/// New or changed agents -> `agent` upserts; agents gone from the roster -> `agent_removed`. Ordered
/// deterministically (`BTreeMap` iteration) so the wire stream is stable.
fn roster_deltas(last: &BTreeMap<String, AgentInfo>, current: &BTreeMap<String, AgentInfo>) -> Vec<Frame> {
    let mut deltas = Vec::new();
    for (name, info) in current {
        if last.get(name) != Some(info) {
            deltas.push(Frame::Agent { name: name.clone(), info: info.clone() });
        }
    }
    for name in last.keys() {
        if !current.contains_key(name) {
            deltas.push(Frame::AgentRemoved { name: name.clone() });
        }
    }
    deltas
}

fn build_tree(
    gateway: &GatewayInfo,
    roster: &BTreeMap<String, AgentInfo>,
    pending: &HashMap<String, Vec<serde_json::Value>>,
    devices: Vec<DeviceInfo>,
) -> Tree {
    let agents = roster
        .iter()
        .map(|(name, info)| {
            let pending = pending.get(name).cloned().unwrap_or_default();
            (name.clone(), AgentNode { info: info.clone(), notifications: NotificationsBranch { pending } })
        })
        .collect();
    Tree { gateway: gateway.clone(), agents, devices }
}

/// The gateway branch as `role` sees it, projected here for the same reason as the roster.
async fn build_gateway_info(state: &SharedState, role: Role) -> GatewayInfo {
    let (update_available, latest_version) = {
        let update = state.update_info.lock().await;
        (
            update.as_ref().is_some_and(|i| i.update_available),
            update.as_ref().map(|i| i.latest.clone()),
        )
    };
    let (auto_update, channel) = {
        let settings = state.settings.read().await;
        (settings.auto_update, crate::channel::Channel::resolve(&settings.channel).as_str().to_string())
    };
    let tunnel_url = state.tunnel_url.lock().await.clone();
    let operation = state.operation.snapshot().map(Into::into);
    let user_notifications_seen_at = state.user_notification_log.seen_at();
    let last_user_notification_at = state.user_notification_log.last_at();
    GatewayInfo {
        version: crate::update::running_version().to_string(),
        channel,
        auto_update,
        port: state.https_port,
        lan: GatewayLan { exposed: state.expose_lan, url: state.lan_url.clone() },
        tunnel_url,
        update_available,
        latest_version,
        managed: crate::is_cloud_managed(),
        operation,
        user_notifications_seen_at,
        last_user_notification_at,
        access: GatewayAccess::Operator,
        guest_mode: state.env_config.guest_mode,
    }
    .project_for(role)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_status::AgentStatusCache;

    fn entry(name: &str, status: AgentStatus) -> ListEntry {
        ListEntry { name: name.to_string(), status, ws_port: 4200, booting: false, rate_limited: None, started_at: Some("2026-01-01T00:00:00Z".into()) }
    }

    #[test]
    fn agent_info_defaults_activity_and_carries_service_revs() {
        let mut activity = HashMap::new();
        activity.insert("scout".to_string(), "thinking".to_string());
        let mut svc = HashMap::new();
        svc.insert("scout".to_string(), HashMap::from([("dashboard".to_string(), ServiceEntry { port: 8080, public: true })]));
        let mut revs = HashMap::new();
        revs.insert("scout".to_string(), HashMap::from([("dashboard".to_string(), 3u64)]));

        let info = agent_info(&entry("scout", AgentStatus::Alive), &activity, &svc, &revs, None, None);
        assert_eq!(info.activity_state, "thinking");
        assert_eq!(info.services["dashboard"], ServiceInfo { port: 8080, rev: 3, public: true });

        // An agent with no activity entry defaults to idle.
        let idle = agent_info(&entry("mona", AgentStatus::Alive), &HashMap::new(), &HashMap::new(), &HashMap::new(), None, None);
        assert_eq!(idle.activity_state, "idle");
    }

    #[test]
    fn agent_info_projects_the_rate_limit_overlay_camelcase_and_omits_it_when_clear() {
        let mut limited = entry("scout", AgentStatus::Alive);
        limited.rate_limited = Some(crate::docker::RateLimitedWindow {
            window: Some("seven_day".to_string()),
            resets_at: Some(1_787_986_800),
        });
        let info = agent_info(&limited, &HashMap::new(), &HashMap::new(), &HashMap::new(), None, None);
        let value = serde_json::to_value(info).expect("serialize");
        assert_eq!(value["rateLimited"]["window"], serde_json::json!("seven_day"));
        assert_eq!(value["rateLimited"]["resetsAt"], serde_json::json!(1_787_986_800));

        let clear = agent_info(&entry("scout", AgentStatus::Alive), &HashMap::new(), &HashMap::new(), &HashMap::new(), None, None);
        let value = serde_json::to_value(clear).expect("serialize");
        assert!(value.get("rateLimited").is_none(), "an unlimited agent carries no rateLimited key");
    }

    fn info_of(status: AgentStatus) -> AgentInfo {
        AgentInfo { status, activity_state: "idle".into(), build_phase: None, operation: None, booting: false, rate_limited: None, started_at: None, services: BTreeMap::new() }
    }

    #[test]
    fn roster_deltas_emit_upserts_and_removals() {
        let mut last = BTreeMap::new();
        last.insert("scout".to_string(), info_of(AgentStatus::Alive));
        last.insert("gone".to_string(), info_of(AgentStatus::Alive));

        let mut current = BTreeMap::new();
        current.insert("scout".to_string(), info_of(AgentStatus::Stopped)); // changed -> agent upsert
        current.insert("new".to_string(), info_of(AgentStatus::Alive)); // added -> agent upsert

        let deltas = roster_deltas(&last, &current);
        assert!(deltas.contains(&Frame::Agent { name: "scout".into(), info: info_of(AgentStatus::Stopped) }));
        assert!(deltas.contains(&Frame::Agent { name: "new".into(), info: info_of(AgentStatus::Alive) }));
        assert!(deltas.contains(&Frame::AgentRemoved { name: "gone".into() }));
        assert_eq!(deltas.len(), 3);

        // No change -> no deltas.
        assert!(roster_deltas(&current, &current).is_empty());
    }

    #[test]
    fn notifications_for_an_agent_absent_from_the_roster_wait_unrecorded() {
        let pending = vec![serde_json::json!("n1")];
        let current = HashMap::from([("newbie".to_string(), pending.clone())]);

        // The roster has not caught up: no delta (the client would drop it) and nothing recorded.
        let empty_roster = BTreeMap::new();
        let (deltas, recorded) = notifications_deltas(&HashMap::new(), current.clone(), &empty_roster);
        assert!(deltas.is_empty());
        assert!(recorded.is_empty());

        // Roster upsert lands; the next emit with the same pending now delivers and records it.
        let roster = BTreeMap::from([("newbie".to_string(), info_of(AgentStatus::Alive))]);
        let (deltas, recorded) = notifications_deltas(&recorded, current, &roster);
        assert_eq!(deltas, vec![Frame::AgentNotifications { agent: "newbie".into(), pending: pending.clone() }]);
        assert_eq!(recorded.get("newbie"), Some(&pending));
    }

    #[test]
    fn build_roster_synthesizes_a_mid_build_agent_without_a_container() {
        let build_phases = HashMap::from([("luna".to_string(), BuildPhase::Pulling)]);
        let roster = build_roster(&[], &HashMap::new(), &HashMap::new(), &HashMap::new(), build_phases, &HashMap::new());

        let luna = roster.get("luna").expect("synthetic row for the creating agent");
        assert_eq!(luna.status, AgentStatus::SettingUp);
        assert_eq!(luna.build_phase, Some(BuildPhase::Pulling));
        assert_eq!(luna.started_at, None);
        assert!(luna.services.is_empty());
    }

    #[test]
    fn build_roster_carries_an_in_flight_operation_onto_the_agents_row() {
        let agents = [entry("luna", AgentStatus::Alive)];
        let operations = HashMap::from([("luna".to_string(), AgentOperation::BackingUp)]);
        let roster = build_roster(
            &agents,
            &HashMap::new(),
            &HashMap::new(),
            &HashMap::new(),
            HashMap::new(),
            &operations,
        );
        // The container stays alive through a backup: only the operation says work is in flight.
        assert_eq!(roster["luna"].status, AgentStatus::Alive);
        assert_eq!(roster["luna"].operation, Some(AgentOperation::BackingUp));

        let settled = build_roster(
            &agents,
            &HashMap::new(),
            &HashMap::new(),
            &HashMap::new(),
            HashMap::new(),
            &HashMap::new(),
        );
        assert_eq!(settled["luna"].operation, None);
    }

    #[test]
    fn build_roster_replaces_the_synthetic_row_when_the_container_appears() {
        // The container now exists while the phase is still recorded: one real row carries the
        // phase, with no lingering synthetic ghost.
        let agents = [entry("luna", AgentStatus::SettingUp)];
        let build_phases = HashMap::from([("luna".to_string(), BuildPhase::Starting)]);
        let roster = build_roster(&agents, &HashMap::new(), &HashMap::new(), &HashMap::new(), build_phases, &HashMap::new());
        assert_eq!(roster.len(), 1);
        assert_eq!(roster["luna"].build_phase, Some(BuildPhase::Starting));

        // Create settled: phase cleared, the real row remains with no phase.
        let settled = build_roster(
            &[entry("luna", AgentStatus::Alive)],
            &HashMap::new(),
            &HashMap::new(),
            &HashMap::new(),
            HashMap::new(),
            &HashMap::new(),
        );
        assert_eq!(settled.len(), 1);
        assert_eq!(settled["luna"].build_phase, None);
    }

    #[test]
    fn set_and_clear_build_phase_wake_the_roster_subscription() {
        let cache = AgentStatusCache::new();
        let mut invalidations = cache.subscribe_invalidations();
        invalidations.borrow_and_update();

        // The roster loop wakes on this channel (Wake::Roster); each transition must fire it.
        cache.set_build_phase("luna", BuildPhase::Building);
        assert!(invalidations.has_changed().expect("sender alive"));
        assert_eq!(cache.build_phases()["luna"], BuildPhase::Building);

        invalidations.borrow_and_update();
        cache.clear_build_phase("luna");
        assert!(invalidations.has_changed().expect("sender alive"));
        assert!(cache.build_phases().is_empty());
    }

    #[test]
    fn token_deadline_is_set_for_jwt_and_absent_for_raw_key() {
        let token = crate::jwt::create_token("secret", "access", crate::jwt::ACCESS_TOKEN_TTL);
        assert!(token_deadline(&token, "secret").is_some());
        assert!(token_deadline("secret", "secret").is_none()); // raw key never expires
        assert!(token_deadline(&token, "other-key").is_none()); // fails validation -> no deadline
    }

    fn connection(bearer: Option<&str>, query: &str, guest: Option<&str>) -> Connection {
        let mut headers = HeaderMap::new();
        if let Some(token) = bearer {
            headers.insert("authorization", format!("Bearer {token}").parse().expect("header"));
        }
        let uri: Uri = format!("/sync?{query}").parse().expect("uri");
        let keys = ClientKeys { operator: "secret".into(), guest: guest.map(str::to_string) };
        Connection::new(&headers, &uri, &keys).expect("a valid credential")
    }

    /// The seconds the socket lives, to the nearest minute, `None` for no deadline.
    fn lifetime_secs(connection: &Connection) -> Option<u64> {
        connection.deadline.map(|at| {
            let left = at.saturating_duration_since(tokio::time::Instant::now());
            (left.as_secs() + 30) / 60 * 60
        })
    }

    /// The exact rule for a gateway with guest mode off, for each way to present a token.
    #[test]
    fn with_guest_mode_off_the_first_presented_token_sets_the_deadline() {
        let hour = crate::jwt::create_token("secret", "access", 3600);
        let minute = crate::jwt::create_token("secret", "access", 60);
        let foreign = crate::jwt::create_token("other", "access", 3600);
        let cases = [
            (None, format!("token={hour}"), Some(3600)),
            (None, format!("a=1&token={minute}&b=2"), Some(60)),
            (None, "token=secret".to_string(), None),
            (Some(hour.as_str()), String::new(), Some(3600)),
            (Some("secret"), String::new(), None),
            // Two valid ones: the header first, then the order of the query.
            (Some(minute.as_str()), format!("token={hour}"), Some(60)),
            (Some(minute.as_str()), "token=secret".to_string(), Some(60)),
            (Some("secret"), format!("token={minute}"), None),
            (None, format!("token={minute}&token={hour}"), Some(60)),
            // A first one that opens nothing sets no deadline, whichever let the socket in.
            (Some(foreign.as_str()), format!("token={hour}"), None),
            (Some("theirs"), format!("token={hour}"), None),
            (None, format!("token=theirs&token={hour}"), None),
        ];
        for (bearer, query, expected) in cases {
            let connection = connection(bearer, &query, None);
            assert_eq!(lifetime_secs(&connection), expected, "{bearer:?} {query}");
            assert_eq!((connection.role, connection.key.as_str()), (Role::Operator, "secret"));
        }
    }

    #[test]
    fn in_guest_mode_the_credential_that_gives_the_role_sets_the_deadline() {
        let operator = crate::jwt::create_token("secret", "access", 60);
        for first in ["guest", "theirs"] {
            let connection = connection(Some(first), &format!("token={operator}"), Some("guest"));
            assert_eq!(connection.role, Role::Operator);
            assert_eq!(lifetime_secs(&connection), Some(60), "{first}");
        }
    }

    #[test]
    fn reauth_extends_on_valid_token_and_breaks_on_invalid() {
        let mut deadline: Option<tokio::time::Instant> = None;

        let token = crate::jwt::create_token("secret", "access", crate::jwt::ACCESS_TOKEN_TTL);
        let flow = apply_reauth(&token, "secret", &mut deadline);
        assert!(matches!(flow, ControlFlow::Continue(())));
        assert!(deadline.is_some(), "a valid reauth extends the deadline");

        let before = deadline;
        let flow = apply_reauth("bad.token.here", "secret", &mut deadline);
        assert!(matches!(flow, ControlFlow::Break(())), "a bad reauth breaks the loop");
        assert_eq!(deadline, before, "a failed reauth leaves the deadline unchanged");
    }
}
