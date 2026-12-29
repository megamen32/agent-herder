import React from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { expect, it } from "vitest";
import { codexWindowLabel, CostSection, subscriptionWindows } from "../src/web-ui/quota-panel.js";

it("shows the selected period, job and expandable mobile-sized branches", () => {
  const job = { root: "root", apiUsd: 4, line: "Claude · 3 вызовов", branches: [
    { session: "child", parent: "root", models: { sonnet: { calls: 3, subagentCalls: 2, apiUsd: 4, unpriced: false } } },
  ] };
  const html = renderToStaticMarkup(<CostSection days={7} setDays={() => {}} reload={() => {}} report={{ jobs: [job], issues: [] }} />);
  for (const text of ["Сегодня", "7 дней", "<details", "<summary", job.line, "root → child", "у подагентов: 2", "class=\"card cost-section\""]) expect(html).toContain(text);
});
it("keeps one row per known subscription and omits empty cards", () => {
  expect(subscriptionWindows([{ name: "Claude", windows: [{ name: "Неделя", remaining: 54 }] }, { name: "GLM", windows: [] }])).toEqual([{ name: "Claude", windows: [{ name: "Неделя", remaining: 54 }] }]);
  expect(codexWindowLabel(5 * 60 * 60)).toBe("В коротком окне");
  expect(codexWindowLabel(7 * 24 * 60 * 60)).toBe("На этой неделе");
});

it("groups repeated missing-cost explanations under details", () => {
  const html = renderToStaticMarkup(<CostSection days={1} setDays={() => {}} reload={() => {}} report={{ jobs: [], issues: ["Codex rollout missing · one", "Codex rollout missing · two", "Other issue"] }} />);
  expect(html).toContain("По 2 чатам расход неизвестен");
  expect(html).toContain("<details");
  expect(html).not.toContain("Codex rollout missing");
});
