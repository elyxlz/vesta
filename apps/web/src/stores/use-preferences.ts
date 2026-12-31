import { create } from "zustand";
import { persist } from "zustand/middleware";
import type { GatewayAccess } from "@vesta/core";

// How the mic is triggered. Both dictate; "hold" confirms on release, "toggle" waits for
// the confirm button.
export type VoiceActivationMode = "toggle" | "hold";

// Every per-device preference, in one persisted store. Each field is remembered on this
// device alone and nothing sets it fleet-wide.
export interface Preferences {
  // Natural chat pacing, per agent (default on).
  naturalPacingByAgent: Record<string, boolean>;
  // This device's location sharing switch: on makes the presence reporter ask the browser for
  // a fix, so the OS permission prompt is the real consent; off retracts the stored position.
  shareLocation: boolean;
  voiceActivation: VoiceActivationMode;
  voiceMuted: boolean;
  // The microphone both mic modes record from, by its browser device id; null is the system default.
  voiceInput: string | null;
  conversationAutoEnd: boolean;
  // Agents whose desktop panel remembers a collapsed chat with the dashboard full-page.
  chatCollapsed: string[];
  // Agents whose desktop view was the dashboard panel when last left, so opening them returns
  // there; an agent this device never left there opens on the full-screen chat.
  dashboardView: string[];
  // The most recently opened agent, so the home carousel can center it on return.
  lastAgent: string | null;
  // The gateway version whose release notes this browser has seen.
  whatsNewLastSeen: string | null;
  // Who the user is on the gateway this device last reached, so an operator keeps their screen
  // while it is down. A new connect link clears it.
  gatewayAccess: { url: string; access: GatewayAccess } | null;
}

interface PreferencesState extends Preferences {
  update: (patch: Partial<Preferences>) => void;
}

const DEFAULTS: Preferences = {
  naturalPacingByAgent: {},
  shareLocation: true,
  voiceActivation: "toggle",
  voiceMuted: false,
  voiceInput: null,
  conversationAutoEnd: true,
  chatCollapsed: [],
  dashboardView: [],
  lastAgent: null,
  whatsNewLastSeen: null,
  gatewayAccess: null,
};

// LEGACY(remove-when: MIN_SUPPORTED_CLIENT_VERSION is above 0.2.17): the values a device stored
// under the per-feature keys, read once as the seed the first persisted blob replaces.
function legacyPreferences(): Preferences {
  if (typeof localStorage === "undefined") return DEFAULTS;
  const flag = (key: string, fallback: boolean) => {
    const raw = localStorage.getItem(key);
    return raw === null ? fallback : raw === "1";
  };
  let naturalPacingByAgent: Record<string, boolean> = {};
  const rawPacing = localStorage.getItem("chat-natural-pacing-by-agent");
  if (rawPacing) {
    try {
      const parsed: unknown = JSON.parse(rawPacing);
      if (parsed && typeof parsed === "object" && !Array.isArray(parsed)) {
        naturalPacingByAgent = Object.fromEntries(
          Object.entries(parsed).filter(
            (entry): entry is [string, boolean] =>
              typeof entry[1] === "boolean",
          ),
        );
      }
    } catch {
      naturalPacingByAgent = {};
    }
  }
  const collapsedPrefix = "vesta:chat-collapsed:";
  const chatCollapsed = Object.keys(localStorage)
    .filter((key) => key.startsWith(collapsedPrefix))
    .map((key) => key.slice(collapsedPrefix.length));
  return {
    naturalPacingByAgent,
    shareLocation: localStorage.getItem("vesta:share-location") !== "off",
    voiceActivation:
      localStorage.getItem("voice-activation") === "hold" ? "hold" : "toggle",
    voiceMuted: flag("voice-muted", false),
    voiceInput: null,
    conversationAutoEnd: flag("voice-conversation-auto-end", true),
    chatCollapsed,
    dashboardView: [],
    lastAgent: localStorage.getItem("vesta:last-agent"),
    whatsNewLastSeen: localStorage.getItem("vesta:whats-new-last-seen"),
    gatewayAccess: null,
  };
}

export const usePreferences = create<PreferencesState>()(
  persist(
    (set) => ({
      ...legacyPreferences(),
      update: (patch) => set(patch),
    }),
    { name: "vesta-preferences", version: 1 },
  ),
);

export function naturalPacingFor(agent: string): boolean {
  return usePreferences.getState().naturalPacingByAgent[agent] ?? true;
}

function withAgent(agents: string[], agent: string, member: boolean): string[] {
  const without = agents.filter((name) => name !== agent);
  return member ? [...without, agent] : without;
}

export function setChatCollapsed(agent: string, collapsed: boolean): void {
  const { chatCollapsed, update } = usePreferences.getState();
  update({ chatCollapsed: withAgent(chatCollapsed, agent, collapsed) });
}

export function setDashboardView(agent: string, dashboard: boolean): void {
  const { dashboardView, update } = usePreferences.getState();
  if (dashboardView.includes(agent) === dashboard) return;
  update({ dashboardView: withAgent(dashboardView, agent, dashboard) });
}

// Where opening an agent lands on desktop: the view it was last left in.
export function agentViewPath(agent: string): string {
  const base = `/agent/${encodeURIComponent(agent)}`;
  return usePreferences.getState().dashboardView.includes(agent)
    ? base
    : `${base}/chat`;
}
