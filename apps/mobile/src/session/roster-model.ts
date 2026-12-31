import type { AgentRow, GatewayAccess, ReleaseChannel } from "@vesta/core";

export interface RosterSnapshot {
  agents: AgentRow[];
  gatewayVersion: string;
  gatewayChannel: ReleaseChannel;
  access: GatewayAccess;
  servesGuests: boolean;
  managed: boolean;
  updateAvailable: boolean;
  latestVersion: string | null;
}

export interface RosterHold {
  connectionKey: string;
  agents: AgentRow[];
  agentsReady: boolean;
  gatewayVersion: string | undefined;
  gatewayChannel: ReleaseChannel | undefined;
  // Undefined until this gateway's first snapshot, so no screen can take a guest for the operator.
  access: GatewayAccess | undefined;
  servesGuests: boolean;
  managed: boolean;
  updateAvailable: boolean;
  latestVersion: string | null;
}

export const emptyRosterHold: RosterHold = {
  connectionKey: "",
  agents: [],
  agentsReady: false,
  gatewayVersion: undefined,
  gatewayChannel: undefined,
  access: undefined,
  servesGuests: false,
  managed: false,
  updateAvailable: false,
  latestVersion: null,
};

// Stale-while-reconnecting hold. A fresh snapshot (the summary tree has arrived) becomes the new
// hold; while none is available (reconnecting, or the controller is torn down on background) the
// last-known hold for THIS gateway is retained so the roster never blanks. A changed connectionKey
// drops the prior gateway's roster so its agents never bleed onto the next gateway.
export function reconcileRosterHold(
  prev: RosterHold,
  connectionKey: string,
  fresh: RosterSnapshot | null,
): RosterHold {
  const base = connectionKey === prev.connectionKey ? prev : emptyRosterHold;
  if (!fresh) return { ...base, connectionKey };
  return {
    connectionKey,
    agents: fresh.agents,
    agentsReady: true,
    gatewayVersion: fresh.gatewayVersion,
    gatewayChannel: fresh.gatewayChannel,
    access: fresh.access,
    servesGuests: fresh.servesGuests,
    managed: fresh.managed,
    updateAvailable: fresh.updateAvailable,
    latestVersion: fresh.latestVersion,
  };
}
