import { describe, expect, it } from "vitest";
import { answerDecision, answerFromTasks, newProposals, question, type Proposal } from "../crates/herder/workflows/skill-review.js";

const proposals: Proposal[] = [
  { id: "off", skills: ["alpha"], do: "off", project: null, chats: 0, lastUsedMs: 0, reason: "unused" },
  { id: "project", skills: ["beta"], do: "project", project: "/work/shop", chats: 3, lastUsedMs: 1, reason: "shop only" },
];

describe("skill review workflow decisions", () => {
  it("only asks about proposals not already seen", () => {
    expect(newProposals(proposals, { off: "2026-12-01" })).toEqual([proposals[1]]);
  });

  it("makes one owner question with the three required choices", () => {
    expect(question("2027-01-01", proposals)).toEqual({
      id: "skill-review-2027-01-01",
      text: "Нашёл 2 предложения по скиллам: выключить или ограничить их проектом?",
      options: ["Сделать всё предложенное", "Посмотрю сам на странице «Скиллы»", "Не сейчас"],
    });
  });

  it("resumes from the owner answer stored under answered", () => {\n    expect(answerFromTasks([{ id: "skill-review-2027-01-01", answered: { answer: "Не сейчас" } }], "skill-review-2027-01-01")).toBe("Не сейчас");\n  });\n\n  it("maps the three answers without applying anything implicitly", () => {
    expect(answerDecision("Сделать всё предложенное")).toEqual({ action: "apply" });
    expect(answerDecision("Посмотрю сам на странице «Скиллы»")).toEqual({ action: "keep", days: 30 });
    expect(answerDecision("Не сейчас")).toEqual({ action: "keep", days: 30 });
    expect(answerDecision("other")).toEqual({ action: "wait" });
  });
});
