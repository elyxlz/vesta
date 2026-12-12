"""Special-use folder resolution from the server's LIST attributes (RFC 6154)."""

from types import SimpleNamespace

from email_client import imap


class _Box:
    def __init__(self, listing):
        self.folder = SimpleNamespace(list=lambda: [SimpleNamespace(name=n, flags=f) for n, f in listing])


GMAIL = [
    ("INBOX", ("\\HasNoChildren",)),
    ("[Gmail]/All Mail", ("\\All", "\\HasNoChildren")),
    ("[Gmail]/Sent Mail", ("\\HasNoChildren", "\\Sent")),
    ("[Gmail]/Trash", ("\\HasNoChildren", "\\Trash")),
]


def test_archive_resolves_to_all_mail_when_no_archive_folder():
    assert imap.resolve_special_folder(_Box(GMAIL), "archive") == "[Gmail]/All Mail"


def test_archive_prefers_advertised_archive_over_all():
    listing = [*GMAIL, ("Archive", ("\\Archive",))]
    assert imap.resolve_special_folder(_Box(listing), "archive") == "Archive"


def test_archive_falls_back_to_default_name_without_special_use():
    assert imap.resolve_special_folder(_Box([("INBOX", ())]), "archive") == "Archive"


def test_all_does_not_stand_in_for_other_roles():
    listing = [("INBOX", ()), ("[Gmail]/All Mail", ("\\All",))]
    assert imap.resolve_special_folder(_Box(listing), "trash") == "Deleted"
