import { describe, expect, it } from "vitest";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { AutopilotGoalPanel, parseComposerGoal, UnfinishedGoalLink, composerGoalDecision, prefillComposerGoal } from "../src/web-ui/autopilot-goal-panel.js";

describe("composer goal command", () => {
  it.each([["/goal", ""], [" /goal Fix tests\nKeep API ", "Fix tests\nKeep API"], ["/goalpost", null], ["Discuss /goal", null], ["//goal", null]])(
    "parses only an explicit goal command: %j",
    (text, expected) => expect(parseComposerGoal(text)).toBe(expected),
  );
});

describe("the Rust goal-control replacement", () => {
  it("renders a real unfinished-work link, not an unavailable action editor", () => {
    const markup = renderToStaticMarkup(createElement(AutopilotGoalPanel, {}));
    expect(markup).toContain('href="/?page=unfinished"');
    expect(markup).toContain("Незавершённая работа");
    expect(markup).not.toContain("<textarea");
    expect(markup).not.toContain("Поставить цель");
    expect(markup).not.toContain("Снять активную цель");
    expect(markup).toContain('target="_blank"');
    const command = renderToStaticMarkup(createElement(AutopilotGoalPanel, {commandUnavailable:true}));
    expect(command).toContain("сообщение не отправлено");
    expect(command).toContain('href="/?page=unfinished"');
    const menu = renderToStaticMarkup(createElement(UnfinishedGoalLink, {menuItem:true}));
    expect(menu).toContain('role="menuitem"');
    expect(menu).toContain('href="/?page=unfinished"');
  });
});

describe("native goal supervisor command routing", () => {
  it.each([
    ["/goal ship", "opencode", true, "send"],
    ["/goal\nship", "chatgpt", true, "send"],
    ["/goal off", "chatgpt", true, "send"],
    ["/goal ", "opencode", true, "local"],
    ["/goal\tship", "chatgpt", true, "local"],
    ["/goal ship", "codex", true, "local"],
    ["/goal off", "opencode", false, "local"],
    ["ordinary text /goal", "codex", true, "ordinary"],
  ] as const)("routes %s for %s", (text, harness, allowed, expected) => expect(composerGoalDecision(text, harness, allowed)).toBe(expected));
  it("prefills without discarding a current draft", () => {
    expect(prefillComposerGoal("")).toBe("/goal ");
    expect(prefillComposerGoal("existing draft")).toBe("/goal existing draft");
    expect(prefillComposerGoal("/goal existing")).toBe("/goal existing");
  });
});
