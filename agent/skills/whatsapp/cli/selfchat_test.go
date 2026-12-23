package main

import (
	"context"
	"path/filepath"
	"testing"
	"time"

	"go.mau.fi/whatsmeow"
	waProto "go.mau.fi/whatsmeow/binary/proto"
	"go.mau.fi/whatsmeow/store/sqlstore"
	"go.mau.fi/whatsmeow/types"
	"go.mau.fi/whatsmeow/types/events"
	waLog "go.mau.fi/whatsmeow/util/log"
	"google.golang.org/protobuf/proto"
)

const (
	selfPhone = "447700900123"
	selfLID   = "123456789012345"
	// The daemon's own companion device; the user's phone is device 0.
	selfDevice = 7
)

// newSelfChatTestClient is newEditTestClient linked as selfPhone, so handleMessage can tell
// the user's own "message yourself" chat and this device's own sends apart.
func newSelfChatTestClient(t *testing.T) (*WhatsAppClient, string) {
	t.Helper()
	wac, notifDir := newEditTestClient(t)
	ctx := context.Background()
	container, err := sqlstore.New(ctx, "sqlite3", "file:"+filepath.Join(t.TempDir(), "whatsmeow.db")+"?_foreign_keys=on", nil)
	if err != nil {
		t.Fatalf("failed to open whatsmeow store: %v", err)
	}
	t.Cleanup(func() { container.Close() })
	device := container.NewDevice()
	device.LIDs = container.LIDMap
	id := types.NewADJID(selfPhone, 0, selfDevice)
	device.ID = &id
	device.LID = types.NewJID(selfLID, types.HiddenUserServer)
	if err := device.LIDs.PutLIDMapping(ctx, device.LID, types.NewJID(selfPhone, types.DefaultUserServer)); err != nil {
		t.Fatalf("failed to seed LID mapping: %v", err)
	}
	wac.client = whatsmeow.NewClient(device, waLog.Noop)
	for _, chat := range []string{selfPhone + "@s.whatsapp.net", selfLID + "@lid"} {
		if err := wac.store.StoreChat(chat, "Me", time.Now()); err != nil {
			t.Fatalf("failed to store chat: %v", err)
		}
	}
	return wac, notifDir
}

func fromMeEvent(id string, chat, sender types.JID) *events.Message {
	return &events.Message{
		Info: types.MessageInfo{
			ID:        types.MessageID(id),
			Timestamp: time.Now(),
			MessageSource: types.MessageSource{
				Chat: chat, Sender: sender, IsFromMe: true,
			},
		},
		Message: &waProto.Message{Conversation: proto.String("hello from the phone")},
	}
}

func TestSelfChatMessageFromThePhoneNotifies(t *testing.T) {
	for _, server := range []string{types.DefaultUserServer, types.HiddenUserServer} {
		t.Run(server, func(t *testing.T) {
			wac, notifDir := newSelfChatTestClient(t)
			user := selfPhone
			if server == types.HiddenUserServer {
				user = selfLID
			}
			chat := types.NewJID(user, server)
			phone := types.NewADJID(user, 0, 0)
			phone.Server = server

			wac.eventHandler(fromMeEvent("MSG-SELF", chat, phone))

			if got := soleNotif(t, notifDir); got.Message != "hello from the phone" {
				t.Errorf("message = %q, want the self-chat text", got.Message)
			}
		})
	}
}

func TestOwnSendsIntoSelfChatDoNotNotify(t *testing.T) {
	wac, notifDir := newSelfChatTestClient(t)
	chat := types.NewJID(selfPhone, types.DefaultUserServer)

	// Echo of a send from this device.
	wac.eventHandler(fromMeEvent("MSG-ECHO", chat, types.NewADJID(selfPhone, 0, selfDevice)))

	// A send recordOutgoingMessage already filed, arriving attributed to another device.
	wac.recordOutgoingMessage(chat, StoreMessageParams{ID: "MSG-SENT", Content: "hi"})
	wac.eventHandler(fromMeEvent("MSG-SENT", chat, types.NewADJID(selfPhone, 0, 0)))

	if notifs := readNotifs(t, notifDir); len(notifs) != 0 {
		t.Fatalf("own sends must not notify, got %+v", notifs)
	}
}

func TestFromMeMessageToSomeoneElseDoesNotNotify(t *testing.T) {
	wac, notifDir := newSelfChatTestClient(t)
	other, _ := types.ParseJID(testChatJID)

	wac.eventHandler(fromMeEvent("MSG-OTHER", other, types.NewADJID(selfPhone, 0, 0)))

	if notifs := readNotifs(t, notifDir); len(notifs) != 0 {
		t.Fatalf("a from-me message to another chat must not notify, got %+v", notifs)
	}
}
