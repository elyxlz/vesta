package main

import (
	"context"
	"fmt"
	"os"
	"strings"
	"time"

	"go.mau.fi/whatsmeow"
	"go.mau.fi/whatsmeow/types"
)

// resolveGroup resolves an identifier to a group JID, returning an error if
// the identifier doesn't point to a group.
func (wac *WhatsAppClient) resolveGroup(identifier string) (types.JID, error) {
	jid, err := wac.ResolveRecipient(identifier)
	if err != nil {
		return types.JID{}, fmt.Errorf("Failed to resolve group: %v", err)
	}
	if jid.Server != types.GroupServer {
		return types.JID{}, fmt.Errorf("The specified identifier is not a WhatsApp group")
	}
	return jid, nil
}

func (wac *WhatsAppClient) CreateGroup(name string, participants []string) (bool, string) {
	if name == "" || len(participants) == 0 {
		return false, "Group name and participants are required"
	}

	jids, err := parseParticipantJIDs(participants)
	if err != nil {
		return false, err.Error()
	}

	resp, err := wac.client.CreateGroup(context.Background(), whatsmeow.ReqCreateGroup{
		Name:         name,
		Participants: jids,
	})
	if err != nil {
		return false, fmt.Sprintf("Failed to create group: %v", err)
	}
	if resp.JID.String() != "" {
		wac.store.StoreChat(resp.JID.String(), name, time.Now())
	}
	msg := fmt.Sprintf("Group '%s' created successfully", name)
	if failed := failedParticipants(resp.Participants); len(failed) > 0 {
		msg += "; but WhatsApp did not add: " + strings.Join(failed, ", ") + ". Send them the invite link (get-group-invite-link) instead"
	}
	return true, msg
}

func (wac *WhatsAppClient) LeaveGroup(groupIdentifier string) (bool, string) {
	if groupIdentifier == "" {
		return false, "Group name is required"
	}

	jid, err := wac.resolveGroup(groupIdentifier)
	if err != nil {
		return false, err.Error()
	}

	err = wac.client.LeaveGroup(context.Background(), jid)
	if err != nil {
		return false, fmt.Sprintf("Failed to leave group: %v", err)
	}
	return true, "Successfully left the group"
}

func (wac *WhatsAppClient) RenameGroup(groupIdentifier, newName string) (bool, string) {
	if groupIdentifier == "" || newName == "" {
		return false, "Group identifier and new name are required"
	}

	jid, err := wac.resolveGroup(groupIdentifier)
	if err != nil {
		return false, err.Error()
	}
	if err := wac.EnsureConnected(); err != nil {
		return false, err.Error()
	}

	if err := wac.client.SetGroupName(context.Background(), jid, newName); err != nil {
		return false, fmt.Sprintf("Failed to rename group: %v", err)
	}
	if err := wac.store.StoreChat(jid.String(), newName, time.Now()); err != nil {
		return false, fmt.Sprintf("Group renamed on WhatsApp but failed to update local store: %v", err)
	}
	return true, fmt.Sprintf("Group renamed to '%s'", newName)
}

func (wac *WhatsAppClient) SetGroupPhoto(groupIdentifier, filePath string) (bool, string) {
	if groupIdentifier == "" || filePath == "" {
		return false, "Group identifier and file path are required"
	}

	jid, err := wac.resolveGroup(groupIdentifier)
	if err != nil {
		return false, err.Error()
	}

	imageBytes, err := os.ReadFile(filePath)
	if err != nil {
		return false, fmt.Sprintf("Failed to read image file: %v", err)
	}
	if err := wac.EnsureConnected(); err != nil {
		return false, err.Error()
	}

	_, err = wac.client.SetGroupPhoto(context.Background(), jid, imageBytes)
	if err != nil {
		return false, fmt.Sprintf("Failed to set group photo: %v", err)
	}
	return true, "Group photo updated successfully"
}

