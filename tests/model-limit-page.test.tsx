import React from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { expect, it } from "vitest";
import { ModelLimitSection, modelLimitRows } from "../src/web-ui/quota-panel.js";

const rates = [
  { account: "codex:file-pro100", model: "GPT-6.3 Astra", dollarsPerPercent: 33, tokensPerPercent: 33_000_000, level: "good", accuracy: "точно", steps: 18, period: "7 дней", outsideUse: 0 },
  { account: "codex:file-pro100", model: "Sol 6.2", dollarsPerPercent: 17.4, tokensPerPercent: 17_400_000, level: "rough", accuracy: "примерно", steps: 8, period: "7 дней", outsideUse: 30 },
];

it("shows model limit rates at the outer limits-page boundary", () => {
  const html = renderToStaticMarkup(<ModelLimitSection accounts={[{ name: "Pro 100", rates }]} />);
  expect(html).toContain("Сколько лимита берёт модель");
  expect(html.indexOf("Sol 6.2")).toBeLessThan(html.indexOf("GPT-6.3 Astra"));
  expect(html).toContain("1 % недели");
  expect(html).toContain("точно");
  expect(html).toContain("Часть лимита тратится мимо пастуха");
});

it("sorts model rows by dollars per percent and preserves account boundaries", () => {
  expect(modelLimitRows(rates).map(row => row.model)).toEqual(["Sol 6.2", "GPT-6.3 Astra"]);
});
