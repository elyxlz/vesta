"""The --skip-signup path resolves the agent's inbox through the SDK 2.x surface: it reuses the inbox
sign-up already created for the username, and otherwise creates one with a CreateInboxRequest. The
address comes from the Inbox model's `email` field."""

import types

import pytest
from agentmail.inboxes import CreateInboxRequest
from agentmail_bridge import setup


class FakeInboxes:
    def __init__(self, existing):
        self.existing = existing
        self.created = []

    def list(self):
        return types.SimpleNamespace(inboxes=self.existing)

    def create(self, *, request):
        self.created.append(request)
        return _inbox(f"{request.username}@agentmail.to")


def _inbox(address):
    return types.SimpleNamespace(inbox_id=address, email=address)


@pytest.fixture
def inboxes(monkeypatch):
    monkeypatch.setenv(setup.AGENTMAIL_API_KEY_ENV, "test-key")
    monkeypatch.setenv("AGENT_NAME", "Athena")
    fake = FakeInboxes([])
    monkeypatch.setattr(setup, "AgentMail", lambda api_key: types.SimpleNamespace(inboxes=fake))
    return fake


def test_an_inbox_sign_up_created_is_reused_not_created_again(inboxes):
    inboxes.existing = [_inbox("other@agentmail.to"), _inbox("athena@agentmail.to")]

    result = setup._create_inbox_for_existing_account("athena")

    assert inboxes.created == []
    assert result == {"api_key": "test-key", "inbox_id": "athena@agentmail.to", "email_address": "athena@agentmail.to"}


def test_a_missing_inbox_is_created_with_a_create_inbox_request(inboxes):
    inboxes.existing = [_inbox("other@agentmail.to")]

    result = setup._create_inbox_for_existing_account("athena")

    assert inboxes.created == [CreateInboxRequest(username="athena", display_name="Athena", client_id="vesta-Athena")]
    assert result["email_address"] == "athena@agentmail.to"
