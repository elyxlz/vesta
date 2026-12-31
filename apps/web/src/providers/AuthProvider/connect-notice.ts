import { ConnectError } from "@vesta/core";
import { errorMessage } from "@/lib/utils";

// Why the user is back at the connect screen with nothing typed yet.
export type ConnectNotice = "session_ended" | "link_rejected";

// Each text holds for a guest, who got the link from a person, and for the gateway's owner.
export const CONNECT_NOTICES: Record<ConnectNotice, string> = {
  session_ended:
    "your link no longer works on this device. if someone gave it to you, ask them for a new one. if the gateway is yours, paste your link again.",
  link_rejected:
    "this link no longer works. if someone gave it to you, ask them for a new one. if the gateway is yours, get a new link on the computer that runs it.",
};

export function isRejectedLink(error: unknown): boolean {
  return error instanceof ConnectError && error.reason === "invalid_key";
}

export function connectFailureText(error: unknown): string {
  return isRejectedLink(error)
    ? CONNECT_NOTICES.link_rejected
    : errorMessage(error, "connection failed");
}
