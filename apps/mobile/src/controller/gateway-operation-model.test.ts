import { describe, expect, it } from "vitest";
import type { GatewayAccess, GatewayOperation, Tree } from "@vesta/core";
import { operationCopy, selectShownOperation } from "./gateway-operation-model";

const updating: GatewayOperation = {
  kind: "update",
  phase: "applying",
  agent: null,
  done: null,
  total: null,
  targetVersion: "0.2.1",
  warnings: [],
  error: null,
};
const failed: GatewayOperation = { ...updating, phase: "failed" };

function treeOf(access: GatewayAccess, operation: GatewayOperation): Tree {
  return {
    gateway: {
      version: "0.2.0",
      channel: "stable",
      autoUpdate: true,
      port: 0,
      lan: { exposed: false, url: null },
      tunnelUrl: null,
      updateAvailable: false,
      latestVersion: null,
      managed: false,
      operation,
      access,
    },
    agents: {},
    devices: [],
  };
}

describe("selectShownOperation", () => {
  it.each(["operator", "guest"] as const)(
    "shows a running update to the %s",
    (access) => {
      expect(selectShownOperation(treeOf(access, updating))).toBe(updating);
    },
  );

  it("shows a failed update to the operator, who can retry it", () => {
    expect(selectShownOperation(treeOf("operator", failed))).toBe(failed);
  });

  it("never blocks a guest on a failed update", () => {
    expect(selectShownOperation(treeOf("guest", failed))).toBeNull();
  });

  it("shows nothing before the first snapshot", () => {
    expect(selectShownOperation(null)).toBeNull();
  });
});

describe("operationCopy", () => {
  it("names the version an update installs", () => {
    expect(operationCopy(updating).title).toBe("Updating to v0.2.1");
  });

  it("titles an update whose version is not known", () => {
    expect(operationCopy({ ...updating, targetVersion: null }).title).toBe(
      "Updating gateway",
    );
  });
});
