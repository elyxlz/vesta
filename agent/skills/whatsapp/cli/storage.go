package main

import (
	"context"
	"database/sql"
	"fmt"
	"os"
	"path/filepath"
	"strings"
	"time"

	_ "github.com/mattn/go-sqlite3"
	"go.mau.fi/whatsmeow/types"
)

type MessageStore struct {
	db *sql.DB
}

func NewMessageStore(dataDir string) (*MessageStore, error) {
	dbPath := filepath.Join(dataDir, "messages.db")

	if err := os.MkdirAll(dataDir, 0755); err != nil {
		return nil, fmt.Errorf("failed to create data directory: %v", err)
	}

	db, err := sql.Open("sqlite3", fmt.Sprintf("%s?_foreign_keys=on&_journal_mode=WAL&_busy_timeout=%d", dbPath, SQLiteBusyTimeout.Milliseconds()))
	if err != nil {
		return nil, fmt.Errorf("failed to open message database: %v", err)
	}
	// SQLite allows only one writer; pin the pool to one connection so concurrent
	// callers queue instead of racing on separate connections (which would surface
	// as SQLITE_BUSY even with a busy_timeout set).
	db.SetMaxOpenConns(1)

	_, err = db.Exec(`
		CREATE TABLE IF NOT EXISTS chats (
			jid TEXT PRIMARY KEY,
			name TEXT,
			last_message_time TIMESTAMP
		);

		CREATE TABLE IF NOT EXISTS messages (
			id TEXT,
			chat_jid TEXT,
			sender TEXT,
			content TEXT,
			timestamp TIMESTAMP,
			is_from_me BOOLEAN,
			is_forwarded BOOLEAN DEFAULT 0,
			media_type TEXT,
			filename TEXT,
			url TEXT,
			media_key BLOB,
			file_sha256 BLOB,
			file_enc_sha256 BLOB,
			file_length INTEGER,
			delivery_status TEXT DEFAULT '',
			delivery_timestamp TIMESTAMP,
			PRIMARY KEY (id, chat_jid),
			FOREIGN KEY (chat_jid) REFERENCES chats(jid)
		);

		CREATE TABLE IF NOT EXISTS contacts (
			jid TEXT PRIMARY KEY,
			phone_number TEXT NOT NULL,
			name TEXT,
			added_at TIMESTAMP DEFAULT CURRENT_TIMESTAMP,
			updated_at TIMESTAMP DEFAULT CURRENT_TIMESTAMP
		);

		CREATE INDEX IF NOT EXISTS idx_messages_timestamp ON messages(timestamp);
		CREATE INDEX IF NOT EXISTS idx_messages_sender ON messages(sender);
		CREATE INDEX IF NOT EXISTS idx_messages_chat ON messages(chat_jid);
		CREATE INDEX IF NOT EXISTS idx_contacts_phone ON contacts(phone_number);
		CREATE INDEX IF NOT EXISTS idx_contacts_name ON contacts(name);
	`)
	if err != nil {
		db.Close()
		return nil, fmt.Errorf("failed to create tables: %v", err)
	}

	// Migrate old external content FTS table to standalone
	var ftsSQL sql.NullString
	db.QueryRow("SELECT sql FROM sqlite_master WHERE type='table' AND name='messages_fts'").Scan(&ftsSQL)
	if ftsSQL.Valid && strings.Contains(ftsSQL.String, "content=") {
		db.Exec("DROP TRIGGER IF EXISTS messages_ai")
		db.Exec("DROP TRIGGER IF EXISTS messages_ad")
		db.Exec("DROP TRIGGER IF EXISTS chats_au")
		db.Exec("DROP TABLE IF EXISTS messages_fts")
	}

	_, err = db.Exec(`
		CREATE VIRTUAL TABLE IF NOT EXISTS messages_fts USING fts5(
			content, chat_name, sender
		);

		CREATE TRIGGER IF NOT EXISTS messages_ai AFTER INSERT ON messages BEGIN
			INSERT INTO messages_fts(rowid, content, chat_name, sender)
			VALUES (new.rowid, new.content,
				(SELECT name FROM chats WHERE jid = new.chat_jid),
				new.sender);
		END;

		CREATE TRIGGER IF NOT EXISTS messages_ad AFTER DELETE ON messages BEGIN
			DELETE FROM messages_fts WHERE rowid = old.rowid;
		END;

		CREATE TRIGGER IF NOT EXISTS messages_au AFTER UPDATE OF content ON messages BEGIN
			UPDATE messages_fts SET content = new.content WHERE rowid = new.rowid;
		END;

		CREATE TRIGGER IF NOT EXISTS chats_au AFTER UPDATE OF name ON chats BEGIN
			DELETE FROM messages_fts WHERE rowid IN (
				SELECT rowid FROM messages WHERE chat_jid = new.jid
			);
			INSERT INTO messages_fts(rowid, content, chat_name, sender)
			SELECT m.rowid, m.content, new.name, m.sender
			FROM messages m WHERE m.chat_jid = new.jid;
		END;
	`)
	if err != nil {
		db.Close()
		return nil, fmt.Errorf("failed to create FTS index: %v", err)
	}

	// Migrate: add delivery_status and delivery_timestamp columns if missing
	var colCheck sql.NullString
	db.QueryRow("SELECT sql FROM sqlite_master WHERE type='table' AND name='messages'").Scan(&colCheck)
	if colCheck.Valid && !strings.Contains(colCheck.String, "delivery_status") {
		db.Exec("ALTER TABLE messages ADD COLUMN delivery_status TEXT DEFAULT ''")
		db.Exec("ALTER TABLE messages ADD COLUMN delivery_timestamp TIMESTAMP")
	}

	// One-time scrub: clear the WhatsApp profile names (pushnames) that direct chats once stored, so
	// a person with no saved contact holds no chat name that could collide with a saved contact's
	// name. SearchContacts reads chats rows only for `@s.whatsapp.net` jids, so those are exactly the
	// names to clear; saved names live in the contacts table and are untouched. getChatName writes a
	// number back on the next message.
	var schemaVersion int
	if err := db.QueryRow("PRAGMA user_version").Scan(&schemaVersion); err != nil {
		db.Close()
		return nil, fmt.Errorf("failed to read schema version: %v", err)
	}
	if schemaVersion < 1 {
		if _, err := db.Exec("UPDATE chats SET name = NULL WHERE jid LIKE '%@s.whatsapp.net' AND name IS NOT NULL"); err != nil {
			db.Close()
			return nil, fmt.Errorf("failed to clear stored profile names: %v", err)
		}
		if _, err := db.Exec("PRAGMA user_version = 1"); err != nil {
			db.Close()
			return nil, fmt.Errorf("failed to set schema version: %v", err)
		}
	}

	ms := &MessageStore{db: db}
	if err := ms.rebuildFTS(); err != nil {
		db.Close()
		return nil, err
	}
	return ms, nil
}

