import { cleanup, render, screen } from "@testing-library/react";
import { MemoryRouter } from "react-router-dom";
import { afterEach, describe, expect, it, vi } from "vitest";
import { ApiError } from "@vesta/core";
import { ControllerContext } from "@/providers/ControllerProvider/context";
import {
  GatewayContext,
  disconnectedValue,
} from "@/providers/GatewayProvider/context";
import { SelectedAgentProvider } from "@/providers/SelectedAgentProvider";
import { ThemeProvider } from "@/providers/ThemeProvider";
import { fakeAgentRow, fakeController, fakeTree } from "@/test/fake-controller";
import { Dashboard } from "./index";

const mint = vi.hoisted(() => vi.fn());
vi.mock("@/lib/service-key-cache", () => ({ serviceKeys: { get: mint } }));

afterEach(cleanup);

describe("Dashboard", () => {
  it.each([
    [403, "your link to this gateway doesn't open this dashboard"],
    [500, "the dashboard server isn't responding"],
  ])("says what a %i on its key means", async (status, text) => {
    window.matchMedia = vi.fn().mockReturnValue({
      matches: false,
      addEventListener: vi.fn(),
      removeEventListener: vi.fn(),
    });
    mint.mockRejectedValue(new ApiError(status, "no key"));
    const services = { dashboard: { port: 0, rev: 1, public: false } };
    const { controller } = fakeController(fakeTree());
    render(
      <GatewayContext.Provider
        value={{ ...disconnectedValue, reachable: true }}
      >
        <ControllerContext.Provider value={controller}>
          <ThemeProvider>
            <MemoryRouter>
              <SelectedAgentProvider agent={fakeAgentRow("ada", { services })}>
                <Dashboard />
              </SelectedAgentProvider>
            </MemoryRouter>
          </ThemeProvider>
        </ControllerContext.Provider>
      </GatewayContext.Provider>,
    );
    expect(await screen.findByText(new RegExp(text))).toBeTruthy();
  });
});
