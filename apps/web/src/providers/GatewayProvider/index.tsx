import { useCallback, useEffect, type ReactNode } from "react";
import type { Controller, SyncState, Tree } from "@vesta/core";
import {
  checkForGatewayUpdate,
  devicesEqual,
  dismissGatewayUpdate as requestDismissUpdate,
  gatewayOperationsEqual,
  rosterFromTree,
  rostersEqual,
  selectDevices,
  selectGatewayOperation,
  triggerGatewayRestart as requestGatewayRestart,
  triggerGatewayUpdate as requestGatewayUpdate,
} from "@vesta/core";
import {
  useReplica,
  useServesGuests,
  useSyncState,
  useUpdateResolution,
} from "@vesta/core/react";
import { AppBehindScreen } from "@/components/AppBehindScreen";
import { GatewayBehindScreen } from "@/components/GatewayBehindScreen";
import { selectAccess, useGatewayAccess } from "@/hooks/use-gateway-access";
import { getConnection } from "@/lib/connection";
import { useAuth } from "@/providers/AuthProvider/context";
import {
  useControllerReconnect,
  useOptionalController,
} from "@/providers/ControllerProvider/context";
import { usePreferences } from "@/stores/use-preferences";
import { useRestartPending } from "@/stores/use-restart-pending";
import {
  GatewayContext,
  disconnectedValue,
  type GatewayContextValue,
} from "./context";

// Before the version gate passes, ControllerProvider renders children with no controller;
// hold the loading screen (versionChecked false) rather than flashing the connect screen.
const checkingValue: GatewayContextValue = {
  ...disconnectedValue,
  versionChecked: false,
};

function selectGateway(tree: Tree | null) {
  return tree?.gateway ?? null;
}

// The gateway-branch slice of the context value, defaulted for the not-yet-synced
// null tree in one place so the component stays under the complexity ceiling.
function gatewayValues(gateway: ReturnType<typeof selectGateway>) {
  if (gateway === null) {
    return {
      gatewayChannel: "stable" as const,
      gatewayAutoUpdate: true,
      gatewayPort: 0,
      updateAvailable: false,
      latestVersion: null,
      agentsFetched: false,
      userNotificationsSeenAt: 0,
      lastUserNotificationAt: null,
    };
  }
  return {
    gatewayChannel: gateway.channel,
    gatewayAutoUpdate: gateway.autoUpdate,
    gatewayPort: gateway.port,
    updateAvailable: gateway.updateAvailable,
    latestVersion: gateway.latestVersion,
    agentsFetched: true,
    // Absent on an older gateway: treat as never caught up / empty log.
    userNotificationsSeenAt: gateway.userNotificationsSeenAt ?? 0,
    lastUserNotificationAt: gateway.lastUserNotificationAt ?? null,
  };
}

// Route compatibility screens inside the provider because their shared navbar reads gateway state.
// The gateway-behind screen offers the update to an operator alone, so it waits for the snapshot
// that says who this user is, which follows the hello at once.
function routeContent(
  syncState: SyncState,
  synced: boolean,
  children: ReactNode,
): ReactNode {
  if (syncState === "app_behind") return <AppBehindScreen />;
  if (syncState === "gateway_behind") {
    return synced ? <GatewayBehindScreen /> : null;
  }
  return children;
}

// Tolerates the ControllerProvider "checking" phase: the controller is null until the version gate
// passes and the controller builds, and every core hook answers a null controller with its
// disconnected value, so the hook order never depends on it.
function ConnectedGateway({
  controller,
  children,
}: {
  controller: Controller | null;
  children: ReactNode;
}) {
  const replica = controller?.replica ?? null;
  const gateway = useReplica(replica, selectGateway);
  const gatewayOperation = useReplica(
    replica,
    selectGatewayOperation,
    gatewayOperationsEqual,
  );
  const agents = useReplica(replica, rosterFromTree, rostersEqual);
  const devices = useReplica(replica, selectDevices, devicesEqual);
  const syncState = useSyncState(controller);
  const reconnect = useControllerReconnect();
  const access = useGatewayAccess(controller);
  const said = useReplica(replica, selectAccess);
  const url = getConnection()?.url ?? null;
  const servesGuests = useServesGuests(
    controller?.http ?? null,
    said === undefined ? null : url,
    access,
  );

  // Remember who the user is, for the times this gateway does not answer.
  useEffect(() => {
    if (said === undefined || url === null) return;
    usePreferences.getState().update({ gatewayAccess: { url, access: said } });
  }, [said, url]);

  // Clear any "restart to apply" flag whose agent has since restarted.
  useEffect(() => {
    useRestartPending.getState().reconcile(agents);
  }, [agents]);

  const gatewayVersion = gateway?.version ?? "";
  const updatedTo = useUpdateResolution(gatewayOperation, gatewayVersion);

  // An update no longer ends the socket the moment it is asked for: vestad accepts it and reports
  // its phases on /sync, and the live socket reconnects on its own through the restart phase. A
  // started update is the only outcome with something to watch; current, busy, and unreachable all
  // bring a spinner started on the click back down.
  const triggerGatewayUpdate = useCallback(async (): Promise<boolean> => {
    if (!controller) return false;
    const outcome = await requestGatewayUpdate(controller.http);
    if (outcome.kind === "busy" || outcome.kind === "unreachable") {
      console.warn("[gateway] update request refused:", outcome.detail);
    }
    return outcome.kind === "started";
  }, [controller]);

  const dismissUpdate = useCallback(
    () =>
      controller
        ? requestDismissUpdate(controller.http)
        : Promise.resolve(false),
    [controller],
  );

  const triggerGatewayRestart = useCallback(async (): Promise<boolean> => {
    if (!controller) return false;
    const ok = await requestGatewayRestart(controller.http);
    // A restart drops the gateway just like an update; re-attach the same way.
    if (ok) reconnect();
    return ok;
  }, [controller, reconnect]);

  const checkForUpdate = useCallback(async (): Promise<void> => {
    if (!controller) return;
    try {
      await checkForGatewayUpdate(controller.http);
    } catch (err) {
      console.warn("[gateway] update check request failed:", err);
    }
    // The refreshed update info flows back as a gateway `state` delta into the replica.
  }, [controller]);

  if (!controller) {
    return (
      <GatewayContext.Provider value={checkingValue}>
        {children}
      </GatewayContext.Provider>
    );
  }

  const value: GatewayContextValue = {
    ...gatewayValues(gateway),
    isGuest: access === "guest",
    isOperator: access === "operator",
    canSignIn: access === "operator" && !servesGuests,
    servesGuests,
    reachable: syncState === "open",
    gatewayVersion,
    versionChecked: true,
    gatewayOperation,
    updatedTo,
    agents,
    devices,
    triggerGatewayUpdate,
    triggerGatewayRestart,
    dismissUpdate,
    checkForUpdate,
  };

  return (
    <GatewayContext.Provider value={value}>
      {routeContent(syncState, gateway !== null, children)}
    </GatewayContext.Provider>
  );
}

export function GatewayProvider({ children }: { children: ReactNode }) {
  const { connected, initialized } = useAuth();
  const controller = useOptionalController();

  if (initialized && connected) {
    return (
      <ConnectedGateway controller={controller}>{children}</ConnectedGateway>
    );
  }

  return (
    <GatewayContext.Provider value={disconnectedValue}>
      {children}
    </GatewayContext.Provider>
  );
}
