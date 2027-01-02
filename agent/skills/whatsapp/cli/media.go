package main

import (
	"context"
	"fmt"
	"math"
	"math/rand/v2"
	"net/url"
	"os"
	"path/filepath"
	"sort"
	"strings"
	"time"

	"go.mau.fi/whatsmeow"
	waProto "go.mau.fi/whatsmeow/binary/proto"
	"go.mau.fi/whatsmeow/proto/waE2E"
	"go.mau.fi/whatsmeow/types"
	"google.golang.org/protobuf/proto"
	"google.golang.org/protobuf/reflect/protoreflect"
)

// extractDirectPath returns the URL path + query (no host) so callers can
// populate the DirectPath proto field. whatsmeow >= 2026-06-04 only consults
// DirectPath in Client.Download (URL alone returns ErrNoURLPresent), and its
// DownloadMediaWithPath appends "&hash=…&mms-type=…" directly to directPath,
// so the query string from the original URL (including the CDN signing
// params ccb/oh/oe/_nc_sid) must be preserved. Returns "" if rawURL is
// empty or unparseable.
func extractDirectPath(rawURL string) string {
	if rawURL == "" {
		return ""
	}
	u, err := url.Parse(rawURL)
	if err != nil {
		return ""
	}
	if u.RawQuery != "" {
		return u.Path + "?" + u.RawQuery
	}
	return u.Path
}

func (wac *WhatsAppClient) DownloadMedia(messageID, chatIdentifier, downloadPath string) (string, error) {
	if messageID == "" {
		return "", fmt.Errorf("message ID cannot be empty")
	}

	jid, err := wac.ResolveRecipient(chatIdentifier)
	if err != nil {
		return "", fmt.Errorf("failed to resolve chat: %v", err)
	}

	mediaInfo, err := wac.store.GetMessageMediaInfo(messageID, jid.String())
	if err != nil {
		return "", err
	}

	directPath := extractDirectPath(mediaInfo.URL)

	var downloadable whatsmeow.DownloadableMessage
	switch mediaInfo.MediaType {
	case MediaTypeImage:
		downloadable = &waProto.ImageMessage{
			URL: proto.String(mediaInfo.URL), DirectPath: proto.String(directPath),
			MediaKey:   mediaInfo.MediaKey,
			FileSHA256: mediaInfo.FileSHA256, FileEncSHA256: mediaInfo.FileEncSHA256,
			FileLength: proto.Uint64(mediaInfo.FileLength),
		}
	case MediaTypeVideo:
		downloadable = &waProto.VideoMessage{
			URL: proto.String(mediaInfo.URL), DirectPath: proto.String(directPath),
			MediaKey:   mediaInfo.MediaKey,
			FileSHA256: mediaInfo.FileSHA256, FileEncSHA256: mediaInfo.FileEncSHA256,
			FileLength: proto.Uint64(mediaInfo.FileLength),
		}
	case MediaTypeAudio:
		downloadable = &waProto.AudioMessage{
			URL: proto.String(mediaInfo.URL), DirectPath: proto.String(directPath),
			MediaKey:   mediaInfo.MediaKey,
			FileSHA256: mediaInfo.FileSHA256, FileEncSHA256: mediaInfo.FileEncSHA256,
			FileLength: proto.Uint64(mediaInfo.FileLength),
		}
	case MediaTypeDocument:
		downloadable = &waProto.DocumentMessage{
			URL: proto.String(mediaInfo.URL), DirectPath: proto.String(directPath),
			MediaKey:   mediaInfo.MediaKey,
			FileSHA256: mediaInfo.FileSHA256, FileEncSHA256: mediaInfo.FileEncSHA256,
			FileLength: proto.Uint64(mediaInfo.FileLength),
		}
	default:
		return "", fmt.Errorf("unsupported media type: %s", mediaInfo.MediaType)
	}

	data, err := wac.client.Download(context.Background(), downloadable)
	if err != nil {
		return "", fmt.Errorf("failed to download media: %v", err)
	}

	savePath := downloadPath
	if savePath == "" {
		downloadsDir := filepath.Join(wac.dataDir, "downloads")
		if err := os.MkdirAll(downloadsDir, 0755); err != nil {
			return "", fmt.Errorf("failed to create downloads directory: %v", err)
		}
		filename := mediaInfo.Filename
		if filename == "" {
			ext := getExtensionForMediaType(mediaInfo.MediaType)
			filename = fmt.Sprintf("%s_%s%s", messageID, time.Now().Format("20060102_150405"), ext)
		}
		savePath = filepath.Join(downloadsDir, filename)
	} else {
		if err := validateFilePath(downloadPath); err != nil {
			return "", fmt.Errorf("invalid download path: %v", err)
		}
	}

	if err := os.MkdirAll(filepath.Dir(savePath), 0755); err != nil {
		return "", fmt.Errorf("failed to create directory: %v", err)
	}
	if err := os.WriteFile(savePath, data, 0644); err != nil {
		return "", fmt.Errorf("failed to save file: %v", err)
	}

	return savePath, nil
}

