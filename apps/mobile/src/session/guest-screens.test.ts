import { createElement, type ComponentType, type ReactNode } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { beforeEach, describe, expect, it, vi } from "vitest";
import type { AgentRow, GatewayAccess } from "@vesta/core";
import GatewayLogsScreen from "../../app/gateway-logs";
import HomeScreen from "../../app/index";
import NewAgentScreen from "../../app/new-agent";
import ConnectActionsScreen from "../../app/(connect)/connect-actions";
import AppSettingsScreen from "../../app/settings";
import AgentDetailScreen from "../../app/agent/[name]/(settings)/details/[section]";
import AgentFileScreen from "../../app/agent/[name]/(settings)/file";
import AgentLogsScreen from "../../app/agent/[name]/(settings)/logs";
import ProviderChooseScreen from "../../app/agent/[name]/(settings)/provider/choose";
import ProviderContextScreen from "../../app/agent/[name]/(settings)/provider/context";
import ProviderModelScreen from "../../app/agent/[name]/(settings)/provider/model";
import ProviderSignInScreen from "../../app/agent/[name]/(settings)/provider/sign-in";
import AgentSettingsScreen from "../../app/agent/[name]/(settings)/settings";
import { SESSION_ENDED } from "../api/connection-link";
import { AgentStatusBadge } from "../components/AgentStatus";
import { GatewayUpdateSheet } from "../controller/gateway-update-sheet";

const fixture = vi.hoisted(() => ({
  access: "guest" as GatewayAccess | undefined,
  servesGuests: false,
  sessionEnded: false,
  agents: [] as AgentRow[],
  params: {} as Record<string, string>,
  authed: true,
  providerLoading: false,
  voiceConfigured: true,
  requested: [] as string[],
}));

// The kit renders as its words, so a test reads the screen as a user does.
const kit = vi.hoisted(() => {
  const slot = (...names: string[]) =>
    function Slot(props: Record<string, unknown>) {
      return names.map((name) => props[name]) as ReactNode;
    };
  return {
    nothing: () => null,
    children: slot("children"),
    section: slot("title", "children", "actions"),
    row: ({ label, value }: { label: string; value?: ReactNode }) =>
      `[${label}${typeof value === "string" ? `: ${value}` : ""}]`,
    button: ({ children }: { children: ReactNode }) => ["[", children, "]"],
    message: slot("title", "message", "detail"),
  };
});

