"""auth add persists env host overrides into the account's config.json.

Later commands run without the EMAIL_CLIENT_* env vars, so a generic IMAP
account registered with EMAIL_CLIENT_HOST must keep that host in its config,
or every command fails with "no IMAP host configured".

The imap module imports imap_tools; we stub it so the module imports without that
dependency.
"""

import json
import sys
import types


def _install_imap_tools_stub():
    if "imap_tools" not in sys.modules:
        it = types.ModuleType("imap_tools")

        def _and(*_a, **_k):
            return None

        class MailBox:
            def __init__(self, *_a, **_k):
                pass

        class MailMessageFlags:
            DRAFT = "\\Draft"
            SEEN = "\\Seen"
            ANSWERED = "\\Answered"

        class MailboxUidsError(Exception):
            pass

        it.AND = _and
        it.MailBox = MailBox
        it.MailMessageFlags = MailMessageFlags
        it.MailboxUidsError = MailboxUidsError
        sys.modules["imap_tools"] = it


_install_imap_tools_stub()
from email_client import auth


def _run_add(monkeypatch, tmp_path, env):
    monkeypatch.setenv("EMAIL_CLIENT_DIR", str(tmp_path))
    for k in ("EMAIL_CLIENT_HOST", "EMAIL_CLIENT_SMTP_HOST", "EMAIL_CLIENT_SMTP_PORT", "EMAIL_CLIENT_USER"):
        monkeypatch.delenv(k, raising=False)
    for k, v in env.items():
        monkeypatch.setenv(k, v)
    monkeypatch.setattr(
        auth,
        "auth_app_password",
        lambda provider, _profile, user: {"provider": provider, "user": user, "password": "not-a-real-secret"},
    )
    auth.run_add("x", user="info@example.it", provider="generic")
    return json.loads((tmp_path / "accounts" / "x" / "config.json").read_text())


def test_env_host_overrides_are_saved(monkeypatch, tmp_path):
    cfg = _run_add(
        monkeypatch,
        tmp_path,
        {
            "EMAIL_CLIENT_HOST": "imap.example.it",
            "EMAIL_CLIENT_SMTP_HOST": "smtp.example.it",
            "EMAIL_CLIENT_SMTP_PORT": "465",
        },
    )
    assert cfg == {
        "user": "info@example.it",
        "provider": "generic",
        "imap_host": "imap.example.it",
        "smtp_host": "smtp.example.it",
        "smtp_port": 465,
    }


def test_no_env_overrides_saves_only_user_and_provider(monkeypatch, tmp_path):
    cfg = _run_add(monkeypatch, tmp_path, {})
    assert cfg == {"user": "info@example.it", "provider": "generic"}
