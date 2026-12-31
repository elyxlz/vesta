"""Tests for VestaConfig and initialization."""

import os
import pathlib as pl

import pydantic as pyd
import pytest

import core.config as cfg
from core.config import (
    ClaudeConfig,
    config_store_path,
    load_config,
    load_notification_rules,
    read_config_store,
    update_config_store,
    validate_config_updates,
)
from core.helpers import get_memory_path


def test_config_paths_under_agent_dir(config, tmp_path):
    assert config.notifications_dir.is_relative_to(config.agent_dir)
    assert config.data_dir.is_relative_to(config.agent_dir)
    assert config.logs_dir.is_relative_to(config.agent_dir)
    assert config.skills_dir.is_relative_to(config.agent_dir)


def test_config_default_values():
    config = cfg.VestaConfig()
    assert config.monitor_tick_interval > 0
    assert config.response_timeout > 0
    assert config.active_skills == []


def test_memory_paths(config):
    assert get_memory_path(config) == config.agent_dir / "MEMORY.md"
    assert config.skills_dir == config.agent_dir / "skills"


def test_default_provider_is_none_when_unprovisioned(agentdir, monkeypatch, tmp_path):
    """A fresh agent (no store, no legacy file, no creds) has no provider chosen at all."""
    from core import config as config_mod

    monkeypatch.setattr(config_mod, "CREDENTIALS_PATH", tmp_path / ".credentials.json")
    config, _ = config_mod.load_config()
    assert config.provider is None


def test_invalid_claude_oauth_shape_is_ignored(monkeypatch, tmp_path):
    from core import config as config_mod

    path = tmp_path / ".credentials.json"
    path.write_text('{"claudeAiOauth":{"expiresAt":"not-an-integer"}}')
    monkeypatch.setattr(config_mod, "CREDENTIALS_PATH", path)
    assert config_mod.read_claude_oauth() is None


# Both the plain-string form (thinking="adaptive") and the legacy JSON-dict form written before
# adaptive.display was required must coerce to the SDK config. thinking lives on the claude provider.
@pytest.mark.parametrize(
    "value,expected",
    [
        ({"type": "adaptive"}, {"type": "adaptive", "display": "summarized"}),
        ({"type": "enabled"}, {"type": "enabled", "budget_tokens": 10000}),
        ({"type": "disabled"}, {"type": "disabled"}),
        ("adaptive", {"type": "adaptive", "display": "summarized"}),
        ("disabled", {"type": "disabled"}),
    ],
)
def test_thinking_coerces(value, expected):
    assert ClaudeConfig(thinking=value).thinking == expected


def test_load_config_reverts_invalid_env_to_default(monkeypatch):
    """A malformed override must never crash the boot: the bad var drops to its default and is
    reported, instead of raising and crash-looping the container."""
    monkeypatch.setenv("RESPONSE_TIMEOUT", "not-a-number")
    config, issues = load_config()

    assert config.response_timeout == 600
    assert len(issues) == 1
    assert "RESPONSE_TIMEOUT" in issues[0]
    assert "RESPONSE_TIMEOUT" not in os.environ


def test_load_config_keeps_other_valid_overrides(monkeypatch):
    """Only the offending var is reverted; valid overrides alongside it survive."""
    monkeypatch.setenv("RESPONSE_TIMEOUT", "300")
    monkeypatch.setenv("NIGHTLY_MEMORY_HOUR", "99")
    config, issues = load_config()

    assert config.response_timeout == 300
    assert config.nightly_memory_hour == 3
    assert len(issues) == 1
    assert "NIGHTLY_MEMORY_HOUR" in issues[0]


def test_load_config_clean_env_has_no_issues(monkeypatch):
    monkeypatch.setenv("LOG_LEVEL", "DEBUG")
    config, issues = load_config()

    assert config.log_level == "DEBUG"
    assert issues == []


