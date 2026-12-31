import {
  ConnectError,
  GATEWAY_CONNECT_TIMEOUT_MS,
  mintConnection,
  refreshConnection,
  type ConnectionConfig,
} from "@vesta/core";
import { LINK_REFUSED, SESSION_ENDED } from "./connection-link";

// Exchange a connect key for a session (core owns the wire flow and its reachability budget,
// GATEWAY_CONNECT_TIMEOUT_MS).
export async function connectWithKey(
  url: string,
  apiKey: string,
): Promise<ConnectionConfig> {
  try {
    return await mintConnection(
      (input, init) => fetch(input, init),
      url,
      apiKey,
    );
  } catch (error) {
    if (error instanceof ConnectError && error.reason === "invalid_key") {
      throw new Error(LINK_REFUSED, { cause: error });
    }
    throw error;
  }
}

export { GATEWAY_CONNECT_TIMEOUT_MS };

// Revive a saved gateway session before reconnecting to it; an expired or refresh-less one asks
// for a fresh connect instead.
export async function resumeGatewaySession(
  connection: ConnectionConfig,
): Promise<ConnectionConfig> {
  const expired = new Error(SESSION_ENDED);
  if (!connection.refreshToken) throw expired;
  const outcome = await refreshConnection(
    (input, init) => fetch(input, init),
    connection,
  );
  if (outcome.kind === "expired") throw expired;
  if (outcome.kind === "transient") {
    throw new Error("Could not restore this saved gateway session.");
  }
  return outcome.connection;
}
