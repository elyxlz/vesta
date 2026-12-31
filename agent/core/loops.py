"""Background processing loops and notification handling."""

import asyncio
import contextlib
import datetime as dt
import hashlib
import json
import pathlib as pl
import time

import pydantic
from watchfiles import Change, awatch

from . import config as cfg
from . import lifecycle, logger, notification_interrupt_policy, state_store, vestad_client
from . import models as vm
from .claude_relay import start_claude_relay
from .client import (
    SDK_ERRORS,
    QueryNotDeliveredError,
    cancel_task,
    client_session,
    compact_session,
    process_message,
    send_preempt,
)
from .codex_proxy import start_codex_proxy
from .diagnostics import format_crash_detail
from .helpers import build_restart_context, clear_notifications, load_prompt
from .notification import (
    CORE_SNOOZE_TYPES,
    CORE_SOURCE,
    TYPE_COMPACTION_FOLLOWUP,
    TYPE_NIGHTLY_DREAM,
    TYPE_PROACTIVE_CHECK,
    DeliveredDisposition,
    Disposition,
    Notification,
)
from .openrouter_cache import resolve_openrouter_max_tokens, start_cache_proxy
from .provider import ProviderAuthState, is_unauthenticated


def _now() -> dt.datetime:
    return dt.datetime.now()


# --- Notifications ---


def _load_notification_files(directory: pl.Path) -> list[tuple[pl.Path, str]]:
    if not directory.exists():
        return []
    results = []
    for f in sorted(directory.glob("*.json")):
        if not f.is_file():
            logger.warning(f"skipping non-file notification entry {f.name}")
            continue
        try:
            results.append((f, f.read_text(encoding="utf-8")))
        except (OSError, UnicodeDecodeError) as e:
            logger.error(f"skipping unreadable notification {f.name}: {e}")
    return results


def drop_core_notification(*, type_: str, body: str, config: cfg.VestaConfig, name: str | None = None) -> pl.Path:
    """Write a `source=core` notification file. `name` is the filename stem; defaults to type+millisecond timestamp for natural ordering.

    Core notifications are exempt from the user's rules; monitor_loop derives their disposition from
    the type (see CORE_SNOOZE_TYPES)."""
    notif = Notification(timestamp=dt.datetime.now(), source=CORE_SOURCE, type=type_, body=body)
    stem = name if name is not None else f"{type_}-{int(time.time() * 1000)}"
    path = config.notifications_dir / f"{stem}.json"
    cfg.atomic_write_text(path, notif.model_dump_json())
    return path


def _notif_disposition(notif: Notification, rules: list[notification_interrupt_policy.NotificationInterruptRule]) -> Disposition:
    """The notification's effective disposition: `interrupt`, `snooze`, or `trash`. Core notifications are
    exempt from the user's rules — their disposition is control-flow, derived from the type
    (CORE_SNOOZE_TYPES), and is never trashed; everything else goes through the ruleset (first match wins,
    else the producer's own interrupt default)."""
    if notif.source == CORE_SOURCE:
        return "snooze" if notif.type in CORE_SNOOZE_TYPES else "interrupt"
    return notification_interrupt_policy.notif_disposition(notif, rules)


async def load_notifications(*, config: cfg.VestaConfig) -> list[Notification]:
    file_contents = _load_notification_files(config.notifications_dir)

    notifications = []
    for file, content in file_contents:
        try:
            data = json.loads(content)
            notif = Notification(**data)
            notif.file_path = str(file)
            notifications.append(notif)
        except (json.JSONDecodeError, pydantic.ValidationError, KeyError, TypeError) as e:
            logger.error(f"Failed to parse notification {file.name}: {e}")
            file.unlink(missing_ok=True)

    return notifications


def _trash_paths(file_paths: list[str], trash_dir: pl.Path) -> None:
    """Move each notification file into the trash dir, replacing any same-named entry. Trashing keeps the
    file recoverable/auditable instead of deleting it; a parked file is never re-scanned (the loader
    globs non-recursively and the watcher ignores subdirs)."""
    if not file_paths:
        return
    trash_dir.mkdir(parents=True, exist_ok=True)
    for path_str in file_paths:
        source = pl.Path(path_str)
        if source.exists():
            source.replace(trash_dir / source.name)


