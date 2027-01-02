"""The identity endpoint must never be able to hold a caller forever."""

import socket
import threading

import pytest
import requests
from microsoft_cli import auth


def test_a_silent_identity_endpoint_times_out_instead_of_hanging(tmp_path, monkeypatch):
    server = socket.socket()
    server.bind(("127.0.0.1", 0))
    server.listen(8)
    port = server.getsockname()[1]
    connect = socket.create_connection
    monkeypatch.setattr("urllib3.util.connection.create_connection", lambda _address, *args, **_kwargs: connect(("127.0.0.1", port), *args[:1]))
    monkeypatch.setattr(auth, "_IDENTITY_TIMEOUT_SECONDS", 0.2, raising=False)
    # Without a timeout only this reset ends the wait, so a regression fails instead of hanging the suite.
    reset = threading.Timer(5, server.close)
    reset.start()
    try:
        with pytest.raises(requests.exceptions.RequestException, match="timed out"):
            auth.get_app(tmp_path / "cache.bin", client_id="11111111-1111-1111-1111-111111111111")
    finally:
        reset.cancel()
        server.close()
