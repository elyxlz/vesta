"""The loopback relay between the Claude CLI and vestad, used while the gateway holds the Claude
sign-in. The stand-in for vestad is a real TLS server with a self-signed certificate."""

import asyncio
import contextlib
import dataclasses as dc
import json
import ssl
import time

import aiohttp
import pytest
from aiohttp import web
from https_stub import self_signed

import core.config as cfg
import core.models as vm
from core import claude_models, loops, provider
from core.claude_relay import start_claude_relay
from core.client import build_client_options
from core.config import ClaudeConfig

_TOKEN = "agent-token"
_CHUNKS = 3_000


def _credentials(token: str) -> str:
    return json.dumps({"claudeAiOauth": {"accessToken": token, "expiresAt": int(time.time() * 1000) + 3_600_000}})


@pytest.fixture
def credentials(tmp_path, monkeypatch):
    path = tmp_path / "home" / ".credentials.json"
    path.parent.mkdir()
    monkeypatch.setattr(cfg, "CREDENTIALS_PATH", path)
    monkeypatch.setattr(provider, "CREDENTIALS_PATH", path)
    return path


@dc.dataclass
class _Vestad:
    requests: list[tuple[str, str, dict[str, str], bytes]]
    dropped: asyncio.Event


async def _answer(request: web.Request) -> web.StreamResponse:
    vestad: _Vestad = request.app["vestad"]
    body = await request.read()
    vestad.requests.append((request.method, request.raw_path, dict(request.headers), body))
    kind = request.headers["x-kind"] if "x-kind" in request.headers else "json"
    if kind == "limited":
        return web.Response(status=429, headers={"retry-after": "60", "anthropic-ratelimit-unified-status": "rejected"}, text="slow down")
    if kind == "json":
        return web.json_response({"data": [{"id": "claude-x", "display_name": "Claude X"}]})
    response = web.StreamResponse(headers={"content-type": "text/event-stream"})
    await response.prepare(request)
    try:
        if kind == "long":
            for index in range(_CHUNKS):
                await response.write(f"data: {index}\n\n".encode())
        elif kind == "cut":
            await response.write(b"data: 0\n\n")
            await asyncio.sleep(0.05)
            if request.transport is not None:
                request.transport.abort()
        else:
            while True:
                await response.write(b"data: 0\n\n")
                await asyncio.sleep(0.005)
    except (ConnectionError, asyncio.CancelledError):
        vestad.dropped.set()
        raise
    return response


@pytest.fixture
async def vestad(tmp_path, monkeypatch):
    app = web.Application(client_max_size=0)
    app["vestad"] = _Vestad(requests=[], dropped=asyncio.Event())
    app.router.add_route("*", "/{tail:.*}", _answer)
    context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    context.minimum_version = ssl.TLSVersion.TLSv1_2
    context.load_cert_chain(*self_signed(tmp_path))
    runner = web.AppRunner(app, handler_cancellation=True, shutdown_timeout=0.1)
    await runner.setup()
    await web.TCPSite(runner, "127.0.0.1", 0, ssl_context=context).start()
    monkeypatch.setenv("BOX_HOST", "127.0.0.1")
    monkeypatch.setenv("VESTAD_PORT", str(runner.addresses[0][1]))
    monkeypatch.setenv("AGENT_NAME", "scout")
    monkeypatch.setenv("AGENT_TOKEN", _TOKEN)
    yield app["vestad"]
    await runner.cleanup()


@pytest.fixture
async def relay(vestad, state):
    await start_claude_relay(state)
    async with aiohttp.ClientSession(base_url=state.claude_relay_url) as session:
        yield session
    await state.claude_relay_runner.cleanup()


@pytest.mark.anyio
async def test_a_request_reaches_the_agents_own_route_unchanged(vestad, relay):
    body = b'{"model": "claude-x",  "keep": "spacing"}' + b" " * 3_000_000
    headers = {"Authorization": "Bearer held-by-gateway", "anthropic-beta": "a,b", "User-Agent": "cli"}
    async with relay.post("/v1/messages?beta=true", data=body, headers=headers) as response:
        assert response.status == 200
        assert await response.json() == {"data": [{"id": "claude-x", "display_name": "Claude X"}]}
    method, path, sent, received = vestad.requests[0]
    assert (method, path, received) == ("POST", "/agents/scout/anthropic/v1/messages?beta=true", body)
    assert (sent["X-Agent-Token"], sent["anthropic-beta"], sent["User-Agent"]) == (_TOKEN, "a,b", "cli")


@pytest.mark.anyio
async def test_an_error_answer_keeps_its_status_and_headers(relay):
    async with relay.post("/v1/messages", headers={"x-kind": "limited"}) as response:
        assert (response.status, await response.text()) == (429, "slow down")
        assert response.headers["retry-after"] == "60"
        assert response.headers["anthropic-ratelimit-unified-status"] == "rejected"


