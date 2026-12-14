package main

import (
	"encoding/json"
	"os"
	"path/filepath"
	"strings"
	"testing"

	"go.mau.fi/whatsmeow/types/events"
)

func undecryptableEvent() *events.UndecryptableMessage {
	return &events.UndecryptableMessage{Info: inboundEvent(nil).Info, IsUnavailable: true}
}

func readUndecryptableNotifs(t *testing.T, dir string) []undecryptableNotif {
	t.Helper()
	entries, err := os.ReadDir(dir)
	if err != nil {
		t.Fatalf("failed to read notifications dir: %v", err)
	}
	notifs := make([]undecryptableNotif, 0, len(entries))
	for _, entry := range entries {
		raw, err := os.ReadFile(filepath.Join(dir, entry.Name()))
		if err != nil {
			t.Fatalf("failed to read notification: %v", err)
		}
		var n undecryptableNotif
		if err := json.Unmarshal(raw, &n); err != nil {
			t.Fatalf("notification is not valid json: %v", err)
		}
		notifs = append(notifs, n)
	}
	return notifs
}

func TestUndecryptableMessageIsNotified(t *testing.T) {
	wac, notifDir := newEditTestClient(t)

	wac.eventHandler(undecryptableEvent())

	notifs := readUndecryptableNotifs(t, notifDir)
	if len(notifs) != 1 {
		t.Fatalf("expected exactly one notification, got %d: %+v", len(notifs), notifs)
	}
	got := notifs[0]
	if got.Source != "whatsapp" || got.Type != "undecryptable" {
		t.Errorf("source/type = %q/%q, want whatsapp/undecryptable", got.Source, got.Type)
	}
	if got.MessageID != "MSG-PROTOCOL" {
		t.Errorf("message_id = %q, want the undecryptable message's id", got.MessageID)
	}
	if got.ChatJID != testChatJID || got.ChatType != "direct" {
		t.Errorf("chat_jid/chat_type = %q/%q, want %q/direct", got.ChatJID, got.ChatType, testChatJID)
	}
	if got.ContactName == "" {
		t.Error("contact_name is empty, want the sender named")
	}
	if !strings.Contains(got.ReplyCommand, "whatsapp send") {
		t.Errorf("reply_command = %q, want a whatsapp send command", got.ReplyCommand)
	}
	if !strings.Contains(got.ReplyHint, "resend") {
		t.Errorf("reply_hint = %q, want it to suggest asking for a resend", got.ReplyHint)
	}
}

func TestUndecryptableMessageSkipsSilentCases(t *testing.T) {
	cases := map[string]func(*events.UndecryptableMessage){
		"view once": func(e *events.UndecryptableMessage) { e.UnavailableType = events.UnavailableTypeViewOnce },
		"hidden":    func(e *events.UndecryptableMessage) { e.DecryptFailMode = events.DecryptFailHide },
		"from me":   func(e *events.UndecryptableMessage) { e.Info.IsFromMe = true },
	}
	for name, mutate := range cases {
		t.Run(name, func(t *testing.T) {
			wac, notifDir := newEditTestClient(t)
			evt := undecryptableEvent()
			mutate(evt)

			wac.eventHandler(evt)

			if notifs := readUndecryptableNotifs(t, notifDir); len(notifs) != 0 {
				t.Errorf("wrote %d notifications, want none", len(notifs))
			}
		})
	}
}
