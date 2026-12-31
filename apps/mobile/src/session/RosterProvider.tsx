import {
  createContext,
  use,
  useEffect,
  useMemo,
  useState,
  type ReactNode,
} from "react";
import type {
  AgentRow,
  DeviceInfo,
  GatewayAccess,
  ReleaseChannel,
  Tree,
} from "@vesta/core";
import {
  devicesEqual,
  isGuestGateway,
  rosterFromTree,
  rostersEqual,
  selectDevices,
} from "@vesta/core";
import { useReplica, useServesGuests, useSyncState } from "@vesta/core/react";
import { ControllerContext } from "@/controller/context";
import { useSession } from "@/session/SessionProvider";
import {
  emptyRosterHold,
  reconcileRosterHold,
  type RosterHold,
  type RosterSnapshot,
} from "./roster-model";

interface RosterValue {
  agents: AgentRow[];
  agentsReady: boolean;
  reachable: boolean;
  gatewayVersion: string | undefined;
  gatewayChannel: ReleaseChannel | undefined;
  // What this client may do on the gateway. Undefined until the first snapshot answers, when a
  // screen shows neither the operator's controls nor the guest's words.
  access: GatewayAccess | undefined;
  managed: boolean;
  updateAvailable: boolean;
  latestVersion: string | null;
  devices: DeviceInfo[];
  // True for the operator of a gateway set up for guests, which refuses their sign-in flow, host
  // folders, and dashboard.
  servesGuests: boolean;
}

const RosterContext = createContext<RosterValue | null>(null);

// The roster consumes six gateway fields; selecting them with their own equality keeps every
// unrelated gateway delta (e.g. an operation phase tick) from re-identifying the context value.
type GatewaySummary = Omit<RosterSnapshot, "agents">;

function selectGatewaySummary(tree: Tree | null): GatewaySummary | null {
  const gateway = tree?.gateway;
  if (!gateway) return null;
  return {
    gatewayVersion: gateway.version,
    gatewayChannel: gateway.channel,
    access: isGuestGateway(gateway) ? "guest" : "operator",
    managed: gateway.managed,
    updateAvailable: gateway.updateAvailable,
    latestVersion: gateway.latestVersion,
  };
}

function gatewaySummariesEqual(
  a: GatewaySummary | null,
  b: GatewaySummary | null,
): boolean {
  if (a === null || b === null) return a === b;
  return (
    a.gatewayVersion === b.gatewayVersion &&
    a.gatewayChannel === b.gatewayChannel &&
    a.access === b.access &&
    a.managed === b.managed &&
    a.updateAvailable === b.updateAvailable &&
    a.latestVersion === b.latestVersion
  );
}

// The stale-while-reconnecting hold survives controller epochs and keeps the last complete roster
// visible while the backgrounded controller is null or a foreground controller awaits its snapshot.
// Keying it to the gateway identity prevents a prior gateway's agents bleeding into a new session.
function createRosterHoldStore() {
  let hold: RosterHold = emptyRosterHold;
  return {
    read: (): RosterHold => hold,
    persist: (next: RosterHold): void => {
      hold = next;
    },
  };
}

type RosterHoldStore = ReturnType<typeof createRosterHoldStore>;

const RosterHoldContext = createContext<RosterHoldStore | null>(null);

export function RosterHoldProvider({ children }: { children: ReactNode }) {
  const [store] = useState(createRosterHoldStore);
  return (
    <RosterHoldContext.Provider value={store}>
      {children}
    </RosterHoldContext.Provider>
  );
}

function useRosterHold(): RosterHoldStore {
  const store = use(RosterHoldContext);
  if (!store) {
    throw new Error("RosterProvider must be used within RosterHoldProvider");
  }
  return store;
}

type ServedRoster = Omit<RosterValue, "devices" | "servesGuests">;

function servedRoster(
  hold: RosterHold,
  live: { reachable: boolean },
): ServedRoster {
  return {
    agents: hold.agents,
    agentsReady: hold.agentsReady,
    reachable: live.reachable,
    gatewayVersion: hold.gatewayVersion,
    gatewayChannel: hold.gatewayChannel,
    access: hold.access,
    managed: hold.managed,
    updateAvailable: hold.updateAvailable,
    latestVersion: hold.latestVersion,
  };
}

// Reconcile the hold for this render (pure; the reducer clears it synchronously on a gateway switch,
// so no stale agents bleed for even one frame) and persist it after commit for the next epoch.
// Memoized end to end: the hold and the served value keep their identity across unrelated renders,
// so useRoster consumers only re-render on real roster changes and the persist effect only fires
// when the hold actually moved.
function useServedRoster(
  store: RosterHoldStore,
  connectionKey: string,
  fresh: RosterSnapshot | null,
  reachable: boolean,
): ServedRoster {
  const hold = useMemo(
    () => reconcileRosterHold(store.read(), connectionKey, fresh),
    [store, connectionKey, fresh],
  );
  useEffect(() => {
    store.persist(hold);
  }, [store, hold]);
  return useMemo(() => servedRoster(hold, { reachable }), [hold, reachable]);
}

// The provider itself never changes type across controller epochs. Only its context value updates,
// so backgrounding cannot unmount the navigation tree or replay native sheet presentation.
export function RosterProvider({ children }: { children: ReactNode }) {
  const controller = use(ControllerContext);
  const session = useSession();
  const store = useRosterHold();
  const connectionKey = session.connectionKey ?? "";
  const replica = controller?.replica ?? null;
  const syncState = useSyncState(controller);
  const agents = useReplica(replica, rosterFromTree, rostersEqual);
  const gateway = useReplica(
    replica,
    selectGatewaySummary,
    gatewaySummariesEqual,
  );
  const devices = useReplica(replica, selectDevices, devicesEqual);
  // A non-null gateway means the summary snapshot has populated the tree; only then is the roster fresh.
  const fresh = useMemo<RosterSnapshot | null>(
    () => (gateway ? { agents, ...gateway } : null),
    [agents, gateway],
  );
  const value = useServedRoster(
    store,
    connectionKey,
    fresh,
    syncState === "open",
  );
  // Asked over the session, not the controller, which is gone while the app is in the background.
  const servesGuests = useServesGuests(
    session.api,
    session.connectionKey,
    value.access,
  );
  const contextValue = useMemo(
    () => ({ ...value, devices, servesGuests }),
    [value, devices, servesGuests],
  );

  return (
    <RosterContext.Provider value={contextValue}>
      {children}
    </RosterContext.Provider>
  );
}

export function useRoster(): RosterValue {
  const value = use(RosterContext);
  if (!value) throw new Error("useRoster must be used within RosterProvider");
  return value;
}