@pytest.mark.anyio
async def test_a_long_stream_passes_whole(relay):
    async with relay.post("/v1/messages", headers={"x-kind": "long"}) as response:
        assert await response.text() == "".join(f"data: {index}\n\n" for index in range(_CHUNKS))


@pytest.mark.anyio
async def test_a_cut_stream_does_not_look_complete(relay):
    async with relay.post("/v1/messages", headers={"x-kind": "cut"}) as response:
        assert response.status == 200
        with pytest.raises(aiohttp.ClientError):
            await response.read()


@pytest.mark.anyio
async def test_a_dropped_request_ends_the_one_to_vestad(vestad, relay):
    async with relay.post("/v1/messages", headers={"x-kind": "endless"}) as response:
        assert await response.content.readany()
        response.close()
    async with asyncio.timeout(10):
        await vestad.dropped.wait()


@pytest.mark.anyio
async def test_an_unreachable_gateway_is_an_error_the_cli_can_read(vestad, state, monkeypatch):
    monkeypatch.setenv("VESTAD_PORT", "1")
    await start_claude_relay(state)
    async with aiohttp.ClientSession() as session, session.get(f"{state.claude_relay_url}/v1/models") as response:
        assert response.status == 502
        assert (await response.json())["error"]["type"] == "api_error"
    await state.claude_relay_runner.cleanup()


@pytest.mark.anyio
async def test_the_model_list_comes_through_the_relay(vestad, relay, state):
    models = await claude_models.fetch_claude_models(cfg.CLAUDE_TOKEN_HELD_BY_GATEWAY, relay_url=state.claude_relay_url)
    assert [model["slug"] for model in models] == ["claude-x"]
    assert vestad.requests[0][1] == "/agents/scout/anthropic/v1/models?limit=1000"


@pytest.mark.anyio
@pytest.mark.parametrize(("token", "starts"), [(cfg.CLAUDE_TOKEN_HELD_BY_GATEWAY, True), ("own-token", False)])
async def test_only_a_held_sign_in_starts_the_relay(credentials, vestad, state, config, monkeypatch, token, starts):
    credentials.write_text(_credentials(token))
    config.provider = ClaudeConfig()
    state.provider_status = provider.derive_status(config)
    seen: list[str | None] = []

    @contextlib.asynccontextmanager
    async def session(*, state: vm.State, config: cfg.VestaConfig):
        seen.append(state.claude_relay_url)
        state.shutdown_event.set()
        yield

    monkeypatch.setattr(loops, "client_session", session)
    await loops.message_processor(asyncio.Queue(), state=state, config=config)
    assert [url is not None for url in seen] == [starts]
    if state.claude_relay_runner is not None:
        await state.claude_relay_runner.cleanup()


def _options_env(config: cfg.VestaConfig, state: vm.State) -> dict[str, str]:
    config.provider = ClaudeConfig()
    (config.agent_dir).mkdir(parents=True, exist_ok=True)
    (config.agent_dir / "MEMORY.md").write_text("my memory body")
    return build_client_options(config, state).env


def test_the_cli_uses_the_relay_only_for_a_held_sign_in(credentials, config, state):
    credentials.write_text(_credentials("own-token"))
    assert {"ANTHROPIC_BASE_URL", "ANTHROPIC_DEFAULT_HAIKU_MODEL"}.isdisjoint(_options_env(config, state))

    credentials.write_text(_credentials(cfg.CLAUDE_TOKEN_HELD_BY_GATEWAY))
    with pytest.raises(RuntimeError, match="relay not started"):
        _options_env(config, state)
    state.claude_relay_url = "http://127.0.0.1:9"
    env = _options_env(config, state)
    assert (env["ANTHROPIC_BASE_URL"], env["ANTHROPIC_DEFAULT_HAIKU_MODEL"]) == ("http://127.0.0.1:9", "claude-haiku-5-5")


def test_boot_removes_copies_beside_a_held_sign_in(credentials, config):
    copy = credentials.with_name(".credentials.json.old")
    config.provider = ClaudeConfig()
    for token, remains in (("own-token", True), (cfg.CLAUDE_TOKEN_HELD_BY_GATEWAY, False)):
        credentials.write_text(_credentials(token))
        copy.write_text("{}")
        provider.enforce_active_credentials(config)
        assert (credentials.exists(), copy.exists()) == (True, remains)


@pytest.mark.anyio
async def test_plan_usage_is_not_read_with_the_placeholder(credentials, config):
    credentials.write_text(_credentials(cfg.CLAUDE_TOKEN_HELD_BY_GATEWAY))
    config.provider = ClaudeConfig()
    with pytest.raises(provider.UsageError, match="gateway holds"):
        await provider.get_usage(config)
