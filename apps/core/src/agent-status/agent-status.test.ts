import { describe, expect, it } from "vitest";

import type { AgentStatus, GatewayInfo } from "../protocol/tree";
import {
  agentIsConnectable,
  agentIsDown,
  agentNeedsUser,
  agentOrbState,
  agentStatusKind,
  agentStatusLabel,
  guestChatLine,
  isGuestGateway,
  selectServesGuests,
  orbIsLive,
  type AgentStatusKind,
  type OrbVisualState,
} from "./agent-status";

const KIND_MEMBERS: Record<AgentStatusKind, AgentStatus[]> = {
  alive: ["alive"],
  working: ["starting", "setting_up", "restarting", "rebuilding"],
  "needs-user": ["not_authenticated", "unprovisioned"],
  down: ["stopped", "dead", "not_found"],
};

const EVERY_STATUS: AgentStatus[] = [
  "alive",
  "starting",
  "setting_up",
  "not_authenticated",
  "unprovisioned",
  "restarting",
  "rebuilding",
  "stopped",
  "dead",
  "not_found",
];

// Membership rather than case-by-case: asserting the whole set catches a status silently joining or
// leaving a group, which a per-status table does not.
describe("agentStatusKind", () => {
  it.each<AgentStatusKind>(["alive", "working", "needs-user", "down"])(
    "puts exactly the right statuses in %s",
    (kind) => {
      expect(
        EVERY_STATUS.filter((status) => agentStatusKind(status) === kind),
      ).toEqual(KIND_MEMBERS[kind]);
    },
  );

  it("waits on the user only where the user is the one who can act", () => {
    expect(EVERY_STATUS.filter(agentNeedsUser)).toEqual(
      KIND_MEMBERS["needs-user"],
    );
  });

  // An agent waiting on the user still answers, which is why chat history loads before sign-in.
  it("counts a waiting agent as connectable", () => {
    expect(EVERY_STATUS.filter(agentIsConnectable)).toEqual([
      "alive",
      "not_authenticated",
      "unprovisioned",
    ]);
  });

  it("treats only the states with no container as down", () => {
    expect(EVERY_STATUS.filter(agentIsDown)).toEqual(KIND_MEMBERS.down);
  });

  it("never calls a status both connectable and down", () => {
    expect(
      EVERY_STATUS.filter((s) => agentIsConnectable(s) && agentIsDown(s)),
    ).toEqual([]);
  });
});

describe("agentOrbState", () => {
  it("distinguishes a thinking agent from an idle one", () => {
    expect(agentOrbState("alive", "thinking")).toBe("thinking");
    expect(agentOrbState("alive", "idle")).toBe("alive");
  });

  it.each<AgentStatus>(["starting", "setting_up", "restarting", "rebuilding"])(
    "keeps %s busy, because the agent resolves it on its own",
    (status) => {
      expect(agentOrbState(status, "idle")).toBe("busy");
    },
  );

  it.each<AgentStatus>(["not_authenticated", "unprovisioned"])(
    "flags the orb for attention on %s, which only the user can resolve",
    (status) => {
      expect(agentOrbState(status, "idle")).toBe("attention");
    },
  );

  it.each<AgentStatus>(["stopped", "dead", "not_found"])(
    "turns the orb off for %s",
    (status) => {
      expect(agentOrbState(status, "idle")).toBe("off");
    },
  );

  it("ignores the activity state unless the agent is alive", () => {
    expect(agentOrbState("rebuilding", "thinking")).toBe("busy");
    expect(agentOrbState("stopped", "thinking")).toBe("off");
  });
});

describe("a running operation", () => {
  // A backup pauses the container, so the raw status reads `stopped` while restic works. Without
  // the operation winning, the orb would tell the user to restart an agent that is mid-backup.
  it("outranks a status the operation itself caused", () => {
    expect(agentOrbState("stopped", "idle", "backing_up")).toBe("busy");
    expect(agentStatusLabel("stopped", "idle", "backing_up")).toBe(
      "backing up...",
    );
  });

  it("keeps the orb alive while a restore tears the container down", () => {
    expect(agentOrbState("not_found", "idle", "restoring")).toBe("busy");
    expect(agentStatusLabel("not_found", "idle", "restoring")).toBe(
      "restoring...",
    );
  });

  it("leaves the status alone once the operation settles", () => {
    expect(agentOrbState("stopped", "idle", null)).toBe("off");
    expect(agentStatusLabel("stopped", "idle", null)).toBe("stopped");
  });

  it("defaults to no operation so a caller that has none reads the status", () => {
    expect(agentOrbState("alive", "idle")).toBe("alive");
    expect(agentStatusLabel("alive", "idle")).toBe("alive");
  });
});

describe("orbIsLive", () => {
  it.each<OrbVisualState>(["alive", "thinking", "busy"])(
    "animates the %s orb",
    (state) => {
      expect(orbIsLive(state)).toBe(true);
    },
  );

  it.each<OrbVisualState>(["limited", "off", "deleting"])(
    "holds the %s orb still",
    (state) => {
      expect(orbIsLive(state)).toBe(false);
    },
  );
});

