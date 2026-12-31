import type { GatewayAccess } from "@vesta/core";

export type AgentPageKey = "chat" | "dashboard" | "notifications" | "logs";

export interface AgentPageOptions {
  showDashboardPage: boolean;
  showNotificationsPage: boolean;
  showLogsPage: boolean;
  access: GatewayAccess | undefined;
}

// Chat is always the first page; the other pages are optional, and only the operator
// reads logs, whatever this device's preference says.
export function getAgentPageKeys({
  showDashboardPage,
  showNotificationsPage,
  showLogsPage,
  access,
}: AgentPageOptions): AgentPageKey[] {
  return [
    "chat",
    ...(showDashboardPage ? (["dashboard"] as const) : []),
    ...(showNotificationsPage ? (["notifications"] as const) : []),
    ...(showLogsPage && access === "operator" ? (["logs"] as const) : []),
  ];
}