// Answering reports whether the store hands out its one connection within timeout. A
// connection held and never released blocks every reader, live notifications included.
func (ms *MessageStore) Answering(timeout time.Duration) bool {
	ctx, cancel := context.WithTimeout(context.Background(), timeout)
	defer cancel()
	return ms.db.PingContext(ctx) == nil
}

func (ms *MessageStore) Close() error {
	return ms.db.Close()
}

// Begin starts a transaction for batched writes.
func (ms *MessageStore) Begin() (*sql.Tx, error) {
	return ms.db.Begin()
}

// execer is satisfied by both *sql.DB and *sql.Tx.
type execer interface {
	Exec(query string, args ...any) (sql.Result, error)
}

func (ms *MessageStore) rebuildFTS() error {
	var count int
	if err := ms.db.QueryRow("SELECT COUNT(*) FROM messages_fts").Scan(&count); err != nil {
		return fmt.Errorf("failed to check FTS index: %v", err)
	}
	if count > 0 {
		// Repair FTS entries where chat_name is NULL — caused by messages being
		// stored before their chat row existed (fixed in handleHistorySync, but
		// repairs any entries created by older versions).
		ms.db.Exec(`DELETE FROM messages_fts WHERE chat_name IS NULL`)
		ms.db.Exec(`
			INSERT INTO messages_fts(rowid, content, chat_name, sender)
			SELECT m.rowid, m.content,
				(SELECT name FROM chats WHERE jid = m.chat_jid),
				m.sender
			FROM messages m
			WHERE m.content IS NOT NULL AND m.content != ''
			AND NOT EXISTS (SELECT 1 FROM messages_fts f WHERE f.rowid = m.rowid)
		`)
		return nil
	}
	var msgCount int
	if err := ms.db.QueryRow("SELECT COUNT(*) FROM messages").Scan(&msgCount); err != nil {
		return fmt.Errorf("failed to count messages: %v", err)
	}
	if msgCount == 0 {
		return nil
	}
	_, err := ms.db.Exec(`
		INSERT INTO messages_fts(rowid, content, chat_name, sender)
		SELECT m.rowid, m.content,
			(SELECT name FROM chats WHERE jid = m.chat_jid),
			m.sender
		FROM messages m
		WHERE m.content IS NOT NULL AND m.content != ''
	`)
	if err != nil {
		return fmt.Errorf("failed to rebuild FTS index: %v", err)
	}
	return nil
}

func (ms *MessageStore) GetOldestMessage(chatJID string) (string, string, bool, time.Time, error) {
	var id, sender string
	var isFromMe bool
	var ts time.Time
	err := ms.db.QueryRow(`
		SELECT id, sender, is_from_me, timestamp
		FROM messages WHERE chat_jid = ?
		ORDER BY timestamp ASC LIMIT 1
	`, chatJID).Scan(&id, &sender, &isFromMe, &ts)
	if err != nil {
		return "", "", false, time.Time{}, err
	}
	return id, sender, isFromMe, ts, nil
}

func (ms *MessageStore) StoreChat(jid, name string, lastMessageTime time.Time) error {
	return storeChat(ms.db, jid, name, lastMessageTime)
}

func (ms *MessageStore) StoreChatTx(tx *sql.Tx, jid, name string, lastMessageTime time.Time) error {
	return storeChat(tx, jid, name, lastMessageTime)
}

