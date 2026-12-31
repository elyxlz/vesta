"""Vesta main entry point and orchestration."""

import asyncio
import os
import signal
import sys
import time
import types
import typing as tp

from rich import print_json

from . import config as cfg
from . import lifecycle, logger, state_store
from . import models as vm
from .api import start_ws_server
from .claude_runtime import ensure_claude_code_version, reconcile_claude_runtime
from .diagnostics import format_crash_detail
from .events import EventBus
from .loops import (
    greeting_turn,
    message_processor,
    monitor_loop,
)
from .migrations import after_sync_migration_turns, before_sync_migration_turns
from .provider import derive_status, enforce_active_credentials
from .upstream_sync import upstream_sync_turn, vesta_version


def _make_signal_handler(state: vm.State, *, allow_force_exit: bool = False) -> tp.Callable[[int, types.FrameType | None], None]:
    def handler(signum: int, _frame: types.FrameType | None) -> None:
        sig_name = signal.Signals(signum).name
        state.shutdown_count += 1
        if state.shutdown_count == 1:
            # Logged here rather than left to the shutdown path below: if the unwind hangs, this is
            # the only evidence the signal ever arrived.
            logger.shutdown(f"received {sig_name}, graceful shutdown")
            state.graceful_shutdown.set()
        elif allow_force_exit and state.shutdown_count > 2:
            logger.shutdown(f"received {sig_name} x{state.shutdown_count}, force exit")
            os._exit(0)
        else:
            logger.shutdown(f"received {sig_name} x{state.shutdown_count}, immediate shutdown")
            state.shutdown_event.set()

    return handler


def handle_processor_done(task: asyncio.Task[None], *, name: str, state: vm.State, config: cfg.VestaConfig) -> None:
    """Set restart_reason + graceful_shutdown on unexpected termination so the agent never wedges silently."""
    if state.graceful_shutdown.is_set():
        return
    if task.cancelled():
        logger.error(f"{name} cancelled unexpectedly, restarting")
        state.persisted.last_restart_reason = f"crash: the {name} was cancelled unexpectedly"
    else:
        exc = task.exception()
        if exc is not None:
            exit_code, stderr_tail = format_crash_detail(exc, state.stderr_buffer)
            logger.error(f"{name} crashed: {type(exc).__name__}: {exc} | exit_code={exit_code}\nRecent stderr:\n{stderr_tail}")
            state.persisted.last_restart_reason = f"crash: {type(exc).__name__}: {exc}"
        else:
            logger.error(f"{name} exited without error, restarting")
            state.persisted.last_restart_reason = f"crash: the {name} exited silently"
    state_store.save_state(state.persisted, config)
    state.graceful_shutdown.set()


