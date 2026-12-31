export {
  compareReleaseVersions,
  resolveClientVersion,
} from "./protocol/release-version";

export {
  fetchReleaseNotes,
  filterReleaseNotes,
} from "./release-notes/release-notes";
export type { ReleaseNote } from "./release-notes/release-notes";

export { parseAnsi, resolveAnsiColor } from "./ansi/ansi";
export type { AnsiColor, AnsiStyle } from "./ansi/ansi";
export {
  CODE_TOKEN_COLORS,
  highlightCode,
} from "./code-highlight/code-highlight";

export type {
  AgentActivityState,
  AgentInfo,
  AgentNode,
  AgentOperation,
  AgentStatus,
  BuildPhase,
  DeviceInfo,
  DeviceKind,
  DevicePlace,
  DevicePosition,
  GatewayAccess,
  GatewayInfo,
  GatewayOperation,
  RateLimitedInfo,
  ReleaseChannel,
  ServiceInfo,
  Tree,
} from "./protocol/tree";
export type {
  InputMethod,
  NotificationEvent,
  VestaEvent,
} from "./protocol/events";
export type { UserNotificationDelta, Delta } from "./protocol/deltas";
export {
  PILL_FALLBACK_ICON,
  PILL_KIND_ICONS,
  pillDisplayLine,
  type PillNotification,
} from "./notifications-pill/notifications-pill";
export { type LoggedUserNotification } from "./notifications-pill/user-notification-feed";
export {
  feedSections,
  feedUnseen,
  feedView,
  type FeedSections,
  type FeedView,
  type NotificationFeed,
} from "./notifications-pill/notification-feed";
export { parseServerFrame } from "./protocol/parse";
export { selectDevices, devicesEqual, splitSelfDevice } from "./tree/devices";
export {
  gatewayOperationLabel,
  gatewayOperationsEqual,
  selectGatewayOperation,
} from "./tree/gateway-operation";

export { createReplica } from "./replica/store";

export { ApiError, jsonInit } from "./transport/http";
export type { FetchLike, HttpClient } from "./transport/http";
export type { SyncState } from "./transport/socket";
export type { ClientKind, DeviceContext } from "./protocol/frames";
export { readSse } from "./transport/sse";
export type { SseHandle, StreamEvent } from "./transport/sse";

export type { ForegroundSignal } from "./adapters/types";

export { agentHoldKey, createKeyedHoldStore } from "./holds/keyed-hold";
export type { KeyedHoldStore } from "./holds/keyed-hold";

export {
  notificationRowKey,
  parseNotificationContent,
} from "./notification-content/notification-content";
export type { NotificationView } from "./notification-content/notification-content";

export {
  TRIM_HISTORY_SETTLE_MS,
  beginSend,
  commitPacedChat,
  foldLiveEvent,
  initialChatState,
  prependPage,
  seedTail,
} from "./chat/chat-stream-model";
export type { ChatMessage, ChatState } from "./chat/chat-stream-model";

export {
  appChatAttachmentPath,
  attachmentKind,
  formatBytes,
  MAX_ATTACHMENTS_PER_MESSAGE,
} from "./attachments/attachment-model";
export type {
  AttachmentKind,
  ChatAttachment,
} from "./attachments/attachment-model";
export type {
  Connectivity,
  UploadErrorReason,
  UploadMeta,
} from "./attachments/upload";
export { draftTotalBytes } from "./attachments/attachment-draft";
export type { DraftAttachment } from "./attachments/attachment-draft";

export { chatMessageSide, startsNewBubbleGroup } from "./chat/bubble-grouping";
export type { ChatMessageSide } from "./chat/bubble-grouping";

export { createChatSession } from "./chat/chat-session";
export type { ChatSession } from "./chat/chat-session";
export { composerExpandedNext } from "./chat/composer-wrap";
export {
  conversationPhase,
  conversationStage,
  splitSpokenTail,
} from "./voice/conversation-panel";
export type {
  ConversationPhase,
  ConversationStage,
} from "./voice/conversation-panel";
export { createDraftStore } from "./attachments/draft-store";
export type { DraftSource, DraftStore } from "./attachments/draft-store";

export { createVoiceSession } from "./voice/voice-session";
export type { VoiceMode, VoiceSession } from "./voice/voice-session";
export type { AudioCapture } from "./voice/engine-session";
export type { Speaker } from "./voice/play-queue";
export { voiceUsageSummary } from "./voice/usage";
export { formatSettingNumber } from "./voice/setting-format";

export { sendMessage } from "./intents/send-message";

// The gateway session: what every client holds, with the app injecting only persistence.
export {
  ConnectError,
  GATEWAY_CONNECT_TIMEOUT_MS,
  REAUTH_POLL_MS,
  TOKEN_REFRESH_BUFFER_MS,
  createSession,
  isTokenExpiringSoon,
  mintConnection,
  refreshConnection,
  runReauthCheck,
} from "./session/session";
export type { ConnectionConfig, Session } from "./session/session";

