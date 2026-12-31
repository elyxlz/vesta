import {
  isGuestGateway,
  selectGatewayOperation,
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

export function operationCopy(operation: GatewayOperation): {
  title: string;
  detail: string;
} {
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
  return {
    title:
      operation.targetVersion === null
        ? "Updating gateway"
        : `Updating to v${operation.targetVersion}`,
    detail: "Each agent is backed up first, so this can take a few minutes.",
  };
}