async def trash_notification_files(notifications: list[Notification], *, trash_dir: pl.Path) -> None:
    _trash_paths([n.file_path for n in notifications if n.file_path], trash_dir)


def format_notification_batch(notifications: list[Notification], *, disposition: DeliveredDisposition | None = None) -> str:
    """Join the batch as newline-separated <channel> elements, matching how Claude Code delivers
    several native channel events together on one turn. No wrapper element: each <channel> is
    self-contained. All read-time guidance is producer-owned: executable reply syntax is carried in
    `reply_command`, while behavioral guidance such as the group-chat caveat stays in
    `reply_hint`; core injects only delivery context (`disposition`, BATCH_TRIAGE_HINT)."""
    return "\n".join(n.format_for_display(disposition=disposition) for n in notifications)


# Prepended to a multi-notification snoozed section only; interrupt batches are delivered bare.
# A pointer, not advice: the triage workflow itself is owned by the notifications skill.
BATCH_TRIAGE_HINT = "[{count} snoozed notifications delivered as one batch; the notifications skill covers working through them.]"


async def process_batch(
    notifications: list[Notification],
    *,
    queue: asyncio.Queue[vm.QueuedTurn],
    disposition: DeliveredDisposition,
) -> None:
    """Render a batch as one prompt and queue it. Mixed batches render in two sections, system (`source=core`) first.
    `disposition` is how the batch was routed, stamped on each external element; a multi-notification
    snoozed section additionally opens with BATCH_TRIAGE_HINT.

    Preempt delivery is owned by the processor's queue-watcher (_run_messages_with_preempts):
    an item landing mid-turn is delivered as a priority:"now" message and consumed at delivery.
    File paths are carried in the queue item; for items that run as turns they are deleted only
    after the message is processed, so that a mid-compaction restart can recover unprocessed
    notifications from disk."""
    if not notifications:
        return

    system = [n for n in notifications if n.source == CORE_SOURCE]
    external = [n for n in notifications if n.source != CORE_SOURCE]

    async def queue_section(group: list[Notification], *, disposition: DeliveredDisposition | None) -> None:
        text = format_notification_batch(group, disposition=disposition)
        if disposition == "snooze" and len(group) > 1:
            text = f"{BATCH_TRIAGE_HINT.format(count=len(group))}\n{text}"
        paths = [n.file_path for n in group if n.file_path]
        await queue.put(vm.QueuedTurn(text, False, paths))

    if system:
        await queue_section(system, disposition=None)
    if external:
        await queue_section(external, disposition=disposition)


def greeting_turn(*, config: cfg.VestaConfig, state: vm.State, agent_message: str, first_start: bool) -> str | None:
    """The boot greeting as a prompt body (or None to skip): first start runs the setup prompt,
    a restart builds the wake-up context (reason + restart prompt + any pending dreamer summary).

    Delivered as a boot turn rather than a notification — it is the agent's own startup context, not
    an external event, so it never enters the interrupt-rules/snooze machinery."""
    # Consume the one-shot boot message up front, before any early return, so it is delivered on the
    # boot it was set for and never strands to a later, unrelated restart (e.g. an unauthenticated
    # boot that returns None below). If this boot has no greeting to attach it to, it is discarded.
    boot_msg = state.persisted.pending_boot_message
    if boot_msg is not None:
        state.persisted.pending_boot_message = None
        state_store.save_state(state.persisted, config)

    if state.provider_status is None or state.provider_status.state != ProviderAuthState.AUTHENTICATED:
        logger.startup("No authenticated provider yet, waiting for sign-in before starting")
        return None

    if first_start:
        setup_prompt = load_prompt("birth", config)
        if not setup_prompt:
            # No prompt to run, flip the flag so we don't loop into first-start every reboot.
            state.persisted.first_start_done = True
            state_store.save_state(state.persisted, config)
            return None
        logger.startup("Boot turn: birth")
        return setup_prompt.strip()

    extras = [boot_msg] if boot_msg is not None else []
    prompt = build_restart_context(agent_message, config, extras=extras)
    if not prompt or not prompt.strip():
        return None

    logger.startup("Boot turn: restart greeting")
    return prompt.strip()


