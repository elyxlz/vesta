import { describe, expect, it } from "vitest";
import { getAgentPageKeys } from "./pager-model";

describe("agent pager", () => {
  it("lists the enabled pages in order", () => {
    expect(
      getAgentPageKeys({
        showDashboardPage: true,
        showNotificationsPage: false,
        showLogsPage: false,
        access: "operator",
      }),
    ).toEqual(["chat", "dashboard"]);
    expect(
      getAgentPageKeys({
        showDashboardPage: false,
        showNotificationsPage: true,
        showLogsPage: true,
        access: "operator",
      }),
    ).toEqual(["chat", "notifications", "logs"]);
  });

  it("shows chat alone when every optional page is off", () => {
    expect(
      getAgentPageKeys({
        showDashboardPage: false,
        showNotificationsPage: false,
        showLogsPage: false,
        access: "operator",
      }),
    ).toEqual(["chat"]);
  });

  it.each(["guest", undefined] as const)(
    "leaves the logs page out for %s access",
    (access) => {
      expect(
        getAgentPageKeys({
          showDashboardPage: true,
          showNotificationsPage: true,
          showLogsPage: true,
          access,
        }),
      ).toEqual(["chat", "dashboard", "notifications"]);
    },
  );
});
