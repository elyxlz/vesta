import {
  isGuestGateway,
  type Controller,
  type GatewayAccess,
  type Tree,
} from "@vesta/core";
import { useReplica } from "@vesta/core/react";
import { getConnection } from "@/lib/connection";
import { usePreferences } from "@/stores/use-preferences";

export function selectAccess(tree: Tree | null): GatewayAccess | undefined {
  if (tree === null) return undefined;
  return isGuestGateway(tree.gateway) ? "guest" : "operator";
}

// Who the user is on this gateway: what it says, or what it last said to this device while it is
// silent. Undefined when neither is known, so a screen then shows words that are true for both.
export function useGatewayAccess(
  controller: Controller | null,
): GatewayAccess | undefined {
  const said = useReplica(controller?.replica ?? null, selectAccess);
  const last = usePreferences((state) => state.gatewayAccess);
  if (said !== undefined) return said;
  return last !== null && last.url === getConnection()?.url
    ? last.access
    : undefined;
}