async def run_vesta(
    config: cfg.VestaConfig,
    *,
    state: vm.State,
    first_start: bool = False,
    restart_reason: lifecycle.RestartReason | None = None,
    config_issues: list[str] | None = None,
) -> bool:
    """Run the agent until shutdown. Returns whether the agent is exiting because it crashed, so the
    entry point can exit non-zero and let Docker's on-failure policy recover it (intentional
    restarts/stops are vestad-driven and return False)."""
    signal.signal(signal.SIGHUP, signal.SIG_IGN)
    signal.signal(signal.SIGINT, _make_signal_handler(state, allow_force_exit=True))
    signal.signal(signal.SIGTERM, _make_signal_handler(state))
    restart_reason = restart_reason or lifecycle.CLEAN_RESTART

    logger.init(f"{config.agent_name.upper()} started")

    message_queue: asyncio.Queue[vm.QueuedTurn] = asyncio.Queue()

    # Boot-time control-flow runs as boot turns: enqueued first (before the processor/input/monitor
    # tasks start) and processed in order before other work, so the agent converges and orients
    # first. Migrations may opt into interruptible batches; every other boot turn is non-interruptible.
    boot_turns = collect_boot_turns(
        state=state,
        config=config,
        config_issues=config_issues or [],
        agent_message=restart_reason.agent_message,
        first_start=first_start,
    )
    # Counted before the WS server binds, so GET /status never reports a boot complete that hasn't
    # started. Only the non-interruptible turns count: once they are done the agent is preemptible.
    state.boot_turns_pending = sum(1 for turn in boot_turns if not turn.interruptible)
    for turn in boot_turns:
        await message_queue.put(turn)

    # Bind the HTTP/WS server on every boot, including first start. vestad reaches
    # GET/PUT /config over this port to read auth state and deliver credentials, so a
    # fresh unauthenticated agent must be reachable before the birth
    # conversation (which itself needs a provider) can run.
    state.ws_runner = await start_ws_server(state.event_bus, config, state)
    logger.init(f"WebSocket server started on port {config.ws_port}")

    processor_task = asyncio.create_task(message_processor(message_queue, state=state, config=config))
    processor_task.add_done_callback(lambda t: handle_processor_done(t, name="message processor", state=state, config=config))

    monitor_task = asyncio.create_task(monitor_loop(message_queue, state=state, config=config))
    monitor_task.add_done_callback(lambda t: handle_processor_done(t, name="notification monitor", state=state, config=config))

    tasks = [processor_task, monitor_task]

    try:
        await state.graceful_shutdown.wait()
    except (KeyboardInterrupt, asyncio.CancelledError):
        state.shutdown_event.set()

    state.shutdown_event.set()

    # A crash (set by the processor/loop error handlers) must exit non-zero so Docker's on-failure
    # policy recovers us. Intentional restarts/stops are driven by vestad (docker restart/stop) and
    # a SIGTERM-driven shutdown carries no crash reason, so those exit 0 — vestad starts us back, or
    # leaves us down. Capture intent before the clean-restart default below overwrites a blank reason.
    crashed = lifecycle.is_crash(state.persisted.last_restart_reason)
    # vestad drops a terse reason into the shutdown inbox just before SIGTERM; a reason this process
    # recorded itself (a crash, a tool-driven restart) is the more specific story, so it wins.
    handed_in = state_store.take_pending_shutdown_reason(config)
    reason = state.persisted.last_restart_reason or handed_in or lifecycle.CLEAN_RESTART.log_reason
    logger.shutdown(f"Shutting down ({reason})")
    if not state.persisted.last_restart_reason:
        state.persisted.last_restart_reason = lifecycle.CLEAN_RESTART.log_reason
        state_store.save_state(state.persisted, config)

    for task in tasks:
        task.cancel()

    _, pending = await asyncio.wait(tasks, timeout=5)
    if pending:
        logger.shutdown("Shutdown timed out (SDK cleanup hung), forcing exit")
        os._exit(1)
    if state.ws_runner is not None:
        await state.ws_runner.cleanup()
    if state.cache_proxy_runner is not None:
        await state.cache_proxy_runner.cleanup()
    if state.claude_relay_runner is not None:
        await state.claude_relay_runner.cleanup()
    state.event_bus.close()
    logger.shutdown("sweet dreams!")
    return crashed


def config_issues_turn(issues: list[str]) -> str | None:
    """Surface config vars that failed validation: log them and return a boot-turn body telling the
    agent to flag the bad values to the user (the agent ran with defaults), or None when clean."""
    if not issues:
        return None
    for issue in issues:
        logger.error(f"Invalid config, using default: {issue}")
    return (
        "Some configuration env vars failed to validate and were reverted to their defaults. "
        "Let the user know so they can fix the values in ~/.bashrc and run restart_vesta:\n" + "\n".join(f"- {issue}" for issue in issues)
    )


def collect_boot_turns(
    *, state: vm.State, config: cfg.VestaConfig, config_issues: list[str], agent_message: str, first_start: bool
) -> list[vm.QueuedTurn]:
    """Boot-time control-flow as ordered prompt bodies: before-sync migrations as a boot barrier;
    otherwise upstream sync, after-sync migrations, config issues, and the greeting last —
    converge first, orient and reach out last. Each is delivered as a boot turn (immediate,
    non-interruptible), not a notification.

    Any pending before-sync migration excludes sync and after-sync migrations from this boot. The
    before-sync batch restarts after marking progress, so the next boot retries that phase or
    proceeds to sync. When sync merges changes, its own restart naturally leaves the still-unmarked
    after-sync migrations for the next boot.

    Daemons come up last, at the greeting's restart turn (it runs the restart skill),
    so they never start against a daemon list the sync or a migration is about to rewrite. The
    greeting is appended every boot, before it is known whether this boot restarts: a boot that
    settles (no-op sync, a migration batch that does not restart, a plain restart) ends on it and
    brings daemons up, while a boot that restarts mid-converge (sync merge, before-sync barrier)
    abandons the still-queued greeting and the next boot re-queues it. Daemons therefore stay down
    for the whole converge, by design, and come up once on the boot that finally settles."""
    turns: list[vm.QueuedTurn] = []
    before_sync_turns = before_sync_migration_turns(state=state, config=config, first_start=first_start)
    if before_sync_turns:
        turns.extend(before_sync_turns)
    else:
        sync_turn = upstream_sync_turn(config=config, first_start=first_start)
        if sync_turn is not None:
            turns.append(vm.QueuedTurn(sync_turn, False, [], interruptible=False))
        turns.extend(after_sync_migration_turns(state=state, config=config, first_start=first_start))
    config_turn = config_issues_turn(config_issues)
    if config_turn is not None:
        turns.append(vm.QueuedTurn(config_turn, False, [], interruptible=False))
    greeting = greeting_turn(config=config, state=state, agent_message=agent_message, first_start=first_start)
    if greeting is not None:
        turns.append(vm.QueuedTurn(greeting, False, [], interruptible=False))
    return turns