describe("a binding rate limit", () => {
  const window = { window: "seven_day", resetsAt: null };

  it("dims an alive agent even while the CLI's retries read as thinking", () => {
    expect(agentOrbState("alive", "idle", null, false, window)).toBe("limited");
    expect(agentOrbState("alive", "thinking", null, false, window)).toBe(
      "limited",
    );
  });

  it("never outranks an operation, a boot, or a non-alive status", () => {
    expect(agentOrbState("alive", "idle", "backing_up", false, window)).toBe(
      "busy",
    );
    expect(agentOrbState("alive", "idle", null, true, window)).toBe("busy");
    expect(
      agentOrbState("not_authenticated", "idle", null, false, window),
    ).toBe("attention");
  });

  it("labels the agent with the reset countdown when the window carries one", () => {
    const inThreeHours = Math.round(Date.now() / 1000) + 3 * 3600;
    expect(
      agentStatusLabel("alive", "idle", null, false, {
        window: "seven_day",
        resetsAt: inThreeHours,
      }),
    ).toBe("rate limited, back in 3h");
    expect(agentStatusLabel("alive", "idle", null, false, window)).toBe(
      "rate limited",
    );
  });

  it("defaults to not limited so a caller without the field reads the status", () => {
    expect(agentOrbState("alive", "idle")).toBe("alive");
    expect(agentStatusLabel("alive", "idle")).toBe("alive");
  });
});

describe("agentStatusLabel", () => {
  it("names the user as the actor for the states only they can resolve", () => {
    expect(agentStatusLabel("not_authenticated", "idle")).toBe(
      "needs you to sign in",
    );
    expect(agentStatusLabel("unprovisioned", "idle")).toBe(
      "needs to be set up",
    );
  });

  it("keeps the waiting labels distinct from a plainly stopped agent", () => {
    expect(agentStatusLabel("stopped", "idle")).toBe("stopped");
  });

  it("says what an agent is doing while it works", () => {
    expect(agentStatusLabel("starting", "idle")).toBe("waking up...");
    expect(agentStatusLabel("setting_up", "idle")).toBe("setting up...");
    expect(agentStatusLabel("restarting", "idle")).toBe("restarting...");
    expect(agentStatusLabel("rebuilding", "idle")).toBe("updating...");
  });

  it("distinguishes a thinking agent from an idle one", () => {
    expect(agentStatusLabel("alive", "thinking")).toBe("thinking");
    expect(agentStatusLabel("alive", "idle")).toBe("alive");
  });

  it("ignores the activity state unless the agent is alive", () => {
    expect(agentStatusLabel("rebuilding", "thinking")).toBe("updating...");
    expect(agentStatusLabel("stopped", "thinking")).toBe("stopped");
  });

  it.each(EVERY_STATUS)("never leaks the raw %s enum into the UI", (status) => {
    const label = agentStatusLabel(status, "idle");
    expect(label).not.toBe("");
    expect(label).not.toContain("_");
  });

  it("renders an alive agent still in its boot turns as one continuous waking up", () => {
    expect(agentStatusLabel("alive", "thinking", null, true)).toBe(
      "waking up...",
    );
    expect(agentOrbState("alive", "thinking", null, true)).toBe("busy");
  });

  it("scopes booting to alive: other statuses keep their own words", () => {
    expect(agentStatusLabel("not_authenticated", "idle", null, true)).toBe(
      "needs you to sign in",
    );
    expect(agentStatusLabel("starting", "idle", null, true)).toBe(
      "waking up...",
    );
  });

  it("keeps an operation outranking the boot flag", () => {
    expect(agentStatusLabel("alive", "idle", "backing_up", true)).toBe(
      "backing up...",
    );
  });
});

describe("isGuestGateway", () => {
  const gateway: GatewayInfo = {
    version: "0.1.0",
    channel: "stable",
    autoUpdate: true,
    port: 0,
    lan: { exposed: false, url: null },
    tunnelUrl: null,
    updateAvailable: false,
    latestVersion: null,
    managed: false,
    operation: null,
  };

  it("is true only when the gateway says guest", () => {
    expect(isGuestGateway({ ...gateway, access: "guest" })).toBe(true);
    expect(isGuestGateway({ ...gateway, access: "operator" })).toBe(false);
    expect(isGuestGateway(gateway)).toBe(false);
    expect(isGuestGateway(null)).toBe(false);
  });

  it.each([
    [
      "the operator in guest mode",
      { access: "operator", guestMode: true },
      true,
    ],
    ["a guest", { access: "guest", guestMode: true }, false],
    ["a normal operator", { access: "operator", guestMode: false }, false],
    ["the user of an older gateway", {}, false],
  ] as const)("finds that %s serves guests: %j -> %s", (_who, said, serves) => {
    const tree = { gateway: { ...gateway, ...said }, agents: {}, devices: [] };
    expect(selectServesGuests(tree)).toBe(serves);
  });

  it("serves no guests before the first snapshot", () => {
    expect(selectServesGuests(null)).toBe(false);
  });
});

describe("guestChatLine", () => {
  const limited = { window: null, resetsAt: null };

  it.each<AgentStatus>(["not_authenticated", "unprovisioned"])(
    "points a guest to the person who gave the link on %s",
    (status) => {
      expect(guestChatLine("ada", status, null)).toBe(
        "ada cannot answer right now. Contact the person who gave you your link.",
      );
    },
  );

  it("says when a rate-limited agent is back, if the time is known", () => {
    const inTwoHours = Math.round(Date.now() / 1000) + 2 * 3600;
    expect(
      guestChatLine("ada", "alive", { window: null, resetsAt: inTwoHours }),
    ).toBe("ada is paused, back in 2h.");
    expect(guestChatLine("ada", "alive", limited)).toBe("ada is paused.");
  });

  it("is silent for an agent that can answer and for every other status", () => {
    expect(guestChatLine("ada", "alive", null)).toBeNull();
    expect(
      EVERY_STATUS.filter(
        (status) => guestChatLine("ada", status, limited) !== null,
      ),
    ).toEqual(["alive", "not_authenticated", "unprovisioned"]);
  });
});
