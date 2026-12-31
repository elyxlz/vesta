"""Agent HTTP/WS server.

Routes:
  - WS   /ws                   bidirectional event bus
  - GET  /history              paginated event history (cursor optional), or full-text search with ?q=
  - GET  /usage                normalized, provider-agnostic plan usage plus the signed-in account
  - GET  /status               operational readiness: {authed, setup_complete, boot_complete} (vestad polls this)
  - GET  /config               prefs + notification_rules (personality, timezone, seed_context, operational)
  - PUT  /config               update prefs and/or notification_rules (provider is set via /provider)
  - GET  /provider             active provider + provider catalog
  - PUT  /provider             sign in / switch provider (OAuth or subscription/provider key)
  - PATCH /provider            change model / context / thinking on the active provider
  - DELETE /provider           sign out: clear credentials, leaving not_authenticated
  - GET  /provider/models      the signed-in Claude account's live model catalog
  - GET  /personalities        personality preset catalog + default
  - GET  /memory               read MEMORY.md
  - PUT  /memory               overwrite MEMORY.md (applies on next restart)

  Prefs writes apply on the caller's next restart; notification_rules apply live (monitor_loop
  re-reads them from the store each tick), so the rules editor and the skill need no restart.

  In guest mode (someone other than the user runs the gateway) GET /usage, /providers/*,
  DELETE /provider, and `thinking` in PATCH /provider answer 403. PUT /provider stays open, because
  the operator's sign-in arrives there.
"""

import asyncio
import dataclasses as dc
import json
import logging
import sqlite3
import time
import typing as tp
import weakref

import aiohttp as _aiohttp
import pydantic as pyd
from aiohttp import web

from . import claude_models, provider_setup
from .config import (
    CLAUDE_TOKEN_HELD_BY_GATEWAY,
    ClaudeConfig,
    KeyProviderKind,
    VestaConfig,
    atomic_write_text,
    load_active_skills,
    load_notification_rules,
    provider_context_default,
    read_provider_catalog,
    stored_config,
    update_config_store,
    validate_config_updates,
    validation_problems,
)
from .events import EventBus, SnapshotConfig, SnapshotEvent, VestaEvent
from .helpers import get_memory_path
from .models import State
from .personalities import read_personality_catalog
from .provider import ProviderAuthState, UsageError, clear_provider, get_usage, set_claude, set_key_provider, set_openai

logger = logging.getLogger("vesta.api")


def _snapshot_config(config: VestaConfig) -> SnapshotConfig:
    """The connect snapshot's config domain: timezone plus the presence toggle vestad's status tap reads."""
    return {
        "timezone": config.timezone,
        "presence_notifications_enabled": config.presence_notifications.enabled,
    }


def _pending_notification_ids(config: VestaConfig) -> list[str]:
    """Notification file stems still on disk — received but not yet processed. Seeds the connect
    snapshot's `notifications.pending`; run off the loop by the caller (globs the dir)."""
    directory = config.notifications_dir
    if not directory.exists():
        return []
    return [p.stem for p in directory.glob("*.json") if p.is_file()]


