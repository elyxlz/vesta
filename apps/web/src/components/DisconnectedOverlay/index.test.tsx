import { cleanup, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { GatewayAccess } from "@vesta/core";
import { ControllerContext } from "@/providers/ControllerProvider/context";
import { usePreferences } from "@/stores/use-preferences";
import {
  fakeController,
  fakeGatewayInfo,
  fakeTree,
} from "@/test/fake-controller";
import { DisconnectedOverlay } from "./index";

vi.mock("@/providers/AuthProvider/context", () => ({
  useAuth: () => ({ disconnect: vi.fn() }),
}));
vi.mock("@/lib/connection", () => ({
  connectionHostname: () => "home.test",
  getConnection: () => ({ url: "https://home.test" }),
}));

const NAMED = "attempting to reconnect to home.test...";
const UNNAMED = "attempting to reconnect...";

function mount(synced: GatewayAccess | null) {
  const tree = synced
    ? fakeTree({ gateway: fakeGatewayInfo({ access: synced }) })
    : null;
  const { controller } = fakeController(tree, { syncState: "reconnecting" });
  render(
    <ControllerContext.Provider value={controller}>
      <DisconnectedOverlay />
    </ControllerContext.Provider>,
  );
}

afterEach(() => {
  cleanup();
  usePreferences.setState({ gatewayAccess: null });
});

describe("DisconnectedOverlay", () => {
  it.each([
    { synced: "operator" as const, last: null, text: NAMED },
    { synced: "guest" as const, last: null, text: UNNAMED },
    { synced: null, last: "operator" as const, text: NAMED },
    { synced: null, last: "guest" as const, text: UNNAMED },
    { synced: null, last: null, text: UNNAMED },
  ])(
    "says $text when the gateway said $synced and this device knew $last",
    ({ synced, last, text }) => {
      if (last)
        usePreferences.setState({
          gatewayAccess: { url: "https://home.test", access: last },
        });
      mount(synced);
      expect(screen.getByText(text)).toBeTruthy();
    },
  );
});
