import { describe, expect, it } from "vitest";
import type { GatewayAccess, GatewayOperation, Tree } from "@vesta/core";
import {
  landingCopy,
  operationCopy,
  selectShownOperation,
} from "./gateway-operation-model";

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
  const snapshotting: GatewayOperation = {
    ...updating,
    phase: "snapshotting",
    agent: "nova",
    done: 1,
    total: 3,
  };

  it("names the version and the backup to the operator", () => {
    const copy = operationCopy(snapshotting, "operator");
    expect(copy.title).toBe("Updating to v0.2.1");
    expect(copy.detail).toContain("backed up");
    expect(copy.progress).toContain("nova");
  });

  it("titles an update whose version is not known", () => {
    expect(
      operationCopy({ ...updating, targetVersion: null }, "operator").title,
    ).toBe("Updating gateway");
  });

  it.each(["guest", undefined] as const)(
    "keeps versions, backups, and agent names from %s access",
    (access) => {
      expect(operationCopy(snapshotting, access)).toEqual({
        title: "Updating gateway",
        detail: "This can take a few minutes. Keep the app open.",
        progress: "Updating",
      });
    },
  );
});

describe("landingCopy", () => {
  it("names the new version to the operator", () => {
    expect(landingCopy("0.2.1", "operator").title).toBe("Updated to v0.2.1");
  });

  it("tells a guest that the update is over, with no version", () => {
    expect(landingCopy("0.2.1", "guest")).toEqual({
      title: "Gateway updated",
      detail: "Everything is back and your agents are connected.",
    });
  });

  it("tells both that a restart is over", () => {
    expect(landingCopy(null, "guest")).toEqual(landingCopy(null, "operator"));
  });
});
