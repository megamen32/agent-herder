import { describe, expect, it } from "vitest";
import { jobTaskName, jobLine, promptItem, workSubject } from "../src/web-ui/scheduled-tasks.js";
import { finishedRunGroups, runGroupLabel, runSubject } from "../src/web-ui/workflow-screen.js";
import { foldNeighbours, levelChoice, levelsForChoice, plainLogLine, toEvent, warningSummary, type LogRow } from "../src/web-ui/logs-console.js";

const prompt = (item: string, list: string) => `${item}: you do this one item of the shared list "${list}".\n\nGoal: fixture`;

describe("background job names say what the work is", () => {
  it("names a hand-out run by its item and list", () => {
    const result = { dispatch: { "2:agent.ask": { hand_out_item: ["agent-herder", "ui-chats"] }, "3:agent.ask": { hand_out_item: ["agent-herder", "ui-chats"] } } };
    expect(jobTaskName({ kind: "workflow", statusMessage: "workflow suspended", result })).toBe("Раздача задач агентам · ui chats (agent-herder)");
  });
  it("names the step kind when no item is known", () => {
    expect(jobTaskName({ kind: "workflow", statusMessage: "workflow running", result: { pending: [{ kind: "autopilot.tick" }] } })).toBe("Шаг автопилота");
  });
  it("recognises finished scenarios by the shape of their answer", () => {
    expect(jobTaskName({ kind: "workflow", statusMessage: "workflow completed", result: { chats: 20, sweep: true, warnings: [] } })).toBe("Поиск задач для автопилота");
    expect(jobTaskName({ kind: "workflow", statusMessage: "workflow completed", result: { open: 1, told: {}, waiting: {} } })).toBe("Слияние проверенных изменений");
  });
  it("falls back to the chat or to the kind of work in words, never to the old generic name", () => {
    expect(jobTaskName({ kind: "workflow", statusMessage: "workflow completed", ownerSessionId: "s1" })).toBe("Работа для чата");
    expect(jobTaskName({ kind: "workflow", statusMessage: "workflow completed" })).toBe("Процесс без описания");
    expect(jobTaskName({ kind: "workflow", statusMessage: "Готовлю отчёт" })).toBe("Готовлю отчёт");
  });
  it("puts the state into one muted line", () => {
    expect(jobLine("waiting")).toEqual({ tone: "wait", word: "Ждёт" });
    expect(jobLine("running")).toEqual({ tone: "ok", word: "Идёт" });
    expect(jobLine("failed")).toEqual({ tone: "bad", word: "Ошибка" });
    expect(jobLine("completed")).toEqual({ tone: "", word: "Завершена" });
  });
  it("reads the item from a hand-out prompt and joins items of one list", () => {
    expect(promptItem(prompt("ui-chats", "agent-herder"))).toEqual(["agent-herder", "ui-chats"]);
    expect(promptItem("free text")).toBeUndefined();
    expect(workSubject([["auto-gram", "own-accounts-speed"], ["auto-gram", "own-account-link"], ["auto-gram", "own-accounts-speed"]])).toBe("own accounts speed, own account link (auto-gram)");
    expect(workSubject([["a", "x"], ["b", "y"]])).toBe("x (a), y (b)");
    expect(workSubject([])).toBe("");
  });
});

describe("process runs", () => {
  const run = (id: string, workflowName: string, status: string, startedAt: string, prompts?: string[]) =>
    ({ id, workflowName, status, startedAt, finishedAt: startedAt, trigger: "", steps: [], state: [], prompts }) as never;
  it("says what a run is about from the prompts of its pending steps", () => {
    expect(runSubject(run("a", "hand-out", "waiting", "2026-12-29T06:00:00Z", [prompt("ui-chats", "agent-herder")]))).toBe("ui chats (agent-herder)");
    expect(runSubject(run("a", "hand-out", "waiting", "2026-12-29T06:00:00Z"))).toBe("");
  });
  it("keeps failures single on top and groups equal finished runs, newest group first", () => {
    const groups = finishedRunGroups([
      run("1", "autopilot-discovery", "completed", "2026-12-29T06:38:00Z"),
      run("2", "limit-handover", "completed", "2026-12-29T06:37:00Z"),
      run("3", "autopilot-discovery", "completed", "2026-12-29T06:36:00Z"),
      run("4", "ci-repair", "failed", "2026-12-29T06:10:00Z"),
      run("5", "ci-repair", "failed", "2026-12-29T06:05:00Z"),
    ]);
    expect(groups.map(g => [g.name, g.runs.map((r: { id: string }) => r.id)])).toEqual([
      ["ci-repair", ["4"]], ["ci-repair", ["5"]], ["autopilot-discovery", ["1", "3"]], ["limit-handover", ["2"]],
    ]);
  });
  it("labels a group with the count and the last time", () => {
    expect(runGroupLabel("Поиск задач для автопилота", 14, "22:29")).toBe("Поиск задач для автопилота · 14 запусков, последний 22:29");
    expect(runGroupLabel("Слияние", 2, "06:10")).toBe("Слияние · 2 запуска, последний 06:10");
    expect(runGroupLabel("Слияние", 21, "06:10")).toBe("Слияние · 21 запуск, последний 06:10");
  });
});