vi.mock("react-native", () => ({
  AccessibilityInfo: {},
  Alert: {},
  Animated: { Value: class {}, View: kit.children, FlatList: kit.nothing },
  Easing: {},
  FlatList: kit.nothing,
  Linking: {},
  Pressable: ({ children }: { children: ReactNode }) =>
    typeof children === "function" ? null : children,
  StyleSheet: { create: (styles: unknown) => styles, hairlineWidth: 1 },
  View: kit.children,
  useWindowDimensions: () => ({ width: 390 }),
}));
vi.mock("react-native-safe-area-context", () => ({
  useSafeAreaInsets: () => ({ top: 0, bottom: 0 }),
}));
vi.mock("@expo/vector-icons", () => ({ Ionicons: kit.nothing }));
vi.mock("expo-haptics", () => ({}));
vi.mock("expo-web-browser", () => ({}));
vi.mock("expo-router", () => ({
  Redirect: () => "[redirect to provider choice]",
  useLocalSearchParams: () => fixture.params,
  useRouter: () => ({}),
}));
vi.mock("expo-router/stack", () => ({
  default: Object.assign(kit.children, {
    Screen: kit.nothing,
    Title: kit.nothing,
    Toolbar: Object.assign(kit.children, { Button: kit.nothing }),
  }),
}));
vi.mock("@tanstack/react-query", () => ({
  useQueryClient: () => ({}),
  useMutation: () => ({ isPending: false }),
  useQuery: ({
    queryKey,
    enabled = true,
  }: {
    queryKey: string[];
    enabled?: boolean;
  }) => {
    const kind = queryKey[0] ?? "";
    if (enabled) fixture.requested.push(kind);
    const entry = {
      display: "Claude",
      order: 0,
      auth_kind: "claude_oauth",
      models: "live",
      default_model: null,
      context: {
        default: 200000,
        max: 200000,
        presets: [{ tokens: 200000, label: "200K", note: "" }],
      },
    };
    const role = {
      configured: fixture.voiceConfigured,
      enabled: true,
      provider: "deepgram",
      connected: ["deepgram", "elevenlabs"],
      settings: [],
    };
    const data = {
      provider: fixture.providerLoading
        ? undefined
        : {
            provider: {
              kind: "claude",
              model: "opus-latest",
              max_context_tokens: 200000,
              authed: fixture.authed,
              plan: null,
            },
            catalog: {
              default_provider: "claude",
              providers: { claude: entry },
            },
          },
      voice: { stt: role, tts: { ...role, configured: false } },
    }[kind];
    return { data, isLoading: data === undefined };
  },
}));
vi.mock("@/preferences/PreferencesProvider", () => ({
  usePreferences: () => ({
    colors: {},
    naturalChatPacingForAgent: () => true,
  }),
}));
vi.mock("@/privacy/privacy-provider", () => ({ usePrivacy: () => ({}) }));
vi.mock("@/device-context/location-consent", () => ({}));
vi.mock("@/notifications/PushCoordinator", () => ({}));
vi.mock("@/session/SessionProvider", () => ({
  useSession: () => ({
    api: {},
    status: "connected",
    sessionEnded: fixture.sessionEnded,
    connection: { url: "https://gateway.example" },
  }),
}));
vi.mock("@/session/RosterProvider", () => ({
  useRoster: () => ({
    access: fixture.access,
    servesGuests: fixture.servesGuests,
    agents: fixture.agents,
    agentsReady: true,
    reachable: true,
    gatewayVersion: "0.2.0",
    updateAvailable: false,
    devices: [],
  }),
}));
vi.mock("@/agent/AgentProvider", () => ({
  useAgent: () => ({
    name: "aria",
    agent: { status: "alive", services: { voice: {} } },
    activityState: "idle",
  }),
}));
vi.mock("@/agent/settings/provider-draft", () => ({
  useProviderDraft: () => ({ draft: { kind: null, credentials: null } }),
}));
vi.mock("@/agent/settings/provider-auth-steps", () => ({}));
vi.mock("@/agent/LogsPage", () => ({ default: () => "agent log lines" }));
vi.mock("@/agent/log-list", () => ({ LogList: () => "gateway log lines" }));
vi.mock("@/agent/settings/rename-agent-panel", () => ({
  RenameAgentPanel: () => "rename panel",
}));
vi.mock("@/agent/settings/FilesSection", () => ({
  FilesSection: () => "files panel",
}));
vi.mock("@/agent/settings/HostAccessSection", () => ({
  HostAccessSection: () => "host access panel",
}));
vi.mock("@/agent/settings/BackupsSection", () => ({
  BackupsSection: () => "backups panel",
}));
vi.mock("@/agent/settings/NotificationsSection", () => ({
  NotificationsSection: () => "notification rules panel",
}));
vi.mock("@/components/AgentOrb", () => ({ AgentOrb: kit.nothing }));
vi.mock("@/components/BootTransition", () => ({}));
vi.mock("@/components/ProviderLogo", () => ({ ProviderLogo: kit.nothing }));
vi.mock("@/components/ProviderPill", () => ({
  ProviderPill: () => "[provider pill]",
}));
vi.mock("@/components/agent-identity-card", () => ({
  AGENT_IDENTITY_ORB_SIZE: 144,
  AgentIdentityCard: ({
    name,
    caption,
  }: {
    name: string;
    caption?: ReactNode;
  }) => [name, caption],
}));
vi.mock("@/components/appearance-preview", () => ({
  AppearancePreview: kit.nothing,
}));
vi.mock("@/components/auth-sheet", () => ({ AuthSheet: kit.section }));
vi.mock("@/components/confirm-dialog", () => ({ ConfirmDialog: kit.nothing }));
vi.mock("@/components/gateway-settings-button", () => ({
  GatewaySettingsButton: kit.nothing,
}));
vi.mock("@/components/layout/Screen", () => ({ Screen: kit.children }));
vi.mock("@/components/loading-spinner", () => ({
  LoadingSpinner: kit.nothing,
}));
vi.mock("@/components/native-sheet-close-button", () => ({
  NativeSheetCloseButton: kit.nothing,
}));
vi.mock("@/components/native-toast", () => ({
  useToast: () => ({ showError: () => undefined }),
}));
vi.mock("@/components/option-picker", () => ({ OptionPicker: kit.nothing }));
vi.mock("@/components/sheet-chrome", () => ({ SheetChrome: kit.nothing }));
vi.mock("@/components/sheet-title", () => ({ SheetTitle: kit.nothing }));
vi.mock("@/components/ui/Button", () => ({
  Button: kit.button,
  ButtonGroup: kit.children,
}));
vi.mock("@/components/ui/Card", () => ({ Card: kit.children }));
vi.mock("@/components/ui/Form", () => ({
  Field: kit.nothing,
  FormGroup: kit.children,
  FormRow: kit.row,
  FormSection: kit.section,
  SwitchRow: kit.row,
}));
vi.mock("@/components/ui/Slider", () => ({ Slider: kit.nothing }));
vi.mock("@/components/ui/States", () => ({
  EmptyState: kit.message,
  ErrorState: kit.message,
  LoadingState: () => "[loading]",
}));
vi.mock("@/components/ui/Typography", () => ({
  Quote: kit.children,
  Text: kit.children,
  TextInput: kit.nothing,
}));
vi.mock("@/components/ui/form-section-skeleton", () => ({
  FormSectionSkeleton: ({ label }: { label: string }) => `[${label}]`,
}));
vi.mock("@/components/ui/segmented-control", () => ({
  SegmentedControl: kit.nothing,
}));

