// @vitest-environment jsdom
import { cleanup, render, waitFor } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { GatewayAccess } from "../protocol/tree";
import { ApiError, type HttpClient } from "../transport/http";
import { useServesGuests } from "./use-serves-guests";

function Probe({
  http,
  access,
}: {
  http: HttpClient;
  access: GatewayAccess | undefined;
}) {
  return <p>{String(useServesGuests(http, "https://one", access))}</p>;
}

afterEach(cleanup);

describe("useServesGuests", () => {
  it.each([
    ["guest gateway", new ApiError(403, "refused"), "true"],
    ["normal gateway", null, "false"],
    ["older gateway", new ApiError(404, "not found"), "false"],
  ])("tells an operator about a %s", async (_name, refusal, text) => {
    const json = refusal
      ? vi.fn().mockRejectedValue(refusal)
      : vi.fn().mockResolvedValue({ folders: [] });
    const { container } = render(
      <Probe http={{ request: vi.fn(), json }} access="operator" />,
    );
    await waitFor(() => {
      expect(container.textContent).toBe(text);
    });
    expect(json).toHaveBeenCalledTimes(1);
    expect(json).toHaveBeenCalledWith("/host/folders");
  });

  it.each(["guest" as const, undefined])(
    "asks nothing when the access is %s",
    (access) => {
      const json = vi.fn();
      const { container } = render(
        <Probe http={{ request: vi.fn(), json }} access={access} />,
      );
      expect(container.textContent).toBe("false");
      expect(json).not.toHaveBeenCalled();
    },
  );
});
