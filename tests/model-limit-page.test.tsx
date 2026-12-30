import React from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { expect, it } from "vitest";
import { ModelLimitSection, type AccountRates, type Subscription } from "../src/web-ui/quota-panel.js";

const day = 86_400_000;
const account: AccountRates = {
  account: "maha", accountId: "codex:maha", title: "ChatGPT · maha", steps: 33, days: 7, outsideUse: 0.2,
  models: [
    { model: "gpt-6.2-sol", level: "good", estimated: false, accuracy: "точно, ±13 %", steps: 24, tokensPerPercent: 74_220_828, dollarsPerPercent: 9.93, dollarsPerPercentInterval: { low: 8.9, high: 11.3 } },
    { model: "gpt-6.3-astra", level: "rough", estimated: false, accuracy: "примерно, ±21 %", steps: 33, tokensPerPercent: 39_270_995, dollarsPerPercent: 26.99, ratioTo: "gpt-6.2-sol", ratio: 1.47, ratioInterval: { low: 1.2, high: 1.9 } },
    { model: "gpt-6.1-terra", level: "none", estimated: true, accuracy: "данных пока мало", steps: 4, tokensPerPercent: 84_000_000, dollarsPerPercent: 17 },
  ],
  timeline: [[[0, 3], [day, 20]], [[2 * day, 0], [3 * day, 10]]],
};

const sub: Subscription = { id: "codex-1", accountId: "codex:maha", title: "ChatGPT", account: "maha", known: true,
  windows: [{ name: "Неделя", usedPercent: 50 }],
  left: [{ model: "gpt-6.2-sol", tokens: 40_000_000, items: 25 }, { model: "gpt-6.3-astra", tokens: 20_000_000 }],
};
const plain = (html: string) => html.replace(/<!-- -->/g, "").replace(/\u00a0/g, " ");

it("draws weekly tokens per model on a shared scale across accounts", () => {
  const other = { ...account, account: "other", accountId: "codex:other", title: "ChatGPT · другой", models: account.models.slice(0, 1) };
  const subscriptions = [sub, { ...sub, id: "codex-2", accountId: "codex:other", left: [{ model: "gpt-6.2-sol", tokens: 80_000_000 }] }];
  const html = plain(renderToStaticMarkup(<ModelLimitSection accounts={[account, other]} subscriptions={subscriptions} />));
  const lead = html.slice(0, html.indexOf("<details"));
  for (const text of ["ChatGPT · maha", 'aria-label="GPT-6.2 Sol: ≈ 40 млн токенов · ≈ 25 дел"', "GPT-6.3 Astra", "≈ 20 млн токенов", "GPT-6.1 Terra", "нет оценки", "width:50%", "width:25%"]) expect(lead).toContain(text);
  expect(html).toContain("width:100%");
  expect(lead).not.toContain("1 % недели");
  for (const text of ["Подробности", "точно, ±13 %", "1 % недели = 74 млн токенов", "За те же токены берёт в 1,5 раза больше", "мимо пастуха (около 20 %)", "$9,9", "отношение 1,5 (от 1,2 до 1,9)", "33 изменениям процента за 7 дней", "сейчас использовано 10 % недели"]) expect(html).toContain(text);
  expect(html).not.toContain("84 млн");
  expect(html.match(/<polyline/g)).toHaveLength(4);
});

it("does not turn a rate or an absent account into a weekly balance", () => {
  const html = plain(renderToStaticMarkup(<ModelLimitSection accounts={[account]} subscriptions={[{ ...sub, accountId: "codex:other" }]} />));
  expect(html).toContain("нет оценки");
  expect(html).not.toContain("≈ 40 млн токенов");
  expect(renderToStaticMarkup(<ModelLimitSection accounts={[]} />)).toBe("");
});
