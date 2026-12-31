import { cleanup, render, screen } from "@testing-library/react";
import { MemoryRouter, Route, Routes } from "react-router-dom";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import {
  GatewayContext,
  disconnectedValue,
  type GatewayContextValue,
} from "@/providers/GatewayProvider/context";
import { HomeLayout } from "./index";

function mount(path: string, gateway: Partial<GatewayContextValue>) {
  render(
    <GatewayContext.Provider value={{ ...disconnectedValue, ...gateway }}>
      <MemoryRouter initialEntries={[path]}>
        <Routes>
          <Route element={<HomeLayout />}>
            <Route index element={<p>home</p>} />
            <Route path="new" element={<p>name your agent</p>} />
          </Route>
        </Routes>
      </MemoryRouter>
    </GatewayContext.Provider>,
  );
}

const newAgent = () => screen.queryByRole("button", { name: "new agent" });

beforeEach(() => {
  window.matchMedia = vi.fn().mockReturnValue({
    matches: false,
    addEventListener: vi.fn(),
    removeEventListener: vi.fn(),
  });
});

afterEach(cleanup);

describe("HomeLayout while the gateway is down", () => {
  it("gives the operator the new-agent button and page", () => {
    mount("/", { isOperator: true });
    expect(newAgent()).not.toBeNull();
    cleanup();
    mount("/new", { isOperator: true });
    expect(screen.getByText("name your agent")).toBeTruthy();
  });

  it.each([
    ["a guest", { isGuest: true }],
    ["a user nobody named yet", {}],
  ])("shows %s no operator control", (_name, gateway) => {
    mount("/", gateway);
    expect(screen.getByText("home")).toBeTruthy();
    expect(newAgent()).toBeNull();
    cleanup();
    mount("/new", gateway);
    expect(screen.queryByText("name your agent")).toBeNull();
  });
});
