import { describe, expect, it } from "vitest";
import { normalizeHealthExecution, normalizeIncidentExecution, healthModelForHarness, INCIDENT_EXECUTION } from "../src/health-remediation.js";

describe("health remediation execution profile", () => {
  it("accepts the exact Notice Place direct subscription profile at the repair boundary", () => {
    expect(normalizeHealthExecution(INCIDENT_EXECUTION)).toEqual(INCIDENT_EXECUTION);
    expect(healthModelForHarness("opencode", normalizeHealthExecution(INCIDENT_EXECUTION)))
      .toBe(healthModelForHarness("opencode", INCIDENT_EXECUTION));
    expect(() => normalizeIncidentExecution({ ...INCIDENT_EXECUTION, model: "other-model" })).toThrow(/model/);
  });
  it("accepts the canonical ZCode/OmniRoute/GLM Flash profile", () => {
    expect(normalizeHealthExecution({
      runtime: "zcode",
      provider: "account:zai-individual-coding-plan",
      model: "GLM-5.3-Flash",
      reasoning: "high",
      topic: "health",
    })).toEqual({
      runtime: "zcode",
      provider: "account:zai-individual-coding-plan",
      model: "GLM-5.3-Flash",
      reasoning: "high",
      topic: "health",
    });
  });

  it("rejects a profile that silently changes runtime, provider, model, or reasoning", () => {
    expect(() => normalizeHealthExecution({
      runtime: "zcode",
      provider: "account:zai-individual-coding-plan",
      model: "gpt-4o",
      reasoning: "high",
      topic: "health",
    })).toThrow(/model/);
  });

  it("accepts the canonical Hermes profile", () => {
    expect(normalizeHealthExecution({
      runtime: "hermes",
      provider: "openai-codex",
      model: "gpt-5.6-luna",
      reasoning: "high",
      topic: "health",
    })).toEqual({
      runtime: "hermes",
      provider: "openai-codex",
      model: "gpt-5.6-luna",
      reasoning: "high",
      topic: "health",
    });
  });
  it("pins independent Fast Agent remediation to MiniMax", () => {
    const execution = normalizeHealthExecution({ runtime: "fast-agent", provider: "minimax", model: INCIDENT_EXECUTION.model, reasoning: "default", topic: "health" });
    expect(healthModelForHarness("fast-agent", execution)).toBe(`anthropic.${INCIDENT_EXECUTION.model}`);
    expect(() => normalizeHealthExecution({ ...execution, provider: "openai-codex" })).toThrow(/provider/);
  });

});