# --- Message processing ---


def _log_queued_turn(text: str, *, user: bool, is_notification: bool) -> None:
    """Render a queued item once, whether it runs as a plain turn or is delivered as a preempt."""
    if user:
        logger.user(text)
        return
    preview = text[:1000] + "..." if len(text) > 1000 else text
    log = logger.notification if is_notification else logger.system
    log(preview)


async def _run_one_turn(
    text: str,
    *,
    user: bool,
    is_notification: bool,
    state: vm.State,
    config: cfg.VestaConfig,
) -> None:
    """Drive one queued turn through process_message, mapping failures to a graceful restart."""
    try:
        _log_queued_turn(text, user=user, is_notification=is_notification)
        state.event_bus.set_state("thinking")
        await process_message(text, state=state, config=config)
    except asyncio.CancelledError:
        if state.shutdown_event.is_set() or state.graceful_shutdown.is_set():
            raise
        logger.error("Message processing cancelled unexpectedly, triggering restart")
        state.event_bus.emit({"type": "error", "text": "processing cancelled"})
        state.persisted.last_restart_reason = "error: a turn was cancelled unexpectedly"
        # Sync save on purpose: no awaits inside a cancellation handler (a second cancel would lose the write).
        state_store.save_state(state.persisted, config)
        state.graceful_shutdown.set()
        raise
    except (*SDK_ERRORS, ValueError, TimeoutError, QueryNotDeliveredError) as e:
        # QueryNotDeliveredError means the CLI never received the prompt (send timeout or a dead
        # transport): the outer loop must keep the notification file instead of clearing it,
        # mirroring the auth-loss branch, since the resumed session never saw the message.
        if isinstance(e, QueryNotDeliveredError):
            state.query_not_delivered = True
        error_msg = "Response timed out" if isinstance(e, TimeoutError) else (str(e) or type(e).__name__)
        exit_code, stderr_tail = format_crash_detail(e, state.stderr_buffer, fallback="")
        detail = f"Error processing message: {error_msg} | exit_code={exit_code}"
        if stderr_tail:
            detail += f"\nRecent stderr:\n{stderr_tail}"
        logger.error(f"{detail}, triggering restart")
        state.event_bus.emit({"type": "error", "text": error_msg})
        state.persisted.last_restart_reason = f"error: {error_msg}"
        await state_store.save_state_async(state.persisted, config)
        state.graceful_shutdown.set()
    finally:
        state.event_bus.set_state("idle")


def _consume_boot_turn(state: vm.State, turn: vm.QueuedTurn) -> None:
    """Count a consumed non-interruptible boot turn (run, delivered as a preempt, or deferred), so
    GET /status flips boot_complete exactly when the last one is done and the agent is preemptible
    again. Every path that finishes with an item calls this, or the count never reaches zero."""
    if not turn.interruptible:
        state.boot_turns_pending = max(0, state.boot_turns_pending - 1)