const read = (screen: ComponentType) =>
  renderToStaticMarkup(createElement(screen));

beforeEach(() => {
  fixture.access = "guest";
  fixture.servesGuests = false;
  fixture.sessionEnded = false;
  fixture.agents = [];
  fixture.params = { name: "aria" };
  fixture.authed = true;
  fixture.providerLoading = false;
  fixture.voiceConfigured = true;
  fixture.requested = [];
});

describe("app settings", () => {
  const OPERATOR_ONLY = [
    "[Host: gateway.example]",
    "[Release channel",
    "[Automatic updates]",
    "[Check for updates]",
    "[View gateway logs]",
    "[Restart gateway]",
  ];

  it("gives the operator every gateway control", () => {
    fixture.access = "operator";
    const text = read(AppSettingsScreen);
    for (const control of OPERATOR_ONLY) expect(text).toContain(control);
    expect(fixture.requested).toEqual(["gateway"]);
  });

  it.each(["guest", undefined] as const)(
    "keeps gateway controls and their requests from %s access",
    (access) => {
      fixture.access = access;
      const text = read(AppSettingsScreen);
      for (const control of OPERATOR_ONLY) expect(text).not.toContain(control);
      expect(text).toContain("[Status: connected][Version: 0.2.0]");
      expect(text).toContain("[Switch gateway]");
      expect(text).toContain("[Disconnect]");
      expect(fixture.requested).toEqual([]);
    },
  );
});

