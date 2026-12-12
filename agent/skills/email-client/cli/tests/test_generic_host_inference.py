"""account_profile() backfills the IMAP/SMTP host for a hostless profile.

When an account is saved under the ``generic`` provider (which has no host
defaults) but its email address is on a domain we recognise, the resolved
profile should borrow just the host/port from the detected provider so an
app-password account on e.g. Gmail works without hand-editing ``imap_host``.
The auth strategy and stored credentials must be left untouched, unknown
domains must not be inferred, and an explicit per-account host must still win.

The imap module imports imap_tools; we stub it so the module imports without that
dependency.
"""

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
from email_client import imap as imap_client


def _patch(monkeypatch, cfg, tok=None):
    monkeypatch.setattr(imap_client, "load_config", lambda _a: cfg)
    monkeypatch.setattr(imap_client, "load_token", lambda _a: tok)


def test_generic_known_domain_infers_host(monkeypatch):
    _patch(monkeypatch, {"user": "someone@gmail.com", "provider": "generic"})
    name, profile = imap_client.account_profile("x")
    assert name == "generic"
    assert profile.get("imap_host") == "imap.gmail.com"
    assert profile.get("smtp_host") == "smtp.gmail.com"
    # The generic provider authenticates with an app password; inference must
    # not switch that to OAuth.
    assert profile.get("auth_strategy") == "app-password"


def test_generic_unknown_domain_stays_hostless(monkeypatch):
    _patch(monkeypatch, {"user": "me@my-corp-vanity.example", "provider": "generic"})
    _name, profile = imap_client.account_profile("y")
    assert not profile.get("imap_host")


def test_explicit_config_host_wins(monkeypatch):
    _patch(
        monkeypatch,
        {
            "user": "someone@gmail.com",
            "provider": "generic",
            "imap_host": "imap.custom.example",
        },
    )
    _name, profile = imap_client.account_profile("z")
    assert profile.get("imap_host") == "imap.custom.example"


def test_generic_aruba_pec_infers_implicit_tls_hosts(monkeypatch):
    _patch(monkeypatch, {"user": "someone@pec.it", "provider": "generic"})
    _name, profile = imap_client.account_profile("pec")
    assert profile.get("imap_host") == "imaps.pec.aruba.it"
    assert profile.get("imap_port") == 993
    assert profile.get("smtp_host") == "smtps.pec.aruba.it"
    assert profile.get("smtp_port") == 465
    assert profile.get("auth_strategy") == "app-password"


def test_generic_tiscali_infers_implicit_tls_hosts(monkeypatch):
    _patch(monkeypatch, {"user": "someone@tiscali.it", "provider": "generic"})
    _name, profile = imap_client.account_profile("tiscali")
    assert profile.get("imap_host") == "imap.tiscali.it"
    assert profile.get("imap_port") == 993
    assert profile.get("smtp_host") == "smtp.tiscali.it"
    assert profile.get("smtp_port") == 465
    assert profile.get("auth_strategy") == "app-password"


def test_explicit_config_host_wins_over_italian_domain(monkeypatch):
    _patch(
        monkeypatch,
        {"user": "someone@pec.it", "provider": "generic", "imap_host": "imap.custom.example"},
    )
    _name, profile = imap_client.account_profile("pec2")
    assert profile.get("imap_host") == "imap.custom.example"


class _FakeSMTP:
    def __init__(self, kind, calls):
        self.kind = kind
        self.calls = calls

    def __call__(self, host, port):
        self.calls.append((self.kind, host, port))
        return self

    def ehlo(self):
        pass

    def starttls(self):
        self.calls.append(("starttls",))

    def login(self, *_a):
        pass

    def send_message(self, _msg):
        pass

    def quit(self):
        pass


def _deliver(monkeypatch, port):
    from email.message import EmailMessage

    from email_client import smtp as smtp_client

    calls = []
    monkeypatch.setattr(smtp_client.smtplib, "SMTP", _FakeSMTP("plain", calls))
    monkeypatch.setattr(smtp_client.smtplib, "SMTP_SSL", _FakeSMTP("ssl", calls))
    monkeypatch.setattr(smtp_client, "get_app_password", lambda _a: "pw")
    profile = {"auth_strategy": "app-password", "smtp_starttls": True}
    smtp_client._smtp_deliver("acct", profile, "u@example.org", "smtp.example.org", port, EmailMessage())
    return calls


def test_smtp_port_465_uses_implicit_tls(monkeypatch):
    assert _deliver(monkeypatch, 465) == [("ssl", "smtp.example.org", 465)]


def test_smtp_port_587_upgrades_with_starttls(monkeypatch):
    assert _deliver(monkeypatch, 587) == [("plain", "smtp.example.org", 587), ("starttls",)]