// reactionSenderJID picks the "original sender" half of a reaction's message key. In a direct chat
// the sender is the chat itself, which holds for a LID chat exactly as it does for a phone-number
// one: isDirectChatJID is the same test send, calls, and contact lookup already use, so a chat you
// can message is a chat you can react in. Groups need the stored per-message sender. Returns an
// empty failure string on success.
func (wac *WhatsAppClient) reactionSenderJID(jid types.JID, messageID string) (types.JID, string) {
	if isDirectChatJID(jid) {
		return jid, ""
	}
	if jid.Server != types.GroupServer {
		return types.JID{}, fmt.Sprintf("Unsupported chat type: %s", jid.Server)
	}

	wac.sendersMutex.RLock()
	storedSender := wac.messageSenders[messageID]
	wac.sendersMutex.RUnlock()
	if storedSender == "" {
		return types.JID{}, "Message sender not found for group reaction"
	}
	senderJID, err := types.ParseJID(storedSender)
	if err != nil {
		return types.JID{}, fmt.Sprintf("Could not resolve the original sender for this message: %v", err)
	}
	return senderJID, ""
}

func (wac *WhatsAppClient) SendReaction(messageID, emoji, chatIdentifier string) (bool, string) {
	jid, err := wac.ResolveRecipient(chatIdentifier)
	if err != nil {
		return false, fmt.Sprintf("Failed to resolve chat: %v", err)
	}

	senderJID, failure := wac.reactionSenderJID(jid, messageID)
	if failure != "" {
		return false, failure
	}

	reactionMsg := wac.client.BuildReaction(jid, senderJID, messageID, emoji)
	sendCtx, cancelSend := context.WithTimeout(context.Background(), SendTimeout)
	defer cancelSend()
	_, err = wac.client.SendMessage(sendCtx, jid, reactionMsg)
	if err != nil {
		return false, wac.classifySendError("send reaction", err)
	}

	action := "sent"
	if emoji == "" {
		action = "removed"
	}
	return true, fmt.Sprintf("Reaction %s successfully", action)
}

func (wac *WhatsAppClient) RevokeMessage(messageID, chatIdentifier string) (bool, string) {
	jid, err := wac.ResolveRecipient(chatIdentifier)
	if err != nil {
		return false, fmt.Sprintf("Failed to resolve chat: %v", err)
	}
	if err := wac.EnsureConnected(); err != nil {
		return false, err.Error()
	}

	revokeCtx, cancelRevoke := context.WithTimeout(context.Background(), SendTimeout)
	defer cancelRevoke()
	resp, err := wac.client.RevokeMessage(revokeCtx, jid, types.MessageID(messageID))
	if err != nil {
		return false, wac.classifySendError("revoke message", err)
	}
	return true, fmt.Sprintf("Message revoked successfully (revocation ID: %s)", resp.ID)
}

func mediaTypeToString(mt whatsmeow.MediaType) string {
	switch mt {
	case whatsmeow.MediaImage:
		return MediaTypeImage
	case whatsmeow.MediaVideo:
		return MediaTypeVideo
	case whatsmeow.MediaAudio:
		return MediaTypeAudio
	case whatsmeow.MediaDocument:
		return MediaTypeDocument
	default:
		return ""
	}
}