func storeChat(ex execer, jid, name string, lastMessageTime time.Time) error {
	_, err := ex.Exec(`
		INSERT INTO chats (jid, name, last_message_time)
		VALUES (?, ?, ?)
		ON CONFLICT(jid) DO UPDATE SET
			name = COALESCE(excluded.name, chats.name),
			last_message_time = CASE
				WHEN excluded.last_message_time > chats.last_message_time
				THEN excluded.last_message_time
				ELSE chats.last_message_time
			END
	`, jid, name, lastMessageTime)
	return err
}

func (ms *MessageStore) StoreMessage(p StoreMessageParams) error {
	return storeMessage(ms.db, p)
}

func (ms *MessageStore) StoreMessageTx(tx *sql.Tx, p StoreMessageParams) error {
	return storeMessage(tx, p)
}

func storeMessage(ex execer, p StoreMessageParams) error {
	deliveryStatus := ""
	if p.IsFromMe {
		deliveryStatus = DeliveryStatusSent
	}
	_, err := ex.Exec(`
		INSERT OR REPLACE INTO messages (
			id, chat_jid, sender, content, timestamp,
			is_from_me, is_forwarded, media_type, filename, url,
			media_key, file_sha256, file_enc_sha256, file_length,
			delivery_status, delivery_timestamp
		) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
	`, p.ID, p.ChatJID, p.Sender, p.Content, p.Timestamp, p.IsFromMe, p.IsForwarded,
		p.MediaType, p.Filename, p.URL, p.MediaKey, p.FileSHA256, p.FileEncSHA256, p.FileLength,
		deliveryStatus, p.Timestamp)
	return err
}

func (ms *MessageStore) UpdateDeliveryStatus(messageID, chatJID, status string, timestamp time.Time) error {
	// Only upgrade status: sent -> delivered -> read -> played
	statusRank := map[string]int{"": 0, DeliveryStatusSent: 1, DeliveryStatusDelivered: 2, DeliveryStatusRead: 3, DeliveryStatusPlayed: 4}
	newRank := statusRank[status]
	if newRank == 0 {
		return nil
	}

	var current sql.NullString
	ms.db.QueryRow("SELECT delivery_status FROM messages WHERE id = ? AND chat_jid = ?", messageID, chatJID).Scan(&current)
	if current.Valid && statusRank[current.String] >= newRank {
		return nil // don't downgrade
	}

	_, err := ms.db.Exec(`
		UPDATE messages SET delivery_status = ?, delivery_timestamp = ?
		WHERE id = ? AND chat_jid = ?
	`, status, timestamp, messageID, chatJID)
	return err
}

// UpdateMessageContent rewrites a message's text in place after the sender edited it.
// Deliberately not storeMessage: that INSERT OR REPLACE would reset delivery_status and
// delivery_timestamp, which the stale-message alerting reads.
func (ms *MessageStore) UpdateMessageContent(messageID, chatJID, content string) error {
	_, err := ms.db.Exec(`
		UPDATE messages SET content = ?
		WHERE id = ? AND chat_jid = ?
	`, content, messageID, chatJID)
	return err
}

// GetMessageSender returns the chat JID string for a given message ID.
// For messages not sent by the local user, returns the chat_jid (the actual JID).
// For messages sent by the local user, returns empty string.
func (ms *MessageStore) GetMessageSender(messageID string) (string, error) {
	var chatJID sql.NullString
	var isFromMe bool
	err := ms.db.QueryRow(`SELECT chat_jid, is_from_me FROM messages WHERE id = ? LIMIT 1`, messageID).Scan(&chatJID, &isFromMe)
	if err == sql.ErrNoRows {
		return "", nil
	}
	if err != nil {
		return "", err
	}
	if !isFromMe {
		return chatJID.String, nil
	}
	return "", nil
}

// IsOutgoingMessage reports whether messageID is already stored as sent by this account.
func (ms *MessageStore) IsOutgoingMessage(messageID string) (bool, error) {
	var isFromMe bool
	err := ms.db.QueryRow(`SELECT is_from_me FROM messages WHERE id = ? LIMIT 1`, messageID).Scan(&isFromMe)
	if err == sql.ErrNoRows {
		return false, nil
	}
	return isFromMe, err
}

// GetMessageContent returns the text content of a message by ID.
// If the message is not found, it returns an empty string and no error.
func (ms *MessageStore) GetMessageContent(messageID string) (string, error) {
	var content sql.NullString
	err := ms.db.QueryRow(`SELECT content FROM messages WHERE id = ? LIMIT 1`, messageID).Scan(&content)
	if err == sql.ErrNoRows {
		return "", nil
	}
	if err != nil {
		return "", err
	}
	return content.String, nil
}

func (ms *MessageStore) GetDeliveryStatus(messageID, chatJID string) (string, *time.Time, error) {
	var status sql.NullString
	var ts sql.NullTime
	err := ms.db.QueryRow(`
		SELECT delivery_status, delivery_timestamp
		FROM messages WHERE id = ? AND (? = '' OR chat_jid = ?)
		ORDER BY timestamp DESC LIMIT 1
	`, messageID, chatJID, chatJID).Scan(&status, &ts)
	if err != nil {
		return "", nil, err
	}
	var tsPtr *time.Time
	if ts.Valid {
		tsPtr = &ts.Time
	}
	return status.String, tsPtr, nil
}

