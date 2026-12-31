import type { GatewayAccess } from "@vesta/core";

// `guestTitle` opens a section to a guest; one without it is the operator's.
const SECTIONS = [
  { key: "name", title: "Rename agent" },
  {
    key: "provider",
    title: "Provider and model",
    guestTitle: "Model and context",
  },
  { key: "voice", title: "Voice", guestTitle: "Voice" },
  {
    key: "notifications",
    title: "Notification rules",
    guestTitle: "Notification rules",
  },
  { key: "files", title: "Files" },
  { key: "host-access", title: "Host access" },
  { key: "backups", title: "Backups" },
] as const;

export type AgentSettingsSectionKey = (typeof SECTIONS)[number]["key"];

export interface AgentSettingsSection {
  key: AgentSettingsSectionKey;
  title: string;
  guestTitle?: string;
}

export const AGENT_SETTINGS_SECTIONS: readonly AgentSettingsSection[] =
  SECTIONS;

export function sectionTitle(key: string, access?: GatewayAccess): string {
  const section = findSection(key);
  return (
    (access === "guest" ? section?.guestTitle : section?.title) ?? "Settings"
  );
}

export function sectionOpenToGuest(section: AgentSettingsSection): boolean {
  return section.guestTitle !== undefined;
}

// Carrying the found section lets a caller index a Record<AgentSettingsSectionKey, ...>
// without re-deriving which keys exist; an unknown deep-link key returns null.
export function findSection(key: string): AgentSettingsSection | null {
  return AGENT_SETTINGS_SECTIONS.find((entry) => entry.key === key) ?? null;
}
