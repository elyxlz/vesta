import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { MemoryRouter } from "react-router-dom";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { AgentStatus } from "@vesta/core";
import { ControllerContext } from "@/providers/ControllerProvider/context";
import {
  GatewayContext,
  disconnectedValue,
} from "@/providers/GatewayProvider/context";
import { SelectedAgentProvider } from "@/providers/SelectedAgentProvider";
import { fakeAgentRow, fakeController, fakeTree } from "@/test/fake-controller";
import { AgentSettings } from "./index";

const http = vi.hoisted(() => ({ json: vi.fn(), request: vi.fn() }));
vi.mock("@/api/client", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/api/client")>()),
  httpClient: http,
}));

const PROVIDER = {
  kind: "claude",
  model: "opus-latest",
  resolved_model: "claude-opus-5",
  max_context_tokens: 500_000,
  authed: true,
  catalog: { default_provider: "claude", providers: {} },
};

// What the gateway leaves a guest of an agent's own routes.
const GUEST_PATHS = [
  "/agents/ada/provider",
  "/agents/ada/provider/models",
  "/agents/ada/config",
];

let provider: object = PROVIDER;

beforeEach(() => {
  provider = PROVIDER;
  http.json.mockImplementation((path: string) => {
    if (path === "/agents/ada/provider") return Promise.resolve(provider);
    return Promise.resolve([]);
  });
  window.matchMedia = vi.fn().mockReturnValue({
    matches: false,
    addEventListener: vi.fn(),
    removeEventListener: vi.fn(),
  });
});

afterEach(() => {
  cleanup();
  vi.clearAllMocks();
});

function mount(
  isGuest: boolean,
  status: AgentStatus = "alive",
  servesGuests = false,
) {
  const { controller } = fakeController(fakeTree());
  return render(
    <GatewayContext.Provider
      value={{
        ...disconnectedValue,
        reachable: true,
        isGuest,
        isOperator: !isGuest,
        servesGuests,
      }}
    >
      <ControllerContext.Provider value={controller}>
        <MemoryRouter>
          <SelectedAgentProvider agent={fakeAgentRow("ada", { status })}>
            <AgentSettings />
          </SelectedAgentProvider>
        </MemoryRouter>
      </ControllerContext.Provider>
    </GatewayContext.Provider>,
  );
}

function tabs(): (string | null)[] {
  return screen.getAllByRole("tab").map((tab) => tab.textContent);
}

function openTab(name: string) {
  fireEvent.mouseDown(screen.getByRole("tab", { name }));
}

function requestedPaths(): string[] {
  return http.json.mock.calls.map(([path]) => String(path));
}

describe("AgentSettings", () => {
  it("gives an operator every tab, the backups, and delete", () => {
    mount(false);
    expect(tabs()).toEqual([
      "general",
      "provider",
      "voice",
      "notifications",
      "files",
      "logs",
    ]);
    expect(screen.getByRole("button", { name: "backups" })).toBeTruthy();
    expect(requestedPaths()).toContain("/agents/ada/backups");
  });

  it("gives a guest the run controls and asks the gateway for nothing it refuses", async () => {
    mount(true);
    expect(tabs()).toEqual(["general", "model", "voice", "notifications"]);
    expect(screen.getByRole("button", { name: "stop" })).toBeTruthy();
    expect(screen.getByRole("button", { name: "restart" })).toBeTruthy();
    expect(screen.queryByRole("button", { name: /backup|delete/ })).toBeNull();

    openTab("model");
    expect(await screen.findByText("Opus 5")).toBeTruthy();
    expect(screen.getByText("500K tokens")).toBeTruthy();
    expect(screen.getByRole("button", { name: "change model" })).toBeTruthy();
    expect(screen.getByRole("button", { name: "change context" })).toBeTruthy();
    expect(
      requestedPaths().filter((path) => !GUEST_PATHS.includes(path)),
    ).toEqual([]);
  });

  it("offers a guest no way to change a model it cannot list", async () => {
    provider = {
      ...PROVIDER,
      kind: "openrouter",
      model: "vendor/model",
      max_context_tokens: null,
    };
    mount(true);
    openTab("model");
    expect(await screen.findByText("vendor/model")).toBeTruthy();
    expect(screen.queryByRole("button", { name: /change/ })).toBeNull();
  });

  it("tells a guest who to contact when the agent has no sign-in", async () => {
    provider = { ...PROVIDER, authed: false };
    mount(true, "not_authenticated");
    openTab("model");
    expect(
      await screen.findByText(
        "ada cannot answer right now. Contact the person who gave you your link.",
      ),
    ).toBeTruthy();
    expect(screen.queryByRole("button", { name: /sign in|change/ })).toBeNull();
  });

  it("tells a guest to start a stopped agent instead of loading forever", async () => {
    http.json.mockRejectedValue(new Error("agent is not running"));
    mount(true, "stopped");
    openTab("model");
    expect(
      await screen.findByText("start ada to see and change the model."),
    ).toBeTruthy();
  });

  it.each([
    ["no provider", { kind: "none", authed: false }],
    ["an expired sign-in", { ...PROVIDER, authed: false }],
  ])(
    "says sign-in is done on the host to the operator of a guest gateway with %s",
    async (_name, answer) => {
      provider = answer;
      mount(false, "not_authenticated", true);
      openTab("provider");
      expect(
        await screen.findByText(
          "ada is not signed in. Sign-in is done on the host.",
        ),
      ).toBeTruthy();
      expect(
        screen.queryByRole("button", { name: /sign in|set up|change/ }),
      ).toBeNull();
    },
  );

  it("leaves the operator of a guest gateway the model and no provider change", async () => {
    mount(false, "alive", true);
    openTab("provider");
    expect(
      await screen.findByRole("button", { name: "change model" }),
    ).toBeTruthy();
    expect(
      screen.queryByRole("button", { name: "change provider" }),
    ).toBeNull();
  });
});
