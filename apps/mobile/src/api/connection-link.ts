const NOT_A_WHOLE_LINK =
  "This link is not complete. Copy all of it and paste it again.";
// Each text holds for a guest, who got the link from a person, and for the gateway's owner.
export const LINK_REFUSED =
  "This link no longer works. If someone gave it to you, ask them for a new one. If the gateway is yours, get a new link on the computer that runs it.";
export const SESSION_ENDED =
  "Your link no longer works on this device. If someone gave it to you, ask them for a new one. If the gateway is yours, connect with your link again.";

export type ConnectLinkResult =
  { ok: true; url: string; key: string } | { ok: false; message: string };

function isPrivateIpv4(hostname: string): boolean {
  const parts = hostname.split(".").map(Number);
  if (parts.length !== 4 || parts.some((part) => !Number.isInteger(part))) {
    return false;
  }
  const first = parts[0];
  const second = parts[1];
  if (first === undefined || second === undefined) return false;
  return (
    first === 0 ||
    first === 10 ||
    first === 127 ||
    (first === 169 && second === 254) ||
    (first === 172 && second >= 16 && second <= 31) ||
    (first === 192 && second === 168)
  );
}

function isPrivateHost(hostname: string): boolean {
  const normalized = hostname.toLowerCase().replace(/^\[|\]$/g, "");
  return (
    normalized === "localhost" ||
    normalized.endsWith(".localhost") ||
    normalized.endsWith(".local") ||
    normalized === "::1" ||
    normalized.startsWith("fe80:") ||
    normalized.startsWith("fc") ||
    normalized.startsWith("fd") ||
    isPrivateIpv4(normalized)
  );
}

export function parseConnectLink(input: string): ConnectLinkResult {
  const trimmed = input.trim();
  let parsed: URL;
  try {
    parsed = new URL(trimmed);
  } catch {
    return { ok: false, message: NOT_A_WHOLE_LINK };
  }

  const key = new URLSearchParams(parsed.hash.slice(1)).get("k")?.trim();
  if (!key) {
    return { ok: false, message: NOT_A_WHOLE_LINK };
  }
  if (parsed.protocol !== "https:") {
    return {
      ok: false,
      message: "Mobile connections require a trusted HTTPS tunnel",
    };
  }
  if (isPrivateHost(parsed.hostname)) {
    return {
      ok: false,
      message: "Direct LAN pairing isn’t supported. Use a public HTTPS tunnel",
    };
  }

  return { ok: true, url: parsed.origin, key };
}
