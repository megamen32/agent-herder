import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";
import {
  NO_PROJECT, UnfinishedList, countBy, degradedText, filterItems, progressText, readUnfinished, sessionHref, stateLabel,
  type UnfinishedAnswer, type UnfinishedItem,
} from "../src/web-ui/session-metadata.js";
import { standalonePage } from "../src/web-ui/codex-navigation.js";

const item = (patch: Partial<UnfinishedItem> = {}): UnfinishedItem => ({
  harness: "codex", id: "t1", title: "Магазин", goal: "Запустить магазин", state: "blocked", cwd: "/work/shop", project: "shop",
  movedAtMs: 1_797_000_000_000, remaining: [], openCount: 0, doneCount: 0, ...patch,
});
const render = (answer: Partial<UnfinishedAnswer>, limit = 50, filter = { harness: "", project: "" }): string => renderToStaticMarkup(createElement(UnfinishedList, {
  answer: { items: [], degraded: [], readAtMs: 1, ...answer }, filter, onFilter: () => undefined, limit, onMore: () => undefined,
}));

describe("unfinished work decisions", () => {
  const items = [item(), item({ id: "z1", harness: "zcode", project: null }), item({ id: "z2", harness: "zcode" })];
  it("filters by harness and project together", () => {
    const ids = (harness: string, project: string) => filterItems(items, { harness, project }).map((row) => row.id);
    expect(ids("", "")).toEqual(["t1", "z1", "z2"]);
    expect(ids("zcode", "")).toEqual(["z1", "z2"]);
    expect(ids("zcode", "shop")).toEqual(["z2"]);
    expect(ids("", NO_PROJECT)).toEqual(["z1"]);
  });
  it("counts values, the most frequent first", () => {
    expect(countBy(items, "harness")).toEqual([{ value: "zcode", count: 2 }, { value: "codex", count: 1 }]);
    expect(countBy(items, "project")).toEqual([{ value: "shop", count: 2 }, { value: NO_PROJECT, count: 1 }]);
  });
  it("says what is left only when there is a list", () => {
    expect(progressText({ openCount: 0, doneCount: 0 })).toBe("");
    expect(progressText({ openCount: 7, doneCount: 3 })).toBe("Осталось 7, сделано 3");
  });
  it("names an unknown state without breaking the row", () => {
    expect(stateLabel("blocked")).toBe("Заблокирована");
    expect(stateLabel("new_state")).toBe("Не закончена");
  });
  it("links to the exact session", () => {
    expect(sessionHref({ harness: "opencode", id: "ses_1" })).toBe("/#/session/opencode%3Ases_1");
  });
});

describe("unfinished work screen", () => {
  it("shows OpenChamber project todos without linking the project to a session", () => {
    const html = render({ items: [item({
      harness: "openchamber", id: "git_1", title: "shop: project to-do list", goal: null,
      state: "open_items", remaining: ["Оплата"], openCount: 1, doneCount: 2,
    })] });
    for (const text of ["shop: project to-do list", "Оплата", "Осталось 1, сделано 2"]) expect(html).toContain(text);
    expect(html).not.toContain('href="/#/session/');
  });
  it("shows the goal, the harness, the project and what is left", () => {
    const html = render({ items: [item({ remaining: ["Оплата"], openCount: 3, doneCount: 1 })] });
    expect(html).toContain('href="/#/session/codex%3At1"');
    for (const text of ["Запустить магазин", "Codex", "shop", "Заблокирована", "Осталось 3, сделано 1", "Оплата", "и ещё 2"]) expect(html).toContain(text);
  });
  it("keeps the other harnesses on the screen when one cannot be read", () => {
    const degraded = [{ harness: "zcode", error: "store_unreadable", lastReadAtMs: null }];
    const html = render({ items: [item()], degraded });
    expect(html).toContain(degradedText(degraded[0]!));
    expect(html).toContain("Запустить магазин");
  });
  it("does not claim an absolute empty result when a source is unreadable", () => {
    const degraded = [{ harness: "zcode", error: "store_unreadable", lastReadAtMs: null }];
    const empty = render({ degraded });
    const filtered = render({ items: [item()], degraded }, 50, { harness: "zcode", project: "" });
    for (const html of [empty, filtered]) {
      expect(html).toContain("В прочитанных данных незаконченной работы не нашлось.");
      expect(html).not.toContain(">Незаконченной работы не нашлось.<");
      expect(html).toContain(degradedText(degraded[0]!));
      expect(html).not.toContain("Запустить магазин");
    }
    expect(render({})).toContain(">Незаконченной работы не нашлось.<");
    expect(render({ items: [item()], degraded })).toContain("Запустить магазин");
  });
  it("offers no way to resume a session", () => {
    expect(render({ items: [item()] })).not.toMatch(/возобнов|продолжить/i);
  });
  it("shows one page and tells how many rows remain", () => {
    expect(render({ items: [item(), item({ id: "t2" }), item({ id: "t3" })] }, 2)).toContain("Показать ещё 1 из 1");
  });
  it("reports a refused read instead of an empty list", async () => {
    await expect(readUnfinished(async () => new Response("", { status: 503 }))).rejects.toThrow("unfinished_503");
  });
  it("has its own address next to the logs", () => {
    expect(standalonePage("?page=unfinished")).not.toBeNull();
    expect(standalonePage("?page=logs")).not.toBeNull();
    expect(standalonePage("?page=chat")).toBeNull();
  });
});
