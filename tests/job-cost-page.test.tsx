import React from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { expect, it } from "vitest";
import { CostSection } from "../src/web-ui/quota-panel.js";

it("shows the selected period, job and expandable mobile-sized branches", () => {
  const job = { root: "root", apiUsd: 4, line: "Claude · 3 вызовов", branches: [
    { session: "child", parent: "root", models: { sonnet: { calls: 3, subagentCalls: 2, apiUsd: 4, unpriced: false } } },
  ] };
  const html = renderToStaticMarkup(<CostSection days={7} setDays={() => {}} reload={() => {}} report={{ jobs: [job], issues: [] }} />);
  for (const text of ["Сколько стоили дела", "Сегодня", "7 дней", "<details", "<summary", job.line, "root → child", "у подагентов: 2", "overflow-wrap:anywhere"]) expect(html).toContain(text);
  expect(html.match(/min-height:44px/g)).toHaveLength(4);
});