// UpgradeSentToDelivered upgrades all outgoing messages in a chat that are
// still in "sent" status to "delivered". This is used when we receive an
// incoming message in a direct chat, which implies the contact saw the chat
// (and thus our messages were delivered), even if they have read receipts off.
func (ms *MessageStore) UpgradeSentToDelivered(chatJID string, asOfTime time.Time) (int64, error) {
	res, err := ms.db.Exec(`
		UPDATE messages SET delivery_status = ?, delivery_timestamp = ?
		WHERE chat_jid = ? AND is_from_me = 1 AND delivery_status = ? AND timestamp <= ?
	`, DeliveryStatusDelivered, asOfTime, chatJID, DeliveryStatusSent, asOfTime)
	if err != nil {
		return 0, err
	}
	return res.RowsAffected()
}

func (ms *MessageStore) GetRecentOutgoingStatus(chatJID string, limit int) ([]map[string]any, error) {
	if limit <= 0 {
		limit = 10
	}
	rows, err := ms.db.Query(`
		SELECT id, content, timestamp, delivery_status, delivery_timestamp
		FROM messages
		WHERE is_from_me = 1 AND (? = '' OR chat_jid = ?)
		ORDER BY timestamp DESC LIMIT ?
	`, chatJID, chatJID, limit)
	if err != nil {
		return nil, err
	}
	defer rows.Close()

	var results []map[string]any
	for rows.Next() {
		var id, content string
		var ts time.Time
		var status sql.NullString
		var deliveryTs sql.NullTime
		if err := rows.Scan(&id, &content, &ts, &status, &deliveryTs); err != nil {
			continue
		}
		entry := map[string]any{
			"id":              id,
			"content":         content,
			"timestamp":       ts.Format(time.RFC3339),
			"delivery_status": status.String,
		}
		if deliveryTs.Valid {
			entry["delivery_timestamp"] = deliveryTs.Time.Format(time.RFC3339)
		}
		results = append(results, entry)
	}
	return results, nil
}

func (ms *MessageStore) GetChatName(jid string) (string, error) {
	var name sql.NullString
	err := ms.db.QueryRow("SELECT name FROM chats WHERE jid = ?", jid).Scan(&name)
	if err != nil {
		return "", err
	}
	return name.String, nil
}

func (ms *MessageStore) SearchContacts(query string, limit int) ([]Contact, error) {
	if limit <= 0 {
		limit = 50
	}

	contacts := make([]Contact, 0, limit)
	seen := make(map[string]struct{})

	lowerQuery := strings.ToLower(query)
	likeName := "%" + lowerQuery + "%"
	jidLike := "%" + lowerQuery + "%"
	rawDigits := digitsOnly(query)
	digitsLike := "%"
	if rawDigits != "" {
		digitsLike = "%" + rawDigits + "%"
	}

	manualConditions := []string{
		"LOWER(COALESCE(name, '')) LIKE ?",
		"phone_number LIKE ?",
		"LOWER(jid) LIKE ?",
	}
	manualArgs := []any{likeName, jidLike, jidLike}
	if rawDigits != "" {
		manualConditions = append(manualConditions, "REPLACE(phone_number, '+', '') LIKE ?")
		manualArgs = append(manualArgs, digitsLike)
	}
	manualQuery := fmt.Sprintf(`
		SELECT jid, name, phone_number
		FROM contacts
		WHERE (%s)
		ORDER BY LOWER(COALESCE(name, phone_number))
		LIMIT ?
	`, strings.Join(manualConditions, " OR "))
	manualArgs = append(manualArgs, limit)

	manualRows, err := ms.db.Query(manualQuery, manualArgs...)
	if err != nil {
		return nil, err
	}
	defer manualRows.Close()

	for manualRows.Next() {
		if len(contacts) >= limit {
			break
		}
		var c Contact
		var name sql.NullString
		if err := manualRows.Scan(&c.JID, &name, &c.PhoneNumber); err != nil {
			continue
		}
		c.Name = name.String
		c.IsManual = true
		contacts = append(contacts, c)
		seen[c.JID] = struct{}{}
	}

	if len(contacts) >= limit {
		return contacts, nil
	}

	remaining := limit - len(contacts)
	chatConditions := []string{
		"LOWER(COALESCE(name, '')) LIKE ?",
		"LOWER(jid) LIKE ?",
	}
	chatArgs := []any{likeName, jidLike}
	if rawDigits != "" {
		chatConditions = append(chatConditions, "SUBSTR(jid, 1, INSTR(jid, '@') - 1) LIKE ?")
		chatArgs = append(chatArgs, digitsLike)
	}
	chatQuery := fmt.Sprintf(`
		SELECT jid, name
		FROM chats
		WHERE jid LIKE '%%@s.whatsapp.net'
		AND (%s)
		ORDER BY LOWER(COALESCE(name, jid))
		LIMIT ?
	`, strings.Join(chatConditions, " OR "))
	chatArgs = append(chatArgs, remaining*2)

	chatRows, err := ms.db.Query(chatQuery, chatArgs...)
	if err != nil {
		return contacts, err
	}
	defer chatRows.Close()

	for chatRows.Next() {
		if len(contacts) >= limit {
			break
		}
		var jid string
		var name sql.NullString
		if err := chatRows.Scan(&jid, &name); err != nil {
			continue
		}
		if _, exists := seen[jid]; exists {
			continue
		}
		c := Contact{
			JID:         jid,
			Name:        name.String,
			PhoneNumber: jidToPhone(jid),
		}
		contacts = append(contacts, c)
		seen[jid] = struct{}{}
	}

	return contacts, nil
}

