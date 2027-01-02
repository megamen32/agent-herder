import React from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";
import { claudeCoverage, ClaudeCoverageView } from "./claude-web-coverage.js";

describe("Claude Web coverage on the quota page", () => {
  it("uses configured account names and does not invent a successful reading", () => {
    const accounts = claudeCoverage({ accountUse: {
      "claude-web:any-profile": { coverage: { inventoryUnavailable: true, unreadProjects: 0, unreadSessions: 0, sessionsWithShortHistory: 0 } },
      "claude-web:other": { coverage: { inventoryUnavailable: false, unreadProjects: 1, unreadSessions: 3, sessionsWithShortHistory: 2 } },
      "claude-web:good": { coverage: { inventoryUnavailable: false, unreadProjects: 0, unreadSessions: 0, sessionsWithShortHistory: 0 } },
      "claude-web:unknown": { coverage: {} },
      "codex:elsewhere": { coverage: {} },
    } });
    expect(accounts).toEqual([
      { account: "claude-web:any-profile", state: "unavailable", unreadProjects: 0, unreadSessions: 0, shortHistory: 0 },
      { account: "claude-web:other", state: "partial", unreadProjects: 1, unreadSessions: 3, shortHistory: 2 },
      { account: "claude-web:good", state: "complete", unreadProjects: 0, unreadSessions: 0, shortHistory: 0 },
      { account: "claude-web:unknown", state: "unavailable", unreadProjects: 0, unreadSessions: 0, shortHistory: 0 },
    ]);
    const html = renderToStaticMarkup(<ClaudeCoverageView accounts={accounts} />);
    expect(html).toContain("claude-web:any-profile");
    expect(html).toContain("Не удалось прочитать аккаунт и его треды. Расход неизвестен.");
    expect(html).toContain("claude-web:other");
    expect(html).toContain("не удалось прочитать тредов: 3");
    expect(html).toContain("не удалось прочитать проектов: 1");
    expect(html).toContain("тредов с неполной историей: 2");
    expect(html).not.toContain("$0");
    expect(html).not.toContain("codex:elsewhere");
  });

  it("does not mistake missing, invalid or failed data for zero use", () => {
    expect(claudeCoverage(null)).toBeNull();
    expect(claudeCoverage({ accountUse: null })).toBeNull();
    expect(claudeCoverage({ accountUse: [] })).toBeNull();
    expect(claudeCoverage({ accountUse: {} })).toEqual([]);
    const broken = claudeCoverage({ accountUse: {
      "claude-web:sample": { coverage: { inventoryUnavailable: false, unreadProjects: 0, unreadSessions: -1, sessionsWithShortHistory: 0 } },
    } });
    expect(broken?.[0]?.state).toBe("unavailable");
    const short = claudeCoverage({ accountUse: {
      "claude-web:sample": { coverage: { inventoryUnavailable: false, unreadProjects: 0, unreadSessions: 0, sessionsWithShortHistory: 1 } },
    } });
    expect(short?.[0]?.state).toBe("partial");
    expect(renderToStaticMarkup(<ClaudeCoverageView accounts={undefined} />)).toContain("Читаю сведения");
    expect(renderToStaticMarkup(<ClaudeCoverageView accounts={null} />)).toContain("Расход неизвестен");
    expect(renderToStaticMarkup(<ClaudeCoverageView accounts={[]} />)).toContain("Расход неизвестен");
  });
});
