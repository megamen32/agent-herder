import { readFileSync, readdirSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { NAVIGATION_GROUPS, createApi, readAgainAfter, PHONE_NAVIGATION, SECTIONS, phoneMenuSections, legacyPagePath, pageFromLocation, pageFromSearch, pagePath, readProblem, screensOf, sectionHref, sectionOfPage, type HerderPage, type SectionId } from "../src/web-ui/codex-navigation.js";

const root = new URL("../src/web-ui/", import.meta.url);
const sheets = readdirSync(root, { recursive: true }).map(String).filter(file => file.endsWith(".css"))
  .map(file => ({ file, css: readFileSync(new URL(file, root), "utf8").replace(/\/\*[\s\S]*?\*\//g, "") }));

describe("меню сайта", () => {
  it("показывает каждый раздел ровно один раз", () => {
    const ids = NAVIGATION_GROUPS.flat().filter(id => id in SECTIONS);
    expect([...ids].sort()).toEqual(Object.keys(SECTIONS).sort());
  });
  it("на телефоне каждый раздел есть внизу или в «Ещё»", () => {
    const reachable = [...PHONE_NAVIGATION, ...phoneMenuSections()].filter(id => id in SECTIONS);
    expect(reachable.sort()).toEqual(Object.keys(SECTIONS).sort());
  });
  it("подсвечивает раздел по адресу", () => {
    const cases: [string, SectionId][] = [["chat", "chat"], ["quota", "quota"], ["logs", "logs"], ["hooks", "skills"], ["harnesses", "settings"], ["autopilot", "chat"]];
    for (const [page, section] of cases) expect(sectionOfPage(page)).toBe(section);
    expect(sectionHref("chat")).toBe("/");
    expect(sectionHref("machines", "/ui/")).toBe("/machines");
    expect(pagePath("quota")).toBe("/limits");
  });
  it("разбирает адреса всех экранов, включая ссылку на вопрос", () => {
    for (const page of [...Object.keys(SECTIONS), "harnesses", "autopilot", "autocontinue", "launch-policy"] as HerderPage[])
      expect(pageFromSearch(`?page=${page}`)).toBe(page);
    expect(pageFromSearch("?page=questions&question=codex%3Afixture")).toBe("questions");
    expect(pageFromSearch("?page=unknown")).toBe("chat");
    expect(pageFromSearch("")).toBe("chat");
    expect(pageFromLocation("/statistics", "")).toBe("statistics");
    expect(pageFromLocation("/limits", "")).toBe("quota");
    expect(pageFromLocation("/hooks", "")).toBe("skills");
    expect(legacyPagePath("?page=hooks")).toBe(pagePath("skills"));
    expect(pageFromLocation("/", "?page=questions&question=fixture")).toBe("questions");
    expect(legacyPagePath("?page=questions&question=fixture")).toBe("/questions");
  });
  it("открывает ровно один экран на каждом адресе, а в чатах ни одного", () => {
    const opened = (page: HerderPage) => Object.values(screensOf(page)).filter(Boolean).length;
    for (const page of [...Object.keys(SECTIONS), "harnesses", "autopilot", "autocontinue", "launch-policy"] as HerderPage[])
      expect([page, opened(page)]).toEqual([page, page === "chat" ? 0 : 1]);
  });
});

const palette = (theme: "dark" | "light"): Record<string, string> => {
  const css = sheets.find(sheet => sheet.file === "tokens.css")!.css;
  const read = (block: string) => Object.fromEntries([...block.matchAll(/(--[\w-]+):\s*(#[0-9a-f]{6})/g)].map(m => [m[1], m[2]]));
  const [dark, light] = css.split(':root[data-theme="light"]');
  return theme === "dark" ? read(dark) : { ...read(dark), ...read(light) };
};
const luminance = (hex: string) => [1, 3, 5].map(at => parseInt(hex.slice(at, at + 2), 16) / 255)
  .map(c => c <= .03928 ? c / 12.92 : ((c + .055) / 1.055) ** 2.4).reduce((sum, c, i) => sum + c * [.2126, .7152, .0722][i], 0);
const contrast = (a: string, b: string) => { const [x, y] = [luminance(a), luminance(b)].sort((p, q) => q - p); return (x + .05) / (y + .05); };

describe("внешний вид", () => {
  it.each(["dark", "light"] as const)("текст читается на всех поверхностях, тема %s", theme => {
    const colours = palette(theme);
    const weak = ["--text", "--text-2", "--muted", "--accent", "--status-error", "--status-waiting", "--status-done"].flatMap(ink =>
      ["--bg", "--surface-1", "--surface-2"].map(ground => ({ ink, ground, ratio: contrast(colours[ink], colours[ground]) }))).filter(pair => pair.ratio < 4.5);
    expect(weak).toEqual([]);
    expect(contrast(colours["--on-accent"], colours["--accent"])).toBeGreaterThan(4.5);
  });
  it("нет текста мельче 13px и надписей капителью", () => {
    const small = sheets.flatMap(({ file, css }) => [...css.matchAll(/font(?:-size)?:[^;}]*?\b(\d+(?:\.\d+)?)px/g)].filter(m => Number(m[1]) < 13).map(m => `${file}: ${m[0]}`));
    expect(small).toEqual([]);
    expect(sheets.filter(({ css }) => /text-transform:\s*uppercase/.test(css)).map(({ file }) => file)).toEqual([]);
  });
  it("цвета темы объявлены в одном месте", () => {
    expect(sheets.filter(({ css }) => /--(bg|text|accent):/.test(css)).map(({ file }) => file)).toEqual(["tokens.css"]);
  });
});

describe("почему список не загрузился", () => {
  it("говорит словами владельца и не показывает кодов", () => {
    expect(readProblem(new Error("owner_sso_unavailable"))).toBe("Проверка входа не отвечает, попробуем ещё раз сами.");
    expect(readProblem("owner_sso_required")).toBe("Вход закончился: обновите страницу и войдите снова.");
    expect(readProblem(new TypeError("Failed to fetch"))).toBe("Нет связи с пастухом, попробуем ещё раз сами.");
    expect(readProblem(new Error("503 Service Unavailable"))).toBe("");
    expect(readProblem(undefined)).toBe("");
  });
});

describe("занятый сервер", () => {
  const answers = (...list: [number, unknown][]) => { const sent: string[] = [], waits: number[] = [];
    const send = async (path: string) => { sent.push(path); const [status, body] = list[Math.min(sent.length, list.length) - 1]; return new Response(JSON.stringify(body), { status }); };
    return { sent, waits, api: createApi(send as typeof fetch, async ms => { waits.push(ms); }) }; };
  const busy: [number, unknown] = [409, { error: "node_busy" }];
  it("чтение повторяется само и отдаёт ответ", async () => {
    const { api, sent, waits } = answers(busy, busy, [200, { ok: 1 }]);
    await expect(api("/api/x")).resolves.toEqual({ ok: 1 });
    expect([sent.length, waits]).toEqual([3, [500, 1000]]);
  });
  it("распознаёт node_busy в объекте Error только для чтения", () => {
    const busyError = new Error("node_busy");
    expect(readAgainAfter("GET", busyError, 0)).toBe(500);
    expect(readAgainAfter(undefined, busyError, 2)).toBe(2000);
    expect(readAgainAfter("GET", busyError, 3)).toBeUndefined();
    expect(readAgainAfter("POST", busyError, 0)).toBeUndefined();
    expect(readAgainAfter("GET", new Error("source_unavailable"), 0)).toBeUndefined();
  });
  it("запись не повторяется, другой отказ тоже, а повторы кончаются", async () => {
    const write = answers(busy), other = answers([409, { error: "source_unavailable" }]), always = answers(busy);
    await expect(write.api("/api/x", { method: "POST" })).rejects.toThrow("node_busy");
    await expect(other.api("/api/x")).rejects.toThrow("source_unavailable");
    await expect(always.api("/api/x")).rejects.toThrow("node_busy");
    expect([write.sent.length, other.sent.length, always.sent.length]).toEqual([1, 1, 4]);
    expect(readAgainAfter("post", "node_busy", 0)).toBeUndefined();
  });
});
