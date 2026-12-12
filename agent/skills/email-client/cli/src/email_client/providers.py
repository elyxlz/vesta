#!/usr/bin/env python3
"""Provider profiles for the email-client skill.

Each provider profile describes how to talk IMAP/SMTP to one mail
host: where to connect, which OAuth client to use (if any), which
scopes to request, and which auth strategy the daemon and CLI should
follow. Providers that also run a CalDAV calendar server carry a
``caldav_url``, reused by the ``calendar`` commands with the same
credential as mail (see ``caldav_client.py``).

Auth strategies:

    "device-flow"      OAuth2 device-code flow (used by Microsoft personal
                       accounts; works headlessly because the user
                       completes the browser step on a separate device).
    "loopback-oauth"   OAuth2 with a localhost redirect URI. Google
                       requires this for desktop/CLI clients now that
                       device-flow is restricted to TV / limited input
                       devices.
    "app-password"     Plain LOGIN with an app-specific password the
                       user generates in their account settings (Gmail
                       with 2FA on, Yahoo, iCloud, Fastmail, custom
                       IMAP servers).

Defaults can be overridden per environment variable so any one
profile can be reshaped without touching the dict (or use the
"generic" profile, which has no defaults at all).
"""

from __future__ import annotations

import os

from .thunderbird_client import resolve_google_client

# Mozilla Thunderbird's published public OAuth client IDs. These are
# baked into Thunderbird's source and are the canonical "open-source
# mail client" choice for personal Microsoft and Google accounts.
THUNDERBIRD_MS_CLIENT_ID = "9e5f94bc-e8a4-4e73-b8be-63364c29d753"
# Thunderbird's CURRENT published Google desktop client. The previous value
# shipped here (...t1glqf) was an older Thunderbird client that Google no
# longer recognizes: its token endpoint returns invalid_client ("The OAuth
# client was not found"), so a fresh Gmail sign-in fails. The live client is
# ...t1hgqj (verified against comm-central OAuth2Providers.sys.mjs and a live
# probe of Google's token endpoint). It is registered under Mozilla's Google
# Cloud project (number 406964657835) whose verified consent screen already
# grants mail + calendar + carddav in one sign-in.
THUNDERBIRD_GOOGLE_CLIENT_ID = "406964657835-aq8lmia8j95dhl1a2bvharmfk3t1hgqj.apps.googleusercontent.com"
# Thunderbird's published desktop-app "client secret". Desktop-app OAuth
# clients are public by design (the binary ships this string), so this is NOT
# a credential to protect: it is baked into every Thunderbird release. Google's
# token endpoint nonetheless requires it in the authorization-code and
# refresh-token exchanges for this client, so it must be sent.
THUNDERBIRD_GOOGLE_CLIENT_SECRET = "kSmqreRr0qwBWJgbf5Y-PjSU"


