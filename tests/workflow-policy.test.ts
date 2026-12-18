import { describe, expect, it } from "vitest";
import type { WorkflowAutomation } from "../src/web-ui/workflow-api.js";
import { automationUpdate, scheduleFailure, shouldRestoreSessionLink } from "../src/web-ui/workflow-policy.js";

const automation = (enabled: boolean, kind: "cron" | "webhook" | "event", nextRunAt?: string): WorkflowAutomation => ({
  id: "automation", workflowName: "mixed", revision: 17, enabled,
  trigger: { kind, label: "0 9 * * *" }, updatedAt: "fixture", nextRunAt,
});

describe("workflow UI decisions", () => {
  it.each([
    [true, "cron", undefined, true],
    [true, "cron", "1970-01-01T00:00:00.000Z", false],
    [false, "cron", undefined, false],
    [false, "cron", "2026-12-12T10:00:00.000Z", false],
    [true, "webhook", undefined, false],
    [true, "event", undefined, false],
  ] as const)("decides schedule activation for enabled=%s kind=%s next=%s", (enabled, kind, next, allowed) => {
    expect(automationUpdate(automation(enabled, kind, next), "enableSchedule"))
      .toEqual(allowed ? { enabled: true, expectedRevision: 17 } : undefined);
  });

  it.each([true, false])("keeps the explicit automation toggle for enabled=%s", enabled => {
    expect(automationUpdate(automation(enabled, "cron"), "toggle"))
      .toEqual({ enabled: !enabled, expectedRevision: 17 });
  });

  it("leaves cron validation to the backend without disabling webhook delivery first", () => {
    const invalid = { ...automation(true, "cron"), trigger: { kind: "cron" as const, label: "invalid cron" } };
    expect(automationUpdate(invalid, "enableSchedule")).toEqual({ enabled: true, expectedRevision: 17 });
  });

  it("reports a rejected cron without treating a valid schedule or webhook as a failure", () => {
    expect(scheduleFailure({ ...automation(true, "cron"), diagnostic: "invalid cron" }, true)).toBe("invalid cron");
    expect(scheduleFailure(automation(true, "cron", "2026-12-12T10:00:00.000Z"), true)).toBeUndefined();
    expect(scheduleFailure({ ...automation(true, "webhook"), diagnostic: "invalid cron" }, true)).toBeUndefined();
    expect(scheduleFailure({ ...automation(true, "cron"), diagnostic: "invalid cron" }, false)).toBeUndefined();
  });

  it.each([["chat", true], ["jobs", false], ["statistics", false], ["settings", false], ["machines", false], ["workflows", false]] as const)("decides session restoration on %s", (page, expected) => {
    expect(shouldRestoreSessionLink(page)).toBe(expected);
  });
});
