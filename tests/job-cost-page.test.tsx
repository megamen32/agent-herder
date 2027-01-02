import React from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { expect, it } from "vitest";
import { QuotaTargetControls } from "../src/web-ui/quota-target.js";
import { CostSection, LimitBar, resetText, subscriptionName } from "../src/web-ui/quota-panel.js";

it("shows the selected period, job and expandable mobile-sized branches", () => {
  const job = { root: "root", apiUsd: 4, line: "Claude · 3 вызовов", branches: [
    { session: "child", link: { label: "codex/child", url: "/#/session/codex%3Achild" }, parentLink: { label: "claude/root", url: "/#/session/claude%3Aroot" }, models: { sonnet: { calls: 3, subagentCalls: 2, apiUsd: 4, unpriced: false } } },
  ] };
  const html = renderToStaticMarkup(<CostSection days={7} setDays={() => {}} reload={() => {}} report={{ jobs: [job], issues: [] }} />);
  for (const text of ["Сегодня", "7 дней", "<details", "<summary", job.line, "claude/root", "codex/child", "у подагентов: 2", "class=\"card cost-section\""]) expect(html).toContain(text);
});
it("says when a limit renews in plain words", () => {
  const now = new Date(2026, 11, 29, 6, 0); // Tuesday
  const at = (d: number, h: number, m = 0) => new Date(2026, 11, d, h, m).getTime() / 1000;
  expect(resetText(at(29, 14, 30), now)).toBe("Обновится сегодня в 14:30");
  expect(resetText(at(30, 0), now)).toBe("Обновится завтра в 00:00");
  expect(resetText(at(31, 0), now)).toBe("Обновится в четверг, 00:00");
  expect(resetText(new Date(2027, 0, 5, 9).getTime() / 1000, now)).toBe("Обновится 5 января, 09:00");
  expect(subscriptionName({ title: "ChatGPT", account: "maha" })).toBe("ChatGPT · maha");
  expect(subscriptionName({ title: "Claude" })).toBe("Claude");
});

it("draws the used share and a mark at the passed share of the period", () => {
  const html = renderToStaticMarkup(<LimitBar now={new Date(2026, 11, 29, 6)} window={{ name: "Неделя", usedPercent: 50, passedPercent: 93, tone: "amber",
    caption: "Сейчас: 7-й день из 7", aria: "Прошло 93 % недели. Сейчас: 7-й день из 7", resetAt: new Date(2026, 11, 30, 0).getTime() / 1000 }} />);
  for (const text of ["использовано 50 %", "width:50%", "left:93%", 'aria-label="Прошло 93 % недели. Сейчас: 7-й день из 7"', "Сейчас: 7-й день из 7", "Обновится завтра в 00:00", "tone-amber"]) expect(html).toContain(text);
  const plain = renderToStaticMarkup(<LimitBar window={{ name: "Лимит", usedPercent: 10 }} />);
  expect(plain).not.toContain("limit-bar-mark");
  expect(plain).not.toContain("осталось");
});

it("counts a bar to the held reset that comes first, and says why one is left to burn", () => {
  const now = new Date(2026, 11, 29, 6);
  const at = (d: Date) => d.getTime() / 1000;
  const cut = renderToStaticMarkup(<LimitBar now={now} window={{ name: "Неделя", usedPercent: 50, passedPercent: 100,
    caption: "Сейчас: 1 дн 16 ч из 1 дн 16 ч · сброс 31 декабря, сгорает", endAt: at(new Date(2026, 11, 31, 2)), resetAt: at(new Date(2027, 0, 5, 9)) }} />);
  for (const text of ["left:100%", "сброс 31 декабря, сгорает", "Обновится в четверг, 02:00"]) expect(cut).toContain(text);
  expect(cut).not.toContain("5 января");
  const unspent = renderToStaticMarkup(<LimitBar now={now} window={{ name: "Неделя", usedPercent: 50, passedPercent: 24, note: "Сброс сгорит: вход в аккаунт не работает",
    resetAt: at(new Date(2027, 0, 5, 9)), endAt: null }} />);
  for (const text of ["Сброс сгорит: вход в аккаунт не работает", "Обновится 5 января, 09:00"]) expect(unspent).toContain(text);
});

it("groups repeated missing-cost explanations under details", () => {
  const html = renderToStaticMarkup(<CostSection days={1} setDays={() => {}} reload={() => {}} report={{ jobs: [], issues: ["Codex rollout missing · one", "Codex rollout missing · two", "Other issue"] }} />);
  expect(html).toContain("По 2 чатам расход неизвестен");
  expect(html).toContain("<details");
  expect(html).not.toContain("Codex rollout missing");
});

it("shows the remainder target in place of the ordinary mark and explains the pause", () => {
  const target = { provider: "codex", account: "maha", canSet: true,
    active: { date: "2027-01-03T18:00:00+03:00", left: 35, mark: 42.5, belowTarget: true } };
  const bar = renderToStaticMarkup(<LimitBar window={{ name: "Неделя", usedPercent: 66, passedPercent: 93, targetControl: target }} />);
  expect(bar).toContain("left:42.5%");
  expect(bar).not.toContain("left:93%");
  const controls = renderToStaticMarkup(<QuotaTargetControls target={target} request={async () => { throw new Error("not called"); }} onSaved={() => {}} />);
  for (const text of ["оставить 35 %", "2027-01-03 18:00:00+03:00", "Снять цель", "Остаток уже ниже цели"]) expect(controls).toContain(text);
});