async def _ws_handler(request: web.Request) -> web.WebSocketResponse:
    """Event bus WebSocket.

    Send: all events from the event bus are pushed to connected clients.
    Recv: drained only to keep the socket live and notice a close (see _recv_loop); no inbound frame
    injects an event. On connect: sends a `snapshot` seed (state + pending notifications + config)."""
    event_bus: EventBus = request.app["event_bus"]
    config: VestaConfig = request.app["config"]

    ws = web.WebSocketResponse()
    await ws.prepare(request)
    request.app["websockets"].add(ws)

    sub = event_bus.subscribe()
    recv_task: asyncio.Task[None] | None = None
    send_task: asyncio.Task[None] | None = None
    try:
        # The connect snapshot: one event seeding the client with current agent state. Chat is not
        # here (the app-chat skill owns it end to end on its own service socket). `notifications`
        # carries the ids still on disk so the view can mark pending without polling. Always sent so the
        # client can tell "still loading" from "no messages". Reads run off the loop: a slow scan must
        # not freeze the agent (it would starve vestad's status poll and flap "starting").
        pending = await asyncio.to_thread(_pending_notification_ids, config)
        await ws.send_json(
            SnapshotEvent(
                type="snapshot",
                state=event_bus.state,
                notifications={"pending": pending},
                config=_snapshot_config(config),
            )
        )
        recv_task = asyncio.create_task(_recv_loop(ws))
        send_task = asyncio.create_task(_send_loop(ws, sub))
        await asyncio.wait([recv_task, send_task], return_when=asyncio.FIRST_COMPLETED)
    finally:
        tasks = [task for task in (recv_task, send_task) if task]
        for task in tasks:
            task.cancel()
        await asyncio.gather(*tasks, return_exceptions=True)
        event_bus.unsubscribe(sub)
        request.app["websockets"].discard(ws)

    return ws


async def _recv_loop(ws: web.WebSocketResponse) -> None:
    """Drain inbound frames. No inbound frame injects an event into the bus (app-chat owns chat on its
    own service socket); this only keeps the connection live and notices a close."""
    async for msg in ws:
        if msg.type in (web.WSMsgType.ERROR, web.WSMsgType.CLOSE):
            break


# Bound on a single WS send. A half-open socket (peer gone, TCP not yet timed out) blocks
# send_json indefinitely while the subscriber queue overflows behind it; timing out closes
# the socket promptly so the client reconnects instead of lingering wedged for minutes.
_SEND_TIMEOUT_S = 30.0


async def _send_loop(ws: web.WebSocketResponse, sub: asyncio.Queue[VestaEvent]) -> None:
    """Forward all event-bus events to the WS client. Exits on the bus's eviction sentinel or a
    stalled send; the handler then closes the WS so the client reconnects and resyncs."""
    try:
        while True:
            event = await sub.get()
            if event["type"] == "evicted":
                logger.info("subscriber evicted by event bus, closing ws")
                break
            await asyncio.wait_for(ws.send_json(event), timeout=_SEND_TIMEOUT_S)
    except asyncio.CancelledError:
        pass
    except TimeoutError:
        logger.info("ws send stalled for %.0fs, closing", _SEND_TIMEOUT_S)
    except (ConnectionError, RuntimeError, TypeError) as e:
        logger.info("ws send_loop exited: %s: %s", type(e).__name__, e)


async def _search_response(event_bus: EventBus, query: str, limit: int | None) -> web.Response:
    """Full-text search branch of /history: matching events ranked by relevance, no cursor."""
    try:
        events = await asyncio.to_thread(event_bus.search, query, limit=limit if limit is not None else 20)
    except sqlite3.OperationalError as e:
        # FTS5 raises OperationalError for a malformed MATCH expression: that's a client error.
        logger.warning("search query rejected: %s", e)
        return web.json_response({"error": "invalid search query"}, status=400)
    except sqlite3.Error as e:
        # A genuine SQLite fault (locked db, disk full, corrupted FTS) must surface, not masquerade as a bad query.
        logger.error("search failed for query=%r: %s", query, e)
        return web.json_response({"error": "search failed"}, status=500)
    return web.json_response({"events": events, "cursor": None})