func getExtensionForMediaType(mediaType string) string {
	switch mediaType {
	case MediaTypeImage:
		return ".jpg"
	case MediaTypeVideo:
		return ".mp4"
	case MediaTypeAudio:
		return ".ogg"
	default:
		return ".bin"
	}
}

func detectMediaType(filePath string) (whatsmeow.MediaType, string) {
	ext := strings.ToLower(filepath.Ext(filePath))
	switch ext {
	case ".jpg", ".jpeg":
		return whatsmeow.MediaImage, "image/jpeg"
	case ".png":
		return whatsmeow.MediaImage, "image/png"
	case ".gif":
		return whatsmeow.MediaImage, "image/gif"
	case ".webp":
		return whatsmeow.MediaImage, "image/webp"
	case ".mp4":
		return whatsmeow.MediaVideo, "video/mp4"
	case ".mov":
		return whatsmeow.MediaVideo, "video/quicktime"
	case ".avi":
		return whatsmeow.MediaVideo, "video/x-msvideo"
	case ".mkv":
		return whatsmeow.MediaVideo, "video/x-matroska"
	case ".webm":
		return whatsmeow.MediaVideo, "video/webm"
	case ".mp3":
		return whatsmeow.MediaAudio, "audio/mpeg"
	case ".ogg":
		return whatsmeow.MediaAudio, "audio/ogg"
	case ".m4a":
		return whatsmeow.MediaAudio, "audio/mp4"
	case ".wav":
		return whatsmeow.MediaAudio, "audio/wav"
	case ".pdf":
		return whatsmeow.MediaDocument, "application/pdf"
	case ".doc":
		return whatsmeow.MediaDocument, "application/msword"
	case ".docx":
		return whatsmeow.MediaDocument, "application/vnd.openxmlformats-officedocument.wordprocessingml.document"
	case ".xls":
		return whatsmeow.MediaDocument, "application/vnd.ms-excel"
	case ".xlsx":
		return whatsmeow.MediaDocument, "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet"
	case ".ppt":
		return whatsmeow.MediaDocument, "application/vnd.ms-powerpoint"
	case ".pptx":
		return whatsmeow.MediaDocument, "application/vnd.openxmlformats-officedocument.presentationml.presentation"
	case ".txt":
		return whatsmeow.MediaDocument, "text/plain"
	case ".csv":
		return whatsmeow.MediaDocument, "text/csv"
	case ".zip":
		return whatsmeow.MediaDocument, "application/zip"
	case ".md":
		return whatsmeow.MediaDocument, "text/markdown"
	case ".vcf":
		return whatsmeow.MediaDocument, "text/vcard"
	case ".ics":
		return whatsmeow.MediaDocument, "text/calendar"
	default:
		return whatsmeow.MediaDocument, "application/octet-stream"
	}
}

func validateFilePath(path string) error {
	if path == "" {
		return fmt.Errorf("file path cannot be empty")
	}
	cleanPath := filepath.Clean(path)
	absPath, err := filepath.Abs(cleanPath)
	if err != nil {
		return fmt.Errorf("invalid file path: %v", err)
	}
	if strings.Contains(absPath, "..") {
		return fmt.Errorf("path traversal detected in file path")
	}
	return nil
}

func extractTextContent(msg *waProto.Message) string {
	if msg == nil {
		return ""
	}
	if msg.GetConversation() != "" {
		return msg.GetConversation()
	}
	if ext := msg.GetExtendedTextMessage(); ext != nil {
		return ext.GetText()
	}
	if img := msg.GetImageMessage(); img != nil && img.GetCaption() != "" {
		return img.GetCaption()
	}
	if vid := msg.GetVideoMessage(); vid != nil && vid.GetCaption() != "" {
		return vid.GetCaption()
	}
	if doc := msg.GetDocumentMessage(); doc != nil && doc.GetCaption() != "" {
		return doc.GetCaption()
	}
	if contact := msg.GetContactMessage(); contact != nil {
		return formatContactCard(contact.GetDisplayName(), contact.GetVcard())
	}
	return extractRichResponseText(richResponse(msg))
}