describe("log feed", () => {
  const row = (message: string, time: string, level: LogRow["level"] = "info"): LogRow =>
    ({ time, last_time: time, level, priority: level === "info" ? 6 : 4, pid: 1, target: "herder-http", unit: "herder-http", message, count: 1 });
  it("folds neighbouring equal lines into one with a count and the time span", () => {
    const events = [
      row(`owner admission {"method":"session_messages"}`, "2026-12-29T06:27:12Z"),
      row(`owner admission {"method":"session_messages"}`, "2026-12-29T06:27:13Z"),
      row(`owner admission {"method":"session_messages"}`, "2026-12-29T06:27:15Z"),
      row(`owner admission {"method":"session_status"}`, "2026-12-29T06:27:16Z"),
      row(`owner admission {"method":"session_messages"}`, "2026-12-29T06:27:17Z"),
    ].map(toEvent);
    const folded = foldNeighbours(events);
    expect(folded.map(e => [e.count, e.time, e.lastTime, e.members.length])).toEqual([
      [3, "2026-12-29T06:27:12Z", "2026-12-29T06:27:15Z", 3],
      [1, "2026-12-29T06:27:16Z", "2026-12-29T06:27:16Z", 1],
      [1, "2026-12-29T06:27:17Z", "2026-12-29T06:27:17Z", 1],
    ]);
  });
  it("folds the start and the end of the same request together under the plain name", () => {
    const events = [
      row(`herder_owner_admission {"event":"start","method":"session_messages","request":1}`, "2026-12-29T06:27:12Z"),
      row(`herder_owner_admission {"event":"end","method":"session_messages","reason":"completed","request":1}`, "2026-12-29T06:27:13Z"),
      row(`herder_owner_admission {"event":"end","method":"session_messages","reason":"completed","request":2}`, "2026-12-29T06:27:14Z"),
    ].map(toEvent);
    expect(foldNeighbours(events).map(e => [e.count, e.label.what])).toEqual([[3, "сообщения чатов"]]);
    expect(foldNeighbours(events.slice(1, 2)).map(e => e.label.what)).toEqual(["сообщения чатов · завершено"]);
  });
  it("gives internal words plain Russian or hides them under the details", () => {
    expect(plainLogLine({ component: "parent callback scan", text: "" })).toEqual({ who: "Пастух", what: "проверяет ответы дочерних чатов" });
    expect(plainLogLine({ component: "stall watchdog", text: "0 targets" })).toEqual({ who: "Сторож зависаний", what: "проверять нечего" });
    expect(plainLogLine({ component: "stall watchdog", text: "3 targets" })).toEqual({ who: "Сторож зависаний", what: "проверяет чатов: 3" });
    expect(plainLogLine({ component: "env", text: "authority watchdog.rs:331=22/639ms" })).toEqual({ who: "Пастух", what: "замер времени служебных операций" });
    expect(plainLogLine({ component: "owner admission", text: "session messages · completed" })).toEqual({ who: "Пастух", what: "сообщения чатов · завершено" });
    expect(plainLogLine({ component: "owner admission", text: "deliver message" })).toEqual({ who: "Пастух", what: "доставка сообщения" });
    expect(plainLogLine({ component: "env", text: "some unknown english words" })).toEqual({ who: "Пастух", what: "служебная запись" });
  });
  it("«Важное» means errors and warnings only", () => {
    expect([...levelsForChoice("important")]).toEqual(["error", "warn"]);
    expect(levelChoice(new Set(["error", "warn"]))).toBe("important");
    expect(levelChoice(new Set(["error", "warn", "info"]))).toBe("normal");
    expect(levelChoice(new Set(["error", "warn", "info", "debug"]))).toBe("all");
    expect(levelChoice(new Set(["info"]))).toBe("info");
    expect(levelChoice(new Set(["info", "debug"]))).toBe("custom");
  });
  it("declines the warning count by the last digits", () => {
    const warn = (n: number) => Array.from({ length: n }, (_, i) => toEvent(row("ahap: remote read error", `2026-12-29T06:27:${String(i % 60).padStart(2, "0")}Z`, "warn"), i));
    expect(warningSummary(warn(132))).toMatch(/^132 предупреждения, больше всего: /);
    expect(warningSummary(warn(5))).toMatch(/^5 предупреждений/);
    expect(warningSummary(warn(21))).toMatch(/^21 предупреждение/);
  });
});
