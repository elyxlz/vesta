import { cleanup, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it } from "vitest";
import type { GatewayOperation } from "@vesta/core";
import {
  GatewayContext,
  disconnectedValue,
} from "@/providers/GatewayProvider/context";
import { UpdateProgressScreen } from "./index";

afterEach(cleanup);

const APPLYING: GatewayOperation = {
  kind: "update",
  phase: "applying",
  agent: null,
  done: null,
  total: null,
  targetVersion: null,
  warnings: [],
  error: null,
};

function mount(operation: GatewayOperation, isGuest: boolean) {
  return render(
    <GatewayContext.Provider
      value={{ ...disconnectedValue, gatewayOperation: operation, isGuest }}
    >
      <UpdateProgressScreen />
    </GatewayContext.Provider>,
  );
}

describe("UpdateProgressScreen", () => {
  it("names the update without a version when the gateway withholds it", () => {
    mount(APPLYING, true);
    expect(screen.getByText("updating the gateway")).toBeTruthy();
    expect(screen.getByText("installing")).toBeTruthy();
  });

  it("offers retry and dismiss on a failed update to an operator only", () => {
    const failed: GatewayOperation = { ...APPLYING, phase: "failed" };
    const { unmount } = mount(failed, false);
    expect(
      screen.getAllByRole("button").map((button) => button.textContent),
    ).toEqual(["retry", "dismiss"]);
    unmount();
    mount(failed, true);
    expect(screen.queryAllByRole("button")).toEqual([]);
  });
});
