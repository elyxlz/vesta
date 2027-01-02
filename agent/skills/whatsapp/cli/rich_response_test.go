package main

import (
	"reflect"
	"testing"

	waProto "go.mau.fi/whatsmeow/binary/proto"
	"go.mau.fi/whatsmeow/proto/waAICommonDeprecated"
	"go.mau.fi/whatsmeow/proto/waE2E"
	"google.golang.org/protobuf/proto"
)

func forwardedBotAnswer() *waE2E.Message {
	return &waE2E.Message{BotForwardedMessage: &waE2E.FutureProofMessage{Message: &waE2E.Message{
		RichResponseMessage: &waE2E.AIRichResponseMessage{
			ContextInfo: &waE2E.ContextInfo{IsForwarded: proto.Bool(true)},
			Submessages: []*waAICommonDeprecated.AIRichResponseSubMessage{
				{MessageText: proto.String("Intro.")},
				{TableMetadata: &waAICommonDeprecated.AIRichResponseTableMetadata{
					Title: proto.String("Years"),
					Rows: []*waAICommonDeprecated.AIRichResponseTableMetadata_AIRichResponseTableRow{
						{Items: []string{"Year", "Event"}}, {Items: []string{"284", "Start"}},
					}}},
				{MessageText: proto.String("Closing.")},
			},
		},
	}}}
}

func TestForwardedBotAnswerIsRead(t *testing.T) {
	wrapped := forwardedBotAnswer()
	want := "Intro.\n\nYears\nYear\tEvent\n284\tStart\n\nClosing."
	for name, msg := range map[string]*waE2E.Message{
		"wrapped": wrapped, "bare": wrapped.GetBotForwardedMessage().GetMessage(),
	} {
		if got := extractTextContent(msg); got != want {
			t.Errorf("%s: got %q, want %q", name, got, want)
		}
		if !isMessageForwarded(msg) {
			t.Errorf("%s: forwarded flag lost", name)
		}
	}
}

func TestUnreadableFieldsNamesOnlyContentTypes(t *testing.T) {
	routine := &waProto.Message{
		SenderKeyDistributionMessage: &waE2E.SenderKeyDistributionMessage{},
		MessageContextInfo:           &waE2E.MessageContextInfo{},
	}
	if got := unreadableFields(routine); got != nil {
		t.Fatalf("routine message reported as %v", got)
	}
	poll := &waProto.Message{PollCreationMessage: &waE2E.PollCreationMessage{}, MessageContextInfo: &waE2E.MessageContextInfo{}}
	if got := unreadableFields(poll); !reflect.DeepEqual(got, []string{"pollCreationMessage"}) {
		t.Fatalf("got %v", got)
	}
	if got := unreadableFields(nil); got != nil {
		t.Fatalf("nil message reported as %v", got)
	}
}
