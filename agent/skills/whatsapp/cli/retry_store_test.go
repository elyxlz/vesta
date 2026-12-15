package main

import (
	"context"
	"testing"

	"go.mau.fi/whatsmeow/proto/waAdv"
	"go.mau.fi/whatsmeow/proto/waE2E"
	"go.mau.fi/whatsmeow/types"
	waLog "go.mau.fi/whatsmeow/util/log"
	"google.golang.org/protobuf/proto"
)

// TestRetryStoreSurvivesRestart proves a sent message stays answerable for a retry
// receipt after the daemon restarts: the client persists outgoing plaintext, and a
// fresh client over the same data dir finds it, including under the peer's alt JID.
func TestRetryStoreSurvivesRestart(t *testing.T) {
	ctx := context.Background()
	dir := t.TempDir()
	pn := types.JID{User: "15551239999", Server: types.DefaultUserServer}
	lid := types.JID{User: "123456789", Server: types.HiddenUserServer}
	sent := &waE2E.Message{Conversation: proto.String("hello")}

	first, err := NewWhatsAppClient(dir, "", "personal", true, true, map[string]bool{}, waLog.Noop)
	if err != nil {
		t.Fatalf("NewWhatsAppClient: %v", err)
	}
	if !first.client.UseRetryMessageStore {
		t.Fatal("UseRetryMessageStore is off, so retry receipts only see the in-memory cache")
	}
	first.client.Store.ID = &types.JID{User: "15551230000", Server: types.DefaultUserServer}
	first.client.Store.Account = &waAdv.ADVSignedDeviceIdentity{
		Details: []byte{}, AccountSignature: make([]byte, 64), AccountSignatureKey: make([]byte, 32), DeviceSignature: make([]byte, 64),
	}
	if err := first.client.Store.Save(ctx); err != nil {
		t.Fatalf("save device: %v", err)
	}
	buf, err := proto.Marshal(sent)
	if err != nil {
		t.Fatalf("marshal: %v", err)
	}
	if err := first.client.Store.EventBuffer.AddOutgoingEvent(ctx, pn, "MSG-SENT", "wa", buf); err != nil {
		t.Fatalf("AddOutgoingEvent: %v", err)
	}
	first.Disconnect()

	second, err := NewWhatsAppClient(dir, "", "personal", true, true, map[string]bool{}, waLog.Noop)
	if err != nil {
		t.Fatalf("reopen NewWhatsAppClient: %v", err)
	}
	t.Cleanup(second.Disconnect)
	format, got, err := second.client.Store.EventBuffer.GetOutgoingEvent(ctx, lid, pn, "MSG-SENT")
	if err != nil {
		t.Fatalf("GetOutgoingEvent after restart: %v", err)
	}
	var msg waE2E.Message
	if err := proto.Unmarshal(got, &msg); err != nil {
		t.Fatalf("unmarshal: %v", err)
	}
	if format != "wa" || msg.GetConversation() != "hello" {
		t.Errorf("got format %q text %q, want wa/hello", format, msg.GetConversation())
	}
}
