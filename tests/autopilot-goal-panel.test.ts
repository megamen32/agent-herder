import { describe, expect, it, vi } from "vitest";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { AutopilotGoalPanel, goalEvaluationIsCurrent, parseComposerGoal } from "../src/web-ui/autopilot-goal-panel.js";

describe("goal panel evaluation freshness", () => {
  it("accepts matching and legacy epochs but rejects an evaluation from before resume", () => {
    const goal = { controlEpoch: 8 };
    expect(goalEvaluationIsCurrent(goal, { controlEpoch: 8 })).toBe(true);
    expect(goalEvaluationIsCurrent(goal, {})).toBe(true);
    expect(goalEvaluationIsCurrent(goal, { controlEpoch: 7 })).toBe(false);
    expect(goalEvaluationIsCurrent(goal, undefined)).toBe(false);
  });
});

describe("composer goal command", () => {
  it.each([["/goal", ""], [" /goal Fix tests\nKeep API ", "Fix tests\nKeep API"], ["/goalpost", null], ["Discuss /goal", null], ["//goal", null]])(
    "parses only an explicit goal command: %j",
    (text, expected) => expect(parseComposerGoal(text)).toBe(expected),
  );
});

describe("the Rust goal-control replacement", () => {
  it("renders a real unfinished-work link, not an unavailable action editor", () => {
    const request = vi.fn(async () => { throw Error("legacy goal requests are not supported"); });
    const markup = renderToStaticMarkup(createElement(AutopilotGoalPanel, {
      session: { harness: "codex", id: "fixture", cwd: "/synthetic" }, supported: true, request,
    }));
    expect(markup).toContain('href="/?page=unfinished"');
    expect(markup).toContain("Незавершённая работа");
    expect(markup).not.toContain("<textarea");
    expect(markup).not.toContain("Поставить цель");
    expect(markup).not.toContain("Снять активную цель");
    expect(request).not.toHaveBeenCalled();
  });
});
