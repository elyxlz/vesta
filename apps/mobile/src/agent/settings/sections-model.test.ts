import { describe, expect, it } from "vitest";
import {
  AGENT_SETTINGS_SECTIONS,
  findSection,
  sectionOpenToGuest,
  sectionTitle,
} from "./sections-model";

describe("sectionTitle", () => {
  it.each([
    ["name", "Rename agent"],
    ["provider", "Provider and model"],
    ["voice", "Voice"],
    ["notifications", "Notification rules"],
    ["files", "Files"],
    ["host-access", "Host access"],
    ["backups", "Backups"],
  ])("titles %s as %s", (key, title) => {
    expect(sectionTitle(key)).toBe(title);
  });

  it("falls back to Settings for a key it does not know", () => {
    expect(sectionTitle("time-travel")).toBe("Settings");
  });
});

describe("guest sections", () => {
  it("opens only the model, voice, and notification rules to a guest", () => {
    expect(
      AGENT_SETTINGS_SECTIONS.filter(sectionOpenToGuest).map(({ key }) => key),
    ).toEqual(["provider", "voice", "notifications"]);
  });

  it("names no provider to a guest", () => {
    expect(sectionTitle("provider", "guest")).toBe("Model and context");
  });
});

describe("findSection", () => {
  it("finds every section, carrying it for content lookup", () => {
    for (const section of AGENT_SETTINGS_SECTIONS) {
      expect(findSection(section.key)).toEqual(section);
    }
  });

  it("returns null for an unknown deep-link key", () => {
    expect(findSection("time-travel")).toBeNull();
  });

  it("no longer lists General as a settings panel", () => {
    expect(findSection("general")).toBeNull();
  });
});