async def _watch_queue_during_turn(
    process_task: asyncio.Task[None],
    *,
    queue: asyncio.Queue[vm.QueuedTurn],
    pending: list[vm.QueuedTurn],
    state: vm.State,
    config: cfg.VestaConfig,
) -> None:
    """The queue-watcher for one running turn, the single owner of preempt delivery: an item
    landing while the turn runs is delivered as a priority:"now" message, ending the turn at its
    next step boundary with background subagents intact (issue #982). Delivery is the item's
    completion (see send_preempt): clear its files on the spot, no Vesta turn is opened for it.
    send_preempt self-gates (idle, boot turn, compaction, auth), so a miss just appends the item
    to `pending` to run as a plain turn."""
    while not process_task.done():
        queue_task: asyncio.Task[vm.QueuedTurn] = asyncio.create_task(queue.get())
        done, _ = await asyncio.wait({process_task, queue_task}, return_when=asyncio.FIRST_COMPLETED)

        if queue_task in done:
            arrived = queue_task.result()
            if await send_preempt(arrived.text, state=state, config=config):
                _log_queued_turn(
                    arrived.text,
                    user=arrived.is_user,
                    is_notification=arrived.interruptible and not arrived.is_user,
                )
                logger.debug("Preempt sent (priority=now)")
                clear_notifications(state, arrived.file_paths)
                _consume_boot_turn(state, arrived)
            else:
                pending.append(arrived)
        else:
            await cancel_task(queue_task)


async def _run_messages_with_preempts(
    first: vm.QueuedTurn,
    *,
    queue: asyncio.Queue[vm.QueuedTurn],
    state: vm.State,
    config: cfg.VestaConfig,
) -> None:
    """Run a turn and any follow-ups. The queue-watcher owns preempt delivery: an item arriving
    mid-turn is delivered via send_preempt as a priority:"now" message and consumed on the spot
    (delivery is completion, see send_preempt); only undeliverable items queue as turns. This
    loop never aborts anything."""
    pending: list[vm.QueuedTurn] = [first]
    process_task: asyncio.Task[None] | None = None

    try:
        while pending:
            if state.graceful_shutdown.is_set():
                for remaining in pending:
                    await queue.put(remaining)
                break

            current = pending.pop(0)
            # Defer (don't drive claude, don't delete the file) while unauthenticated: a dead token
            # just burns the CLI's full retry budget per message. Keeping the notification file on
            # disk means it re-runs after the user re-authenticates — which restarts the agent, so
            # monitor_loop re-reads the dir and re-queues it. (Migrations regenerate on boot anyway.)
            if is_unauthenticated(state.provider_status):
                logger.client("Provider not authenticated; deferring message until re-auth")
                _consume_boot_turn(state, current)
                continue
            state.noninterruptible_turn_active = not current.interruptible
            state.in_flight_notification_paths = current.file_paths
            state.query_not_delivered = False
            process_task = asyncio.create_task(
                _run_one_turn(
                    current.text,
                    user=current.is_user,
                    is_notification=current.interruptible and not current.is_user,
                    state=state,
                    config=config,
                )
            )
            await _watch_queue_during_turn(process_task, queue=queue, pending=pending, state=state, config=config)
            await process_task
            state.noninterruptible_turn_active = False
            _consume_boot_turn(state, current)
            # Keep the file if the turn flipped auth to not_authenticated (converse detects a
            # terminal 401/402 mid-turn) or the query never reached the CLI (state.query_not_delivered):
            # like a deferred message above, either way it must re-run, on re-auth or on the next
            # restart. Operate on in_flight_notification_paths, not current.file_paths: an intentional
            # restart mid-turn already cleared and emptied it, so this stays a no-op instead of re-emitting.
            authenticated = state.provider_status is None or state.provider_status.state == ProviderAuthState.AUTHENTICATED
            if authenticated and not state.query_not_delivered:
                clear_notifications(state, state.in_flight_notification_paths)
            state.in_flight_notification_paths = []
            state.query_not_delivered = False
            process_task = None
    except asyncio.CancelledError:
        if process_task:
            await cancel_task(process_task)
        raise
    finally:
        state.noninterruptible_turn_active = False


# The one core-owned follow-up string: a fact only core can state (it ran /compact, so the prior
# conversation is now the summary at the top of context). Prepended to a follow-up ONLY when the
# compaction actually succeeded, so we never falsely claim a summary is above. "above" holds in
# both channels (live notification on the compacted session; boot greeting resuming it).
COMPACTION_ORIENTATION = "[Your context was just compacted; the summary is above.]"


