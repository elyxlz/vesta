import type { GatewayAccess } from "@vesta/core";

export type AgentPageKey = "chat" | "dashboard" | "notifications" | "logs";

export interface AgentPageOptions {
  showDashboardPage: boolean;
  showNotificationsPage: boolean;
  showLogsPage: boolean;
  access: GatewayAccess | undefined;
  servesGuests: boolean;
}

// Chat is always the first page; the other pages are optional, and only the operator
// reads logs, whatever this device's preference says. A gateway set up for guests opens a dashboard
// to its guests alone.
export function getAgentPageKeys({
  showDashboardPage,
  showNotificationsPage,
  showLogsPage,
  access,
  servesGuests,
}: AgentPageOptions): AgentPageKey[] {
  return [
    "chat",
    ...(showDashboardPage && !servesGuests ? (["dashboard"] as const) : []),
    ...(showNotificationsPage ? (["notifications"] as const) : []),
    ...(showLogsPage && access === "operator" ? (["logs"] as const) : []),
  ];
}
