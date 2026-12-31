import type { ConnectionConfig } from "@vesta/core";

export function changesGateway(
  current: ConnectionConfig | null,
  next: ConnectionConfig,
): boolean {
  return !current || current.url !== next.url || current.hosted !== next.hosted;
}

// The identity that warrants a fresh controller (and socket) and that every cache is keyed by: the
// gateway plus the sign-in, which counts the user's connects. A token refresh preserves the key, so
// the controller is reused and reauths in-band. A new link on the same gateway changes it, since
// that link can make the user someone else there.
export function connectionKeyOf(
  connection: ConnectionConfig | null,
  signIn: number,
): string | null {
  return connection
    ? `${connection.url}|${String(connection.hosted)}|${signIn}`
    : null;
}

export interface ConnectionStore {
  read: () => ConnectionConfig | null;
  key: () => string | null;
  // The same sign-in: a rotated token, a restored session, or none.
  write: (connection: ConnectionConfig | null) => void;
  // A connect by the user, whatever gateway it is on.
  signIn: (connection: ConnectionConfig) => void;
}

export function createConnectionStore(): ConnectionStore {
  let connection: ConnectionConfig | null = null;
  let signIns = 0;
  return {
    read: () => connection,
    key: () => connectionKeyOf(connection, signIns),
    write: (next) => {
      connection = next;
    },
    signIn: (next) => {
      connection = next;
      signIns += 1;
    },
  };
}

// The stored connection to adopt on foreground when another writer rotated the tokens while the app
// was suspended (the background device-context poll refreshes and writes SecureStore): the same
// gateway with newer tokens. Never adopts across a sign-out (no current) or a gateway switch.
export function rotatedStoredConnection(
  current: ConnectionConfig | null,
  stored: ConnectionConfig | null,
): ConnectionConfig | null {
  if (!current || !stored || changesGateway(current, stored)) return null;
  return stored.refreshToken !== current.refreshToken ? stored : null;
}
