import React from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { expect, it } from "vitest";
import { AccountOwner } from "../src/web-ui/codex-quota-settings.js";
import { LimitPeekBody, peekPlace, peekReset, ringLimit, type LimitBoard, type Subscription } from "../src/web-ui/quota-panel.js";

const sub = (title: string, account: string | null, ...used: number[]): Subscription => ({
  id: `${title}${account}`, title, account, known: used.length > 0,
  windows: used.map((usedPercent, index) => ({ name: index ? "Неделя" : "Окно 5 ч", usedPercent, passedPercent: 50, resetAt: 1_798_600_000 })),
});
const subs = [sub("ChatGPT", "maha", 15, 20), sub("ChatGPT", "pro100", 65), sub("Claude", null, 5, 2), sub("GLM", null)];

it("the ring shows the fullest window of the chat's own provider, else of all", () => {
  for (const [model, title, used] of [["openai/gpt-6.3-astra", "ChatGPT", 65], ["claude-opus-5-6", "Claude", 5], ["glm-5.4", "ChatGPT", 65], [undefined, "ChatGPT", 65]] as const) {
    const ring = ringLimit(subs, model);
    expect([ring?.sub.title, ring?.window.usedPercent]).toEqual([title, used]);
  }
  expect(ringLimit([sub("GLM", null)])).toBeUndefined();
});

it("the reset fits in a word or two", () => {
  const now = new Date(2026, 11, 30, 1, 0);
  const at = (day: number, hour: number) => new Date(2026, 11, day, hour, 30).getTime() / 1000;
  expect([at(30, 5), at(31, 5), at(33, 14), at(39, 14)].map(reset => peekReset(reset, now))).toEqual(["сброс в 05:30", "сброс завтра в 05:30", "сброс в сб, 14:30", "сброс 8 янв., 14:30"]);
});

it("the panel stays on the screen", () => {
  const view = { width: 1000, height: 800 }, size = { width: 360, height: 400 };
  expect(peekPlace({ left: 10, top: 700, right: 200, bottom: 740 }, size, view, "right")).toEqual({ left: 208, top: 388 });
  expect(peekPlace({ left: 900, top: 700, right: 930, bottom: 730 }, size, view, "top")).toEqual({ left: 628, top: 292 });
  expect(peekPlace({ left: 20, top: 100, right: 50, bottom: 130 }, size, { width: 390, height: 800 }, "top")).toEqual({ left: 18, top: 138 });
});

it("names every account with its windows, and says when one is unknown", () => {
  const board: LimitBoard = { headline: "ChatGPT · pro100 опережает время", subscriptions: subs };
  const html = renderToStaticMarkup(<LimitPeekBody board={board} now={new Date(2026, 11, 30, 1, 0)} />).replace(/<!-- -->/g, "");
  for (const text of ["ChatGPT · maha", "ChatGPT · pro100", "Claude", "GLM", "65 %", "сброс", "Остаток неизвестен"]) expect(html).toContain(text);
  const owned = renderToStaticMarkup(<LimitPeekBody board={{ ...board, subscriptions: [{ ...subs[3], accountId: "glm:1", account: "Мой", reason: "Ключ больше не подходит" }] }} accounts={[{ id: "glm:1", title: "GLM", email: "учётная запись владельца" }]} />).replace(/<!-- -->/g, "");
  for (const text of ["GLM · Мой", "учётная запись владельца", "Ключ больше не подходит"]) expect(owned).toContain(text);
  expect(renderToStaticMarkup(<LimitPeekBody board={null} />)).toContain("не прочитать");
});

it("the owner sees the mail and can name the account, others see nothing", () => {
  const html = renderToStaticMarkup(<AccountOwner account={{ id: "glm:1", title: "GLM", email: "учётная запись владельца" }} onSaved={() => {}} />);
  expect(html).toContain("учётная запись владельца"); expect(html).toContain("Назвать");
  expect(renderToStaticMarkup(<AccountOwner onSaved={() => {}} />)).toBe("");
});

it("shows model estimates next to the account's week, never beside the five-hour window", () => {
  const board: LimitBoard = { headline: "", subscriptions: [
    { ...subs[0], left: [{ model: "gpt-6.2-sol", tokens: 40_000_000, items: 25 }, { model: "gpt-6.3-astra", tokens: 20_000_000 }] }, subs[1],
  ] };
  const html = renderToStaticMarkup(<LimitPeekBody board={board} />).replace(/<!-- -->/g, "").replace(/\u00a0/g, " ");
  const maha = html.slice(html.indexOf("ChatGPT · maha"), html.indexOf("ChatGPT · pro100"));
  expect(maha.indexOf("Неделя")).toBeLessThan(maha.indexOf("GPT-6.2 Sol"));
  expect(maha).toContain("GPT-6.2 Sol: ≈ 40 млн токенов · ≈ 25 дел");
  expect(maha).toContain("GPT-6.3 Astra: ≈ 20 млн токенов");
  expect(maha).toContain("width:50%");
  expect(html.slice(html.indexOf("ChatGPT · pro100"))).not.toContain("токенов");
  expect(maha).toContain('aria-description="По прошлому расходу: остаток недели, не 5-часового окна."');
  expect(html).toContain("По прошлому расходу: остаток недели, не 5-часового окна.");
});