async def _history_handler(request: web.Request) -> web.Response:
    """Paginated event history, or full-text search when `q` is given (both return matching events in
    the same shape; search has no cursor).

    Query params:
      q       (str, optional): FTS5 search; returns events ranked by relevance (cursor is null).
      cursor  (int, optional): fetch events before this id. Omit for most recent. Ignored with `q`.
      limit   (int, optional): max events to return (default: EventBus.PAGE_SIZE; 20 for search).
      channel (str, optional): "notifications" filters to the arrivals list. "app-chat" is gone (410,
              moved to the app-chat skill service). Ignored with `q`.
    """
    event_bus: EventBus = request.app["event_bus"]

    limit_raw = request.query.get("limit", "")
    try:
        limit = int(limit_raw) if limit_raw else None
    except ValueError:
        return web.json_response({"error": "invalid limit"}, status=400)

    query = request.query.get("q", "").strip()
    if query:
        return await _search_response(event_bus, query, limit)

    kwargs = {"limit": limit} if limit is not None else {}
    channel = request.query.get("channel", "") or None
    if channel == "app-chat":
        return web.json_response({"error": "app-chat history moved to the app-chat service"}, status=410)

    cursor_raw = request.query.get("cursor", "")
    if cursor_raw:
        try:
            cursor = int(cursor_raw)
        except ValueError:
            return web.json_response({"error": "invalid cursor"}, status=400)
        events, next_cursor = await asyncio.to_thread(event_bus.before, cursor, channel=channel, **kwargs)
    else:
        events, next_cursor = await asyncio.to_thread(event_bus.recent, channel=channel, **kwargs)

    return web.json_response({"events": events, "cursor": next_cursor})


async def _usage_handler(request: web.Request) -> web.Response:
    """Report normalized, provider-agnostic plan usage plus the signed-in account for the active
    provider."""
    config = request.app["config"]
    try:
        usage = await get_usage(config)
    except UsageError as e:
        logger.error("usage fetch failed: %s", e)
        return web.json_response({"error": str(e)}, status=502)
    return web.json_response(dc.asdict(usage))


async def _config_get_handler(request: web.Request) -> web.Response:
    """Prefs + notification_rules (secrets redacted). The provider is its own resource at GET /provider.
    notification_rules is overlaid from the store, not the boot-time config, so it reflects live edits
    (the skill relies on this read-modify-write to append/remove rules without a restart)."""
    config: VestaConfig = request.app["config"]
    data = stored_config(config)
    data.pop("provider", None)
    data["active_skills"] = list[pyd.JsonValue](load_active_skills(config))
    data["notification_rules"] = [rule.model_dump(mode="json") for rule in load_notification_rules()]
    return web.json_response(data)


async def _validate_and_store(config: VestaConfig, data: object, *, label: str) -> web.Response:
    """The shared tail of a config write (PUT /config, PATCH /provider): validate the updates against
    the current config, write them to the store, and map each failure to its response."""
    try:
        updates = validate_config_updates(config, data)
    except pyd.ValidationError as e:
        return web.json_response({"error": f"invalid {label}: {validation_problems(e)}"}, status=400)
    except ValueError as e:
        return web.json_response({"error": str(e)}, status=400)
    if not updates:
        return web.json_response({"error": "no config provided"}, status=400)
    try:
        await asyncio.to_thread(update_config_store, updates)
    except OSError as e:
        return web.json_response({"error": f"failed to write config: {e}"}, status=500)
    return web.json_response({"ok": True})


async def _config_put_handler(request: web.Request) -> web.Response:
    """Update prefs (personality, timezone, seed_context) and/or notification_rules. The provider is set
    via /provider, not here. Prefs apply on the caller's next restart; notification_rules apply live
    (monitor_loop re-reads them from the store each tick), so a rules-only write needs no restart."""
    config: VestaConfig = request.app["config"]
    try:
        data = await request.json()
    except (json.JSONDecodeError, TypeError):
        return web.json_response({"error": "invalid json body"}, status=400)
    if isinstance(data, dict) and "provider" in data:
        return web.json_response({"error": "provider is set via PUT/PATCH /provider"}, status=400)
    return await _validate_and_store(config, data, label="config")


_NonEmptyString = tp.Annotated[str, pyd.StringConstraints(strip_whitespace=True, min_length=1)]


class _ClaudeSignIn(pyd.BaseModel):
    kind: tp.Literal["claude"]
    # None on re-auth: preserve the agent's existing model rather than reset it.
    model: _NonEmptyString | None = None
    max_context_tokens: int | None = None
    credentials: str


class _KeySignIn(pyd.BaseModel):
    kind: KeyProviderKind
    model: _NonEmptyString
    max_context_tokens: int | None = None
    key: _NonEmptyString


