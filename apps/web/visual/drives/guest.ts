import { type Page } from "@playwright/test";
import type {
  AgentInfo,
  AgentNode,
  AgentStatus,
  GatewayAccess,
  GatewayInfo,
} from "@vesta/core";
import { CONVERSATION, rateLimitedLine } from "../harness/chat-fixtures";
import {
  AGENT,
  PROVIDER_CATALOG,
  type RouteFixture,
} from "../harness/http-fixtures";
import {
  FIXED_TIME,
  type Scenario,
  type ScenarioState,
} from "../harness/scenario-state";
import { VISUAL_CONNECTION } from "../harness/storage";
import { AGENT_SETTINGS } from "./agent-settings";
import { APP_SETTINGS } from "./app-settings";
import { CHAT } from "./chat";

const BACK_IN_TWO_HOURS = FIXED_TIME.getTime() / 1000 + 2 * 60 * 60;

const noDrive = (): Promise<void> => Promise.resolve();

function reused(scenarios: Record<string, Scenario>, id: string) {
  const state = scenarios[id]?.state;
  if (!state) throw new Error(`Missing guest fixture: ${id}`);
  return state;
}

// The same world as an operator scenario, seen by a guest: the gateway names the guest, and the
// harness refuses every route a guest has no right to.
function asGuest(
  state: ScenarioState,
  options: {
    route?: string;
    agent?: AgentNode;
    gateway?: Partial<GatewayInfo>;
    routes?: RouteFixture[];
  } = {},
): ScenarioState {
  return {
    ...state,
    route: options.route ?? state.route,
    sync: {
      ...state.sync,
      agents: options.agent ? { [AGENT]: options.agent } : state.sync?.agents,
      gateway: { ...state.sync?.gateway, ...options.gateway, access: "guest" },
    },
    routes: [...(state.routes ?? []), ...(options.routes ?? [])],
  };
}

function guestAgent(info: Partial<AgentInfo> = {}): AgentNode {
  return {
    info: {
      status: "alive",
      activityState: "idle",
      buildPhase: null,
      operation: null,
      booting: false,
      startedAt: "2026-08-18T08:00:00Z",
      services: {
        "app-chat": { port: 0, rev: 1, public: false },
        dashboard: { port: 0, rev: 1, public: false },
        voice: { port: 0, rev: 1, public: false },
      },
      ...info,
    },
    notifications: { pending: [] },
  };
}

// The guest's answer carries the active provider alone, with no plan and no thinking.
const claude = PROVIDER_CATALOG.providers.claude;
if (claude === undefined) throw new Error("the catalog must include Claude");
const GUEST_PROVIDER_ROUTE: RouteFixture = {
  path: `/agents/${AGENT}/provider`,
  method: "GET",
  json: {
    kind: "claude",
    model: "opus-latest",
    resolved_model: "claude-opus-5",
    max_context_tokens: 500_000,
    authed: true,
    catalog: {
      default_provider: "claude",
      providers: {
        claude: {
          ...claude,
          context: {
            default: 1_000_000,
            max: 1_000_000,
            presets: [
              { tokens: 1_000_000, label: "1M", note: "most context" },
              { tokens: 500_000, label: "500K", note: "balanced" },
              { tokens: 200_000, label: "200K", note: "compacts soonest" },
            ],
          },
        },
      },
    },
  },
};

const settings = asGuest(reused(AGENT_SETTINGS, "settings-general"), {
  agent: guestAgent(),
  routes: [GUEST_PROVIDER_ROUTE],
});

function openTab(page: Page, name: string): Promise<void> {
  return page.getByRole("tab", { name, exact: true }).click();
}

function settingsTab(name: string): Scenario {
  return { state: settings, drive: (page) => openTab(page, name) };
}

function chat(info: Partial<AgentInfo>): ScenarioState {
  return asGuest(reused(CHAT, "chat-populated"), {
    agent: guestAgent(info),
    routes: [
      GUEST_PROVIDER_ROUTE,
      {
        path: `/agents/${AGENT}/app-chat/history`,
        json: {
          events: [...CONVERSATION, rateLimitedLine(2, BACK_IN_TWO_HOURS)],
          cursor: null,
        },
      },
    ],
  });
}

const PAUSED: Partial<AgentInfo> = {
  rateLimited: { resetsAt: BACK_IN_TWO_HOURS, window: null },
};