def test_config_issues_turn_tells_agent(config):
    """Config issues reach the agent as a boot-turn body so it can tell the user."""
    from core.main import config_issues_turn

    body = config_issues_turn(["THINKING='bogus' is invalid (...); reverted to default"])

    assert body is not None
    assert "THINKING" in body
    assert "restart_vesta" in body


def test_config_issues_turn_noop_without_issues(config):
    from core.main import config_issues_turn

    assert config_issues_turn([]) is None


# --- Config store (nested provider + scalar prefs) ---


@pytest.fixture
def agentdir(tmp_path, monkeypatch):
    monkeypatch.setenv("AGENT_DIR", str(tmp_path / "agent"))
    (tmp_path / "agent" / "data").mkdir(parents=True)
    return tmp_path / "agent"


def test_loads_shipped_defaults_with_no_env_or_store(agentdir, monkeypatch, tmp_path):
    # The crash class: nothing in env, no store -> field defaults (provider unchosen), no raise.
    from core import config as config_mod

    monkeypatch.setattr(config_mod, "CREDENTIALS_PATH", tmp_path / ".credentials.json")
    config, issues = load_config()
    assert config.provider is None
    assert config.agent_personality == "warm"
    assert issues == []
    assert isinstance(config, cfg.VestaConfig)


def test_store_sets_nested_provider(agentdir):
    update_config_store({"provider": {"kind": "claude", "model": "sonnet"}})
    assert config_store_path().stat().st_mode & 0o777 == 0o600
    provider = cfg.VestaConfig().provider
    assert isinstance(provider, ClaudeConfig)
    assert provider.model == "sonnet"


def test_update_merges_and_clear_reverts(agentdir):
    update_config_store({"provider": {"kind": "claude", "model": "sonnet"}, "agent_personality": "warm"})
    assert read_config_store() == {"provider": {"kind": "claude", "model": "sonnet"}, "agent_personality": "warm"}
    # A None clears just that key; the provider override stays.
    update_config_store({"agent_personality": None})
    assert read_config_store() == {"provider": {"kind": "claude", "model": "sonnet"}}
    assert cfg.VestaConfig().agent_personality == "warm"


def test_active_skills_load_from_config_store(agentdir):
    update_config_store({"active_skills": ["whatsapp", "tasks"]})
    assert cfg.VestaConfig().active_skills == ["tasks", "whatsapp"]


def test_update_rejects_keys_that_are_not_config_fields(agentdir):
    with pytest.raises(ValueError):
        update_config_store({"not_a_field": "x"})


def test_corrupt_store_does_not_crash_load(agentdir, monkeypatch, tmp_path):
    from core import config as config_mod

    monkeypatch.setattr(config_mod, "CREDENTIALS_PATH", tmp_path / ".credentials.json")
    config_store_path().write_text("{ not json")
    assert read_config_store() == {}
    config, _ = load_config()
    assert config.provider is None


def _deny_read_text(self, *args, **kwargs):
    raise PermissionError("permission denied")


def test_unreadable_store_aborts_update(agentdir, monkeypatch):
    # A transient OSError on the read (permission flip, EIO) over an intact store must abort the
    # merge-and-write: handing back {} as the merge base would clobber the stored provider, prefs,
    # and rules with only the incoming keys. Fail loud, leave the file untouched.
    update_config_store({"agent_personality": "warm"})
    before = config_store_path().read_text()
    with monkeypatch.context() as patched:
        patched.setattr(pl.Path, "read_text", _deny_read_text)
        with pytest.raises(OSError):
            update_config_store({"seed_context": "fresh"})
    assert config_store_path().read_text() == before


def test_load_rules_coerces_legacy_pool_action(agentdir):
    # LEGACY: stores written before the rename carry action="pool"; they must load as "snooze".
    update_config_store({"notification_rules": [{"id": "a", "source": "twitter", "action": "pool"}]})
    assert [rule.action for rule in load_notification_rules()] == ["snooze"]