func (ms *MessageStore) SaveManualContact(name, phone string) (Contact, error) {
	normalizedDigits, displayNumber, err := normalizePhoneInput(phone)
	trimmedName := strings.TrimSpace(name)
	if err != nil {
		return Contact{}, err
	}
	if trimmedName == "" {
		return Contact{}, fmt.Errorf("contact name cannot be empty")
	}
	if err := errIfGroupIDDigits(normalizedDigits); err != nil {
		return Contact{}, err
	}
	jid := fmt.Sprintf("%s@%s", normalizedDigits, types.DefaultUserServer)
	if err := ms.upsertManualContact(jid, displayNumber, trimmedName); err != nil {
		return Contact{}, err
	}

	return Contact{
		JID:         jid,
		Name:        trimmedName,
		PhoneNumber: displayNumber,
		IsManual:    true,
	}, nil
}

// SaveManualContactByChatJID saves a user-confirmed contact under a chat's own JID, for a peer
// WhatsApp addresses only by a LID: no phone number exists to key them under, and this is the key
// the send gate looks them up by. Callers pass the canonical chat JID.
func (ms *MessageStore) SaveManualContactByChatJID(name, chatJID string) (Contact, error) {
	trimmedName := strings.TrimSpace(name)
	if trimmedName == "" {
		return Contact{}, fmt.Errorf("contact name cannot be empty")
	}
	if strings.TrimSpace(chatJID) == "" {
		return Contact{}, fmt.Errorf("chat id cannot be empty")
	}
	if err := ms.upsertManualContact(chatJID, "", trimmedName); err != nil {
		return Contact{}, err
	}

	return Contact{JID: chatJID, Name: trimmedName, IsManual: true}, nil
}

func (ms *MessageStore) upsertManualContact(jid, phoneNumber, name string) error {
	_, err := ms.db.Exec(`
		INSERT INTO contacts (jid, phone_number, name, added_at, updated_at)
		VALUES (?, ?, ?, CURRENT_TIMESTAMP, CURRENT_TIMESTAMP)
		ON CONFLICT(jid) DO UPDATE SET
			name = excluded.name,
			phone_number = excluded.phone_number,
			updated_at = CURRENT_TIMESTAMP
	`, jid, phoneNumber, name)
	if err != nil {
		return fmt.Errorf("failed to save contact: %v", err)
	}
	return nil
}

// getManualContact loads a manual contact by a single equality column (jid or
// phone_number); returns (nil, nil) when no row matches.
func (ms *MessageStore) getManualContact(whereColumn, value string) (*Contact, error) {
	var jid, phone string
	var name sql.NullString
	err := ms.db.QueryRow(
		"SELECT jid, name, phone_number FROM contacts WHERE "+whereColumn+" = ?", value,
	).Scan(&jid, &name, &phone)
	if err == sql.ErrNoRows {
		return nil, nil
	}
	if err != nil {
		return nil, err
	}
	return &Contact{JID: jid, Name: name.String, PhoneNumber: phone, IsManual: true}, nil
}

func (ms *MessageStore) GetManualContact(jid string) (*Contact, error) {
	return ms.getManualContact("jid", jid)
}

// ManualContactJIDsByName returns the key of every contact row carrying name. A name matches the
// name column alone, so a revoke reads the keys here and clears the peers behind them rather than
// deleting by name, which would leave a peer's row under another key form standing.
func (ms *MessageStore) ManualContactJIDsByName(name string) ([]string, error) {
	rows, err := ms.db.Query(`SELECT jid FROM contacts WHERE name = ?`, name)
	if err != nil {
		return nil, err
	}
	defer rows.Close()

	var jids []string
	for rows.Next() {
		var jid string
		if err := rows.Scan(&jid); err != nil {
			return nil, err
		}
		jids = append(jids, jid)
	}
	return jids, rows.Err()
}

// ManualContactsByName returns every contact row whose name equals name once trimmed and lowercased,
// so a duplicate-name check catches a near-copy that differs only by case or surrounding spaces.
func (ms *MessageStore) ManualContactsByName(name string) ([]Contact, error) {
	rows, err := ms.db.Query(
		`SELECT jid, name, phone_number FROM contacts WHERE lower(trim(name)) = lower(trim(?))`,
		name,
	)
	if err != nil {
		return nil, err
	}
	defer rows.Close()

	var contacts []Contact
	for rows.Next() {
		var jid, phone string
		var rowName sql.NullString
		if err := rows.Scan(&jid, &rowName, &phone); err != nil {
			return nil, err
		}
		contacts = append(contacts, Contact{JID: jid, Name: rowName.String, PhoneNumber: phone, IsManual: true})
	}
	return contacts, rows.Err()
}

