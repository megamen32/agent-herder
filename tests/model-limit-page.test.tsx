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

it("the page model section compares remaining tokens, leaving rate prose inside closed details", () => {
  const subscriptions: Subscription[] = [
    { id: "first", accountId: "fixture:first", title: "Первый", known: true, windows: [], left: [{ model: "gpt-6.2-sol", tokens: 80e6, items: 21 }, { model: "gpt-6.3-astra", tokens: 40e6, items: 2 }] },
    { id: "second", accountId: "fixture:second", title: "Второй", known: true, windows: [], left: [{ model: "claude-opus-5-6", tokens: 20e6 }] },
    { id: "third", accountId: "fixture:third", title: "Третий", known: true, windows: [] },
  ];
  const html = renderToStaticMarkup(<ModelLimitSection subscriptions={subscriptions} accounts={[{ ...account, accountId: "fixture:first", title: "Первый" }]} />).replace(/<!-- -->/g, "");
  const visible = html.replace(/<details\b[^>]*>[\s\S]*?<\/details>/g, "");
  expect(visible.match(/class="limit-left-fill" style="width:[^"]+"/g)).toEqual([100,50,25].map(width => `class="limit-left-fill" style="width:${width}%"`));
  const labels = [...visible.matchAll(/class="limit-left-label"><span>([^<]+)<\/span><b>([^<]+)<\/b>/g)];
  expect(labels.map(([, model, label]) => [model, label.split(" · ")[1] ?? null])).toEqual([
    ["GPT-6.2 Sol", "≈ 21 дело"], ["GPT-6.3 Astra", "≈ 2 дела"], ["Claude Opus 5.6", null],
  ]);
  expect(visible).toContain("Нет оценки"); expect(visible).not.toContain("1 % недели"); expect(visible).not.toContain("За те же токены");
  expect(html).toContain("1 % недели = 74 млн токенов"); expect(html).toContain("Подробности");
  expect(html.match(/>Первый</g)).toHaveLength(1);
});

it("a positive subtoken estimate never masquerades as exhausted", () => {
  const sub: Subscription = { id: "fraction", title: "Первый", known: true, windows: [], left: [{ model: "gpt-6.2-sol", tokens: 0.4 }, { model: "gpt-6.3-astra", tokens: 0 }] };
  expect(leftScale([sub])).toBe(0.4);
  const html = renderToStaticMarkup(<LimitTokensLeft sub={sub} scale={leftScale([sub])} />).replace(/<!-- -->/g, "");
  expect(html).toContain("&lt; 1 токена"); expect(html).toContain("width:100%"); expect(html).toContain("0 токенов");
  expect(html).toContain('aria-label="GPT-6.2 Sol: примерно &lt; 1');
});

it("does not attach a rate to a known subscription sharing an ID with an unread one", () => {
  const subscriptions: Subscription[] = [
    { id: "read", accountId: "fixture:duplicate", title: "Текущий", known: true, windows: [] },
    { id: "unread", accountId: "fixture:duplicate", title: "Непрочитанный", known: false, windows: [] },
  ];
  const html = renderToStaticMarkup(<ModelLimitSection subscriptions={subscriptions}
    accounts={[{ ...account, accountId: "fixture:duplicate", title: "Отдельная история" }]} />);
  // The rate details remain visible as their own account, never attached to
  // either of two indistinguishable subscription identities.
  expect(html).toContain("<strong>Отдельная история</strong>");
  expect(html).toContain("Подробности");
  expect(html).not.toContain("class=\"limit-left-fill\"");
});