// richResponse returns the Meta AI answer in msg, inside the wrapper a forwarded one arrives in or bare.
func richResponse(msg *waProto.Message) *waE2E.AIRichResponseMessage {
	if rich := msg.GetBotForwardedMessage().GetMessage().GetRichResponseMessage(); rich != nil {
		return rich
	}
	return msg.GetRichResponseMessage()
}

// extractRichResponseText flattens a Meta AI answer, which carries its text, tables and code
// as ordered submessages instead of a conversation body. Table cells are tab-separated.
func extractRichResponseText(rich *waE2E.AIRichResponseMessage) string {
	var parts []string
	for _, sub := range rich.GetSubmessages() {
		if text := strings.TrimSpace(sub.GetMessageText()); text != "" {
			parts = append(parts, text)
		}
		if table := sub.GetTableMetadata(); table != nil {
			var lines []string
			if table.GetTitle() != "" {
				lines = append(lines, table.GetTitle())
			}
			for _, row := range table.GetRows() {
				lines = append(lines, strings.Join(row.GetItems(), "\t"))
			}
			parts = append(parts, strings.Join(lines, "\n"))
		}
		var code strings.Builder
		for _, block := range sub.GetCodeMetadata().GetCodeBlocks() {
			code.WriteString(block.GetCodeContent())
		}
		if code.Len() > 0 {
			parts = append(parts, code.String())
		}
	}
	return strings.Join(parts, "\n\n")
}

// routineFields carry no user content, so a message holding only these is dropped quietly.
var routineFields = map[string]bool{
	"messageContextInfo":                         true,
	"senderKeyDistributionMessage":               true,
	"fastRatchetKeySenderKeyDistributionMessage": true,
	"protocolMessage":                            true,
	"reactionMessage":                            true,
	"encReactionMessage":                         true,
}

// unreadableFields names the populated message fields nothing here can read. Names only:
// the log never carries message content.
func unreadableFields(msg *waProto.Message) []string {
	var names []string
	msg.ProtoReflect().Range(func(field protoreflect.FieldDescriptor, _ protoreflect.Value) bool {
		if name := string(field.Name()); !routineFields[name] {
			names = append(names, name)
		}
		return true
	})
	sort.Strings(names)
	return names
}

func formatContactCard(displayName, vcard string) string {
	if displayName == "" && vcard == "" {
		return ""
	}
	phone := extractVCardPhone(vcard)
	if phone != "" {
		return fmt.Sprintf("[Contact: %s — %s]", displayName, phone)
	}
	return fmt.Sprintf("[Contact: %s]", displayName)
}

func extractVCardPhone(vcard string) string {
	for _, line := range strings.Split(vcard, "\n") {
		line = strings.TrimSpace(line)
		upper := strings.ToUpper(line)
		if strings.HasPrefix(upper, "TEL") {
			if idx := strings.Index(line, ":"); idx >= 0 {
				phone := strings.TrimSpace(line[idx+1:])
				if phone != "" {
					return phone
				}
			}
		}
	}
	return ""
}

// messageContextInfo returns the ContextInfo of whichever message variant
// carries one. The protobuf getters are nil-safe, so callers can chain further
// Get* accessors on the result without a nil check.
func messageContextInfo(msg *waProto.Message) *waProto.ContextInfo {
	if msg == nil {
		return nil
	}
	switch {
	case msg.GetExtendedTextMessage() != nil:
		return msg.GetExtendedTextMessage().GetContextInfo()
	case msg.GetImageMessage() != nil:
		return msg.GetImageMessage().GetContextInfo()
	case msg.GetVideoMessage() != nil:
		return msg.GetVideoMessage().GetContextInfo()
	case msg.GetDocumentMessage() != nil:
		return msg.GetDocumentMessage().GetContextInfo()
	case richResponse(msg) != nil:
		return richResponse(msg).GetContextInfo()
	}
	return nil
}

func isMessageForwarded(msg *waProto.Message) bool {
	return messageContextInfo(msg).GetIsForwarded()
}