PROVIDERS: dict[str, dict] = {
    "microsoft-personal": {
        "label": "Microsoft personal (Outlook.com, Hotmail, Live)",
        "auth_strategy": "device-flow",
        "imap_host": "outlook.office365.com",
        "imap_port": 993,
        "smtp_host": "smtp.office365.com",
        "smtp_port": 587,
        "smtp_starttls": True,
        "sent_folder": "Sent",
        "oauth_client_id": THUNDERBIRD_MS_CLIENT_ID,
        "oauth_authority": "https://login.microsoftonline.com/consumers",
        "oauth_scopes": [
            "https://outlook.office.com/IMAP.AccessAsUser.All",
            "https://outlook.office.com/SMTP.Send",
        ],
    },
    "microsoft-work": {
        "label": "Microsoft 365 work (Exchange Online, custom domain)",
        "auth_strategy": "device-flow",
        "imap_host": "outlook.office365.com",
        "imap_port": 993,
        "smtp_host": "smtp.office365.com",
        "smtp_port": 587,
        "smtp_starttls": True,
        "sent_folder": "Sent Items",
        "oauth_client_id": THUNDERBIRD_MS_CLIENT_ID,
        # /organizations restricts to AAD-backed tenants, so the refresh
        # token is bound to the specific tenant. /common can mint a token
        # the first time but then fails refresh with AADSTS7000012
        # ("grant was obtained for a different tenant") because the
        # resolved tenant doesn't match /common's "any-account" scope.
        "oauth_authority": "https://login.microsoftonline.com/organizations",
        "oauth_scopes": [
            "https://outlook.office.com/IMAP.AccessAsUser.All",
            "https://outlook.office.com/SMTP.Send",
        ],
    },
    "gmail": {
        "label": "Gmail (personal Google account)",
        "auth_strategy": "loopback-oauth",
        "imap_host": "imap.gmail.com",
        "imap_port": 993,
        "smtp_host": "smtp.gmail.com",
        "smtp_port": 587,
        "smtp_starttls": True,
        "sent_folder": "[Gmail]/Sent Mail",
        "oauth_client_id": THUNDERBIRD_GOOGLE_CLIENT_ID,
        "oauth_client_secret": THUNDERBIRD_GOOGLE_CLIENT_SECRET,
        # Google does not use this field but we keep the shape uniform.
        "oauth_authority": "https://accounts.google.com",
        "oauth_auth_url": "https://accounts.google.com/o/oauth2/v2/auth",
        "oauth_token_url": "https://oauth2.googleapis.com/token",
        # mail.google.com covers IMAP/SMTP. The calendar scope rides the same
        # verified Thunderbird consent screen, so one Gmail sign-in also grants
        # Google Calendar (used by the `calendar` commands over CalDAV).
        # calendar is a "sensitive" (not "restricted") scope, so no CASA.
        # Existing Gmail accounts authed before this scope was added must
        # re-run: email-client auth add --account <name> --provider gmail --reauth
        "oauth_scopes": [
            "https://mail.google.com/",
            "https://www.googleapis.com/auth/calendar",
        ],
        # CalDAV, not the Calendar REST API: Thunderbird's Cloud project has the
        # REST API disabled, while CalDAV needs only the scope above.
        "caldav_url": "https://apidata.googleusercontent.com/caldav/v2",
    },
    # Gmail / Google Workspace over an app password (requires 2FA on the account),
    # the fallback when OAuth is unavailable or blocked. Mail only on purpose, no
    # caldav_url: Google's CalDAV root is not verified against Basic auth here, so
    # calendar stays off this profile and errors cleanly rather than guessing.
    "gmail-app-password": {
        "label": "Gmail / Google Workspace (app password)",
        "auth_strategy": "app-password",
        "imap_host": "imap.gmail.com",
        "imap_port": 993,
        "smtp_host": "smtp.gmail.com",
        "smtp_port": 587,
        "smtp_starttls": True,
        "sent_folder": "[Gmail]/Sent Mail",
    },
    "yahoo-app-password": {
        "label": "Yahoo Mail (app password)",
        "auth_strategy": "app-password",
        "imap_host": "imap.mail.yahoo.com",
        "imap_port": 993,
        "smtp_host": "smtp.mail.yahoo.com",
        "smtp_port": 587,
        "smtp_starttls": True,
        "sent_folder": "Sent",
    },
    "icloud-app-password": {
        "label": "iCloud Mail (app password)",
        "auth_strategy": "app-password",
        "imap_host": "imap.mail.me.com",
        "imap_port": 993,
        "smtp_host": "smtp.mail.me.com",
        "smtp_port": 587,
        "smtp_starttls": True,
        "sent_folder": "Sent Messages",
        # Same app password as mail; iCloud redirects to per-user partition hosts.
        "caldav_url": "https://caldav.icloud.com",
    },
    "fastmail-app-password": {
        "label": "Fastmail (app password)",
        "auth_strategy": "app-password",
        "imap_host": "imap.fastmail.com",
        "imap_port": 993,
        "smtp_host": "smtp.fastmail.com",
        "smtp_port": 587,
        "smtp_starttls": True,
        "sent_folder": "Sent",
        # Same app password as mail (scope it to include CalDAV when generating).
        "caldav_url": "https://caldav.fastmail.com",
    },
    # Aruba PEC (Italian certified mail): both ports are implicit TLS.
    "aruba-pec": {
        "label": "Aruba PEC (account password)",
        "auth_strategy": "app-password",
        "imap_host": "imaps.pec.aruba.it",
        "imap_port": 993,
        "smtp_host": "smtps.pec.aruba.it",
        "smtp_port": 465,
        "smtp_starttls": False,
        "sent_folder": "Sent",
    },
    "tiscali": {
        "label": "Tiscali (account password)",
        "auth_strategy": "app-password",
        "imap_host": "imap.tiscali.it",
        "imap_port": 993,
        "smtp_host": "smtp.tiscali.it",
        "smtp_port": 465,
        "smtp_starttls": False,
        "sent_folder": "Sent",
    },
    "generic": {
        "label": "Generic IMAP/SMTP (env-driven, no defaults)",
        "auth_strategy": "app-password",
        "imap_host": None,
        "imap_port": 993,
        "smtp_host": None,
        "smtp_port": 587,
        "smtp_starttls": True,
        "sent_folder": "Sent",
    },
}