class _OpenAISignIn(pyd.BaseModel):
    kind: tp.Literal["openai"]
    model: _NonEmptyString
    max_context_tokens: int | None = None
    credentials: str


_ProviderSignIn = tp.Annotated[
    _ClaudeSignIn | _KeySignIn | _OpenAISignIn,
    pyd.Field(discriminator="kind"),
]
_SIGN_IN_ADAPTER: pyd.TypeAdapter[_ClaudeSignIn | _KeySignIn | _OpenAISignIn] = pyd.TypeAdapter(_ProviderSignIn)


class _ProviderPrefs(pyd.BaseModel):
    """The PATCH /provider body: change the active provider's settable knobs (no credential change)."""

    model_config = pyd.ConfigDict(extra="forbid")

    model: _NonEmptyString | None = None
    max_context_tokens: int | None = None
    thinking: str | None = None


async def _provider_get_handler(request: web.Request) -> web.Response:
    """The active provider and its harness-owned setup catalog. Readiness lives at GET /status."""
    config: VestaConfig = request.app["config"]
    state: State = request.app["state"]
    status = state.provider_status
    provider = stored_config(config)["provider"]
    body = dict(provider) if isinstance(provider, dict) else {}
    body["authed"] = status is not None and status.state == ProviderAuthState.AUTHENTICATED
    body["catalog"] = read_provider_catalog()
    # The Claude plan tier (from the on-disk OAuth blob, excluded from stored_config) so the context
    # picker can restrict >200K windows to Max, the only plan entitled to the 1M-context beta.
    if isinstance(config.provider, ClaudeConfig) and config.provider.oauth is not None:
        body["plan"] = config.provider.oauth.subscription_type
    # The concrete model the live session runs as, so clients can label a floating alias exactly.
    if state.resolved_model is not None:
        body["resolved_model"] = state.resolved_model
    return web.json_response(body)


async def _status_handler(request: web.Request) -> web.Response:
    """The agent's operational readiness: whether the active provider is authenticated, whether one is
    configured at all (so vestad can tell unprovisioned from unauthenticated), whether first-start
    has finished, and whether this boot's non-interruptible boot turns are done. vestad polls this to
    gate Alive / SettingUp / NotAuthenticated / Unprovisioned and to label a still-booting agent.
    `rate_limited` projects the persisted rejection so the roster can overlay it on an alive agent;
    a window whose reset instant has passed reports null without waiting for the clearing turn."""
    state: State = request.app["state"]
    status = state.provider_status
    limited = state.persisted.rate_limited
    if limited is not None and limited.resets_at is not None and limited.resets_at <= time.time():
        limited = None
    return web.json_response(
        {
            "authed": status is not None and status.state == ProviderAuthState.AUTHENTICATED,
            "provider_configured": status is not None and status.kind != "none",
            "setup_complete": state.persisted.first_start_done,
            "boot_complete": state.boot_turns_pending == 0,
            "rate_limited": None if limited is None else {"window": limited.window, "resets_at": limited.resets_at},
        }
    )


async def _provider_put_handler(request: web.Request) -> web.Response:
    """Sign in / switch provider. Applied by the next restart."""
    state: State = request.app["state"]
    config: VestaConfig = request.app["config"]
    try:
        raw = await request.json()
    except (json.JSONDecodeError, TypeError):
        return web.json_response({"error": "invalid json body"}, status=400)
    try:
        signin = _SIGN_IN_ADAPTER.validate_python(raw)
    except pyd.ValidationError as e:
        return web.json_response({"error": f"invalid provider: {validation_problems(e)}"}, status=400)
    try:
        if isinstance(signin, _ClaudeSignIn):
            state.provider_status = await asyncio.to_thread(
                set_claude, signin.credentials, signin.model, signin.max_context_tokens, config=config
            )
        elif isinstance(signin, _KeySignIn):
            state.provider_status = await asyncio.to_thread(
                set_key_provider, signin.kind, signin.key, signin.model, signin.max_context_tokens, config=config
            )
        else:
            state.provider_status = await asyncio.to_thread(
                set_openai, signin.credentials, signin.model, signin.max_context_tokens, config=config
            )
    except pyd.ValidationError as e:
        return web.json_response({"error": f"invalid credentials: {validation_problems(e)}"}, status=400)
    except (ValueError, TypeError) as e:
        return web.json_response({"error": f"invalid credentials: {e}"}, status=400)
    except OSError as e:
        return web.json_response({"error": f"auth write failed: {e}"}, status=500)
    return web.json_response({"ok": True})