def _consume_restart_reason(
    state: vm.State,
    config: cfg.VestaConfig,
    *,
    first_start: bool,
) -> lifecycle.RestartReason:
    """Return the reason to log for this boot and clear it from persisted state. On a never-run agent
    the absence of a stored reason is innocent; report FIRST_START instead of a misleading crash
    label."""
    # A backup/rebuild snapshot can capture the shutdown inbox if the old process was force-killed
    # before its signal handler drained it. It is never valid after boot, so discard it first.
    state_store.take_pending_shutdown_reason(config)
    # Drain the boot inbox on every boot, including first start: a file left behind would fire stale
    # on some later, unrelated boot.
    pending = state_store.take_pending_reason(config)
    if first_start:
        return lifecycle.FIRST_START
    stored = state.persisted.last_restart_reason
    if pending is not None and not lifecycle.is_crash(stored):
        # An external actor (vestad export/import/mounts/manual restart) handed in a reason for this boot.
        # It overrides the clean-restart placeholder the prior run persisted on its way down, but
        # never a recorded crash: the crash detail is the more important story to surface.
        reason = pending
    else:
        reason = lifecycle.from_legacy(stored) if stored else lifecycle.CRASH_RESTART
    state.persisted.last_restart_reason = None
    state_store.save_state(state.persisted, config)
    return reason


def init_state(*, config: cfg.VestaConfig) -> vm.State:
    persisted = state_store.load_state(config)
    if persisted.session_id:
        logger.init(f"Resuming session {persisted.session_id[:16]}...")
    event_bus = EventBus(data_dir=config.data_dir)
    provider_status = derive_status(config)
    logger.init(f"Provider: {provider_status.kind} ({provider_status.state.value})")
    return vm.State(persisted=persisted, event_bus=event_bus, provider_status=provider_status)


def _log_startup_reason(reason: lifecycle.RestartReason, *, first_start: bool) -> None:
    label = "Startup reason" if first_start else "Restart reason"
    logger.startup(f"{label}: {reason.log_reason}")


async def async_main() -> bool:
    config, config_issues = cfg.load_config()
    # Apply the configured timezone to the process once, here at the entry point, so every consumer
    # (shell `date`, calendar/reminders skills, tasks' tzlocal) inherits it. Config is inert data:
    # a PUT /config timezone change applies on the next restart, never mid-request.
    os.environ["TZ"] = config.timezone
    time.tzset()

    for path in [config.agent_dir, config.notifications_dir, config.logs_dir, config.data_dir, config.dreamer_dir]:
        path.mkdir(parents=True, exist_ok=True)

    reconcile_claude_runtime(config)
    logger.init("Config:")
    print_json(data=config.model_dump(mode="json"))

    # seed_context (one-shot setup notes) is delivered through the config store; materialize it to the
    # file the first-wake prompt reads. Only when absent, so a re-delivery never clobbers notes the
    # agent already consumed.
    seed_path = config.data_dir / "seed-context.md"
    if config.seed_context and not seed_path.exists():
        seed_path.write_text(config.seed_context)

    logger.setup(config.logs_dir, log_level=config.log_level)
    logger.init(f"{config.agent_name} starting on vesta v{vesta_version(config)}")
    await ensure_claude_code_version(config.agent_dir / "core")
    # A previous harness may have refreshed its token after sign-in but before vestad stopped it.
    # Boot is the final enforcement point; the helper cross-checks the raw store before deleting.
    enforce_active_credentials(config)

    initial_state = init_state(config=config)
    first_start = not initial_state.persisted.first_start_done
    restart_reason = _consume_restart_reason(initial_state, config, first_start=first_start)
    logger.init("Starting main loop...")
    _log_startup_reason(restart_reason, first_start=first_start)
    return await run_vesta(config, state=initial_state, first_start=first_start, restart_reason=restart_reason, config_issues=config_issues)


def main() -> None:
    crashed = False
    try:
        crashed = asyncio.run(async_main())
    except KeyboardInterrupt:
        pass
    except Exception:
        logger.exception("Fatal error")
        crashed = True
    # Exit non-zero on a crash so Docker's on-failure policy restarts the container; a clean or
    # vestad-driven shutdown exits 0 (the container stays down unless vestad starts it back).
    if crashed:
        sys.exit(1)


if __name__ == "__main__":
    main()
