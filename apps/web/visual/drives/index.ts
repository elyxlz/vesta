import type { Scenario } from "../harness/scenario-state";
import { AGENT } from "./agent";
import { AGENT_SETTINGS } from "./agent-settings";
import { APP_SETTINGS } from "./app-settings";
import { CHAT } from "./chat";
import { GUEST } from "./guest";
import { HOME } from "./home";
import { ONBOARDING } from "./onboarding";
import { PAGES } from "./pages";

const AREAS: Record<string, Record<string, Scenario>> = {
  "pages.ts": PAGES,
  "onboarding.ts": ONBOARDING,
  "home.ts": HOME,
  "agent.ts": AGENT,
  "chat.ts": CHAT,
  "agent-settings.ts": AGENT_SETTINGS,
  "app-settings.ts": APP_SETTINGS,
  "guest.ts": GUEST,
};

// Every web scenario by id: its initial state and how to reach the screenshot.
// scenarios.json carries the matching card; the runner owns pixel stability.
export const SCENARIOS: Record<string, Scenario> = Object.fromEntries(
  Object.values(AREAS).flatMap((scenarios) => Object.entries(scenarios)),
);
