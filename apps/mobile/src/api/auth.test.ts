import { afterEach, describe, expect, it, vi } from "vitest";
import { connectWithKey, resumeGatewaySession } from "./auth";
import { LINK_REFUSED, SESSION_ENDED } from "./connection-link";

describe("gateway connection", () => {
  afterEach(() => {
    vi.useRealTimers();
    vi.clearAllMocks();
    vi.unstubAllGlobals();
  });

  it("stops waiting when an unreachable gateway never responds", async () => {
    vi.useFakeTimers();
    vi.stubGlobal(
      "fetch",
      vi.fn(
        (_url: string, init?: RequestInit) =>
          new Promise<Response>((_resolve, reject) => {
            init?.signal?.addEventListener("abort", () =>
              reject(new DOMException("Aborted", "AbortError")),
            );
          }),
      ),
    );

    const connection = connectWithKey("https://offline.vesta.run", "key");
    const result = expect(connection).rejects.toThrow(
      "could not reach the gateway",
    );
    await vi.runAllTimersAsync();
    await result;
  });

  it("refreshes a saved gateway session before reconnecting", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn().mockResolvedValue(
        new Response(
          JSON.stringify({
            access_token: "new-access",
            refresh_token: "new-refresh",
            expires_in: 7200,
          }),
          { status: 200 },
        ),
      ),
    );

    const connection = await resumeGatewaySession({
      url: "https://gateway.vesta.run",
      accessToken: "old-access",
      refreshToken: "old-refresh",
      expiresAt: 0,
      hosted: true,
    });

    expect(connection).toMatchObject({
      accessToken: "new-access",
      refreshToken: "new-refresh",
      hosted: true,
    });
    expect(fetch).toHaveBeenCalledWith(
      "https://gateway.vesta.run/auth/refresh",
      expect.objectContaining({ method: "POST" }),
    );
  });

  it("rejects an expired saved gateway session", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn().mockResolvedValue(new Response("", { status: 401 })),
    );

    await expect(
      resumeGatewaySession({
        url: "https://gateway.vesta.run",
        accessToken: "old-access",
        refreshToken: "expired-refresh",
        expiresAt: 0,
        hosted: false,
      }),
    ).rejects.toThrow(SESSION_ENDED);
  });

  it("says that a refused link no longer works", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn((url: string) =>
        Promise.resolve(
          new Response("{}", { status: url.endsWith("/health") ? 200 : 401 }),
        ),
      ),
    );

    await expect(
      connectWithKey("https://gateway.vesta.run", "old-key"),
    ).rejects.toThrow(LINK_REFUSED);
  });
});
