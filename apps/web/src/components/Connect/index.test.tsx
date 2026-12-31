import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { MemoryRouter } from "react-router-dom";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import {
  GatewayContext,
  disconnectedValue,
} from "@/providers/GatewayProvider/context";
import { AuthProvider } from "@/providers/AuthProvider";
import { session } from "@/api/client";
import { restoreConnection } from "@/lib/connection";
import { usePreferences } from "@/stores/use-preferences";
import { Connect } from "./index";

const REJECTED =
  "this link no longer works. if someone gave it to you, ask them for a new one. if the gateway is yours, get a new link on the computer that runs it.";
const ENDED =
  "your link no longer works on this device. if someone gave it to you, ask them for a new one. if the gateway is yours, paste your link again.";

function mount() {
  render(
    <AuthProvider>
      <GatewayContext.Provider value={disconnectedValue}>
        <MemoryRouter>
          <Connect />
        </MemoryRouter>
      </GatewayContext.Provider>
    </AuthProvider>,
  );
}

function submit(link: string) {
  fireEvent.change(screen.getByLabelText("Connect link"), {
    target: { value: link },
  });
  fireEvent.click(screen.getByRole("button", { name: "connect" }));
}

// A gateway that answers its health probe and gives `session` for a key.
function gateway(session: Response) {
  vi.stubGlobal(
    "fetch",
    vi.fn((url: string) =>
      Promise.resolve(url.endsWith("/health") ? new Response("ok") : session),
    ),
  );
}

beforeEach(() => {
  localStorage.clear();
  gateway(new Response(null, { status: 401 }));
  window.matchMedia = vi.fn().mockReturnValue({
    matches: false,
    addEventListener: vi.fn(),
    removeEventListener: vi.fn(),
  });
});

afterEach(() => {
  cleanup();
  history.replaceState(null, "", "/");
});

describe("Connect", () => {
  it("asks for the whole link when the text is not one", () => {
    mount();
    submit("https://home.test/app");
    expect(screen.getByRole("alert").textContent).toBe(
      "that isn't a whole connect link. copy all of it and paste it again.",
    );
  });

  it("says a refused link no longer works and who gives a new one", async () => {
    mount();
    submit("https://home.test/app#k=old");
    expect((await screen.findByRole("alert")).textContent).toBe(REJECTED);
  });

  it("says the same when the link that opened the page is refused", async () => {
    history.replaceState(null, "", "/connect#k=old");
    mount();
    expect(await screen.findByText(REJECTED)).toBeTruthy();
    expect(window.location.hash).toBe("");
  });

  it("says why a session the gateway refuses to renew brought the user back", async () => {
    mount();
    restoreConnection({
      url: "https://home.test",
      accessToken: "a",
      refreshToken: "r",
      expiresAt: 0,
    });
    await session.ensureFresh();
    expect(await screen.findByText(ENDED)).toBeTruthy();
  });

  it("forgets who the user was when a new link connects", async () => {
    usePreferences.setState({
      gatewayAccess: { url: "https://home.test", access: "operator" },
    });
    gateway(
      Response.json({ access_token: "a", refresh_token: "r", expires_in: 60 }),
    );
    mount();
    submit("https://home.test/app#k=new");
    await vi.waitFor(() => {
      expect(usePreferences.getState().gatewayAccess).toBeNull();
    });
  });
});