// DeleteManualContactsByJID removes the contact rows under the given keys, reporting whether any
// did. Callers pass every key form of one peer, so a revoke leaves nothing behind.
func (ms *MessageStore) DeleteManualContactsByJID(jids []string) (bool, error) {
	if len(jids) == 0 {
		return false, nil
	}
	placeholders := strings.Repeat("?,", len(jids))
	placeholders = placeholders[:len(placeholders)-1]
	args := make([]any, len(jids))
	for i, jid := range jids {
		args[i] = jid
	}
	return ms.deleteContacts(`DELETE FROM contacts WHERE jid IN (`+placeholders+`)`, args...)
}

func (ms *MessageStore) deleteContacts(query string, args ...any) (bool, error) {
	result, err := ms.db.Exec(query, args...)
	if err != nil {
		return false, err
	}
	rows, err := result.RowsAffected()
	if err != nil {
		return false, fmt.Errorf("failed to check delete result: %v", err)
	}
	return rows > 0, nil
}

func digitsOnly(input string) string {
	var b strings.Builder
	for _, r := range input {
		if r >= '0' && r <= '9' {
			b.WriteRune(r)
		}
	}
	return b.String()
}

func jidToPhone(jid string) string {
	if idx := strings.Index(jid, "@"); idx > 0 {
		digits := digitsOnly(jid[:idx])
		if digits != "" {
			return "+" + digits
		}
		return digits
	}
	return ""
}

func normalizePhoneInput(input string) (string, string, error) {
	clean := strings.TrimSpace(input)
	if clean == "" {
		return "", "", fmt.Errorf("phone number cannot be empty")
	}
	if at := strings.Index(clean, "@"); at > 0 {
		clean = clean[:at]
	}
	clean = strings.TrimPrefix(clean, "+")
	digits := digitsOnly(clean)
	if digits == "" {
		return "", "", fmt.Errorf("phone number must contain digits")
	}
	return digits, "+" + digits, nil
}

// ListMessages reads stored messages. chatJIDs filters by chat; pass every storage key one
// conversation can live under (a direct chat splits across the peer's phone JID and their LID),
// or nil for no chat filter.
func (ms *MessageStore) ListMessages(
	after, before *time.Time,
	senderPhone string,
	chatJIDs []string,
	query string,
	limit, offset int,
) ([]Message, error) {
	// Try the FTS index first when searching; fall back to a LIKE scan if the
	// FTS query errors (e.g. a syntactically invalid MATCH expression).
	if query != "" {
		messages, err := ms.listMessagesQuery(true, after, before, senderPhone, chatJIDs, query, limit, offset)
		if err == nil {
			return dedupeByID(messages, len(chatJIDs) > 1), nil
		}
	}

	messages, err := ms.listMessagesQuery(false, after, before, senderPhone, chatJIDs, query, limit, offset)
	if err != nil {
		return nil, err
	}
	return dedupeByID(messages, len(chatJIDs) > 1), nil
}

// dedupeByID drops repeats of the same message id, keeping the first (most recent) copy. The
// messages primary key is (id, chat_jid), so one message re-stored under a chat's other storage
// key is two rows, and a union across both keys would show it twice. Only runs when more than one
// key was queried, since a single key cannot repeat an id.
func dedupeByID(messages []Message, active bool) []Message {
	if !active || len(messages) < 2 {
		return messages
	}
	seen := make(map[string]struct{}, len(messages))
	out := messages[:0]
	for _, m := range messages {
		if _, dup := seen[m.ID]; dup {
			continue
		}
		seen[m.ID] = struct{}{}
		out = append(out, m)
	}
	return out
}

func (ms *MessageStore) listMessagesQuery(
	useFTS bool,
	after, before *time.Time,
	senderPhone string,
	chatJIDs []string,
	query string,
	limit, offset int,
) ([]Message, error) {
	qb := strings.Builder{}
	qb.WriteString(`
		SELECT
			m.id, m.chat_jid, c.name, m.sender, m.content,
			m.timestamp, m.is_from_me, m.is_forwarded, m.media_type, m.filename,
			m.delivery_status, m.delivery_timestamp
		FROM messages m
		JOIN chats c ON m.chat_jid = c.jid`)
	var args []any
	if useFTS {
		qb.WriteString("\n\t\tJOIN messages_fts ON messages_fts.rowid = m.rowid\n\t\tWHERE messages_fts MATCH ?")
		args = append(args, query)
	} else {
		qb.WriteString("\n\t\tWHERE 1=1")
	}

	if after != nil {
		qb.WriteString(" AND m.timestamp >= ?")
		args = append(args, *after)
	}
	if before != nil {
		qb.WriteString(" AND m.timestamp <= ?")
		args = append(args, *before)
	}
	if senderPhone != "" {
		qb.WriteString(" AND m.sender LIKE ?")
		args = append(args, "%"+senderPhone+"%")
	}
	if len(chatJIDs) > 0 {
		placeholders := strings.Repeat("?,", len(chatJIDs))
		placeholders = placeholders[:len(placeholders)-1]
		qb.WriteString(" AND m.chat_jid IN (" + placeholders + ")")
		for _, jid := range chatJIDs {
			args = append(args, jid)
		}
	}
	if !useFTS && query != "" {
		qb.WriteString(" AND m.content LIKE ?")
		args = append(args, "%"+query+"%")
	}

	qb.WriteString(" ORDER BY m.timestamp DESC LIMIT ? OFFSET ?")
	args = append(args, limit, offset)

	return ms.scanMessages(ms.db.Query(qb.String(), args...))
}

