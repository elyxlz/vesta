import { ApiError, createSession } from "@vesta/core";
import { getConnection, restoreConnection } from "@/lib/connection";

// Tells AuthProvider that the gateway refused to renew the stored session.
export const sessionEnded = new EventTarget();

// The web app's one gateway session, built over the connection store the native bridge persists.
// @vesta/core owns the refresh, the expiry buffer, the token-in-URL carriers, and the http client;
// web injects only persistence.
export const session = createSession({
  fetch: (input, init) => fetch(input, init),
  read: getConnection,
  write: restoreConnection,
  onExpired: () => {
    sessionEnded.dispatchEvent(new Event("ended"));
  },
});

// The single web-side HttpClient. Every api/* wrapper binds it, and the controller shares it.
export const httpClient = session.http;
export const authedUrl = session.authedUrl;
export const websocketUrl = session.websocketUrl;

export { ApiError };
