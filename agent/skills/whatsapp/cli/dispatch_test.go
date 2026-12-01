package main

import (
	"slices"
	"testing"
)

// TestLookupCommandAliases pins the short-alias-to-canonical resolution the command
// registry performs.
func TestLookupCommandAliases(t *testing.T) {
	cases := []struct {
		input string
		want  string
	}{
		{"send", "send-message"},
		{"messages", "list-messages"},
		{"chats", "list-chats"},
		{"contacts", "list-contacts"},
		{"search-contacts", "list-contacts"},
		{"groups", "list-groups"},
		{"file", "send-file"},
		{"react", "send-reaction"},
		{"rename", "rename-group"},
		{"delivery", "check-delivery"},
		{"send-message", "send-message"},
		{"clear-all-chats", "clear-all-chats"},
	}
	for _, c := range cases {
		cmd, ok := lookupCommand(c.input)
		if !ok {
			t.Fatalf("lookupCommand(%q) not found", c.input)
		}
		if cmd.name != c.want {
			t.Errorf("lookupCommand(%q).name = %q, want %q", c.input, cmd.name, c.want)
		}
	}
}

// TestProfileCommandMapping pins the friendly `whatsapp profile <sub>` surface to
// the canonical set-profile-* commands (which stay directly usable).
func TestProfileCommandMapping(t *testing.T) {
	cases := []struct {
		sub     string
		command string
		flag    string
		ok      bool
	}{
		{"name", "set-profile-name", "name", true},
		{"photo", "set-profile-photo", "file", true},
		{"bogus", "", "", false},
	}
	for _, tc := range cases {
		command, flag, ok := profileCommand(tc.sub)
		if ok != tc.ok || command != tc.command || flag != tc.flag {
			t.Errorf("profileCommand(%q) = (%q,%q,%v), want (%q,%q,%v)", tc.sub, command, flag, ok, tc.command, tc.flag, tc.ok)
		}
		if tc.ok {
			if _, found := lookupCommand(command); !found {
				t.Errorf("profile maps to %q which is not a registered command", command)
			}
		}
	}
}

func TestLookupCommandUnknown(t *testing.T) {
	if _, ok := lookupCommand("definitely-not-a-command"); ok {
		t.Error("lookupCommand returned ok for unknown command")
	}
	// serve and authenticate are handled specially in main, not socket commands.
	if _, ok := lookupCommand("serve"); ok {
		t.Error("serve must not be a registry command")
	}
}

// TestCommandWriteFlags pins the read-only block set the registry carries.
func TestCommandWriteFlags(t *testing.T) {
	writeExpected := map[string]bool{
		"send-message": true, "send-file": true, "send-reaction": true,
		"send-audio": true, "add-contact": true, "remove-contact": true,
		"leave-group": true, "create-group": true, "rename-group": true,
		"update-group-participants": true, "set-group-photo": true, "set-group-description": true,
		"set-profile-photo": true, "set-profile-name": true,
		"revoke-message": true, "archive-chat": true, "archive-all-chats": true,
		"delete-chat": true, "clear-all-chats": true,
		"call": true, "say": true, "hangup": true,
	}
	for _, cmd := range commands {
		want := writeExpected[cmd.name]
		if cmd.write != want {
			t.Errorf("command %q write = %v, want %v", cmd.name, cmd.write, want)
		}
	}
}

// TestCommandPositionals pins the positional-to-flag rewrite specs the registry carries.
func TestCommandPositionals(t *testing.T) {
	positionalExpected := map[string][]string{
		"send-message":          {"to", "message"},
		"list-messages":         {"to"},
		"send-file":             {"to", "file-path"},
		"send-reaction":         {"to", "message-id", "emoji"},
		"add-contact":           {"name", "phone"},
		"remove-contact":        {"identifier"},
		"leave-group":           {"group"},
		"backfill":              {"to"},
		"rename-group":          {"group", "name"},
		"set-group-description": {"group", "description"},
		"set-profile-photo":     {"file"},
		"set-profile-name":      {"name"},
		"check-delivery":        {"message-id"},
		"delete-chat":           {"to"},
		"archive-chat":          {"to"},
		"call":                  {"to"},
		"say":                   {"text"},
	}
	for _, cmd := range commands {
		want := positionalExpected[cmd.name]
		if len(cmd.positionals) != len(want) {
			t.Errorf("command %q positionals = %v, want %v", cmd.name, cmd.positionals, want)
			continue
		}
		for i := range want {
			if cmd.positionals[i] != want[i] {
				t.Errorf("command %q positionals = %v, want %v", cmd.name, cmd.positionals, want)
				break
			}
		}
	}
}

// A bare `-` is the stdin body, so `send <to> -` must reach the client as `--message -` for the
// heredoc to be read; only a real flag ends the positionals.
func TestRewritePositionals(t *testing.T) {
	send, _ := lookupCommand("send")
	cases := []struct {
		args []string
		want []string
	}{
		{[]string{"+15550000000", "hi"}, []string{"--to", "+15550000000", "--message", "hi"}},
		{[]string{"+15550000000", "-"}, []string{"--to", "+15550000000", "--message", "-"}},
		{[]string{"+15550000000", "-", "--longform"}, []string{"--to", "+15550000000", "--message", "-", "--longform"}},
		{[]string{"+15550000000", "--message", "-"}, []string{"--to", "+15550000000", "--message", "-"}},
		{[]string{"--to", "+15550000000", "hi"}, []string{"--to", "+15550000000", "hi"}},
	}
	for _, c := range cases {
		if got := rewritePositionals(send, c.args); !slices.Equal(got, c.want) {
			t.Errorf("rewritePositionals(%q) = %q, want %q", c.args, got, c.want)
		}
	}
}
