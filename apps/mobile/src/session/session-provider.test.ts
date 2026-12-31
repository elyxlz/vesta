// @vitest-environment jsdom
import { createElement } from "react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act, cleanup, render } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { ConnectionConfig } from "@vesta/core";
import { SessionProvider, useSession } from "./SessionProvider";

const LINK = "https://gateway.example/app#k=";

const storage = vi.hoisted(() => ({
  connection: null as ConnectionConfig | null,
}));

vi.mock("react-native", () => ({
  AppState: { addEventListener: () => ({ remove: () => undefined }) },
}));
vi.mock("@/storage/connection", () => ({
  readConnection: async () => storage.connection,
  writeConnection: async (next: ConnectionConfig) => {
    storage.connection = next;
  },
  clearConnection: async () => {
    storage.connection = null;
  },
}));
vi.mock("@/storage/recent-gateways", () => ({
  forgetRecentGateway: async () => [],
  readRecentGatewayCredential: async () => null,
  readRecentGateways: async () => [],
  saveRecentGateway: async () => [],
}));

const grant = (name: string) =>
  new Response(
    JSON.stringify({
      access_token: `${name}-access`,
      refresh_token: `${name}-refresh`,
      expires_in: 7200,
    }),
  );

// A gateway that accepts every key, and refuses a refresh once `revoked`.
const gateway = { revoked: false };

function serve(url: string, init?: RequestInit): Promise<Response> {
  if (url.endsWith("/health")) return Promise.resolve(new Response("ok"));
  if (url.endsWith("/auth/session"))
    return Promise.resolve(
      grant(String(init?.body).includes("guest") ? "guest" : "operator"),
    );
  return Promise.resolve(
    gateway.revoked ? new Response("", { status: 401 }) : grant("rotated"),
  );
}

async function connected(key: string) {
  const queryClient = new QueryClient();
  let current: ReturnType<typeof useSession> | null = null;
  function Reader() {
    current = useSession();
    return null;
  }
  await act(async () => {
    render(
      createElement(
        QueryClientProvider,
        { client: queryClient },
        createElement(SessionProvider, null, createElement(Reader)),
      ),
    );
  });
  const session = () => {
    if (!current) throw new Error("the session is not rendered");
    return current;
  };
  await act(() => session().connectLink(LINK + key));
  queryClient.setQueryData(["backups", "aria"], ["a backup"]);
  return {
    session,
    cached: () => queryClient.getQueryData(["backups", "aria"]),
  };
}

beforeEach(() => {
  storage.connection = null;
  gateway.revoked = false;
  vi.stubGlobal("fetch", vi.fn(serve));
});

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

describe("SessionProvider", () => {
  it("drops every cached answer when a new link connects to the same gateway", async () => {
    const { session, cached } = await connected("operator-key");
    const before = session().connectionKey;

    await act(() => session().connectLink(`${LINK}guest-key`));

    expect(session().connection?.accessToken).toBe("guest-access");
    expect(session().connectionKey).not.toBe(before);
    expect(cached()).toBeUndefined();
  });

  it("keeps the cache and the key when only the tokens rotate", async () => {
    const { session, cached } = await connected("operator-key");
    const before = session().connectionKey;

    await act(async () => {
      await session().refreshAccessToken();
    });

    expect(session().connection?.accessToken).toBe("rotated-access");
    expect(storage.connection?.accessToken).toBe("rotated-access");
    expect(session().connectionKey).toBe(before);
    expect(cached()).toEqual(["a backup"]);
  });

  it("says that the session ended when the gateway refuses it, until the next connect", async () => {
    const { session, cached } = await connected("guest-key");
    gateway.revoked = true;

    await act(async () => {
      await session().refreshAccessToken();
    });

    expect(session()).toMatchObject({
      status: "disconnected",
      connection: null,
      connectionKey: null,
      sessionEnded: true,
    });
    expect(storage.connection).toBeNull();
    expect(cached()).toBeUndefined();

    await act(() => session().connectLink(`${LINK}guest-key`));
    expect(session()).toMatchObject({
      status: "connected",
      sessionEnded: false,
    });
  });

  it("gives no such reason when the user disconnects", async () => {
    const { session } = await connected("operator-key");
    await act(() => session().disconnect());
    expect(session()).toMatchObject({
      status: "disconnected",
      sessionEnded: false,
    });
  });
});
