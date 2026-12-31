import { cleanup, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import {
  GatewayContext,
  disconnectedValue,
} from "@/providers/GatewayProvider/context";
import { DomainSection } from "./domain-section";

afterEach(cleanup);

function mount(isGuest: boolean) {
  return render(
    <GatewayContext.Provider value={{ ...disconnectedValue, isGuest }}>
      <DomainSection
        icon={null}
        title="speech to text"
        configured
        enabled
        onToggleEnabled={vi.fn()}
        provider="first"
        connected={["first", "second"]}
        onUseProvider={vi.fn()}
        domain="stt"
        agentName="ada"
        onSettingChange={vi.fn()}
        usageContent={<p>usage</p>}
      />
    </GatewayContext.Provider>,
  );
}

describe("DomainSection", () => {
  it("offers an operator the usage and the switch between two providers", () => {
    mount(false);
    expect(screen.getByText("usage")).toBeTruthy();
    expect(screen.getByText("provider", { exact: false })).toBeTruthy();
  });

  it("keeps the on and off switch for a guest, with no usage and no provider switch", () => {
    mount(true);
    expect(screen.getByRole("switch")).toBeTruthy();
    expect(screen.queryByText("usage")).toBeNull();
    expect(screen.queryByText("provider", { exact: false })).toBeNull();
  });
});
