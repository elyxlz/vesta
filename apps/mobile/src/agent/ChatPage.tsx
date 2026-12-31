import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  agentHoldKey,
  agentNeedsUser,
  TRIM_HISTORY_SETTLE_MS,
  conversationPhase,
  fetchVoiceStatus,
  guestChatLine,
  hostSignInLine,
  type AgentRow,
  type GatewayAccess,
  type OrbMotion,
} from "@vesta/core";
import { StyleSheet, View, useWindowDimensions } from "react-native";
import { useQuery } from "@tanstack/react-query";
import {
  KeyboardStickyView,
  useReanimatedKeyboardAnimation,
} from "react-native-keyboard-controller";
import Animated, {
  interpolate,
  useAnimatedStyle,
  useSharedValue,
} from "react-native-reanimated";
import * as Haptics from "expo-haptics";
import { useSafeAreaInsets } from "react-native-safe-area-context";
import { useAgent } from "@/agent/AgentProvider";
import {
  ChatComposerInput,
  type ChatComposerInputRef,
} from "@/components/chat-composer-input";
import { CHAT_COMPOSER_CONTROL_HEIGHT } from "@/components/chat-composer-input.types";
import { useToast } from "@/components/native-toast";
import { usePreferences } from "@/preferences/PreferencesProvider";
import { useRoster } from "@/session/RosterProvider";
import { useSession } from "@/session/SessionProvider";
import { useLiveVoice } from "@/voice/useLiveVoice";
import { createInvertedChatRows, type ChatRow } from "@/agent/chat-list-model";
import { quotedReply, type ReplyTarget } from "@/agent/message-actions";
import { useInvertedChatScroll } from "@/agent/use-inverted-chat-scroll";
import { ComposerRow } from "@/agent/chat/composer-row";
import { usePagerScrollLock } from "@/agent/pager-scroll-lock";
import { GlassSurface } from "@/components/ui/glass-surface";
import { Text } from "@/components/ui/Typography";
import {
  AttachGlyph,
  AttachMenuTrigger,
  ComposerActions,
  ReplySlot,
} from "@/agent/chat/chat-composer";
import { useComposerInset } from "@/agent/chat/use-composer-inset";
import { AttachmentChips } from "@/agent/chat/attachment-chips";
import type { PickedAsset } from "@/attachments/pick";
import { AttachmentViewer } from "@/agent/chat/attachment-viewer";
import type { OpenViewerRequest } from "@/agent/chat/attachment-content";
import { useAttachmentDrafts } from "@/attachments/use-attachment-drafts";
import { VoiceConversationPanel } from "@/agent/chat/voice-conversation-panel";
import { ChatTranscript } from "@/agent/chat/chat-transcript";
import { ScrollToBottomButton } from "@/agent/chat/scroll-to-bottom-button";
import { useTranscriptWordHaptics } from "@/agent/chat/use-transcript-word-haptics";
import { agentHolds } from "@/holds/agent-holds";

const COMPOSER_SURFACE_PADDING = 8;
// Space kept below the composer: above the home indicator while the keyboard
// is closed, and above the keyboard once it is open.
const COMPOSER_CLOSED_GAP = 6;
const COMPOSER_KEYBOARD_GAP = 10;
// The dock sits further inset while the keyboard is closed and widens to
// the chat list edge once it is open, in step with the keyboard's own motion.
// The closed inset is a share of the screen width, so the pill keeps one
// proportion from a small phone to a tablet.
const COMPOSER_INSET_CLOSED_FRACTION = 0.08;
const COMPOSER_INSET_OPEN = 12;

// Why the agent is silent, for a user who cannot fix it from this app: a guest, and the operator of
// a gateway set up for guests, where sign-in is done on the host.
function chatStatusLine(
  { name, status, rateLimited }: AgentRow,
  user: { access: GatewayAccess | undefined; servesGuests: boolean },
): string | null {
  if (user.access === "guest") {
    return guestChatLine(name, status, rateLimited ?? null);
  }
  return user.servesGuests && agentNeedsUser(status)
    ? hostSignInLine(name)
    : null;
}

