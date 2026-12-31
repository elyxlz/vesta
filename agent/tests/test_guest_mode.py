"""Guest mode: vestad writes VESTA_GUEST_MODE into the agent's env file when someone other than the user
runs the gateway. Core then adds a prompt that says so and refuses the operator's settings on its own port."""

import pathlib as pl
import socket

import pydantic as pyd
import pytest
from aiohttp import ClientSession

import core.config as cfg
import core.models as vm
from core import provider
from core.api import start_ws_server
from core.client import build_client_options
from core.config import ClaudeConfig, load_config, read_config_store, stored_config, update_config_store, validate_config_updates

_GUEST_PROMPT = (pl.Path(cfg.__file__).parent / "prompts" / "guest_mode.md").read_text().strip()
_REFUSAL = {"error": "the operator of this gateway manages this"}
_AUTH = {"X-Agent-Token": "secret"}


@pytest.fixture
def guest_env(monkeypatch):
    monkeypatch.setenv("VESTA_GUEST_MODE", "1")


def _prompt_config(config: cfg.VestaConfig) -> cfg.VestaConfig:
    config.provider = ClaudeConfig()
    config.core_prompts_dir.mkdir(parents=True)
    (config.core_prompts_dir / "guest_mode.md").write_text(_GUEST_PROMPT + "\n")
    (config.agent_dir / "MEMORY.md").write_text("my memory body")
    return config


@pytest.fixture
async def agent_url(event_bus, config, tmp_path, monkeypatch):
    # Sign-out deletes the credentials file, so no request here may reach the one in the real home.
    monkeypatch.setattr(provider, "CREDENTIALS_PATH", tmp_path / "credentials.json")
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as probe:
        probe.bind(("127.0.0.1", 0))
        config.ws_port = probe.getsockname()[1]
    config.agent_token = pyd.SecretStr("secret")
    runner = await start_ws_server(event_bus, config, vm.State(), host="127.0.0.1")
    yield f"http://127.0.0.1:{config.ws_port}"
    await runner.cleanup()


def test_prompt_sits_between_the_constitution_and_memory(guest_env, config, state):
    config = _prompt_config(config)
    (config.agent_dir / "constitution.md").write_text("Always tell the truth.")
    prompt = build_client_options(config, state).system_prompt
    assert isinstance(prompt, str)
    assert prompt.index("Always tell the truth.") < prompt.index(_GUEST_PROMPT) < prompt.index("my memory body")
    assert "set by the operator of this gateway and is immutable" in prompt


def test_prompt_is_absent_without_the_env_line(config, state):
    assert build_client_options(_prompt_config(config), state).system_prompt == "my memory body"


def test_guest_mode_is_not_a_config_field_a_caller_can_read_or_write(guest_env, config):
    assert "guest_mode" not in stored_config(config)
    with pytest.raises(ValueError, match="not config fields: guest_mode"):
        validate_config_updates(config, {"guest_mode": False})


def test_guest_mode_survives_an_unusable_config_store(guest_env, config):
    update_config_store({"monitor_tick_interval": 0})
    loaded, issues = load_config()
    assert issues
    assert loaded.guest_mode is True


@pytest.mark.anyio
@pytest.mark.parametrize(
    ("method", "path"),
    [
        ("GET", "/usage"),
        ("DELETE", "/provider"),
        ("POST", "/providers/claude/oauth/start"),
        ("POST", "/providers/claude/models"),
        ("GET", "/providers/openrouter/models/top"),
    ],
)
async def test_operator_routes_are_refused(guest_env, agent_url, method, path):
    async with ClientSession(headers=_AUTH) as session, session.request(method, agent_url + path) as response:
        assert response.status == 403
        assert await response.json() == _REFUSAL


@pytest.mark.anyio
async def test_a_patch_with_thinking_is_refused_and_writes_nothing(guest_env, agent_url):
    before = read_config_store()
    body = {"model": "sonnet", "thinking": None}
    async with ClientSession(headers=_AUTH) as session, session.patch(f"{agent_url}/provider", json=body) as response:
        assert response.status == 403
        assert await response.json() == _REFUSAL
    assert read_config_store() == before


@pytest.mark.anyio
async def test_model_and_context_stay_changeable(guest_env, agent_url):
    update_config_store({"provider": {"kind": "claude", "model": "opus"}})
    body = {"model": "sonnet", "max_context_tokens": 300_000}
    async with ClientSession(headers=_AUTH) as session, session.patch(f"{agent_url}/provider", json=body) as response:
        assert response.status == 200
    assert read_config_store()["provider"] == {"kind": "claude", **body}


@pytest.mark.anyio
async def test_the_sign_in_route_stays_open(guest_env, agent_url):
    async with ClientSession(headers=_AUTH) as session, session.put(f"{agent_url}/provider", json={}) as response:
        assert response.status == 400


@pytest.mark.anyio
async def test_the_token_is_checked_before_guest_mode(guest_env, agent_url):
    async with ClientSession() as session, session.get(f"{agent_url}/usage") as response:
        assert response.status == 401


@pytest.mark.anyio
async def test_the_operator_routes_work_without_the_env_line(agent_url):
    async with ClientSession(headers=_AUTH) as session:
        async with session.patch(f"{agent_url}/provider", json={"thinking": None}) as patched:
            assert patched.status != 403
        async with session.delete(f"{agent_url}/provider") as deleted:
            assert deleted.status == 200
