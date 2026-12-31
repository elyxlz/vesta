import { createContext, useContext } from "react";
import type { DeviceInfo, GatewayOperation, ReleaseChannel } from "@vesta/core";
import type { AgentRow } from "@/lib/types";

export interface GatewayContextValue {
  reachable: boolean;
  gatewayVersion: string;
  gatewayChannel: ReleaseChannel;
  gatewayAutoUpdate: boolean;
  gatewayPort: number;
  /** The gateway's owner lets this user talk to the agents and not run the gateway. False with
   * `isOperator` false too means that nothing said yet who the user is, so a control that can show
   * before the first snapshot asks for `isOperator`. */
  isGuest: boolean;
  isOperator: boolean;
  /** The user can sign an agent in from this app. */
  canSignIn: boolean;
  /** The user is the operator of a gateway set up for guests: sign-in is done on the host, and the
   * gateway refuses the operator a dashboard. */
  servesGuests: boolean;
  versionChecked: boolean;
  updateAvailable: boolean;
  latestVersion: string | null;
  /** The gateway operation in flight (an update or a restart), null while the gateway is idle.
   * Locks the app to home. */
  gatewayOperation: GatewayOperation | null;
  /** The version an update just landed on, held briefly after the operation clears. */
  updatedTo: string | null;
  agents: AgentRow[];
  agentsFetched: boolean;
  devices: DeviceInfo[];
  /** The user-notification feed's synced seen watermark, 0 before the first catch-up ever. */
  userNotificationsSeenAt: number;
  /** The newest feed entry's stamp, null on an empty log or an older gateway. */
  lastUserNotificationAt: number | null;
  triggerGatewayUpdate: () => Promise<boolean>;
  triggerGatewayRestart: () => Promise<boolean>;
  dismissUpdate: () => Promise<boolean>;
  checkForUpdate: () => Promise<void>;
}

export const GatewayContext = createContext<GatewayContextValue | null>(null);

export const disconnectedValue: GatewayContextValue = {
  reachable: false,
  gatewayVersion: "",
  gatewayChannel: "stable",
  gatewayAutoUpdate: true,
  gatewayPort: 0,
  isGuest: false,
  isOperator: false,
  canSignIn: false,
  servesGuests: false,
  versionChecked: true,
  updateAvailable: false,
  latestVersion: null,
  gatewayOperation: null,
  updatedTo: null,
  agents: [],
  agentsFetched: false,
  devices: [],
  userNotificationsSeenAt: 0,
  lastUserNotificationAt: null,
  triggerGatewayUpdate: () => Promise.resolve(false),
  triggerGatewayRestart: () => Promise.resolve(false),
  dismissUpdate: () => Promise.resolve(false),
  checkForUpdate: () => Promise.resolve(),
};

export function useGateway() {
  const context = useContext(GatewayContext);
  if (!context) {
    throw new Error("useGateway must be used within GatewayProvider");
  }
  return context;
}
