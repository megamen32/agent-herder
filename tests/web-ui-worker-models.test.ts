import React from "react";
import { readFileSync } from "node:fs";
import { renderToStaticMarkup } from "react-dom/server";
import { expect, test, vi } from "vitest";
import { accountRows, add, projectLimit, available, Cards, Editor, limitText, leftMeter, strengthMeter, strengthText, move, remove, toggle, autosave, SaveStatus } from "../src/web-ui/settings/worker-models.js";

const models = { sizes: { S: ["A", "B"], M: ["B", "C"] }, places: { D: { instance: "local" } }, projects: { app: { sizes: { L: ["E"] }, future: true } }, extra: 42 };
test.each([
  [move(["A", "B"], 0, 1), ["B", "A"]], [move(["A"], 0, -1), ["A"]],
  [toggle([], "A"), ["A"]], [toggle(["A"], "A"), []],
  [add([], "A"), ["A"]], [add(["A"], "A"), ["A"]],
  [remove(["A", "B"], "A"), ["B"]], [remove([], "A"), []],
  [available(models, ["A", "B"]), ["C", "D", "E"]], [available(models, []), ["A", "B", "C", "D", "E"]],
])("list operation %j gives %j", (actual, expected) => expect(actual).toEqual(expected));

test("account parallel placeholder stays readable at desktop and phone widths", () => {
  const css = readFileSync(new URL("../src/web-ui/settings/settings.css", import.meta.url), "utf8");
  expect(css).toMatch(/\.worker-models input\[type=number\]\s*\{\s*width: min\(12em, 100%\)/);
});

test.each([[undefined, "лимит неизвестен"], [{ remainingPercent: 0, window: "weekly" }, "осталось 0 % на неделю"],
  [{ remainingPercent: 94, window: "session" }, "осталось 94 % на сессию"],
  [{ remainingPercent: 69, window: "weekly" }, "осталось 69 % на неделю"]] as const)("limit %j", (limit, text) => expect(limitText(limit)).toBe(text));

// Walk the actual JSX handlers without a browser dependency.
function find(tree: React.ReactNode, label: string): any {
  for (const child of React.Children.toArray(tree)) {
    if (!React.isValidElement<any>(child)) continue;
    if (child.props["aria-label"] === label || child.props.children === label) return child.props;
    const result = find(child.props.children, label);
    if (result) return result;
  }
}

test.each([
  { name: 'A', y: 125, expected: ['B', 'C', 'A'] },
  { name: 'C', y: 75, expected: ['A', 'C', 'B'] },
])('drag $name preserves the fallback order from old nested lists', ({ name, y, expected }) => {
  const change = vi.fn();
  const draft = { ...models, sizes: { S: [['A', 'B'], 'C'] } };
  const handle = find(Cards({ models: draft, change, limits: {} }), `Переместить ${name}`);
  const currentTarget = { setPointerCapture: vi.fn(), hasPointerCapture: () => true,
    closest: () => ({ children: [50, 100, 150].map(bottom => ({ getBoundingClientRect: () => ({ bottom }) })) }) };
  handle.onPointerDown({ currentTarget, pointerId: 1, button: 0 });
  handle.onPointerUp({ currentTarget, pointerId: 1, clientY: y });
  expect(change.mock.calls[0][0].sizes.S).toEqual(expected);
});

test("the project can turn equality off; the page explains the server's chosen peer", () => {
  const change = vi.fn();
  const status = { reason: "ready", room: 4500 } as const;
  const routing = { "": { S: {
    percent: 10,
    levels: [[{ name: "A", rating: { base: 9500, score: 9500, samples: 0 }, status: { reason: "pastMark" } as const },
      { name: "B", rating: { base: 9000, score: 9000, samples: 0 }, status }]],
    winner: { name: "B", model: "pool/b", level: 1, status },
  } } };
  const page = renderToStaticMarkup(Cards({ models, change, limits: {}, routing }));
  expect(page).toContain("Уровни силы · допуск 10%");
  expect(page).toContain("Равные:");
  expect(page).toContain("Наибольший известный запас в этом уровне");
  expect(page).toContain("pool/b");
  const input = find(Editor({ models, change, limits: {} }), "Допуск равенства моделей: app");
  input.onChange({ target: { validity: { valid: true }, value: "0", valueAsNumber: 0 } });
  expect(change.mock.calls[0][0].projects.app.equalPercent).toBe(0);
});

test("invalid equality tolerances restore the saved values on blur", () => {
  const change = vi.fn();
  const saved = { ...models, equalPercent: 14, projects: { app: { ...models.projects.app, equalPercent: 0 } } };
  const editor = Editor({ models: saved, change, limits: {} });
  for (const [label, invalid, expected] of [
    ["Общий допуск равенства моделей", "101", "14"],
    ["Допуск равенства моделей: app", "10.5", "0"],
  ]) {
    const input = find(editor, label);
    const target = { value: invalid, valueAsNumber: Number(invalid), validity: { valid: false } };
    input.onChange({ target });
    input.onBlur({ target });
    expect(target.value).toBe(expected);
  }
  expect(change).not.toHaveBeenCalled();
});

test("pointer drag, arrows, global switch and inherited project list", () => {
  const change = vi.fn();
  const cards = Cards({ models, change, limits: {}, project: "app" });
  const handle = find(cards, "Переместить A");
  const currentTarget = { setPointerCapture: vi.fn(), hasPointerCapture: () => true,
    closest: () => ({ children: [50, 100].map(bottom => ({ getBoundingClientRect: () => ({ bottom }) })) }) };
  handle.onPointerDown({ currentTarget, pointerId: 1, button: 0 });
  handle.onPointerUp({ currentTarget, pointerId: 1, clientY: 75 });
  const override = { ...models, projects: { app: { future: true, sizes: { L: ["E"], S: ["B", "A"] } } } };
  expect(change).toHaveBeenCalledWith(override);
  handle.onKeyDown({ key: "ArrowDown", preventDefault: vi.fn() });
  expect(change).toHaveBeenCalledTimes(2);
  find(cards, "A во всех списках").onChange();
  expect(change).toHaveBeenLastCalledWith({ ...models, off: ["A"] });
  find(Cards({ models: override, change, limits: {}, project: "app" }), "Вернуть общий список").onClick();
  expect(change).toHaveBeenLastCalledWith(models);
});

test("discovered projects inherit defaults and only edited projects are saved", () => {
  const change = vi.fn();
  const knownProjects = { fresh: { openSized: 2 }, other: { openSized: 1, folder: "/other" } };
  const editor = Editor({ models, change, limits: {}, knownProjects });
  const toggle = find(editor, "Раздавать дела: fresh");
  expect(toggle.checked).toBe(true);
  expect(toggle.disabled).toBeFalsy();
  expect(find(editor, "Папка: other").placeholder).toBe("/other");
  expect(change).not.toHaveBeenCalled();
  toggle.onChange({ target: { checked: false } });
  expect(change).toHaveBeenCalledWith({ ...models, projects: { ...models.projects, fresh: { sizes: {}, handOut: false } } });
});

test("archive-after choice offers only the four supported delays and saves the selection", () => {
  const change = vi.fn();
  const editor = Editor({ models, change, limits: {} });
  const choice = find(editor, "Убирать законченные чаты в архив");
  expect(React.Children.toArray(choice.children).map((option: any) => [option.props.value, option.props.children])).toEqual([
    [0, "никогда"], [60, "через 1 час"], [360, "через 6 часов"], [1440, "через сутки"],
  ]);
  choice.onChange({ target: { value: "360" } });
  expect(change).toHaveBeenCalledWith({ ...models, archiveAfterMinutes: 360 });
});

test("the pace by the mark is on until it is switched off", () => {
  const change = vi.fn();
  const pace = (byMark?: boolean) => find(Editor({ models: { ...models, byMark }, change, limits: {} }), "Раздавать дела по отметке лимита");
  expect([pace().checked, pace(false).checked]).toEqual([true, false]);
  pace().onChange({ target: { checked: false } });
  expect(change).toHaveBeenLastCalledWith({ ...models, byMark: false });
  pace(false).onChange({ target: { checked: true } });
  expect(change).toHaveBeenLastCalledWith({ ...models, byMark: undefined });
});

test("the measuring of models can be switched where a ladder is set", () => {
  const change = vi.fn();
  const set = { ...models, ladder: { models: [["A low", "A max"]] } };
  const choice = find(Editor({ models: set, change, limits: {} }), "Измерять модели на делах");
  expect(choice.checked).toBe(false);
  choice.onChange({ target: { checked: true } });
  expect(change).toHaveBeenCalledWith({ ...set, ladder: { models: [["A low", "A max"]], measure: true } });
});

test("failed save keeps the complete draft for retry", async () => {
  vi.useFakeTimers();
  try {
    const put = vi.fn().mockRejectedValueOnce(new Error()).mockResolvedValue(undefined);
    const status = vi.fn();
    const save = autosave(put, status);
    save({ ...models, parallel: 1 });
    save(models);
    await vi.runAllTimersAsync();
    expect(status).toHaveBeenLastCalledWith("failed");
    find(SaveStatus({ state: status.mock.lastCall![0], retry: () => save(models) }), "Повторить").onClick();
    await vi.runAllTimersAsync();
    expect(put.mock.calls).toEqual([[models], [models]]);
    expect(status).toHaveBeenLastCalledWith("saved");
  } finally { vi.useRealTimers(); }
});

test("one shared account limit can be set and cleared", () => {
  const change = vi.fn();
  const weekMark = { usedPercent: 28, passedPercent: 93, tone: "neutral", caption: "Сейчас: 7-й день из 7", aria: "Прошло 93 % недели. Сейчас: 7-й день из 7" } as const;
  const limit = { remainingPercent: 40, window: "session", accounts: { shared: { name: "pro", reported: true, options: [], weekLeft: 72, weekMark } } };
  const editor = Editor({ models, change, limits: { "GPT A": limit, "GPT B": limit, "maha/GPT A": limit, "maha/": limit } });
  const html = renderToStaticMarkup(editor);
  expect(html.match(/Одновременно дел: GPT maha/g)).toHaveLength(1);
  expect(html).toContain("использовано 28 %");
  expect(html).toContain('aria-label="Прошло 93 % недели. Сейчас: 7-й день из 7"');
  const unread = { accounts: { side: { reported: false, options: [] } } } as never;
  expect(renderToStaticMarkup(Editor({ models, change, limits: { "side/GPT A": unread } }))).toContain("Остаток неизвестен");
  expect(limitText(unread)).toBe("лимит неизвестен");
  const input = find(editor, "Одновременно дел: GPT maha");
  input.onChange({ target: { validity: { valid: true }, value: "2", valueAsNumber: 2 } });
  expect(change.mock.lastCall?.[0].accountParallel).toEqual({ shared: 2 });
  find(Editor({ models: change.mock.lastCall?.[0], change, limits: { "maha/GPT A": limit } }), "Одновременно дел: GPT maha")
    .onChange({ target: { validity: { valid: true }, value: "" } });
  expect(change.mock.lastCall?.[0].accountParallel).toEqual({});
});

test("an account is called by its models and its own name, never by its key", () => {
  const of = (id: string) => ({ remainingPercent: 40, window: "weekly", accounts: { [id]: { reported: true, options: [] } } });
  const rows = accountRows({ "GPT Astra": of("key-1"), "maha/GPT Astra": of("key-1"), "pro100/GPT Astra": of("key-2"), "pro100/": of("key-2"), "Claude Opus": of("claude"), "Claude Haiku": of("claude") }, ["gone"]);
  expect(rows.map(row => [row.id, row.title])).toEqual([["claude", "Claude"], ["gone", "gone"], ["key-1", "GPT maha"], ["key-2", "GPT pro100"]]);
});

test("approximate cost and account plan selection", () => {
  const limit = { remainingPercent: 405, window: "weekly", itemPercent: 0.001, estimated: true,
    accounts: { key: { reported: false, options: ["plus", "prolite", "pro"] } } };
  expect(limitText(limit)).toContain("одно дело ≈ 0,001 % недели (по цене)");
  const change = vi.fn();
  find(Editor({ models, change, limits: { D: limit } }), "Тариф D: 1").onChange({ target: { value: "prolite" } });
  expect(change).toHaveBeenCalledWith({ ...models, accountPlans: { key: "prolite" } });
  const reported = { ...limit, accounts: { key: { ...limit.accounts.key, name: "pro", reported: true } } };
  expect(find(Editor({ models, change, limits: { D: reported } }), "Тариф D: 1")).toBeUndefined();
});

test("a place keeps members of the mail instead of an instance", () => {
  const change = vi.fn();
  const blank = { ...models, places: { Dot: { instance: "" } } };
  find(Editor({ models: blank, change, limits: {} }), "Участники почты: Dot").onChange({ target: { value: " pro100-dot, maha-dot ," } });
  const kept = change.mock.calls[0][0];
  expect(kept.places.Dot).toEqual({ members: ["pro100-dot", "maha-dot"] });
  expect(find(Editor({ models: kept, change, limits: {} }), "Участники почты: Dot").defaultValue).toBe("pro100-dot, maha-dot");
  expect(find(Editor({ models, change, limits: {} }), "Участники почты: D")).toBeUndefined();
});

test.each([
  [{ rank: 8, of: 81, effort: "medium", ours: "low" }, "Сила: 8-е место из 81 (замер на Medium, у нас Low)"],
  [{ rank: 4, of: 81, effort: "high", ours: "high" }, "Сила: 4-е место из 81"],
  [{ rank: 22, of: 81, effort: null, ours: "low" }, "Сила: 22-е место из 81"],
  [{ rank: 61, of: 81, effort: "medium", ours: null }, "Сила: 61-е место из 81"],
  [{ rank: 2, of: 81, effort: "xhigh", ours: "max" }, "Сила: 2-е место из 81 (замер на xHigh, у нас Max)"],
] as const)("strength %j", (strength, text) => expect(strengthText(strength)).toBe(text));

test("a name with a place shows its strength, a name without one shows the note or why it gets nothing", () => {
  const draft = { ...models, sizes: { S: ["A", "B", "D"] }, notes: { A: "Работает только в браузере" } };
  const strength = { D: { rank: 8, of: 81, effort: "medium", ours: "low" } };
  const text = renderToStaticMarkup(Cards({ models: draft, change: vi.fn(), limits: { A: { remainingPercent: 42 } }, strength }))
    .replace(/<details\b[^>]*>.*?<\/details>/gs, '');
  expect(text).not.toContain('лимит неизвестен');
  expect(text).not.toContain('42 %');
  expect(text).toContain("Сила: 8-е место из 81 (замер на Medium, у нас Low)");
  expect(text).toContain("Работает только в браузере");
  expect(text).toContain("Дела не получает: не указано, где запускать");
  expect(text).not.toContain("herder сам не запускает");
  expect(text.match(/model-meter-track/g)).toHaveLength(1);
});

test("a note is edited under the places only for listed names without a place", () => {
  const change = vi.fn();
  const editor = Editor({ models, change, limits: {} });
  expect(find(editor, "Заметка: D")).toBeUndefined();
  find(editor, "Заметка: A").onChange({ target: { value: "Только вручную" } });
  expect(change).toHaveBeenLastCalledWith({ ...models, notes: { A: "Только вручную" } });
  expect(find(editor, "Заметка: A").maxLength).toBe(200);
});

test("one control per project: any account, one only, or any except one", () => {
  const change = vi.fn();
  const accountPlaces = { "gpt/one": ["codex"], "gpt/two": ["oc/pool"], "claude/own": ["cc"] };
  const draft = { ...models, accountPlaces, projects: { app: { sizes: {}, onlyAccounts: ["claude/own"] } } };
  const select = (page: unknown) => find(page, "Аккаунт GPT: app");
  const page = Editor({ models: draft, change, limits: {} });
  expect(find(page, "Аккаунт Claude: app")).toBeUndefined();
  for (const [rule, onlyAccounts, exceptAccounts] of [["only:gpt/two", ["claude/own", "gpt/two"], undefined],
    ["except:gpt/one", ["claude/own"], ["gpt/one"]], ["", ["claude/own"], undefined]] as const) {
    select(page).onChange({ target: { value: rule } });
    const next = change.mock.lastCall?.[0];
    expect(next.projects.app).toMatchObject({ onlyAccounts });
    expect(next.projects.app.exceptAccounts).toEqual(exceptAccounts);
    expect(select(Editor({ models: next, change, limits: {} })).value).toBe(rule);
  }
  const text = renderToStaticMarkup(page);
  for (const option of ["любой, пастух выбирает по лимиту", "только two", "любой, кроме one"]) expect(text).toContain(option);
  find(page, "Входит в проект: app").onChange({ target: { value: "a, ,b" } });
  expect(change.mock.lastCall?.[0].projects.app.parts).toEqual(["a", "b"]);
  expect(select(Editor({ models, change, limits: {} }))).toBeUndefined();
});

test("a project shows the limit of the account it takes", () => {
  const draft = { ...models, accounts: { one: { pool: "a" } }, accountPlaces: { "gpt/two": ["oc/pool"] }, places: { G: { instance: "oc", model: "pool/g" } } };
  const limits = { G: { remainingPercent: 1, window: "weekly" }, "one/G": { remainingPercent: 2, window: "weekly" } };
  const left = (project: object) => projectLimit(draft, { sizes: {}, ...project }, limits, "G")?.remainingPercent;
  expect([left({}), left({ onlyAccounts: ["gpt/two"] }), left({ exceptAccounts: ["gpt/one"] })]).toEqual([1, 1, 1]);
  expect([left({ onlyAccounts: ["gpt/one"] }), left({ exceptAccounts: ["gpt/two"] })]).toEqual([2, 2]);
});

test.each([
  [{ rank: 1, of: 81 }, { fill: 100, text: "1-е место" }],
  [{ rank: 61, of: 81, effort: "medium", ours: null }, { fill: 26, text: "61-е место" }],
  [{ rank: 81, of: 81 }, { fill: 1, text: "81-е место" }],
  [undefined, { fill: undefined, text: "нет оценки" }],
  [{ rank: 3, of: 0 }, { fill: undefined, text: "нет оценки" }],
])("strength %j is a bar, longer is stronger", (strength, meter) => expect(strengthMeter(strength)).toEqual(meter));

test.each([
  [{ remainingPercent: 32, window: "weekly", itemPercent: 0.0084 }, { fill: 32, text: "32 %, ≈ 3 800 дел", tone: "neutral" }],
  [{ remainingPercent: 91, window: "session", itemPercent: 0.5 }, { fill: 91, text: "91 % сессии", tone: "neutral" }],
  [{ remainingPercent: 12.6, window: "weekly" }, { fill: 13, text: "13 %", tone: "amber" }],
  [{ remainingPercent: 0, window: "weekly", itemPercent: 0.1 }, { fill: 0, text: "0 %", tone: "red" }],
  [undefined, { fill: undefined, text: "неизвестно", tone: "neutral" }],
])("what is left %j is a bar", (limit, meter) => expect(leftMeter(limit)).toEqual(meter));

test("draws strength and what is left, and says it when a model has no rating", () => {
  const draft = { sizes: { S: ["Rated", "Bare"] }, projects: {}, places: { Rated: { instance: "a" }, Bare: { instance: "b" } } };
  const html = renderToStaticMarkup(Cards({ models: draft, change: vi.fn(), limits: { Rated: { remainingPercent: 32, window: "weekly" } }, strength: { Rated: { rank: 61, of: 81 } } }));
  expect(html).toContain("width:26%");
  expect(html).toContain("width:32%");
  expect(html).toContain("нет оценки");
  expect(html.match(/model-meter-none/g)).toHaveLength(1);
});