def _followup_turn(followup: str, *, compacted_ok: bool) -> str:
    # Only claim the compaction happened if it did; otherwise deliver the caller's intent bare.
    return f"{COMPACTION_ORIENTATION}\n\n{followup}" if compacted_ok else followup


async def drain_compaction_request(*, state: vm.State, config: cfg.VestaConfig) -> None:
    """Drain a deferred compaction. Compact, then route the optional follow-up to the channel
    that survives a restart: a boot message when restarting (a live notification would race the
    SIGTERM), a live notification otherwise. Compaction failure is logged, not fatal: the
    follow-up is still delivered (without the false 'summary above' claim) and the restart still
    happens (resume works on the un-compacted session)."""
    pending = state.pending_compaction
    state.pending_compaction = None
    if state.client is None or pending is None:
        return
    logger.client(f"Compacting session (restart={pending.restart})")
    state.event_bus.set_state("thinking")
    state.compacting = True
    compacted_ok = True
    try:
        await compact_session(state=state, config=config, prompt=pending.prompt)
    except (*SDK_ERRORS, TimeoutError) as exc:
        compacted_ok = False
        logger.warning(f"compaction failed: {exc}")
    finally:
        state.compacting = False
        state.event_bus.set_state("idle")

    turn = _followup_turn(pending.followup, compacted_ok=compacted_ok) if pending.followup is not None else None
    deliver_live = not pending.restart
    if pending.restart:
        if turn is not None:
            # Persist before requesting the restart: vestad SIGTERMs us during request_restart(),
            # so there is no later moment to write it.
            state.persisted.pending_boot_message = turn
            await state_store.save_state_async(state.persisted, config)
        # vestad owns the restart and starts us back on the compacted session. If it is unreachable
        # we stay up on this session, so the boot channel is moot: clear it and fall back to the
        # live channel below instead of losing the follow-up.
        if not await vestad_client.request_restart(lifecycle.COMPACTION_RESTART):
            logger.warning("vestad unreachable for restart; continuing on the compacted session")
            if turn is not None:
                state.persisted.pending_boot_message = None
                await state_store.save_state_async(state.persisted, config)
            deliver_live = True
    if deliver_live and turn is not None:
        drop_core_notification(type_=TYPE_COMPACTION_FOLLOWUP, body=turn, config=config)


async def message_processor(queue: asyncio.Queue[vm.QueuedTurn], *, state: vm.State, config: cfg.VestaConfig) -> None:
    # An agent with no authenticated provider can't drive the model. It still boots and stays reachable
    # so vestad can deliver credentials over the API, but there is nothing to process here until sign-in
    # restarts the process with a provider applied — so idle instead of building an SDK client (which
    # requires a provider). Messages are deferred upstream while unauthenticated, so the queue stays empty.
    if state.provider_status is None or state.provider_status.state != ProviderAuthState.AUTHENTICATED:
        logger.client("No authenticated provider; idling until sign-in")
        await state.shutdown_event.wait()
        return
    logger.client("Creating new client session...")
    if isinstance(config.provider, cfg.OpenRouterConfig):
        if state.openrouter_max_tokens is None:
            real_window = await resolve_openrouter_max_tokens(config)
            if real_window:
                # OpenRouter reports this per model. A configured value is an optional user cap;
                # absent one, use the complete advertised window rather than a provider-wide guess.
                cap = config.provider.max_context_tokens or real_window
                state.openrouter_max_tokens = min(real_window, cap)
                capped = f" (model supports {real_window:,})" if real_window > state.openrouter_max_tokens else ""
                logger.startup(f"OpenRouter context window: {state.openrouter_max_tokens:,} tokens{capped}")
        if state.openrouter_proxy_url is None:
            await start_cache_proxy(config, state)
    elif isinstance(config.provider, cfg.OpenAIConfig):
        await start_codex_proxy(config, state)
    elif isinstance(config.provider, cfg.ClaudeConfig) and cfg.claude_token_held_by_gateway():
        await start_claude_relay(state)
    async with client_session(state=state, config=config):
        while not state.shutdown_event.is_set():
            try:
                turn = await asyncio.wait_for(queue.get(), timeout=1.0)
            except TimeoutError:
                # The one drain site for deferred compactions, on the idle tick rather than
                # after queue items: a compaction can be requested by a turn the processor
                # never ran (a delivered preempt executing as its own CLI turn calls
                # compact_context turnlessly), and /compact needs the whole session idle,
                # which the bus state tracks across turnless work too.
                if state.pending_compaction is not None and state.event_bus.state == "idle":
                    state.processor_busy = True
                    try:
                        await drain_compaction_request(state=state, config=config)
                    finally:
                        state.processor_busy = False
                continue

            state.processor_busy = True
            try:
                await _run_messages_with_preempts(turn, queue=queue, state=state, config=config)
            finally:
                state.processor_busy = False