// The operator of a gateway set up for guests: it keeps the host's folders, which is how the app
// knows, and every sign-in route.
const HOST_REFUSAL: RouteFixture = {
  path: "/host/folders",
  status: 403,
  json: { error: "not available through the gateway" },
};

function servingGuests(id: string, status: AgentStatus): ScenarioState {
  const state = id.startsWith("chat")
    ? reused(CHAT, id)
    : reused(AGENT_SETTINGS, id);
  return {
    ...state,
    sync: { ...state.sync, agents: { [AGENT]: guestAgent({ status }) } },
    routes: [...(state.routes ?? []), HOST_REFUSAL],
  };
}

// A gateway that never answers, and what this device last knew of the user there.
function silentGateway(access: GatewayAccess | null): ScenarioState {
  const gatewayAccess = access && { url: VISUAL_CONNECTION.url, access };
  return {
    route: "/",
    sync: { mode: "refuse" },
    storage: {
      "vesta-preferences": JSON.stringify({
        state: { gatewayAccess },
        version: 1,
      }),
    },
  };
}

export const GUEST: Record<string, Scenario> = {
  "guest-disconnected": { state: silentGateway("guest"), drive: noDrive },
  "operator-disconnected": { state: silentGateway("operator"), drive: noDrive },
  "host-sign-in-chat": {
    state: servingGuests("chat-populated", "not_authenticated"),
    drive: noDrive,
  },
  "host-sign-in-provider": {
    state: servingGuests("settings-provider-signed-out", "not_authenticated"),
    drive: (page) => openTab(page, "provider"),
  },
  "host-sign-in-provider-none": {
    state: servingGuests("settings-provider-none", "unprovisioned"),
    drive: (page) => openTab(page, "provider"),
  },
  "host-sign-in-provider-ready": {
    state: servingGuests("settings-provider-claude", "alive"),
    drive: (page) => openTab(page, "provider"),
  },
  "host-sign-in-new-agent": {
    state: { routes: [HOST_REFUSAL] },
    drive: async (page) => {
      await page.getByPlaceholder("name your agent").fill(AGENT);
      await page.getByRole("button", { name: "continue" }).click();
      await page.getByRole("button", { name: "go home" }).waitFor();
    },
  },
  "guest-home-empty": {
    state: asGuest({ route: "/new", sync: { agents: {} } }),
    drive: noDrive,
  },
  "guest-chat-paused": { state: chat(PAUSED), drive: noDrive },
  "guest-chat-signed-out": {
    state: chat({ status: "not_authenticated" }),
    drive: noDrive,
  },
  "guest-agent-menu": {
    state: chat({}),
    drive: (page) =>
      page.getByRole("button", { name: "agent actions" }).click(),
  },
  "guest-agent-island": {
    state: chat({}),
    drive: (page) =>
      page.getByRole("button", { name: new RegExp(`^${AGENT}, `) }).click(),
  },
  "guest-agent-general": {
    state: { ...settings, route: `/agent/${AGENT}/logs` },
    drive: noDrive,
  },
  "guest-agent-model": settingsTab("model"),
  "guest-agent-context-dialog": {
    state: settings,
    drive: async (page) => {
      await openTab(page, "model");
      await page.getByRole("button", { name: "change context" }).click();
    },
  },
  "guest-agent-model-signed-out": {
    state: asGuest(settings, {
      agent: guestAgent({ status: "not_authenticated" }),
      routes: [
        {
          ...GUEST_PROVIDER_ROUTE,
          json: { kind: "claude", model: null, authed: false },
        },
      ],
    }),
    drive: (page) => openTab(page, "model"),
  },
  "guest-agent-voice": settingsTab("voice"),
  "guest-agent-notifications": settingsTab("notifications"),
  "guest-app-settings": {
    state: asGuest(reused(APP_SETTINGS, "app-settings-devices"), {
      agent: guestAgent(),
    }),
    drive: noDrive,
  },
  "guest-update": {
    state: asGuest(
      { route: "/" },
      {
        agent: guestAgent(),
        gateway: {
          operation: {
            kind: "update",
            phase: "applying",
            agent: null,
            done: null,
            total: null,
            targetVersion: null,
            warnings: [],
            error: null,
          },
        },
      },
    ),
    drive: noDrive,
  },
};