describe("agent settings", () => {
  const OPERATOR_ONLY = [
    "[Name: aria]",
    "[provider pill]",
    "[Provider and model]",
    "[Logs]",
    "[Files]",
    "[Host access]",
    "[Manage backups]",
    "[Back up now]",
    "[Delete agent]",
  ];

  it("gives the operator every control", () => {
    fixture.access = "operator";
    const text = read(AgentSettingsScreen);
    for (const control of OPERATOR_ONLY) expect(text).toContain(control);
  });

  it("gives a guest the model, voice, notifications, and lifecycle", () => {
    const text = read(AgentSettingsScreen);
    for (const control of OPERATOR_ONLY) expect(text).not.toContain(control);
    for (const control of [
      "[Model and context]",
      "[Voice]",
      "[Notifications]",
      "[Dashboard]",
      "[Stop agent]",
      "[Restart agent]",
    ]) {
      expect(text).toContain(control);
    }
  });

  it("never asks a guest to sign the agent in", () => {
    fixture.authed = false;
    const text = read(AgentSettingsScreen);
    expect(text).not.toContain("Sign in again");
    expect(text).not.toContain("[Model and context]");
    expect(text).toContain("Agent[Voice]");
  });
});

describe("settings sections", () => {
  it.each(["name", "files", "host-access", "backups", "time-travel"])(
    "opens nothing for a guest who follows a link to %s",
    (section) => {
      fixture.params = { name: "aria", section };
      expect(read(AgentDetailScreen)).toBe("");
      expect(fixture.requested).toEqual([]);
    },
  );

  it("mounts no section before the first snapshot", () => {
    fixture.access = undefined;
    fixture.params = { name: "aria", section: "backups" };
    expect(read(AgentDetailScreen)).toBe("");
  });

  it("still opens each of them for the operator", () => {
    fixture.access = "operator";
    fixture.params = { name: "aria", section: "backups" };
    expect(read(AgentDetailScreen)).toBe("backups panel");
  });

  it("shows a guest the model and the context window alone", () => {
    fixture.params = { name: "aria", section: "provider" };
    expect(read(AgentDetailScreen)).toBe("[Model: Opus][Context window: 200K]");
  });

  it("tells a guest whom to contact when the agent is signed out", () => {
    fixture.authed = false;
    fixture.params = { name: "aria", section: "provider" };
    expect(read(AgentDetailScreen)).toBe(
      "Not available right nowaria cannot answer right now. Contact the person who gave you your link.",
    );
  });

  it("shows a guest no voice usage, provider switch, or unset role", () => {
    fixture.params = { name: "aria", section: "voice" };
    const text = read(AgentDetailScreen);
    expect(text).toContain("Speech to text");
    expect(text).toContain("[Enabled]");
    expect(text).not.toContain("[Usage");
    expect(text).not.toContain("[Provider");
    expect(text).not.toContain("Text to speech");
    expect(fixture.requested).toEqual(["voice"]);
  });

  it("explains voice to a guest when no role is set up", () => {
    fixture.voiceConfigured = false;
    fixture.params = { name: "aria", section: "voice" };
    expect(read(AgentDetailScreen)).toContain("Voice is not set up yet");
  });
});

describe("operator routes", () => {
  it.each([
    ["new agent", NewAgentScreen],
    ["gateway logs", GatewayLogsScreen],
    ["agent logs", AgentLogsScreen],
    ["file editor", AgentFileScreen],
    ["provider choice", ProviderChooseScreen],
    ["provider sign-in", ProviderSignInScreen],
  ])("opens nothing on %s for a guest", (_name, screen) => {
    expect(read(screen)).toBe("");
    expect(fixture.requested).toEqual([]);
  });

  it.each([
    ["new agent", NewAgentScreen],
    ["gateway logs", GatewayLogsScreen],
  ])("waits on %s for the first snapshot", (_name, screen) => {
    fixture.access = undefined;
    expect(read(screen)).toBe("[loading]");
  });
});