# --- Proactive & dreamer ---


def _skill_file_mtime(skill: str, name: str, *, config: cfg.VestaConfig) -> dt.datetime | None:
    path = config.skills_dir / skill / name
    if not path.exists():
        return None
    return dt.datetime.fromtimestamp(path.stat().st_mtime)


def _changed_since(mtime: dt.datetime | None, since: dt.datetime | None) -> bool:
    return mtime is not None and (since is None or mtime > since)


def _read_nudge(skill: str, name: str) -> str:
    return f"Read `~/agent/skills/{skill}/{name}`, it has changed since last time."


def proactive_check_prompt(base: str, *, focus_mtime: dt.datetime | None, skill_mtime: dt.datetime | None, since: dt.datetime | None) -> str:
    """The check's prompt: the base plus a read nudge per skill file edited after the previous check
    (`since`). The first check after boot has no `since` and nudges focus.md alone; core only ever
    reads mtimes, never the files."""
    nudges: list[str] = []
    if _changed_since(focus_mtime, since):
        nudges.append(_read_nudge("proactive-check", "focus.md"))
    if since is not None and _changed_since(skill_mtime, since):
        nudges.append(_read_nudge("proactive-check", "SKILL.md"))
    return " ".join([base.rstrip(), *nudges])


def check_proactive_task(*, config: cfg.VestaConfig, since: dt.datetime | None) -> None:
    base = load_prompt("proactive_check", config)
    if not base:
        return
    logger.proactive(f"Running {config.proactive_check_interval}-minute check...")
    prompt = proactive_check_prompt(
        base,
        focus_mtime=_skill_file_mtime("proactive-check", "focus.md", config=config),
        skill_mtime=_skill_file_mtime("proactive-check", "SKILL.md", config=config),
        since=since,
    )
    drop_core_notification(type_=TYPE_PROACTIVE_CHECK, body=prompt, config=config)


DREAMER_CATCHUP_HOURS = 6
DREAMER_JITTER_MINUTES = 60


def _dream_delay(night: dt.date, *, config: cfg.VestaConfig) -> dt.timedelta:
    """Per-night start delay inside the configured hour, hashed from (agent name, night): stable
    across restarts and checks (a fresh random would keep moving the target), different each night
    and per agent, so dream restarts across a host never land on the same minute."""
    digest = hashlib.sha256(f"{config.agent_name}:{night.isoformat()}".encode()).digest()
    return dt.timedelta(minutes=int.from_bytes(digest[:4], "big") % DREAMER_JITTER_MINUTES)