func (wac *WhatsAppClient) SetGroupDescription(groupIdentifier, description string) (bool, string) {
	if groupIdentifier == "" || description == "" {
		return false, "Group identifier and description are required"
	}
	jid, err := wac.resolveGroup(groupIdentifier)
	if err != nil {
		return false, err.Error()
	}
	if err := wac.EnsureConnected(); err != nil {
		return false, err.Error()
	}

	if err := wac.client.SetGroupTopic(context.Background(), jid, "", "", description); err != nil {
		return false, fmt.Sprintf("Failed to set group description: %v", err)
	}
	return true, "Group description updated"
}

func (wac *WhatsAppClient) GetGroupInviteLink(groupIdentifier string) (bool, string, string) {
	jid, err := wac.resolveGroup(groupIdentifier)
	if err != nil {
		return false, "", err.Error()
	}

	link, err := wac.client.GetGroupInviteLink(context.Background(), jid, false)
	if err != nil {
		return false, "", fmt.Sprintf("Failed to get invite link: %v", err)
	}
	return true, link, "Invite link retrieved successfully"
}

func (wac *WhatsAppClient) UpdateGroupParticipants(groupIdentifier, action string, participants []string) (bool, string) {
	if groupIdentifier == "" {
		return false, "group is required"
	}

	jid, err := wac.resolveGroup(groupIdentifier)
	if err != nil {
		return false, err.Error()
	}

	participantJIDs, err := parseParticipantJIDs(participants)
	if err != nil {
		return false, err.Error()
	}

	changeType, ok := map[string]whatsmeow.ParticipantChange{
		"add":     whatsmeow.ParticipantChangeAdd,
		"remove":  whatsmeow.ParticipantChangeRemove,
		"promote": whatsmeow.ParticipantChangePromote,
		"demote":  whatsmeow.ParticipantChangeDemote,
	}[action]
	if !ok {
		return false, "Invalid action: must be 'add', 'remove', 'promote', or 'demote'"
	}

	result, err := wac.client.UpdateGroupParticipants(context.Background(), jid, participantJIDs, changeType)
	if err != nil {
		return false, fmt.Sprintf("Failed to update participants: %v", err)
	}
	if failed := failedParticipants(result); len(failed) > 0 {
		list := strings.Join(failed, ", ")
		if len(failed) == len(participantJIDs) {
			return false, fmt.Sprintf("WhatsApp rejected the %s for: %s. For an add, send them the invite link (get-group-invite-link) instead", action, list)
		}
		return true, fmt.Sprintf("Partially %sed participants; WhatsApp rejected: %s", action, list)
	}
	return true, fmt.Sprintf("Successfully %sed participants", action)
}

// failedParticipants lists participants WhatsApp refused individually while the
// request itself succeeded; 403 means their privacy settings block being added.
func failedParticipants(ps []types.GroupParticipant) []string {
	var out []string
	for _, p := range ps {
		if p.Error == 0 {
			continue
		}
		who := p.JID.User
		if !p.PhoneNumber.IsEmpty() {
			who = "+" + p.PhoneNumber.User
		}
		reason := fmt.Sprintf("error %d", p.Error)
		if p.Error == 403 {
			reason = "403, privacy settings block adds"
		}
		out = append(out, fmt.Sprintf("%s (%s)", who, reason))
	}
	return out
}

func parseParticipantJIDs(participants []string) ([]types.JID, error) {
	jids := make([]types.JID, 0, len(participants))
	for _, p := range participants {
		var jid types.JID
		var err error
		if strings.Contains(p, "@") {
			jid, err = types.ParseJID(p)
		} else {
			p = strings.TrimPrefix(p, "+")
			jid = types.NewJID(p, types.DefaultUserServer)
		}
		if err != nil {
			return nil, fmt.Errorf("invalid participant: %s", p)
		}
		jids = append(jids, jid)
	}
	return jids, nil
}