# Map an email domain (or domain suffix) to a provider key. The first
# match wins, so put the most specific entries first if you ever add
# overlapping ones.
DOMAIN_TO_PROVIDER: list[tuple[str, str]] = [
    ("gmail.com", "gmail"),
    ("googlemail.com", "gmail"),
    ("yahoo.com", "yahoo-app-password"),
    ("yahoo.co.uk", "yahoo-app-password"),
    ("yahoo.fr", "yahoo-app-password"),
    ("yahoo.de", "yahoo-app-password"),
    ("yahoo.it", "yahoo-app-password"),
    ("yahoo.es", "yahoo-app-password"),
    ("ymail.com", "yahoo-app-password"),
    ("rocketmail.com", "yahoo-app-password"),
    ("icloud.com", "icloud-app-password"),
    ("me.com", "icloud-app-password"),
    ("mac.com", "icloud-app-password"),
    ("fastmail.com", "fastmail-app-password"),
    ("fastmail.fm", "fastmail-app-password"),
    ("pec.it", "aruba-pec"),
    ("tiscali.it", "tiscali"),
    ("outlook.com", "microsoft-personal"),
    ("outlook.co.uk", "microsoft-personal"),
    ("hotmail.com", "microsoft-personal"),
    ("hotmail.co.uk", "microsoft-personal"),
    ("hotmail.fr", "microsoft-personal"),
    ("hotmail.de", "microsoft-personal"),
    ("hotmail.it", "microsoft-personal"),
    ("hotmail.es", "microsoft-personal"),
    ("live.com", "microsoft-personal"),
    ("live.co.uk", "microsoft-personal"),
    ("msn.com", "microsoft-personal"),
]


def detect_provider(email: str) -> str | None:
    """Return a provider key for the given email address, or None.

    Matches on the lower-cased domain. A match on either the exact
    domain or a parent domain wins (e.g. ``foo@inbox.gmail.com`` would
    not match ``gmail.com`` here; we only do exact-domain matches to
    avoid surprising users with corporate vanity domains).
    """
    if not email or "@" not in email:
        return None
    domain = email.rsplit("@", 1)[1].strip().lower()
    for d, key in DOMAIN_TO_PROVIDER:
        if domain == d:
            return key
    return None


