import { describe, expect, it } from "vitest";
import {
  LINK_REFUSED,
  parseConnectLink,
  SESSION_ENDED,
} from "./connection-link";

describe("parseConnectLink", () => {
  it("accepts a trusted HTTPS tunnel link", () => {
    expect(parseConnectLink("https://agent.example.com/app#k=secret")).toEqual({
      ok: true,
      url: "https://agent.example.com",
      key: "secret",
    });
  });

  it.each([
    "http://agent.example.com/app#k=secret",
    "https://localhost:8443/app#k=secret",
    "https://192.168.1.2:8443/app#k=secret",
    "https://vesta.local/app#k=secret",
  ])("rejects unsupported mobile connection %s", (link) => {
    expect(parseConnectLink(link).ok).toBe(false);
  });

  it.each(["https://agent.example.com/app", "agent.example", ""])(
    "asks for the whole link when only %j was pasted",
    (link) => {
      expect(parseConnectLink(link)).toEqual({
        ok: false,
        message:
          "This link is not complete. Copy all of it and paste it again.",
      });
    },
  );

  it("tells a guest and an owner where a new link comes from", () => {
    for (const text of [LINK_REFUSED, SESSION_ENDED]) {
      expect(text).toContain("no longer works");
      expect(text).toContain(
        "If someone gave it to you, ask them for a new one.",
      );
      expect(text).toContain("If the gateway is yours,");
      expect(text).not.toMatch(/vestad|session/i);
    }
  });
});
