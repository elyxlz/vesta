import { describe, expect, it } from "vitest";
import type { ConnectionConfig } from "@vesta/core";
import {
  changesGateway,
  connectionKeyOf,
  createConnectionStore,
  rotatedStoredConnection,
} from "./session-model";

const connection: ConnectionConfig = {
  url: "https://gateway.example",
  accessToken: "access",
  refreshToken: "refresh",
  expiresAt: 1,
  hosted: false,
};

describe("gateway session identity", () => {
  it("keeps cached data when only credentials refresh", () => {
    expect(
      changesGateway(connection, {
        ...connection,
        accessToken: "next-access",
        refreshToken: "next-refresh",
      }),
    ).toBe(false);
  });

  it("invalidates cached data when the active gateway changes", () => {
    expect(changesGateway(null, connection)).toBe(true);
    expect(
      changesGateway(connection, {
        ...connection,
        url: "https://other-gateway.example",
      }),
    ).toBe(true);
    expect(changesGateway(connection, { ...connection, hosted: true })).toBe(
      true,
    );
  });
});

describe("the connection key (what caches and the controller are keyed by)", () => {
  const signedIn = () => {
    const store = createConnectionStore();
    store.signIn(connection);
    return store;
  };

  it("is stable when only the tokens rotate, so the controller is reused", () => {
    const store = signedIn();
    const before = store.key();
    store.write({
      ...connection,
      accessToken: "next-access",
      refreshToken: "next-refresh",
      expiresAt: 999,
    });
    expect(store.key()).toBe(before);
  });

  it("changes with a new credential on the same gateway, so nothing cached is kept", () => {
    const store = signedIn();
    const before = store.key();
    store.signIn({ ...connection, accessToken: "guest-access" });
    expect(store.key()).not.toBe(before);
  });

  it("changes across a sign-out and a new connect to the same gateway", () => {
    const store = signedIn();
    const before = store.key();
    store.write(null);
    expect(store.key()).toBeNull();
    store.signIn(connection);
    expect(store.key()).not.toBe(before);
  });

  it("differs between gateways", () => {
    expect(
      connectionKeyOf({ ...connection, url: "https://other.example" }, 1),
    ).not.toBe(connectionKeyOf(connection, 1));
    expect(connectionKeyOf({ ...connection, hosted: true }, 1)).not.toBe(
      connectionKeyOf(connection, 1),
    );
  });
});

describe("rotatedStoredConnection", () => {
  const rotated = {
    ...connection,
    accessToken: "next-access",
    refreshToken: "next-refresh",
  };

  it("adopts the same gateway's stored tokens when they rotated underneath the app", () => {
    expect(rotatedStoredConnection(connection, rotated)).toEqual(rotated);
  });

  it("adopts nothing when the tokens match, across a sign-out, or across a gateway switch", () => {
    expect(rotatedStoredConnection(connection, connection)).toBeNull();
    expect(rotatedStoredConnection(null, rotated)).toBeNull();
    expect(rotatedStoredConnection(connection, null)).toBeNull();
    expect(
      rotatedStoredConnection(connection, {
        ...rotated,
        url: "https://other-gateway.example",
      }),
    ).toBeNull();
  });
});
