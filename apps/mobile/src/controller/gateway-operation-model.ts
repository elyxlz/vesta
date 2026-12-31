import {
  gatewayOperationLabel,
  isGuestGateway,
  selectGatewayOperation,
  type GatewayAccess,
  type GatewayOperation,
  type Tree,
} from "@vesta/core";

// The operation the app renders. A failed one waits for a retry or a dismissal, which only the
// operator can give, so for a guest it is over: showing it would block the app with no way out.
export function selectShownOperation(
  tree: Tree | null,
): GatewayOperation | null {
  const operation = selectGatewayOperation(tree);
  if (operation?.phase === "failed" && isGuestGateway(tree?.gateway ?? null)) {
    return null;
  }
  return operation;
}

export interface SheetText {
  title: string;
  detail: string;
}

// Versions, backups, and the names of agents are the operator's. Anyone else reads that the update
// runs and that the app must stay open.
export function operationCopy(
  operation: GatewayOperation,
  access: GatewayAccess | undefined,
): SheetText & { progress: string } {
  const progress =
    access === "operator" || operation.kind === "restart"
      ? gatewayOperationLabel(operation)
      : "Updating";
  return { ...operationText(operation, access), progress };
}

function operationText(
  operation: GatewayOperation,
  access: GatewayAccess | undefined,
): SheetText {
  if (operation.phase === "failed") {
    return {
      title: "Update didn’t finish",
      detail:
        operation.error ??
        "Something stopped the update. Your agents are untouched.",
    };
  }
  if (operation.kind === "restart") {
    return {
      title: "Restarting gateway",
      detail: "Your agents keep running. This takes a few seconds.",
    };
  }
  if (access !== "operator") {
    return {
      title: "Updating gateway",
      detail: "This can take a few minutes. Keep the app open.",
    };
  }
  return {
    title:
      operation.targetVersion === null
        ? "Updating gateway"
        : `Updating to v${operation.targetVersion}`,
    detail: "Each agent is backed up first, so this can take a few minutes.",
  };
}

// What the sheet says for a moment once the operation is over. `updatedTo` is null after a restart.
export function landingCopy(
  updatedTo: string | null,
  access: GatewayAccess | undefined,
): SheetText {
  if (updatedTo !== null && access === "operator") {
    return {
      title: `Updated to v${updatedTo}`,
      detail: "Your gateway is running the new version.",
    };
  }
  return {
    title: updatedTo === null ? "Gateway restarted" : "Gateway updated",
    detail: "Everything is back and your agents are connected.",
  };
}
