"""The loopback OAuth redirect handler keeps the first captured code."""

import io

import pytest
from email_client.auth import _RedirectHandler


def _hit(path: str) -> bytes:
    handler = _RedirectHandler.__new__(_RedirectHandler)
    handler.path = path
    handler.request_version = "HTTP/1.1"
    handler.requestline = f"GET {path} HTTP/1.1"
    handler.command = "GET"
    handler.wfile = io.BytesIO()
    handler.do_GET()
    return handler.wfile.getvalue()


@pytest.fixture(autouse=True)
def _reset_capture():
    _RedirectHandler.captured = None
    yield
    _RedirectHandler.captured = None


def test_later_error_redirect_keeps_first_code():
    _hit("/?code=good&state=s1")
    body = _hit("/?error=access_denied&state=s1")
    assert _RedirectHandler.captured == {"code": "good", "state": "s1", "error": None}
    assert b"auth complete" in body


def test_error_then_code_takes_the_code():
    _hit("/?error=access_denied&state=s1")
    _hit("/?code=good&state=s1")
    assert _RedirectHandler.captured["code"] == "good"


def test_unrelated_request_does_not_capture():
    _hit("/favicon.ico")
    assert _RedirectHandler.captured is None
