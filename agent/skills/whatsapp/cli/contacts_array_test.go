package main

import (
	"strings"
	"testing"

	waProto "go.mau.fi/whatsmeow/binary/proto"
	"google.golang.org/protobuf/proto"
)

func TestExtractTextContentReadsEverySharedContact(t *testing.T) {
	msg := &waProto.Message{ContactsArrayMessage: &waProto.ContactsArrayMessage{
		Contacts: []*waProto.ContactMessage{
			{DisplayName: proto.String("Ann"), Vcard: proto.String("BEGIN:VCARD\nTEL;type=CELL:+44 7700 900001\nEND:VCARD")},
			{DisplayName: proto.String("Ben"), Vcard: proto.String("BEGIN:VCARD\nTEL;type=CELL:+44 7700 900002\nEND:VCARD")},
		},
	}}
	got := extractTextContent(msg)
	for _, want := range []string{"Ann", "900001", "Ben", "900002"} {
		if !strings.Contains(got, want) {
			t.Fatalf("extractTextContent() = %q, missing %q", got, want)
		}
	}
}
