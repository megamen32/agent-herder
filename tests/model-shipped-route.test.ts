import { describe, expect, it } from "vitest";
import { modelCandidates, workingModelId } from "../src/web-ui/model-status.js";
import { fallbackModelIssue } from "../src/web-ui/fallback-models-controls.js";

describe("the shipped route runs through OCX without a separate OmniRoute", () => {
  // A clean install: the OpenCode catalog confirms only native OCX ids.
  const confirmed = ["opencodex/gpt-6-luna", "opencodex/maha/gpt-6-luna"];

  it("ships the native OCX route for OpenCode, no OmniRoute id in the route", () => {
    expect(workingModelId("opencode", { confirmed })).toBe("opencodex/gpt-6-luna");
    expect(modelCandidates("opencode", { confirmed }).every((id) => !id.startsWith("omniroute/"))).toBe(true);
  });

  it("keeps the account choice: the named account of the model stays selectable", () => {
    expect(modelCandidates("opencode", { confirmed })).toContain("opencodex/maha/gpt-6-luna");
  });

  it("the reserve route accepts a native OCX id and asks for no OmniRoute", () => {
    expect(fallbackModelIssue("opencodex/gpt-6-luna")).toBeUndefined();
    expect(fallbackModelIssue("")).not.toMatch(/OmniRoute/i);
    expect(fallbackModelIssue("model-only")).toMatch(/провайдер\/модель/i);
  });
});