// resolveMentionsInContent rewrites @<lid-or-phone> tokens in an incoming message's text
// to @<display name>, so a notification shows who was actually tagged instead of a raw
// numeric LID. A mention of our own account is rewritten to @<agent name> so the agent
// can tell when it is the one being addressed. General by construction: names come from
// the shared contact/LID stores and self-detection from our own JID + LID, so it works
// for any contact and any agent instance. No-op when the message carries no mentions.
func (wac *WhatsAppClient) resolveMentionsInContent(content string, msg *waProto.Message) string {
	ci := messageContextInfo(msg)
	if ci == nil {
		return content
	}
	mentioned := ci.GetMentionedJID()
	if len(mentioned) == 0 {
		return content
	}
	ownUser, ownLIDUser := "", ""
	if wac.client != nil && wac.client.Store != nil {
		if wac.client.Store.ID != nil {
			ownUser = wac.client.Store.ID.User
		}
		if !wac.client.Store.LID.IsEmpty() {
			ownLIDUser = wac.client.Store.LID.User
		}
	}
	selfName := os.Getenv("AGENT_NAME")
	if selfName == "" {
		selfName = "me"
	}
	for _, raw := range mentioned {
		jid, err := types.ParseJID(raw)
		if err != nil || jid.User == "" {
			continue
		}
		token := "@" + jid.User
		var name string
		if jid.User == ownUser || (ownLIDUser != "" && jid.User == ownLIDUser) {
			name = "@" + selfName
		} else {
			resolved := jid
			if isLIDServer(jid.Server) {
				if pn, err := wac.client.Store.LIDs.GetPNForLID(context.Background(), jid); err == nil && !pn.IsEmpty() {
					resolved = pn
				}
			}
			name = "@" + wac.getChatName(resolved)
		}
		content = strings.ReplaceAll(content, token, name)
	}
	return content
}

func extractQuoteContext(msg *waProto.Message) (quotedMessageID, quotedText string) {
	ci := messageContextInfo(msg)
	if ci == nil {
		return "", ""
	}
	quotedMessageID = ci.GetStanzaID()
	if qm := ci.GetQuotedMessage(); qm != nil {
		quotedText = extractTextContent(qm)
	}
	return quotedMessageID, quotedText
}

func extractMediaInfo(msg *waProto.Message) (
	mediaType, filename, url string,
	mediaKey, fileSHA256, fileEncSHA256 []byte,
	fileLength uint64,
) {
	if msg == nil {
		return
	}
	if img := msg.GetImageMessage(); img != nil {
		return MediaTypeImage, "", img.GetURL(),
			img.GetMediaKey(), img.GetFileSHA256(), img.GetFileEncSHA256(), img.GetFileLength()
	}
	if vid := msg.GetVideoMessage(); vid != nil {
		return MediaTypeVideo, "", vid.GetURL(),
			vid.GetMediaKey(), vid.GetFileSHA256(), vid.GetFileEncSHA256(), vid.GetFileLength()
	}
	if aud := msg.GetAudioMessage(); aud != nil {
		return MediaTypeAudio, "", aud.GetURL(),
			aud.GetMediaKey(), aud.GetFileSHA256(), aud.GetFileEncSHA256(), aud.GetFileLength()
	}
	if doc := msg.GetDocumentMessage(); doc != nil {
		return MediaTypeDocument, doc.GetFileName(), doc.GetURL(),
			doc.GetMediaKey(), doc.GetFileSHA256(), doc.GetFileEncSHA256(), doc.GetFileLength()
	}
	return
}

func analyzeOpusOgg(data []byte) (uint32, []byte) {
	duration := uint32(len(data) / 2000)
	if duration < 1 {
		duration = 1
	} else if duration > 300 {
		duration = 300
	}

	waveform := make([]byte, 64)
	rng := rand.New(rand.NewPCG(uint64(duration), uint64(duration)))
	for i := range waveform {
		pos := float64(i) / 64.0
		val := 35.0*math.Sin(pos*math.Pi*8) + (rng.Float64()-0.5)*15 + 50
		waveform[i] = byte(max(0, min(100, int(val))))
	}

	return duration, waveform
}