describe("model and context steps", () => {
  const STEPS = [
    ["model", ProviderModelScreen, "[Opus]"],
    ["context", ProviderContextScreen, "[200K]"],
  ] as const;

  it.each(STEPS)(
    "treats a bare %s link from a guest as a change",
    (_name, screen, choice) => {
      expect(read(screen)).toContain(choice);
    },
  );

  it.each(STEPS)(
    "never sends a guest from the %s step to the provider choice",
    (_name, screen) => {
      fixture.authed = false;
      expect(read(screen)).toBe("");
      fixture.providerLoading = true;
      expect(read(screen)).toMatch(/^\[Loading .*\]$/);
    },
  );

  it.each(STEPS)(
    "still sends an operator with no draft from the %s step to the choice",
    (_name, screen) => {
      fixture.access = "operator";
      expect(read(screen)).toBe("[redirect to provider choice]");
    },
  );
});

describe("the operator of a gateway set up for guests", () => {
  const LINE = "aria is not signed in. Sign-in is done on the host.";

  beforeEach(() => {
    fixture.access = "operator";
    fixture.servesGuests = true;
  });

  it("gets no dashboard and no host folders in the settings", () => {
    const text = read(AgentSettingsScreen);
    expect(text).not.toContain("[Dashboard]");
    expect(text).not.toContain("[Host access]");
    expect(text).toContain("[Files]");
    expect(text).toContain("[Manage backups]");
  });

  it("reads where sign-in is done in place of a sign-in button", () => {
    fixture.authed = false;
    const text = read(AgentSettingsScreen);
    expect(text).toContain(LINE);
    expect(text).not.toContain("Sign in again");
  });

  it("reads the same line in the provider section", () => {
    fixture.authed = false;
    fixture.params = { name: "aria", section: "provider" };
    expect(read(AgentDetailScreen)).toBe(`Not available right now${LINE}`);
  });

  it("opens no host access section", () => {
    fixture.params = { name: "aria", section: "host-access" };
    expect(read(AgentDetailScreen)).toBe("");
  });

  it.each([
    ["provider choice", ProviderChooseScreen],
    ["provider sign-in", ProviderSignInScreen],
  ])("opens nothing on %s", (_name, screen) => {
    expect(read(screen)).toBe("");
    expect(fixture.requested).toEqual([]);
  });

  it.each([
    ["model", ProviderModelScreen],
    ["context", ProviderContextScreen],
  ])("never goes from the %s step to the provider choice", (_name, screen) => {
    fixture.authed = false;
    expect(read(screen)).toBe("");
  });
});

describe("the connect screen", () => {
  it("says nothing extra on a first visit", () => {
    expect(read(ConnectActionsScreen)).toBe("[Connect to Vesta]");
  });

  it("says why the user is back when the gateway ended the session", () => {
    fixture.sessionEnded = true;
    expect(read(ConnectActionsScreen)).toBe(
      `${SESSION_ENDED}[Connect to Vesta]`,
    );
  });
});

describe("the required gateway update", () => {
  it("offers the operator the update", () => {
    fixture.access = "operator";
    expect(read(GatewayUpdateSheet)).toContain("[Update gateway]");
  });

  it("gives a guest a contact and a way out", () => {
    expect(read(GatewayUpdateSheet)).toBe(
      "This gateway needs an update.Contact the person who gave you your link.[Disconnect gateway]",
    );
  });

  it("offers no update before the gateway says who this client is", () => {
    fixture.access = undefined;
    expect(read(GatewayUpdateSheet)).toBe(
      "This gateway needs an update.[Disconnect gateway]",
    );
  });
});

describe("home with no agent", () => {
  it("offers the operator to create one", () => {
    fixture.access = "operator";
    expect(read(HomeScreen)).toBe("Create your agent");
  });

  it("tells a guest whom to contact", () => {
    expect(read(HomeScreen)).toBe(
      "There is no agent here yet.Contact the person who gave you your link.",
    );
  });
});

describe("the status badge", () => {
  const badge = () =>
    read(() => AgentStatusBadge({ status: "not_authenticated" }));

  it("asks the operator to sign in", () => {
    fixture.access = "operator";
    expect(badge()).toBe("needs you to sign in");
  });

  it("tells a guest only that the agent is not available", () => {
    expect(badge()).toBe("unavailable");
  });
});