def test_unreadable_store_does_not_crash_rules_load(agentdir, monkeypatch):
    # load_notification_rules runs on monitor_loop's per-tick hot path; an unreadable store must
    # yield no rules, never an exception that kills notification processing.
    update_config_store({"notification_rules": [{"id": "a", "source": "twitter", "action": "snooze"}]})
    monkeypatch.setattr(pl.Path, "read_text", _deny_read_text)
    assert load_notification_rules() == []


def test_stored_config_serializes_null_provider(agentdir, monkeypatch, tmp_path):
    from core import config as config_mod
    from core.config import stored_config

    monkeypatch.setattr(config_mod, "CREDENTIALS_PATH", tmp_path / ".credentials.json")
    config, _ = config_mod.load_config()
    assert stored_config(config)["provider"] is None


# --- PUT /config (prefs) + PATCH /provider validation ---


@pytest.mark.parametrize("key", ["openrouter_key", "agent_provider", "agent_model", "max_context_tokens", "thinking"])
def test_validate_config_rejects_non_pref_keys(config, key):
    # Flat provider keys are not config fields; the provider is set via /provider.
    with pytest.raises(ValueError, match="not config fields"):
        validate_config_updates(config, {key: "x"})


@pytest.mark.parametrize(
    "key,value",
    [
        ("agent_personality", "playful"),
        ("timezone", "Europe/London"),
        ("seed_context", "they like terse replies"),
        ("active_skills", ["whatsapp", "tasks", "tasks"]),
    ],
)
def test_validate_config_accepts_every_preference(config, key, value):
    expected = ["tasks", "whatsapp"] if key == "active_skills" else value
    assert validate_config_updates(config, {key: value}) == {key: expected}


def test_presence_notifications_defaults_enabled(config):
    assert config.presence_notifications.enabled is True


def test_validate_config_accepts_presence_notifications(config):
    result = validate_config_updates(config, {"presence_notifications": {"enabled": False}})
    assert result == {"presence_notifications": {"enabled": False}}


@pytest.mark.parametrize("value", ["whatsapp", ["../core"], ["has/slash"], [""], [1]])
def test_validate_config_rejects_bad_active_skills(config, value):
    with pytest.raises((pyd.ValidationError, ValueError)):
        validate_config_updates(config, {"active_skills": value})


def test_validate_provider_partial_deep_merges(config):
    # A provider partial (PATCH /provider) merges onto the current provider and revalidates. PATCH only
    # applies to an already-chosen provider, so seed one in the store first.
    update_config_store({"provider": {"kind": "claude", "model": "opus"}})
    updates = validate_config_updates(config, {"provider": {"model": "sonnet"}})
    assert updates["provider"] == {"kind": "claude", "model": "sonnet"}


def test_config_applies_timezone_to_process_env(monkeypatch):
    # The TZ alias lets a legacy agent's env seed the timezone field; main.py applies it to the
    # process once at boot (this construction itself must not touch TZ, asserted below).
    monkeypatch.setenv("TZ", "Asia/Tokyo")
    config = cfg.VestaConfig()
    assert config.timezone == "Asia/Tokyo"
    assert os.environ["TZ"] == "Asia/Tokyo"


def test_validating_a_config_update_does_not_apply_it(config, monkeypatch):
    """Config is inert data: a PUT /config with a new timezone validates by constructing a full
    VestaConfig, which must not flip the live process TZ (or read credentials); the new value
    applies on the next restart, at main.py's boot apply."""
    monkeypatch.setenv("TZ", "UTC")
    updates = validate_config_updates(config, {"timezone": "Pacific/Auckland"})
    assert updates == {"timezone": "Pacific/Auckland"}
    assert os.environ["TZ"] == "UTC"


def test_stored_config_never_holds_the_sign_in(agentdir):
    # Boot prints this to the container log, and GET /config answers with it.
    from core.config import ClaudeConfig, ClaudeOAuth, stored_config

    config = cfg.VestaConfig(provider=ClaudeConfig(oauth=ClaudeOAuth(accessToken="real-token")))
    assert "real-token" not in str(stored_config(config))