def process_nightly_memory(*, state: vm.State, config: cfg.VestaConfig) -> None:
    """Drop a dream notification if this night's dream hasn't completed yet. Caller (`monitor_loop`)
    rate-limits this to once an hour and we bound retries to `DREAMER_CATCHUP_HOURS` after the
    configured hour, so a silent failure to call `mark_dreamer_complete` retries a few times but
    cannot preempt the agent for the rest of the day. Naming the file after its night makes a re-drop
    over a still-pending dream an overwrite rather than a second queued turn; once consumed the file
    is gone, so a later check inside the window recreates it."""
    if config.ephemeral or config.nightly_memory_hour is None:
        return
    # A brand-new agent has no history to curate; a catch-up dream firing inside the morning
    # window would compact + restart mid-onboarding. Wait until first-start has completed.
    if not state.persisted.first_start_done:
        return
    now = _now()
    # Circular window so a late hour (e.g. 22:00) still catches up past midnight.
    hours_since_start = (now.hour - config.nightly_memory_hour) % 24
    if hours_since_start >= DREAMER_CATCHUP_HOURS:
        return
    # The instant this night's window opened, and the one owner of which night this is. Checks land at
    # an arbitrary minute, so the hour is truncated to match the hour-granular window: an unaligned
    # boundary would read a completion earlier in the same hour as belonging to an older night.
    night_start = now.replace(minute=0, second=0, microsecond=0) - dt.timedelta(hours=hours_since_start)
    last = state.persisted.last_dreamer_run
    if last is not None and last >= night_start:
        return
    if now < night_start + _dream_delay(night_start.date(), config=config):
        return
    logger.dreamer("Nightly dreamer starting...")
    prompt = (load_prompt("nightly_dream", config) or "").rstrip()
    if _changed_since(_skill_file_mtime("dream", "SKILL.md", config=config), last):
        prompt = f"{prompt} {_read_nudge('dream', 'SKILL.md')}"
    name = f"{TYPE_NIGHTLY_DREAM}-{night_start.date().isoformat()}"
    drop_core_notification(type_=TYPE_NIGHTLY_DREAM, body=prompt, config=config, name=name)
    logger.dreamer("Dreamer notification dropped")


# --- Monitor loop ---


def _is_new_json(change: Change, path: str) -> bool:
    return change != Change.deleted and path.endswith(".json")


async def _notification_watcher(notify: asyncio.Event, *, notifications_dir: pl.Path, shutdown: asyncio.Event) -> None:
    """Watch the notifications directory for new .json files and signal the monitor loop.

    watchfiles SETS the stop_event it is handed when its watch thread is torn down, so we never pass the shared
    shutdown_event directly: any watcher exception would then flip shutdown_event and wedge the whole process
    silently. We hand awatch a local event and bridge the shared shutdown_event into it instead."""
    local_stop = asyncio.Event()

    async def _bridge() -> None:
        await shutdown.wait()
        local_stop.set()

    bridge_task = asyncio.create_task(_bridge())
    try:
        async for _ in awatch(notifications_dir, stop_event=local_stop, recursive=False, debounce=100, watch_filter=_is_new_json):
            notify.set()
    finally:
        bridge_task.cancel()


def _existing_paths(paths: set[str]) -> set[str]:
    """Prune paths whose files were processed and deleted; this is how the monitor knows a queued
    item completed, preventing unbounded set growth."""
    return {p for p in paths if pl.Path(p).exists()}


async def _scan_notifications(
    *,
    queue: asyncio.Queue[vm.QueuedTurn],
    queued_paths: set[str],
    state: vm.State,
    config: cfg.VestaConfig,
) -> list[Notification]:
    """One monitor tick's notification intake: load the files, decide each fresh notification's
    disposition, emit its history event, trash or queue it, and return the newly snoozed ones.
    Adds queued/snoozed file paths to `queued_paths` in place so kept files never re-emit."""
    notifications = await load_notifications(config=config)
    rules = await asyncio.to_thread(cfg.load_notification_rules)
    fresh = [n for n in notifications if not n.file_path or n.file_path not in queued_paths]
    decisions = [(n, _notif_disposition(n, rules)) for n in fresh]
    interrupt_notifs = [n for n, disposition in decisions if disposition == "interrupt"]
    new_snoozed = [n for n, disposition in decisions if disposition == "snooze"]
    trashed = [n for n, disposition in decisions if disposition == "trash"]

    # Emit each genuinely-new notification to the bus exactly once, enriched with structured
    # facets + the effective disposition for the history view. load_notifications re-reads every
    # file each tick, so files kept on disk (e.g. deferred while unauthenticated) must not
    # re-emit — that was the notification storm.
    for notif, disposition in decisions:
        state.event_bus.emit(
            {
                "type": "notification",
                "source": notif.source,
                "summary": notif.format_for_display(),
                "notif_type": notif.type,
                "sender": notification_interrupt_policy.notif_sender(notif) or "",
                "fields": notification_interrupt_policy.notif_facet_fields(notif),
                "decided": disposition,
                "notif_id": pl.Path(notif.file_path).stem if notif.file_path else "",
            }
        )

    # Trashed notifications are recorded in history above but never reach the agent: move the
    # files out of the active dir (recoverable, and so they never re-emit) and create no turn.
    # They are resolved the moment they arrive, so clear each one's pending marker right away —
    # the arrival emit carried a notif_id, and without a matching notification_cleared the
    # history view would show a trashed notification pending forever.
    if trashed:
        await trash_notification_files(trashed, trash_dir=config.notif_trash_dir)
        for notif in trashed:
            if notif.file_path:
                state.event_bus.emit({"type": "notification_cleared", "notif_id": pl.Path(notif.file_path).stem})

    queued_paths.update(n.file_path for n, disposition in decisions if disposition != "trash" and n.file_path)

    if interrupt_notifs:
        await process_batch(interrupt_notifs, queue=queue, disposition="interrupt")
    return new_snoozed


