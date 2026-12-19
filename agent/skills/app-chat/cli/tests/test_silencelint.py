import argparse
import json

import pytest
from app_chat_cli import commands
from app_chat_cli.silencelint import count_unanswered_turns, silence_lint_reason
from app_chat_cli.store import Store, StoredEvent, store_path


def _events(*rows: tuple[str, str]) -> list[tuple[str, str]]:
    """Rows oldest first, returned newest first the way the store is scanned."""
    return list(reversed(rows))


def test_a_multi_bubble_burst_is_one_turn():
    rows = _events(("2026-01-01T10:00:00", "user"), ("2026-01-01T10:01:00", "chat"), ("2026-01-01T10:01:03", "chat"))
    assert count_unanswered_turns(rows) == 1


def test_bursts_split_by_a_long_gap_are_separate_turns():
    rows = _events(
        ("2026-01-01T10:00:00", "user"),
        ("2026-01-01T10:01:00", "chat"),
        ("2026-01-01T11:00:00", "chat"),
        ("2026-01-01T12:00:00", "chat"),
        ("2026-01-01T12:00:02", "chat"),
    )
    assert count_unanswered_turns(rows) == 3


def test_a_user_message_resets_the_run():
    rows = _events(
        ("2026-01-01T09:00:00", "chat"),
        ("2026-01-01T10:00:00", "chat"),
        ("2026-01-01T11:00:00", "user"),
        ("2026-01-01T11:01:00", "chat"),
    )
    assert count_unanswered_turns(rows) == 1
    assert count_unanswered_turns(_events(("2026-01-01T10:00:00", "chat"), ("2026-01-01T10:05:00", "user"))) == 0


def _seed(data_dir, kinds_and_times):
    store = Store(store_path(data_dir))
    for kind, ts in kinds_and_times:
        store.append(StoredEvent(ts=ts, type=kind, text="x"))
    store.close()


_THREE_UNANSWERED = [
    ("user", "2026-01-01T08:00:00"),
    ("chat", "2026-01-01T09:00:00"),
    ("chat", "2026-01-01T10:00:00"),
    ("chat", "2026-01-01T11:00:00"),
]


def test_reason_fires_at_the_limit_and_not_below(tmp_path):
    _seed(tmp_path, _THREE_UNANSWERED[:3])
    assert silence_lint_reason(store_path(tmp_path)) is None
    _seed(tmp_path, _THREE_UNANSWERED[3:])
    assert "silence lint: 3 turns" in (silence_lint_reason(store_path(tmp_path)) or "")


def test_missing_or_unreadable_store_never_blocks(tmp_path):
    assert silence_lint_reason(store_path(tmp_path)) is None
    store_path(tmp_path).write_text("not a database")
    assert silence_lint_reason(store_path(tmp_path)) is None


def _send_args(tmp_path, **overrides):
    sock = tmp_path / "app-chat.sock"
    sock.touch()
    defaults = {"message": ["hey"], "socket": str(sock), "longform": False, "attach": [], "gap": 0, "silence_ok": None}
    defaults.update(overrides)
    return argparse.Namespace(**defaults)


def _fake_socket(monkeypatch):
    sent: list[str] = []

    async def fake_send(sock_path, message, attach):
        sent.append(message)
        return {"ok": True, "message": message, "id": len(sent)}

    monkeypatch.setattr(commands, "_send_via_socket", fake_send)
    return sent


def test_cmd_send_refuses_a_fourth_unanswered_turn(tmp_path, monkeypatch, capsys):
    sent = _fake_socket(monkeypatch)
    _seed(tmp_path, _THREE_UNANSWERED)

    with pytest.raises(SystemExit):
        commands.cmd_send(_send_args(tmp_path))
    assert "silence lint" in json.loads(capsys.readouterr().err)["error"]
    assert sent == []


def test_cmd_send_silence_ok_bypasses_and_must_carry_a_reason(tmp_path, monkeypatch, capsys):
    sent = _fake_socket(monkeypatch)
    _seed(tmp_path, _THREE_UNANSWERED)

    with pytest.raises(SystemExit):
        commands.cmd_send(_send_args(tmp_path, silence_ok="  "))
    assert "--silence-ok" in json.loads(capsys.readouterr().err)["error"]

    commands.cmd_send(_send_args(tmp_path, silence_ok="their deadline is in an hour"))
    assert sent == ["hey"]
