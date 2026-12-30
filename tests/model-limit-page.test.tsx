import React from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { expect, it } from "vitest";
import { LimitTokensLeft, leftScale, ModelLimitSection, type AccountRates, type Subscription } from "../src/web-ui/quota-panel.js";

const day = 86_400_000;
const account: AccountRates = {
  account: "maha", title: "ChatGPT · maha", steps: 33, days: 7, outsideUse: 0.2,
  models: [
    { model: "gpt-6.2-sol", level: "good", estimated: false, accuracy: "точно, ±13 %", steps: 24, tokensPerPercent: 74_220_828, dollarsPerPercent: 9.93, dollarsPerPercentInterval: { low: 8.9, high: 11.3 } },
    { model: "gpt-6.3-astra", level: "rough", estimated: false, accuracy: "примерно, ±21 %", steps: 33, tokensPerPercent: 39_270_995, dollarsPerPercent: 26.99, ratioTo: "gpt-6.2-sol", ratio: 1.47, ratioInterval: { low: 1.2, high: 1.9 } },
    { model: "gpt-6.1-terra", level: "none", estimated: true, accuracy: "данных пока мало", steps: 4, tokensPerPercent: 84_000_000, dollarsPerPercent: 17 },
  ],
  timeline: [[[0, 3], [day, 20]], [[2 * day, 0], [3 * day, 10]]],
};

it("says per model what 1 % of the week holds, how sure that is and what is missing", () => {
  const html = renderToStaticMarkup(<ModelLimitSection accounts={[account]} />).replace(/<!-- -->/g, "");
  for (const text of ["ChatGPT · maha", "точно, ±13 %", "1 % недели = 74 млн токенов", "За те же токены берёт в 1,5 раза больше", "Мало данных: ", "мимо пастуха (около 20 %)", "$9,9", "отношение 1,5 (от 1,2 до 1,9)", "33 изменениям процента за 7 дней", "сейчас использовано 10 % недели"]) expect(html).toContain(text);
  // A rate nobody measured is not shown as a number, and a reset cuts the line.
  expect(html).not.toContain("84 млн");
  expect(html.match(/<polyline/g)).toHaveLength(2);
});

it("stays away without data", () => {
  expect(renderToStaticMarkup(<ModelLimitSection accounts={[]} />)).toBe("");
});


it("the shared page rows keep a real zero distinct from invalid and missing estimates", () => {
  const sub: Subscription = { id: "fixture", title: "ChatGPT", known: true, windows: [], left: [
    { model: "gpt-6.2-sol", tokens: 0 }, { model: "gpt-6.3-astra", tokens: NaN }, { model: "gpt-6.1-terra", tokens: -1 },
  ] };
  expect(leftScale([sub, { ...sub, known: false, left: [{ model: "unknown", tokens: 999 }] }])).toBe(1);
  const html = renderToStaticMarkup(<LimitTokensLeft sub={sub} scale={1} />).replace(/<!-- -->/g, "");
  expect(html).toContain("0 токенов"); expect(html).toContain("width:0%");
  expect(html).not.toContain("Astra"); expect(html).not.toContain("Terra"); expect(html).not.toContain("Нет оценки");
  expect(renderToStaticMarkup(<LimitTokensLeft sub={{ ...sub, left: undefined }} scale={1} />)).toContain("Нет оценки");
  expect(renderToStaticMarkup(<LimitTokensLeft sub={{ ...sub, known: false }} scale={1} />)).toBe("");
});
