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
        servesGuests: false,
      }),
    ).toEqual(["chat", "dashboard"]);
    expect(
      getAgentPageKeys({
        showDashboardPage: false,
        showNotificationsPage: true,
        showLogsPage: true,
        access: "operator",
        servesGuests: false,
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
        servesGuests: false,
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
          servesGuests: false,
        }),
      ).toEqual(["chat", "dashboard", "notifications"]);
    },
  );

  it("leaves the dashboard out on a gateway set up for guests", () => {
    expect(
      getAgentPageKeys({
        showDashboardPage: true,
        showNotificationsPage: true,
        showLogsPage: true,
        access: "operator",
        servesGuests: true,
      }),
    ).toEqual(["chat", "notifications", "logs"]);
  });
});
