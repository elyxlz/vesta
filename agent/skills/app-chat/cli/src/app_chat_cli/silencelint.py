"""Silence lint: refuse a send that would be another turn spoken into an unanswered chat.

"Stop after three unanswered messages" is a rule an agent only has to remember, and it keeps
regressing into a fourth, fifth and sixth turn while the user is away. Checking at send time,
where every send passes through, makes it structural.

A TURN is a contiguous burst of the agent's messages with no user message between them and no
internal gap over ``TURN_GAP_SECS``, so a multi-bubble reply is one turn, not several. Any user
message resets the run. The single bypass is ``--silence-ok "<why it cannot wait>"``.
"""

import datetime as dt
import pathlib as pl
import sqlite3

MAX_UNANSWERED_TURNS = 3
TURN_GAP_SECS = 90
_SCAN_ROWS = 200


def count_unanswered_turns(events: list[tuple[str, str]], gap_secs: float = TURN_GAP_SECS) -> int:
    """Agent turns since the last user message. `events` is (ts, type) newest first, type 'chat'
    (agent) or 'user'."""
    turns = 0
    newer: dt.datetime | None = None
    for ts, kind in events:
        if kind == "user":
            break
        when = dt.datetime.fromisoformat(ts)
        if newer is None or (newer - when).total_seconds() > gap_secs:
            turns += 1
        newer = when
    return turns


def unanswered_turns(db_path: pl.Path) -> int | None:
    """The live run from the store, read-only. None when the store cannot be read, so a broken
    probe never blocks a send."""
    if not db_path.exists():
        return None
    try:
        conn = sqlite3.connect(f"file:{db_path}?mode=ro", uri=True, timeout=5)
        try:
            rows = conn.execute(
                "SELECT ts, json_extract(data, '$.type') FROM events "
                "WHERE json_extract(data, '$.type') IN ('chat', 'user') ORDER BY id DESC LIMIT ?",
                (_SCAN_ROWS,),
            ).fetchall()
        finally:
            conn.close()
        return count_unanswered_turns(rows)
    except (sqlite3.Error, ValueError, TypeError):
        return None


def silence_lint_reason(db_path: pl.Path) -> str | None:
    run = unanswered_turns(db_path)
    if run is None or run < MAX_UNANSWERED_TURNS:
        return None
    return (
        f"silence lint: {run} turns already sent since the user's last message (limit {MAX_UNANSWERED_TURNS}). "
        "Hold it until they answer, or fold it into the next reply. Only if it cannot wait (their own deadline, "
        'a blocker, a correction to something they may act on), re-send with --silence-ok "<why it cannot wait>"'
    )