// The gateway REST catalog: every route once, as a function taking the app's HttpClient first.
export {
  AgentStatusError,
  agentPath,
  createAgent,
  deleteAgent,
  fetchUsage,
  renameAgent,
  restartAgent,
  startAgent,
  stopAgent,
  waitUntilReady,
  waitUntilRunning,
} from "./api/agents";
export type { Account, Usage, UsageCredits, UsageMeter } from "./api/agents";
export {
  completeClaudeOAuth,
  completeOpenAIOAuth,
  fetchAgentClaudeModels,
  fetchClaudeModelsWithCredentials,
  fetchOpenRouterModels,
  getProvider,
  provisionAgent,
  setContextWindow,
  setModel,
  signOutProvider,
  startClaudeOAuth,
  startOpenAIOAuth,
  validateOpenRouterKey,
} from "./api/provider";
export type {
  ClaudeOAuthStart,
  OpenAIOAuthStart,
  OpenRouterModelOption,
  ProviderResource,
} from "./api/provider";
export {
  createBackup,
  deleteBackup,
  fetchAgentBackupSettings,
  listBackups,
  restoreBackup,
  setAgentBackupSettings,
} from "./api/backups";
export type { BackupInfo } from "./api/backups";
export {
  getNotificationInterruptRules,
  setNotificationInterruptRules,
} from "./api/config-rules";
export type {
  FieldPredicate,
  NotificationInterruptRule,
} from "./api/config-rules";
export { chatSocketPath, getNotificationHistory } from "./api/history";
export { fetchFileTree, readFile, writeFile } from "./api/files";
export type { FileReadResponse, FileTreeEntry } from "./api/files";
export {
  getAgentMounts,
  getHostFolderSuggestions,
  setAgentMounts,
} from "./api/mounts";
export type { HostMount } from "./api/mounts";
export {
  checkForGatewayUpdate,
  dismissGatewayUpdate,
  fetchGatewayInfo,
  fetchGatewaySettings,
  triggerGatewayRestart,
  triggerGatewayUpdate,
  updateGatewaySettings,
} from "./api/gateway";
export type { GatewayEndpointInfo, GatewaySettings } from "./api/gateway";
export {
  contextForModel,
  fetchPersonalities,
  fetchProviderCatalog,
} from "./api/catalogs";
export type { Personality, PersonalityCatalog } from "./api/catalogs";
export {
  fetchVoiceSettings,
  fetchVoiceStatus,
  fetchVoiceUsage,
  prepareSpeech,
  selectVoiceProvider,
  setVoiceBehavior,
  setVoiceEnabled,
  setVoiceSetting,
  ttsStreamPath,
  ttsStreamQuery,
  voicePlayPath,
  voiceSessionPath,
} from "./api/voice";
export type {
  SettingDef,
  VoiceBehaviors,
  VoiceDomain,
  VoiceSettingsData,
  VoiceStatus,
  VoiceUsage,
} from "./api/voice";
export { agentLogsPath, gatewayLogsPath } from "./api/logs";
export {
  registerMobileDevice,
  reportDeviceContext,
  unregisterMobileDevice,
} from "./api/devices";

export {
  createServiceKeyCache,
  serviceKeyPathUrl,
} from "./service-keys/service-keys";
export type { ServiceKeyCache } from "./service-keys/service-keys";

export { rosterFromTree, rostersEqual } from "./tree/roster";
export type { AgentRow } from "./tree/roster";

export {
  agentIsConnectable,
  agentIsDown,
  agentNeedsUser,
  agentStatusKind,
  agentStatusLabel,
  formatResetTime,
  guestChatLine,
  hostSignInLine,
  isGuestGateway,
  selectServesGuests,
} from "./agent-status/agent-status";
export type { OrbVisualState } from "./agent-status/agent-status";

export {
  agentVisualStatus,
  createAgentRequests,
} from "./agent-request/agent-request";
export type { AgentRequest } from "./agent-request/agent-request";

export { ORB_GRADIENT_ANGLE_DEG, orbVisual } from "./orb/orb";
export type { OrbMotion } from "./orb/orb";

export {
  buildBackupTimeline,
  formatSnapshotStamp,
  parseBackupKind,
} from "./backups/backup-timeline";
export type {
  BackupTimelinePoint,
  BackupTimelineRow,
} from "./backups/backup-timeline";

export {
  CLAUDE_ALIASES,
  canonicalClaudeModel,
  resolveProviderIdentity,
} from "./provider/provider";
export {
  modelStepInitialModel,
  planContextOptions,
  planFromCredentials,
  providerResult,
  providerUsesOAuth,
} from "./provider/provider-setup";
export type {
  ProviderContextPolicy,
  ProviderContextPreset,
  ProviderInfo,
  ProviderIdentity,
  ProviderKind,
  ProviderCatalog,
  ProviderCatalogEntry,
  ProviderSelection,
} from "./provider/provider";

export {
  ANDROID_APP_URL,
  IOS_APP_URL,
  RELEASES_URL,
} from "./app-downloads/app-downloads";

export { createController } from "./controller/controller";
export type { Controller, ControllerDeps } from "./controller/controller";
export type { SocketLike } from "./transport/websocket";
export type { ProviderInfoWire } from "./provider/provider";