func (ms *MessageStore) scanMessages(rows *sql.Rows, err error) ([]Message, error) {
	if err != nil {
		return nil, err
	}
	defer rows.Close()

	var messages []Message
	for rows.Next() {
		var m Message
		var chatName, mediaType, filename, deliveryStatus sql.NullString
		var deliveryTimestamp sql.NullTime
		if err := rows.Scan(
			&m.ID, &m.ChatJID, &chatName, &m.Sender, &m.Content,
			&m.Timestamp, &m.IsFromMe, &m.IsForwarded, &mediaType, &filename,
			&deliveryStatus, &deliveryTimestamp,
		); err != nil {
			continue
		}
		m.ChatName = chatName.String
		m.MediaType = mediaType.String
		m.Filename = filename.String
		m.DeliveryStatus = deliveryStatus.String
		if deliveryTimestamp.Valid {
			t := deliveryTimestamp.Time
			m.DeliveryTimestamp = &t
		}
		messages = append(messages, m)
	}
	return messages, nil
}

func (ms *MessageStore) ListChats(
	query string,
	limit, offset int,
	includeLastMessage bool,
	sortBy string,
) ([]Chat, error) {
	return ms.listChatsFiltered(query, "", limit, offset, includeLastMessage, sortBy)
}

func (ms *MessageStore) ListGroups(limit, offset int) ([]Chat, error) {
	return ms.listChatsFiltered("", "%@g.us", limit, offset, true, "last_active")
}

// SearchGroups searches groups by name, returning only groups whose name matches the query.
func (ms *MessageStore) SearchGroups(query string, limit int) ([]Chat, error) {
	return ms.listChatsFiltered(query, "%@g.us", limit, 0, false, "last_active")
}

func (ms *MessageStore) listChatsFiltered(
	query, jidFilter string,
	limit, offset int,
	includeLastMessage bool,
	sortBy string,
) ([]Chat, error) {
	qb := strings.Builder{}

	if includeLastMessage {
		qb.WriteString(`
			SELECT c.jid, c.name, c.last_message_time,
				m.content, m.sender, m.is_from_me
			FROM chats c
			LEFT JOIN messages m ON c.jid = m.chat_jid
				AND c.last_message_time = m.timestamp`)
	} else {
		qb.WriteString(`
			SELECT c.jid, c.name, c.last_message_time,
				NULL, NULL, NULL
			FROM chats c`)
	}

	args := []any{}
	clauses := []string{}

	if jidFilter != "" {
		clauses = append(clauses, "c.jid LIKE ?")
		args = append(args, jidFilter)
	}
	if query != "" {
		clauses = append(clauses, "c.name LIKE ?")
		args = append(args, "%"+query+"%")
	}
	if len(clauses) > 0 {
		qb.WriteString(" WHERE " + strings.Join(clauses, " AND "))
	}

	if sortBy == "name" {
		qb.WriteString(" ORDER BY c.name")
	} else {
		qb.WriteString(" ORDER BY c.last_message_time DESC")
	}

	qb.WriteString(" LIMIT ? OFFSET ?")
	args = append(args, limit, offset)

	rows, err := ms.db.Query(qb.String(), args...)
	if err != nil {
		return nil, err
	}
	defer rows.Close()

	var chats []Chat
	for rows.Next() {
		var c Chat
		var name, lastMsg, lastSender sql.NullString
		var lastTime sql.NullTime
		var lastIsFromMe sql.NullBool

		if err := rows.Scan(
			&c.JID, &name, &lastTime,
			&lastMsg, &lastSender, &lastIsFromMe,
		); err != nil {
			continue
		}

		c.Name = name.String
		if lastTime.Valid {
			c.LastMessageTime = lastTime.Time
		}
		c.LastMessage = lastMsg.String
		c.LastSender = lastSender.String
		c.LastIsFromMe = lastIsFromMe.Bool
		c.IsGroup = strings.HasSuffix(c.JID, "@g.us")

		chats = append(chats, c)
	}

	return chats, nil
}

func (ms *MessageStore) GetManualContactByPhone(phone string) (*Contact, error) {
	return ms.getManualContact("phone_number", phone)
}