export default function ChatPage() {
  const insets = useSafeAreaInsets();
  const composerInsetClosed =
    useWindowDimensions().width * COMPOSER_INSET_CLOSED_FRACTION;
  const { agent, socket, name } = useAgent();
  const { api, connectionKey } = useSession();
  const { access, servesGuests } = useRoster();
  const { showError } = useToast();
  const { colors } = usePreferences();
  // The draft and armed reply live in a per-agent hold, so popping back to home (or switching
  // agents) never discards half-typed input; a successful send clears the cell via setInput("").
  const holdKey = agentHoldKey(name, connectionKey ?? "");
  const [input, setInputState] = useState(
    () => agentHolds.composer.read(holdKey)?.draft ?? "",
  );
  const inputValueRef = useRef(input);
  const [replyTarget, setReplyTargetState] = useState<ReplyTarget | null>(
    () => agentHolds.composer.read(holdKey)?.replyTarget ?? null,
  );
  const replyTargetRef = useRef(replyTarget);
  const setInput = useCallback(
    (value: string) => {
      inputValueRef.current = value;
      setInputState(value);
      agentHolds.composer.persist(holdKey, {
        draft: value,
        replyTarget: replyTargetRef.current,
      });
    },
    [holdKey],
  );
  const setReplyTarget = useCallback(
    (target: ReplyTarget | null) => {
      replyTargetRef.current = target;
      setReplyTargetState(target);
      agentHolds.composer.persist(holdKey, {
        draft: inputValueRef.current,
        replyTarget: target,
      });
    },
    [holdKey],
  );
  const notifyTranscriptWords = useTranscriptWordHaptics();
  const handleTranscript = useCallback(
    (text: string) => {
      setInput(text);
      notifyTranscriptWords(text);
    },
    [notifyTranscriptWords, setInput],
  );
  const inputRef = useRef<ChatComposerInputRef>(null);
  const lockPagerScroll = usePagerScrollLock();
  // How far the dock drops back toward an open keyboard, so that of its
  // closed bottom padding only the keyboard gap stays above the keys.
  const composerKeyboardOffset =
    insets.bottom + COMPOSER_CLOSED_GAP - COMPOSER_KEYBOARD_GAP;
  const keyboard = useReanimatedKeyboardAnimation();
  // A message menu closes the keyboard on iOS; the transcript holds its place under the menu,
  // and the keyboard it closed comes back when the menu does.
  const menuOpen = useSharedValue(false);
  const keyboardOpenAtMenuRef = useRef(false);
  const {
    composerInset,
    scrollOffset,
    replyHeight,
    transcriptShift,
    handleComposerLayout,
    slideReplyTo,
  } = useComposerInset(menuOpen);
  const {
    attachList,
    handleScroll,
    handleContentSizeChange,
    isAwayFromLatest,
    renderScrollComponent,
    scrollToLatest,
  } = useInvertedChatScroll<ChatRow>(
    composerInset,
    composerKeyboardOffset,
    menuOpen,
    scrollOffset,
  );
  const rows = useMemo(
    () => createInvertedChatRows(socket.events, socket.isTyping, access),
    [socket.events, socket.isTyping, access],
  );

  // Settled at the latest message: paged-in history far above the viewport (held for the whole
  // session by the chat hold) is released; scrolling up refetches through the ordinary paging.
  const trimHistory = socket.trimHistory;
  useEffect(() => {
    if (isAwayFromLatest) return;
    const timer = setTimeout(trimHistory, TRIM_HISTORY_SETTLE_MS);
    return () => clearTimeout(timer);
  }, [isAwayFromLatest, trimHistory]);

  const hasVoiceService = Boolean(agent && "voice" in agent.services);
  const speechToText = useQuery({
    queryKey: ["voice", name, "stt"],
    queryFn: () => fetchVoiceStatus(api, name, "stt"),
    enabled: Boolean(name && hasVoiceService),
  });
  const voiceEnabled = Boolean(
    speechToText.data?.configured && speechToText.data.enabled,
  );
  const canSend = socket.connected && agent?.status === "alive";
  const statusLine = agent
    ? chatStatusLine(agent, { access, servesGuests })
    : null;
  const canSendRef = useRef(canSend);
  useEffect(() => {
    canSendRef.current = canSend;
  });
  const sendChat = socket.send;
  const attachments = useAttachmentDrafts(name, holdKey, api, showError);
  const attachmentsRef = useRef(attachments);
  useEffect(() => {
    attachmentsRef.current = attachments;
  }, [attachments]);
  const [conversationTranscript, setConversationTranscript] = useState("");
  const modeRef = useRef<"dictation" | "conversation" | null>(null);
  // Reads the armed reply and attachments from refs, so a captured turn is sent with whatever is
  // armed at turn end, not at start. Ready chips ride along and clear on any send (typed,
  // dictation confirm, or a conversation turn); chips still uploading stay put while the text
  // sends alone, so no turn is ever silently dropped.
  const sendText = useCallback(
    (text: string, source?: "voice") => {
      const trimmed = text.trim();
      if (!canSendRef.current) return;
      const drafts = attachmentsRef.current;
      const uploaded = drafts.ready ? drafts.uploaded : undefined;
      if (!trimmed && !uploaded) return;
      const reply = replyTargetRef.current;
      const outgoing = reply ? `${quotedReply(reply.text)}${trimmed}` : trimmed;
      if (sendChat(outgoing, source, uploaded)) {
        setInput("");
        setReplyTarget(null);
        if (uploaded) drafts.clear();
      }
    },
    [sendChat, setInput, setReplyTarget],
  );
  const handleVoiceTranscript = useCallback(
    (text: string) => {
      if (modeRef.current === "conversation") setConversationTranscript(text);
      else handleTranscript(text);
    },
    [handleTranscript],
  );
  const voice = useLiveVoice({
    name,
    enabled: voiceEnabled,
    onTranscript: handleVoiceTranscript,
    // A conversation sends each turn as it ends; dictation sends the composer on confirm
    // (below), so a manual edit made during dictation rides along.
    onSend: (text) => {
      if (modeRef.current === "conversation") sendText(text, "voice");
    },
    onError: showError,
    onInactivityStop: () =>
      showError(
        "Conversation ended after 15 minutes of silence.",
        "Voice conversation",
      ),
    onUserSpeakingChange: socket.reportSpeaking,
  });
  const recordingMode = voice.recordingMode;
  // A conversation takes the full width the open keyboard would give the dock.
  const conversationActive = recordingMode === "conversation";
  const composerDockStyle = useAnimatedStyle(
    () => ({
      paddingHorizontal: conversationActive
        ? COMPOSER_INSET_OPEN
        : interpolate(
            keyboard.progress.value,
            [0, 1],
            [composerInsetClosed, COMPOSER_INSET_OPEN],
          ),
    }),
    [composerInsetClosed, conversationActive],
  );
  useEffect(() => {
    modeRef.current = recordingMode;
  }, [recordingMode]);
  const speechEnabled = voice.ttsEnabled;
  const speakLatest = voice.speak;
  const spokenRef = useRef<string | null>(null);
  useEffect(() => {
    const latest = socket.latestLiveChat;
    if (latest && latest !== spokenRef.current) {
      spokenRef.current = latest;
      speakLatest(latest);
    }
  }, [socket.latestLiveChat, speakLatest]);
  // This page reads each reply aloud while TTS is on, so each send tells the agent so.
  const setRepliesSpoken = socket.setRepliesSpoken;
  useEffect(() => {
    setRepliesSpoken(speechEnabled);
    return () => {
      setRepliesSpoken(false);
    };
  }, [speechEnabled, setRepliesSpoken]);

  const focusComposer = useCallback(() => {
    setTimeout(() => inputRef.current?.focus(), 250);
  }, []);
  const handleMenuOpenChange = useCallback(
    (open: boolean) => {
      if (open) {
        keyboardOpenAtMenuRef.current = keyboard.progress.get() > 0;
        menuOpen.set(true);
        return;
      }
      menuOpen.set(false);
      if (keyboardOpenAtMenuRef.current) inputRef.current?.focus();
      keyboardOpenAtMenuRef.current = false;
    },
    [keyboard.progress, menuOpen],
  );
  const cancelReply = useCallback(() => setReplyTarget(null), [setReplyTarget]);
  const replyToMessage = useCallback(
    (text: string, user: boolean) => {
      setReplyTarget({ text, sender: user ? "You" : name });
      focusComposer();
    },
    [focusComposer, name, setReplyTarget],
  );
  const editAndResend = useCallback(
    (text: string) => {
      setReplyTarget(null);
      setInput(text);
      focusComposer();
    },
    [focusComposer, setInput, setReplyTarget],
  );
  const readAloud = useCallback(
    (text: string) => {
      speakLatest(text);
    },
    [speakLatest],
  );
  const send = () => {
    sendText(inputValueRef.current);
  };

  const hasChips = attachments.drafts.length > 0;
  // The send affordance lights up for text or a ready batch of chips; a still-uploading
  // chips-only draft keeps the trailing button in its voice form until the uploads finish.
  const hasDraft = input.trim().length > 0 || attachments.ready;
  const addPickedAssets = useCallback((assets: PickedAsset[]) => {
    void attachmentsRef.current.addAssets(assets);
  }, []);
  const [viewer, setViewer] = useState<OpenViewerRequest | null>(null);
  const openAttachment = useCallback((request: OpenViewerRequest) => {
    setViewer(request);
  }, []);
  const closeViewer = useCallback(() => {
    setViewer(null);
  }, []);

  const heavyHaptic = () => {
    if (process.env.EXPO_OS === "ios")
      void Haptics.impactAsync(Haptics.ImpactFeedbackStyle.Heavy).catch(
        () => undefined,
      );
  };
  const startDictation = () => {
    heavyHaptic();
    setInput("");
    void voice.start("dictation").catch((cause) => {
      showError(cause, "Voice could not start");
    });
  };
  const confirmDictation = () => {
    const text = inputValueRef.current;
    voice.stop();
    sendText(text, "voice");
    setInput("");
  };
  const cancelDictation = () => {
    voice.cancel();
    setInput("");
  };
  const startConversation = () => {
    heavyHaptic();
    setConversationTranscript("");
    void voice.start("conversation").catch((cause) => {
      showError(cause, "Voice could not start");
    });
  };
  const endConversation = () => voice.stop();
  const conversationPhaseNow = conversationPhase({
    listening: voice.listening,
    micMuted: voice.micMuted,
    speaking: voice.speaking,
    thinking: agent?.activityState === "thinking",
  });
  // The status decides the orb's look; the voice phase only decides its motion. A muted mic or a
  // still-dialing session holds the orb still rather than pretending to listen.
  const conversationMotion: OrbMotion | undefined = voice.speaking
    ? "talking"
    : voice.listening && !voice.micMuted
      ? "listening"
      : undefined;

  return (
    <View style={styles.screen}>
      <ChatTranscript
        rows={rows}
        agentName={name}
        canSpeak={speechEnabled}
        welcome={statusLine === null}
        historyLoaded={socket.historyLoaded}
        loadingMore={socket.loadingMore}
        composerInset={composerInset}
        shift={transcriptShift}
        keyboardOffset={composerKeyboardOffset}
        attachList={attachList}
        onScroll={handleScroll}
        onContentSizeChange={handleContentSizeChange}
        renderScrollComponent={renderScrollComponent}
        onLoadEarlier={socket.loadMore}
        onReply={replyToMessage}
        onEditAndResend={editAndResend}
        onReadAloud={readAloud}
        onRetry={socket.retry}
        onOpenAttachment={openAttachment}
        onMenuOpenChange={handleMenuOpenChange}
      />
      <AttachmentViewer
        api={api}
        agent={name}
        request={viewer}
        onClose={closeViewer}
      />
      <KeyboardStickyView
        offset={{ closed: 0, opened: composerKeyboardOffset }}
        pointerEvents="box-none"
        style={styles.composerOverlay}
      >
        <View
          onLayout={handleComposerLayout}
          onTouchStart={() => lockPagerScroll(true)}
          onTouchEnd={() => lockPagerScroll(false)}
          onTouchCancel={() => lockPagerScroll(false)}
        >
          <Animated.View
            style={[
              styles.composerDock,
              composerDockStyle,
              { paddingBottom: insets.bottom + COMPOSER_CLOSED_GAP },
            ]}
          >
            <View pointerEvents="box-none" style={styles.scrollToBottomSlot}>
              <ScrollToBottomButton
                visible={isAwayFromLatest && rows.length > 0}
                onPress={scrollToLatest}
              />
            </View>
            <View>
              <GlassSurface style={styles.composerSurface}>
                {recordingMode === "conversation" ? (
                  <VoiceConversationPanel
                    agent={agent}
                    name={name}
                    phase={conversationPhaseNow}
                    motion={conversationMotion}
                    transcript={conversationTranscript}
                    micMuted={voice.micMuted}
                    height={CONVERSATION_PANEL_HEIGHT}
                    onToggleMute={voice.toggleMicMuted}
                    onEnd={endConversation}
                  />
                ) : (
                  <>
                    {statusLine ? (
                      <Text
                        accessibilityLiveRegion="polite"
                        style={[
                          styles.statusLine,
                          { color: colors.secondaryText },
                        ]}
                      >
                        {statusLine}
                      </Text>
                    ) : null}
                    <ReplySlot
                      target={replyTarget}
                      height={replyHeight}
                      onCancel={cancelReply}
                      onHeight={slideReplyTo}
                    />
                    <AttachmentChips
                      drafts={attachments.drafts}
                      previewUri={attachments.previewUri}
                      onRetry={attachments.retry}
                      onRemove={attachments.remove}
                    />
                    <ComposerRow
                      value={input}
                      attach={<AttachGlyph disabled={!canSend} />}
                      input={
                        <ChatComposerInput
                          ref={inputRef}
                          maxLength={20_000}
                          onChangeText={setInput}
                          placeholder={
                            recordingMode === "dictation"
                              ? "Listening…"
                              : !canSend
                                ? "Waiting for agent…"
                                : hasChips && input.length === 0
                                  ? "Add a caption…"
                                  : `Message ${name}`
                          }
                          placeholderTextColor={colors.tertiaryText}
                          selectionColor={colors.accent}
                          textColor={colors.text}
                          value={input}
                        />
                      }
                      actions={
                        <ComposerActions
                          canSend={canSend}
                          hasDraft={hasDraft}
                          recordingMode={recordingMode}
                          voiceEnabled={voiceEnabled}
                          onSend={send}
                          onDictate={startDictation}
                          onConfirm={confirmDictation}
                          onCancel={cancelDictation}
                          onConversation={startConversation}
                        />
                      }
                    />
                  </>
                )}
              </GlassSurface>
              {recordingMode === "conversation" ? null : (
                <AttachMenuTrigger
                  disabled={!canSend}
                  onAssets={addPickedAssets}
                  inset={COMPOSER_SURFACE_PADDING}
                />
              )}
            </View>
          </Animated.View>
        </View>
      </KeyboardStickyView>
    </View>
  );
}

const CONVERSATION_PANEL_HEIGHT = 264;

const styles = StyleSheet.create({
  screen: { flex: 1 },
  composerOverlay: {
    position: "absolute",
    top: 0,
    right: 0,
    bottom: 0,
    left: 0,
    zIndex: 2,
    justifyContent: "flex-end",
  },
  composerDock: { paddingTop: 8 },
  composerSurface: {
    padding: COMPOSER_SURFACE_PADDING,
    borderRadius: CHAT_COMPOSER_CONTROL_HEIGHT / 2 + COMPOSER_SURFACE_PADDING,
    overflow: "hidden",
  },
  statusLine: {
    paddingHorizontal: 12,
    paddingTop: 6,
    paddingBottom: 10,
    fontSize: 14,
    lineHeight: 20,
    textAlign: "center",
  },
  scrollToBottomSlot: {
    position: "absolute",
    top: -36,
    right: 0,
    left: 0,
    zIndex: 3,
    alignItems: "center",
  },
});