async def monitor_loop(queue: asyncio.Queue[vm.QueuedTurn], *, state: vm.State, config: cfg.VestaConfig) -> None:
    boot_at = _now()
    # None until the first check after boot: that check re-reads its focus whatever the file's mtime.
    last_proactive: dt.datetime | None = None
    # Log a busy-deferral once per due window, not every 2s tick while the agent stays busy.
    proactive_defer_logged = False
    # Init one hour back so the first dreamer check runs on the first tick after boot.
    last_dreamer_check = _now() - dt.timedelta(hours=1)
    pending_snoozed: list[Notification] = []
    idle_since: dt.datetime | None = None
    # Files sent to the queue but not yet processed (and thus not yet deleted from disk).
    # Trimmed each tick to the paths that still exist; prevents re-queueing mid-compaction.
    queued_paths: set[str] = set()
    notify = asyncio.Event()

    watcher_task = asyncio.create_task(_notification_watcher(notify, notifications_dir=config.notifications_dir, shutdown=state.shutdown_event))

    try:
        while not state.shutdown_event.is_set():
            # Wait for either a file change or the periodic tick
            with contextlib.suppress(TimeoutError):
                await asyncio.wait_for(notify.wait(), timeout=config.monitor_tick_interval)
            notify.clear()

            if state.shutdown_event.is_set():
                break

            now = _now()

            proactive_due_from = boot_at if last_proactive is None else last_proactive
            if config.proactive_check_interval and (now - proactive_due_from).total_seconds() >= config.proactive_check_interval * 60:
                if state.processor_busy or not queue.empty():
                    if not proactive_defer_logged:
                        logger.debug("Proactive check deferred: agent busy, will run when idle")
                        proactive_defer_logged = True
                else:
                    check_proactive_task(config=config, since=last_proactive)
                    last_proactive = now
                    proactive_defer_logged = False

            if (now - last_dreamer_check).total_seconds() >= 3600:
                process_nightly_memory(state=state, config=config)
                last_dreamer_check = now

            queued_paths = _existing_paths(queued_paths)
            pending_snoozed.extend(await _scan_notifications(queue=queue, queued_paths=queued_paths, state=state, config=config))

            # Track how long the agent has been continuously idle; micro-gaps shorter than the
            # grace never qualify, so a brief breather between turns doesn't flush the snoozed batch.
            if state.event_bus.state == "idle":
                if idle_since is None:
                    idle_since = now
            else:
                idle_since = None

            if pending_snoozed and idle_since is not None and (now - idle_since).total_seconds() >= config.notif_snooze_idle_grace_seconds:
                await process_batch(pending_snoozed, queue=queue, disposition="snooze")
                pending_snoozed = []
    finally:
        await cancel_task(watcher_task)
