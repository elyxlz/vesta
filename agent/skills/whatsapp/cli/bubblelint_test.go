package main

import "testing"

// TestBubbleLintPasses pins the sends that must reach the recipient untouched:
// short bubbles that end at their one mark (or carry none at all), and the
// protected spans (urls, decimals, initialisms, abbreviations, ellipses) whose
// dots must not read as full stops.
func TestBubbleLintPasses(t *testing.T) {
	cases := []string{
		"nope, nothing",
		"on it",
		"yep",
		"checked both folders, nothing from them either",
		"running late, see you at 8",
		"done, anything else?",                          // a trailing mark ends the bubble
		"one thought.",                                  // a trailing full stop ends the bubble
		"meet at 8.30 by the door",                      // decimal must not read as a full stop
		"the W.A.S.T.E. system is down",                 // initialism protected
		"see https://example.com/a.b.c for the details", // url protected
		"call Dr. Smith back today",                     // abbreviation protected
		"meet on Jan. 5",                                // month abbreviation protected
		"call Acme Inc. tomorrow",                       // company abbreviation protected
		"it's on Oxford Ave. somewhere",                 // street abbreviation protected
		"ask Jr. about it",                              // name suffix protected
		"see vol. 3 for that",                           // reference abbreviation protected
		"lo dice l'art. 5 della legge",                  // Italian article citation protected
		"artt. 3 e 4 del contratto",                     // plural article citation protected
		"scrivi all'avv. Rossi",                         // Italian title protected
		"fattura n. 12 del mese scorso",                 // Italian number abbreviation protected
		"cfr. lett. b del comma 2",                      // Italian reference abbreviations protected
		"le due rate del Mod. 5 non si rateizzano",      // Italian form number protected
		"mi serve il mod. F24",                          // Italian form code protected
		"via Roma 10 int. 6, secondo piano",             // Italian address interior protected
		"fg. 12 part. 345 sub. 7 al catasto",            // Italian cadastral refs protected
		"art. 19 c. 1 lett. g-bis",                      // Italian comma ref protected
		"wait... what",                                  // ellipsis is a beat, not a full stop
		"hmm... ok",                                     // ellipsis is a beat, not a full stop
		"it's in main.py",                               // no whitespace gap, so not a full stop
		"check example.com later",                       // no whitespace gap, so not a full stop
		"order off UGG.co.uk today, they do next-day",   // bare multi-part domain: an interior "co." must not read as a full stop
		"the site is sub-domain.example.co.uk honestly", // hyphenated multi-part host protected too
		"protocollata, INPS.7010.10/12/2026.0801072",    // dotted id: a digit-led segment must not split out as a decimal
		"ver 2.10.3 is out",                             // dotted version number is one token too
		"1. eggs\n2. milk",                              // multiline numbered list: line-leading markers are not full stops
		"1. eggs\n2) milk",                              // "2)" marker style is also exempt
		"here are steps:\n1. open\n2. run",              // list under a lead-in line
		"- eggs\n- milk",                                // bullets carry no dot, so they always passed
		"Is one of you in Sardinia? ☀️",                 // a trailing emoji decorates the bubble, not a second thought
		"ok! 👍",                                         // same for a thumbs-up
		"done. 🚀🚀",                                      // several trailing emoji still decorate one bubble
	}
	for _, msg := range cases {
		if reason := bubbleLintReason(msg); reason != "" {
			t.Errorf("bubbleLintReason(%q) = %q, want pass", msg, reason)
		}
	}
}

// TestBubbleLintBlocks pins the walls that must be rejected so the agent re-sends
// as several short bubbles. Anything past a full stop is a second thought.
func TestBubbleLintBlocks(t *testing.T) {
	cases := []struct {
		name string
		msg  string
	}{
		{"text after a full stop", "hey. ok"},
		{"two sentences in one bubble", "done. anything else?"},
		{"three sentences in one bubble", "i checked the first folder. then the second one. nothing in either."},
		{"text after a question mark", "hey! how are you?"},
		{"text after an exclamation mark", "nice! on it"},
		{"ellipsis does not license a later full stop", "wait... what. ok"},
		// An abbreviation that can end a thought would hide these walls, so none is protected.
		{"no. is not protected", "the answer is no. anyway i tried"},
		{"etc. is not protected", "eggs, milk, etc. also bread"},
		{"sec. is not protected", "one sec. i'll check"},
		{"min. is not protected", "takes 20 min. i'll wait"},
		{"art. without a number is not protected", "she loves art. anyway i tried"},
		{"rag. without a name is not protected", "wipe it with a rag. then dry it"},
		// Only a line-leading marker is exempt: a single-line "1. x 2. y" has a mid-line
		// "2." that still reads as a wall, and a real full stop inside an item still trips.
		{"mid-line marker on one line is a wall", "1. Hello 2. Hi"},
		{"real full stop inside a list item", "1. one thought. and another"},
		{"emoji then words is still a second thought", "done! ☀️ see you tomorrow"},
		{"long single sentence", "so the thing about the deploy is that it kept timing out on the build step and i had to bump the worker memory and also tweak the cache config and re-run it twice and then clear the layer cache before it finally went green for us this afternoon"},
	}
	for _, c := range cases {
		if reason := bubbleLintReason(c.msg); reason == "" {
			t.Errorf("%s: bubbleLintReason(%q) passed, want a block reason", c.name, c.msg)
		}
	}
}

// TestTextAfterFullStop pins the detector directly, including the protected
// spans that must not read as full stops.
func TestTextAfterFullStop(t *testing.T) {
	cases := []struct {
		msg  string
		want bool
	}{
		{"one thought", false},
		{"one thought.", false},
		{"hey. ok", true},
		{"first. second.", true},
		{"first. second. third.", true},
		{"meet at 8.30 sharp", false},
		{"order off ugg.co.uk today", false},
		{"go to example.com. then leave", true},    // domain then a real second thought still trips
		{"costa 8.6. poi esco", true},              // decimal then a real second thought still trips
		{"era tutto mod. poi altro", true},         // mod. without a number or capital still trips
		{"prendi la vitamina c. poi riposa", true}, // c. without a number still trips
		{"the U.K. office opens at 9", false},
		{"check https://a.com/x.y now", false},
		{"e.g. this should not count", false},
		{"wait... what", false},
		{"wait...", false},
		{"1. eggs\n2. milk", false},
		{"here are steps:\n1. open\n2. run", false},
		{"1.", false},
		{"1. one thought. and another", true},
		{"1. Hello 2. Hi", true},
	}
	for _, c := range cases {
		if got := textAfterFullStop(c.msg); got != c.want {
			t.Errorf("textAfterFullStop(%q) = %v, want %v", c.msg, got, c.want)
		}
	}
}
