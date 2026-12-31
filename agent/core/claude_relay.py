"""Loopback relay for a Claude sign-in that the gateway holds.

The credentials file holds a placeholder and vestad holds the token. The Claude CLI sends its
requests here (ANTHROPIC_BASE_URL), and each one goes on unchanged to this agent's own route on
vestad, which adds the token, decides what passes, and owns the size limit.
"""

import socket

import aiohttp
import yarl
from aiohttp import web

from . import logger
from .models import State
from .vestad_client import AgentEndpoint, agent_endpoint

# Headers that describe one hop; each side of the relay sets its own.
_HOP_BY_HOP = frozenset({"host", "connection", "keep-alive", "transfer-encoding", "content-length"})
# No total: an answer streams for as long as the model writes. sock_read bounds the silence inside one.
_TIMEOUT = aiohttp.ClientTimeout(total=None, sock_connect=15, sock_read=660)
_SHUTDOWN_TIMEOUT = 5.0
_ENDPOINT: web.AppKey[AgentEndpoint] = web.AppKey("endpoint", AgentEndpoint)
_CLIENT: web.AppKey[aiohttp.ClientSession] = web.AppKey("client", aiohttp.ClientSession)


async def _handle(request: web.Request) -> web.StreamResponse:
    url, token = request.app[_ENDPOINT]
    headers = [(name, value) for name, value in request.headers.items() if name.lower() not in _HOP_BY_HOP]
    headers.append(("X-Agent-Token", token))
    body = await request.read()
    response: web.StreamResponse | None = None
    try:
        async with request.app[_CLIENT].request(
            request.method, yarl.URL(url + request.raw_path, encoded=True), data=body, headers=headers, allow_redirects=False
        ) as upstream:
            response = web.StreamResponse(status=upstream.status)
            for name, value in upstream.headers.items():
                if name.lower() not in _HOP_BY_HOP:
                    response.headers.add(name, value)
            await response.prepare(request)
            async for chunk in upstream.content.iter_any():
                await response.write(chunk)
            await response.write_eof()
            return response
    except (aiohttp.ClientError, TimeoutError) as exc:
        logger.warning(f"claude relay: {type(exc).__name__}")
        if response is None:
            error = {"type": "api_error", "message": "the gateway is unreachable"}
            return web.json_response({"type": "error", "error": error}, status=502)
        # The answer already started: cut the connection, since a clean end would read as complete.
        if request.transport is not None:
            request.transport.abort()
        return response


async def _close_client(app: web.Application) -> None:
    await app[_CLIENT].close()


async def start_claude_relay(state: State) -> None:
    """Serve the relay on a free loopback port and set state.claude_relay_url."""
    endpoint = agent_endpoint("anthropic")
    if endpoint is None:
        raise RuntimeError("the gateway holds the Claude sign-in, but this agent cannot address the gateway")
    app = web.Application(client_max_size=0)
    app[_ENDPOINT] = endpoint
    app[_CLIENT] = aiohttp.ClientSession(
        connector=aiohttp.TCPConnector(ssl=False),
        timeout=_TIMEOUT,
        auto_decompress=False,
        skip_auto_headers=("User-Agent", "Accept", "Accept-Encoding", "Content-Type"),
    )
    app.on_cleanup.append(_close_client)
    app.router.add_route("*", "/{tail:.*}", _handle)
    # handler_cancellation: a request the CLI drops ends the upstream request with it.
    runner = web.AppRunner(app, shutdown_timeout=_SHUTDOWN_TIMEOUT, handler_cancellation=True, access_log=None)
    await runner.setup()
    state.claude_relay_runner = runner
    sock = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    sock.bind(("127.0.0.1", 0))
    await web.SockSite(runner, sock).start()
    state.claude_relay_url = f"http://127.0.0.1:{sock.getsockname()[1]}"
    logger.startup(f"Claude relay listening on {state.claude_relay_url}")
