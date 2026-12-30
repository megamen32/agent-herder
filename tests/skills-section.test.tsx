import { describe, expect, it } from "vitest";
import { groupSkills, skillStatusText } from "../src/web-ui/settings/skills-section.js";

describe("skill switch page", () => {
  it("groups skills by name and records harnesses", () => {
    expect(groupSkills([
      { name: "docs", harness: "codex", instanceRef: "a", status: "installed" },
      { name: "docs", harness: "claude", instanceRef: "b", status: "disabled" },
      { name: "lint", harness: "codex", instanceRef: "a", status: "working" },
    ])).toEqual([
      { name: "docs", harnesses: ["codex", "claude"], active: 1 },
      { name: "lint", harnesses: ["codex"], active: 1 },
    ]);
  });

  it("explains all, none, and partial coverage", () => {
    expect(skillStatusText(0, 0)).toBe("Нет подключённых сред");
    expect(skillStatusText(0, 2)).toBe("Выключен везде");
    expect(skillStatusText(1, 2)).toBe("Включён в 1 из 2");
  });
});