func (ms *MessageStore) GetStaleOutgoingMessages(olderThan time.Duration) ([]string, error) {
	cutoff := time.Now().Add(-olderThan)
	rows, err := ms.db.Query(`
		SELECT id FROM messages
		WHERE delivery_status = ? AND is_from_me = 1 AND timestamp < ?
	`, DeliveryStatusSent, cutoff)
	if err != nil {
		return nil, fmt.Errorf("failed to query stale messages: %v", err)
	}
	defer rows.Close()

	var ids []string
	for rows.Next() {
		var id string
		if err := rows.Scan(&id); err != nil {
			return nil, fmt.Errorf("failed to scan stale message id: %v", err)
		}
		ids = append(ids, id)
	}
	return ids, rows.Err()
}

const sqliteMaxVars = 500

func (ms *MessageStore) MarkMessagesUnconfirmed(ids []string) error {
	for len(ids) > 0 {
		batch := ids
		if len(batch) > sqliteMaxVars {
			batch = ids[:sqliteMaxVars]
		}
		ids = ids[len(batch):]

		args := make([]any, 0, len(batch)+2)
		args = append(args, DeliveryStatusUnconfirmed)
		for _, id := range batch {
			args = append(args, id)
		}
		args = append(args, DeliveryStatusSent)

		placeholders := strings.Repeat("?,", len(batch))
		placeholders = placeholders[:len(placeholders)-1]
		if _, err := ms.db.Exec(
			"UPDATE messages SET delivery_status = ? WHERE id IN ("+placeholders+") AND delivery_status = ?",
			args...,
		); err != nil {
			return err
		}
	}
	return nil
}

func (ms *MessageStore) ListAllChatJIDs() ([]string, error) {
	rows, err := ms.db.Query(`SELECT jid FROM chats ORDER BY last_message_time DESC`)
	if err != nil {
		return nil, err
	}
	defer rows.Close()

	var jids []string
	for rows.Next() {
		var jid string
		if err := rows.Scan(&jid); err != nil {
			continue
		}
		jids = append(jids, jid)
	}
	return jids, nil
}

func (ms *MessageStore) GetMessageMediaInfo(messageID, chatJID string) (*MediaInfo, error) {
	var info MediaInfo
	var mediaType, filename, url sql.NullString
	var mediaKey, fileSHA256, fileEncSHA256 []byte
	var fileLength sql.NullInt64

	const selectCols = `SELECT id, chat_jid, media_type, filename, url,
			media_key, file_sha256, file_enc_sha256, file_length
		FROM messages WHERE `
	scan := func(where string, qargs ...any) error {
		return ms.db.QueryRow(selectCols+where, qargs...).Scan(
			&info.MessageID, &info.ChatJID, &mediaType, &filename, &url,
			&mediaKey, &fileSHA256, &fileEncSHA256, &fileLength,
		)
	}

	// Fallback: some contacts use LID JIDs (@lid) instead of phone JIDs (@s.whatsapp.net),
	// so retry by message ID alone if the chat-scoped lookup misses.
	err := scan("id = ? AND chat_jid = ?", messageID, chatJID)
	if err == sql.ErrNoRows {
		err = scan("id = ?", messageID)
	}

	if err != nil {
		if err == sql.ErrNoRows {
			return nil, fmt.Errorf("message %s not found in this chat", messageID)
		}
		return nil, fmt.Errorf("failed to query media info: %v", err)
	}

	info.MediaType = mediaType.String
	info.Filename = filename.String
	info.URL = url.String
	info.MediaKey = mediaKey
	info.FileSHA256 = fileSHA256
	info.FileEncSHA256 = fileEncSHA256
	if fileLength.Valid {
		info.FileLength = uint64(fileLength.Int64)
	}

	if info.MediaType == "" || info.URL == "" {
		return nil, fmt.Errorf("message %s has no media", messageID)
	}

	return &info, nil
}

// GetLastMessageInfo returns the timestamp and ID of the most recent message in a chat.
// Used to build the message range for chat deletion app state patches.
func (ms *MessageStore) GetLastMessageInfo(chatJID string) (time.Time, string, error) {
	var msgID string
	var ts time.Time
	err := ms.db.QueryRow(`
		SELECT id, timestamp FROM messages
		WHERE chat_jid = ?
		ORDER BY timestamp DESC LIMIT 1
	`, chatJID).Scan(&msgID, &ts)
	if err != nil {
		return time.Time{}, "", err
	}
	return ts, msgID, nil
}

// DeleteChatMessages removes all messages for the given chat JID from the local DB.
// The chat row itself is kept so the chat still appears in list-chats.
func (ms *MessageStore) DeleteChatMessages(chatJID string) (int64, error) {
	// Remove FTS entries for this chat before deleting messages.
	// This is faster than letting the per-row AFTER DELETE trigger fire for each message,
	// and avoids wiping and rebuilding the entire FTS index.
	ms.db.Exec(`DELETE FROM messages_fts WHERE rowid IN (SELECT rowid FROM messages WHERE chat_jid = ?)`, chatJID)

	res, err := ms.db.Exec(`DELETE FROM messages WHERE chat_jid = ?`, chatJID)
	if err != nil {
		return 0, err
	}
	n, _ := res.RowsAffected()
	return n, nil
}
