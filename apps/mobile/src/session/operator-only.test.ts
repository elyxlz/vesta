import { beforeEach, expect, it, vi } from "vitest";
import type { GatewayAccess } from "@vesta/core";
import { OperatorOnly, RouteExit } from "./operator-only";

const fixture = vi.hoisted(() => ({
  access: undefined as GatewayAccess | undefined,
  name: undefined as string | undefined,
  dismissTo: vi.fn(),
}));
vi.mock("react", async (load) => ({
  ...(await load<typeof import("react")>()),
  useEffect: (effect: () => void) => effect(),
}));
vi.mock("expo-router", () => ({
  useRouter: () => ({ dismissTo: fixture.dismissTo }),
  useLocalSearchParams: () => ({ name: fixture.name }),
}));
vi.mock("@/components/ui/States", () => ({ LoadingState: "LoadingState" }));
vi.mock("@/session/RosterProvider", () => ({
  useRoster: () => ({ access: fixture.access }),
}));

beforeEach(() => {
  vi.clearAllMocks();
});

it("opens the route for the operator", () => {
  fixture.access = "operator";
  expect(OperatorOnly({ children: "the route" })).toBe("the route");
});

it("holds the route back until the gateway says who this client is", () => {
  fixture.access = undefined;
  expect(OperatorOnly({ children: "the route" })).toMatchObject({
    type: "LoadingState",
  });
});

it("takes a guest off the route", () => {
  fixture.access = "guest";
  expect(OperatorOnly({ children: "the route" })).toMatchObject({
    type: RouteExit,
  });
});

it("leaves an agent route for the agent's settings", () => {
  fixture.name = "aria";
  RouteExit();
  expect(fixture.dismissTo).toHaveBeenCalledWith({
    pathname: "/agent/[name]/settings",
    params: { name: "aria" },
  });
});

it("leaves any other route for home", () => {
  fixture.name = undefined;
  RouteExit();
  expect(fixture.dismissTo).toHaveBeenCalledWith("/");
});