async def _provider_patch_handler(request: web.Request) -> web.Response:
    """Change the active provider's settable knobs (model / context / thinking), deep-merged onto the
    current provider and re-validated. No credential change. Applied by the next restart."""
    config: VestaConfig = request.app["config"]
    try:
        raw = await request.json()
    except (json.JSONDecodeError, TypeError):
        return web.json_response({"error": "invalid json body"}, status=400)
    try:
        prefs = _ProviderPrefs.model_validate(raw)
    except pyd.ValidationError as e:
        return web.json_response({"error": f"invalid provider prefs: {validation_problems(e)}"}, status=400)
    if config.guest_mode and "thinking" in prefs.model_fields_set:
        return _operator_managed()
    patch = prefs.model_dump(exclude_unset=True)
    if not patch:
        return web.json_response({"error": "no provider fields provided"}, status=400)
    # Reset context when changing fixed-catalog models so a larger old window cannot violate the new
    # model's ceiling. Claude and OpenRouter keep their explicit user cap across model changes.
    if (
        isinstance(patch.get("model"), str)
        and "max_context_tokens" not in patch
        and config.provider is not None
        and config.provider.kind not in {"claude", "openrouter"}
    ):
        patch["max_context_tokens"] = provider_context_default(config.provider.kind, tp.cast("str", patch["model"]))
    return await _validate_and_store(config, {"provider": patch}, label="provider")


async def _provider_delete_handler(request: web.Request) -> web.Response:
    """Sign out: clear the provider credentials, resetting to a valid signed-out state. Idempotent.
    Applied by the next restart."""
    state: State = request.app["state"]
    try:
        state.provider_status = await asyncio.to_thread(clear_provider)
    except OSError as e:
        return web.json_response({"error": f"sign out failed: {e}"}, status=500)
    return web.json_response({"ok": True})


async def _personalities_handler(_request: web.Request) -> web.Response:
    """The personality skill's live preset metadata and default."""
    try:
        catalog = await asyncio.to_thread(read_personality_catalog)
    except (OSError, ValueError, pyd.ValidationError) as exc:
        logger.error("personality catalog load failed: %s", exc)
        return web.json_response({"error": "personality catalog load failed"}, status=500)
    return web.json_response(catalog)


async def _provider_models_handler(request: web.Request) -> web.Response:
    """The signed-in Claude account's live model catalog, for the settings model picker."""
    token = await asyncio.to_thread(claude_models.read_claude_access_token)
    if token is None:
        return web.json_response({"error": "no claude credentials"}, status=409)
    state: State = request.app["state"]
    if token == CLAUDE_TOKEN_HELD_BY_GATEWAY and state.claude_relay_url is None:
        return web.json_response({"error": "restart the agent to use its new sign-in"}, status=409)
    relay_url = state.claude_relay_url if token == CLAUDE_TOKEN_HELD_BY_GATEWAY else None
    try:
        models = await claude_models.fetch_claude_models(token, relay_url=relay_url)
    # ValueError covers a malformed 200 body: pydantic ValidationError and json.JSONDecodeError.
    except (_aiohttp.ClientError, TimeoutError, ValueError) as exc:
        logger.error("claude models fetch failed: %s", exc)
        return web.json_response({"error": "claude models fetch failed"}, status=502)
    return web.json_response(models)


