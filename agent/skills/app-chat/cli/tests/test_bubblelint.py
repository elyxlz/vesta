"""Mirrors telegram/whatsapp cli/bubblelint_test.go for the app-chat Python port."""

from app_chat_cli.bubblelint import bubble_lint_reason, text_after_full_stop


def test_bubble_lint_passes():
    # Short bubbles that end at their one mark (or carry none at all), and the
    # protected spans (urls, decimals, initialisms, abbreviations, ellipses)
    # whose dots must not read as full stops.
    for msg in [
        "nope, nothing",
        "on it",
        "yep",
        "checked both folders, nothing from them either",
        "running late, see you at 8",
        "done, anything else?",
        "one thought.",
        "meet at 8.30 by the door",
        "the W.A.S.T.E. system is down",
        "see https://example.com/a.b.c for the details",
        "call Dr. Smith back today",
        "meet on Jan. 5",
        "call Acme Inc. tomorrow",
        "it's on Oxford Ave. somewhere",
        "ask Jr. about it",
        "see vol. 3 for that",
        "lo dice l'art. 5 della legge",
        "artt. 3 e 4 del contratto",
        "scrivi all'avv. Rossi",
        "fattura n. 12 del mese scorso",
        "cfr. lett. b del comma 2",
        "le due rate del Mod. 5 non si rateizzano",
        "mi serve il mod. F24",
        "via Roma 10 int. 6, secondo piano",
        "fg. 12 part. 345 sub. 7 al catasto",
        "art. 19 c. 1 lett. g-bis",
        "wait... what",
        "hmm... ok",
        "it's in main.py",
        "check example.com later",
        # A bare multi-part domain is one token: an interior "co." must not read as a full
        # stop, and a hyphenated multi-part host stays protected too.
        "order off UGG.co.uk today, they do next-day",
        "the site is sub-domain.example.co.uk honestly",
        # A dotted id whose segments start with digits is one token too: the decimal
        # rule must not split "7010.10" out of it before the host rule sees the whole run.
        "protocollata, INPS.7010.10/12/2026.0801072",
        "ver 2.10.3 is out",
        # A multiline list is one send, each item a short thought: the line-leading
        # marker ("1.", "2)") must not read as a full stop.
        "1. eggs\n2. milk",
        "1. eggs\n2) milk",
        "here are steps:\n1. open\n2. run",
        "- eggs\n- milk",
    ]:
        assert bubble_lint_reason(msg) == "", msg


def test_bubble_lint_blocks():
    for msg in [
        "hey. ok",
        "done. anything else?",
        "i checked the first folder. then the second one. nothing in either.",
        "hey! how are you?",
        "nice! on it",
        "wait... what. ok",
        # An abbreviation that can end a thought would hide these walls, so none is protected.
        "the answer is no. anyway i tried",
        "eggs, milk, etc. also bread",
        "one sec. i'll check",
        "takes 20 min. i'll wait",
        # An Italian form that is also an English word is protected only before its digit or name.
        "she loves art. anyway i tried",
        "wipe it with a rag. then dry it",
        # Only a line-leading marker is exempt: a single-line "1. x 2. y" has a mid-line
        # "2." that still reads as a wall, and a real full stop inside an item still trips.
        "1. Hello 2. Hi",
        "1. one thought. and another",
        (
            "so the thing about the deploy is that it kept timing out on the build step "
            "and i had to bump the worker memory and also tweak the cache config and re-run "
            "it twice and then clear the layer cache before it finally went green for us this afternoon"
        ),
    ]:
        assert bubble_lint_reason(msg) != "", msg


def test_text_after_full_stop():
    for msg, want in [
        ("one thought", False),
        ("one thought.", False),
        ("hey. ok", True),
        ("first. second.", True),
        ("first. second. third.", True),
        ("meet at 8.30 sharp", False),
        ("order off ugg.co.uk today", False),
        ("go to example.com. then leave", True),  # domain then a real second thought still trips
        ("costa 8.6. poi esco", True),  # decimal then a real second thought still trips
        ("era tutto mod. poi altro", True),  # mod. without a number or capital still trips
        ("prendi la vitamina c. poi riposa", True),  # c. without a number still trips
        ("the U.K. office opens at 9", False),
        ("check https://a.com/x.y now", False),
        ("e.g. this should not count", False),
        ("wait... what", False),
        ("wait...", False),
        ("1. eggs\n2. milk", False),
        ("here are steps:\n1. open\n2. run", False),
        ("1.", False),
        ("1. one thought. and another", True),
        ("1. Hello 2. Hi", True),
    ]:
        assert text_after_full_stop(msg) is want, msg