def gmail_oauth_client() -> tuple[str, str]:
    """Resolve the Gmail OAuth client id/secret via the dynamic resolver.

    Reads Thunderbird's current published Google client from the local cache
    (populated by the daily health-probe / self-heal), falling back to the
    hardcoded ``...t1hgqj`` constant when there is no cache yet. This is the
    cache-only, no-network path so building a Gmail profile never blocks on the
    network; the daily probe is what actually refreshes the cache from upstream.

    Set ``EMAIL_CLIENT_NO_DYNAMIC_GOOGLE_CLIENT=1`` to pin the hardcoded constant
    and skip the resolver entirely.
    """
    if os.environ.get("EMAIL_CLIENT_NO_DYNAMIC_GOOGLE_CLIENT"):
        return THUNDERBIRD_GOOGLE_CLIENT_ID, THUNDERBIRD_GOOGLE_CLIENT_SECRET
    try:
        creds = resolve_google_client(
            THUNDERBIRD_GOOGLE_CLIENT_ID,
            THUNDERBIRD_GOOGLE_CLIENT_SECRET,
            allow_fetch=False,
        )
        return creds["client_id"], creds["client_secret"]
    except Exception:
        # The resolver never raises by contract, but never let a Gmail profile
        # fail to build over client resolution: the hardcoded constant is the floor.
        return THUNDERBIRD_GOOGLE_CLIENT_ID, THUNDERBIRD_GOOGLE_CLIENT_SECRET


def get_profile(name: str) -> dict:
    """Return a copy of the named provider profile.

    Raises ``KeyError`` if the profile name is unknown. Callers
    typically pass the result through :func:`apply_env_overrides` to
    let the user override defaults via environment variables.

    For the Gmail profile the OAuth client id/secret are resolved through the
    dynamic Thunderbird resolver (cache-only) so an upstream client rotation is
    followed automatically; the hardcoded constants remain the fallback.
    """
    if name not in PROVIDERS:
        raise KeyError(f"unknown provider {name!r}; known: {sorted(PROVIDERS)}")
    profile = dict(PROVIDERS[name])
    if name == "gmail":
        client_id, client_secret = gmail_oauth_client()
        profile["oauth_client_id"] = client_id
        profile["oauth_client_secret"] = client_secret
    return profile


def apply_env_overrides(profile: dict, env: dict) -> dict:
    """Overlay ``EMAIL_CLIENT_*`` env vars onto a provider profile.

    Any field set via env wins. Unset fields keep the profile default.
    """
    p = dict(profile)
    overrides = {
        "imap_host": env.get("EMAIL_CLIENT_HOST"),
        "smtp_host": env.get("EMAIL_CLIENT_SMTP_HOST"),
        "smtp_port": env.get("EMAIL_CLIENT_SMTP_PORT"),
        "oauth_client_id": env.get("EMAIL_CLIENT_OAUTH_CLIENT_ID"),
        "oauth_client_secret": env.get("EMAIL_CLIENT_OAUTH_CLIENT_SECRET"),
        "oauth_authority": env.get("EMAIL_CLIENT_OAUTH_AUTHORITY"),
    }
    for k, v in overrides.items():
        if v:
            p[k] = int(v) if k.endswith("_port") else v
    scopes = env.get("EMAIL_CLIENT_OAUTH_SCOPES")
    if scopes:
        p["oauth_scopes"] = [s for s in scopes.split() if s]
    return p


def resolve_provider(env: dict) -> tuple[str, dict]:
    """Pick a provider for the current environment.

    Resolution order:
      1. ``EMAIL_CLIENT_PROVIDER``
      2. Auto-detect from ``EMAIL_CLIENT_USER``'s domain
      3. Fall back to ``microsoft-personal``.

    Returns ``(provider_name, profile_with_overrides)``.
    """
    name = (env.get("EMAIL_CLIENT_PROVIDER") or "").strip()
    if not name:
        user = env.get("EMAIL_CLIENT_USER") or ""
        name = detect_provider(user) or "microsoft-personal"
    profile = apply_env_overrides(get_profile(name), env)
    return name, profile
