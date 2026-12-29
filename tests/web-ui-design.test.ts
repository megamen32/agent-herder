import { readFileSync, readdirSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { NAVIGATION_GROUPS, PHONE_NAVIGATION, SECTIONS, phoneMenuSections, pageFromSearch, readProblem, screensOf, sectionHref, sectionOfPage, type HerderPage, type SectionId } from "../src/web-ui/codex-navigation.js";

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
    const cases: [string, SectionId][] = [["chat", "chat"], ["quota", "quota"], ["logs", "logs"], ["hooks", "settings"], ["harnesses", "settings"], ["autopilot", "chat"]];
    for (const [page, section] of cases) expect(sectionOfPage(page)).toBe(section);
    expect(sectionHref("chat")).toBe("/");
    expect(sectionHref("machines", "/ui/")).toBe("/ui/?page=machines");
  });
  it("разбирает адреса всех экранов, включая ссылку на вопрос", () => {
    for (const page of [...Object.keys(SECTIONS), "harnesses", "hooks", "autopilot", "autocontinue", "launch-policy"] as HerderPage[])
      expect(pageFromSearch(`?page=${page}`)).toBe(page);
    expect(pageFromSearch("?page=questions&question=codex%3Afixture")).toBe("questions");
    expect(pageFromSearch("?page=unknown")).toBe("chat");
    expect(pageFromSearch("")).toBe("chat");
  });
  it("открывает ровно один экран на каждом адресе, а в чатах ни одного", () => {
    const opened = (page: HerderPage) => Object.values(screensOf(page)).filter(Boolean).length;
    for (const page of [...Object.keys(SECTIONS), "harnesses", "hooks", "autopilot", "autocontinue", "launch-policy"] as HerderPage[])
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
