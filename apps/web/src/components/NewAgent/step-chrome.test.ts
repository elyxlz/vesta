import { describe, expect, it } from "vitest";
import { stepChrome } from "./step-chrome";

const STATE = {
  step: "provider" as const,
  nameValid: true,
  vibeReady: false,
  failed: false,
};

describe("stepChrome at the provider step", () => {
  it("leaves the provider choice to its own screen", () => {
    expect(stepChrome({ ...STATE, signInOnHost: false })).toMatchObject({
      heading: null,
      action: null,
    });
  });

  it("says sign-in is done on the host and leads home on a guest gateway", () => {
    expect(stepChrome({ ...STATE, signInOnHost: true })).toMatchObject({
      heading: {
        description:
          "sign-in is done on the host. after that, your agent can talk.",
      },
      action: { kind: "go-home", disabled: false },
    });
  });
});