async def _memory_get_handler(request: web.Request) -> web.Response:
    """Return current contents of MEMORY.md."""
    config: VestaConfig = request.app["config"]
    path = get_memory_path(config)
    if not path.exists():
        return web.json_response({"error": "MEMORY.md not found"}, status=404)
    return web.json_response({"content": path.read_text()})


async def _memory_put_handler(request: web.Request) -> web.Response:
    """Overwrite MEMORY.md. Takes effect after agent restart."""
    config: VestaConfig = request.app["config"]
    try:
        data = await request.json()
    except (json.JSONDecodeError, TypeError):
        return web.json_response({"error": "invalid json body"}, status=400)
    if not isinstance(data, dict) or "content" not in data or not isinstance(data["content"], str):
        return web.json_response({"error": "body must be {content: string}"}, status=400)
    path = get_memory_path(config)
    await asyncio.to_thread(atomic_write_text, path, data["content"])
    return web.json_response({"ok": True})


@web.middleware
async def _auth_middleware(request: web.Request, handler):
    expected = request.app["agent_token"]
    if expected is None:
        return await handler(request)
    token = request.headers.get("X-Agent-Token") or request.query.get("agent_token")
    if token != expected:
        return web.json_response({"error": "unauthorized"}, status=401)
    return await handler(request)


def _operator_managed() -> web.Response:
    return web.json_response({"error": "the operator of this gateway manages this"}, status=403)


@web.middleware
async def _guest_mode_middleware(request: web.Request, handler):
    config: VestaConfig = request.app["config"]
    managed = request.path == "/usage" or request.path.startswith("/providers/") or (request.method == "DELETE" and request.path == "/provider")
    if config.guest_mode and managed:
        return _operator_managed()
    return await handler(request)


_SHUTDOWN_TIMEOUT_S = 5.0  # bound the WS server drain on shutdown


async def start_ws_server(
    event_bus: EventBus,
    config: VestaConfig,
    state: State | None = None,
    *,
    # This container has its own Docker bridge network, and vestad's proxy reaches this
    # server at the container's address on it, so loopback would be unreachable. Binding
    # every interface exposes it only within that network, whose sole members are vestad
    # and this container; AGENT_TOKEN auth (_auth_middleware) is the real gate.
    host: str = "0.0.0.0",
) -> web.AppRunner:
    app = web.Application(middlewares=[_auth_middleware, _guest_mode_middleware])
    app["event_bus"] = event_bus
    app["agent_token"] = config.agent_token.get_secret_value() if config.agent_token is not None else None
    app["config"] = config
    app["state"] = state
    app["websockets"] = weakref.WeakSet()
    app.on_shutdown.append(_close_all_websockets)
    app.router.add_get("/ws", _ws_handler)
    app.router.add_get("/history", _history_handler)
    app.router.add_get("/usage", _usage_handler)
    app.router.add_get("/status", _status_handler)
    app.router.add_get("/config", _config_get_handler)
    app.router.add_put("/config", _config_put_handler)
    app.router.add_get("/provider", _provider_get_handler)
    app.router.add_get("/provider/models", _provider_models_handler)
    app.router.add_put("/provider", _provider_put_handler)
    app.router.add_patch("/provider", _provider_patch_handler)
    app.router.add_delete("/provider", _provider_delete_handler)
    app.router.add_get("/personalities", _personalities_handler)
    app.router.add_get("/memory", _memory_get_handler)
    app.router.add_put("/memory", _memory_put_handler)
    provider_setup.register_routes(app)

    runner = web.AppRunner(app, shutdown_timeout=_SHUTDOWN_TIMEOUT_S)
    await runner.setup()
    await web.TCPSite(runner, host, config.ws_port).start()
    return runner


async def _close_all_websockets(app: web.Application) -> None:
    sockets = list(app["websockets"])
    if not sockets:
        return
    await asyncio.gather(
        *(ws.close(code=_aiohttp.WSCloseCode.GOING_AWAY, message=b"server shutdown") for ws in sockets),
        return_exceptions=True,
    )
