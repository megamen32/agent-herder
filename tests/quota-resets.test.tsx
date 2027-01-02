import React from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { expect, it } from "vitest";
import { QuotaResets, resetGrantWords, type ResetGrant } from "../src/web-ui/quota-resets.js";

const grant: ResetGrant = {
  window: "weekly", left: 2, expiresAt: 1_798_387_199_000, spendAt: 1_798_383_599_000,
  whenExhausted: true, renewals: [1_798_492_000], token: "fixture",
};

it("shows the count and window, expiry, automatic policy, and a manual action", () => {
  const html = renderToStaticMarkup(<QuotaResets card={{ account: "fixture", grants: [grant] }}
    now={grant.spendAt! - 1} busy={false} onReset={() => {}} />);
  expect(html).toContain("Недельный лимит · осталось 2");
  expect(html).toContain("Пастух применит");
  expect(html).toContain("Сбросить сейчас");
  expect(html).not.toContain("fixture");
  expect(resetGrantWords(grant, 0).renewal).toMatch(/^Без сброса лимит обновится: .+\.$/);
  expect(resetGrantWords(grant, grant.spendAt!).automatic).toContain("при ближайшей проверке");
});

it("distinguishes an unread account from one with no expirations or no grants", () => {
  expect(resetGrantWords({ ...grant, expiresAt: null, spendAt: null, renewals: [] }, 0)).toMatchObject({
    expiry: "Срок не указан", automatic: "Пастух не применит автоматически",
    renewal: "Когда лимит обновится сам, неизвестно.",
  });
  const html = renderToStaticMarkup(<QuotaResets card={{ unread: true, grants: [] }} busy={false} onReset={() => {}} />);
  expect(html).toContain("Не удалось прочитать доступные сбросы.");
  expect(html).not.toContain("Сбросить сейчас");
});
