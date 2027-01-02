import { execFileSync } from "node:child_process";
import { expect, test, vi } from "vitest";
import main, { plan, emptyState, type Report, type Mark, type Item } from "../crates/herder/workflows/ci-marks";

const a = "a".repeat(40), b = "b".repeat(40), c = "c".repeat(40);
const now = Date.parse("2027-01-02T00:00:00Z");
const mark = (fields: Partial<Mark> = {}): Mark => ({
  id: "old-wire", kind: "remove", size: "M", to: "MCP", by: null, when: null, done: null,
  parent: null, item: null, moved: 0, where: "src/old.rs:1", text: "Старый путь",
  scope_lines: 20, uses_left: 3, count: null, when_true: false, state: "open", problems: [], ...fields,
});
const report = (marks: Mark[], commit = a, parent: string | null = null): Report =>
  ({ repo: "agent-herder", commit, parent, marks, future_tests: {} });
const item = (id: string, extra: Partial<Item> = {}): Item => ({ id, state: "open", ...extra });
const id = "mark-agent-herder-old-wire";
const action = (r: ReturnType<typeof plan>, target = id) => r.actions.find(x => x.id === target);
const run = (marks: Mark[], items: Item[] = [], previous = emptyState(), time = now) =>
  plan(report(marks), items, previous, time);

test("files by stable mark id, size/parent/check, and never invents due", () => {
  const parent = item("direction", { level: "direction" });
  const result = run([mark({ parent: "direction", done: "test:door" })], [parent]);
  const filed = action(result)!;
  expect(filed.fields).toMatchObject({ state: "open", size: "M", parent: "direction" });
  expect(filed.fields.text).toContain("src/old.rs:1");
  expect(filed.fields.check).toContain("door");
  expect(filed.fields).not.toHaveProperty("due");
  const persisted = item(id, { from: "ci-marks", parent: filed.fields.parent as string, note: filed.fields.note as string });
  const again = run([mark({ parent: "direction", done: "test:door" })], [persisted, {
    ...parent, measure: action(result, "direction")!.fields.measure as Item["measure"],
  }], result.next);
  expect(again.actions).toEqual([]);
});

test("adopts without replacing text/check, keeps owner's note and never closes adopted item", () => {
  const adopted = item("original", { note: "Вручную", from: "human" });
  const r = run([mark({ item: "original" })], [adopted]);
  expect(action(r, "original")!.fields.note).toContain("Вручную");
  expect(action(r, "original")!.fields).not.toHaveProperty("text");
  expect(action(r, "original")!.fields).not.toHaveProperty("state");
  const next = plan(report([], b, a), [{ ...adopted, note: action(r, "original")!.fields.note as string }], r.next, now);
  expect(action(next, "original")!.fields.note).toContain(b);
  expect(action(next, "original")!.fields).not.toHaveProperty("state");
});

test("waits for item/mark dependencies, clears only workflow wait when it fires", () => {
  const waiting = mark({ when: "item:dep" });
  const first = run([waiting], [item("dep")]);
  expect(action(first)!.fields.after).toEqual(["dep"]);
  const present = item(id, { from: "ci-marks", after: ["dep", "other"], note: action(first)!.fields.note as string });
  const next = run([waiting], [present, item("dep", { state: "done" })], first.next, now + 86400000);
  expect(action(next)!.fields.after).toEqual(["other"]);
  expect(action(next)!.fields.note).toContain("Условие выполнено");
  const named = run([mark({ when: "mark:other" }), mark({ id: "other" })]);
  expect(action(named)!.fields.after).toEqual(["mark-agent-herder-other"]);
});

test.each(["gone:path", "unused:Old", "test:future", "probe:quiet", "count0"])("waits for unproved condition %s", condition => {
  const r = run([mark({ when: condition })]);
  expect(action(r)!.fields.until).toContain(condition);
  expect(action(r)!.fields).not.toHaveProperty("due");
});
test("future test fires only with pass, count0 only with zero", () => {
  const marked = mark({ when: "test:future", when_true: true });
  const r = plan({ ...report([marked]), future_tests: { future: "not_run" } }, [], emptyState(), now);
  expect(action(r)!.fields.until).toContain("test:future");
  const q = plan({ ...report([marked]), future_tests: { future: "pass" } }, [], emptyState(), now);
  expect(action(q)!.fields.until).toBeUndefined();
  expect(action(run([mark({ when: "count0", count: 0 })]))!.fields.until).toBeUndefined();
});

test("nearby deadline is a note, not owner-only urgent flag; overdue one-line notice", () => {
  const r = run([mark({ by: "2027-01-03" })]);
  expect(action(r)!.fields.note).toContain("Срочно");
  expect(action(r)!.fields).not.toHaveProperty("urgent");
  expect(run([mark({ by: "2027-01-01" })]).overdue).toEqual([id]);
  const conflict = run([mark({ by: "2027-01-01", when: "item:dep" })], [item("dep")]);
  expect(action(conflict)!.fields.note).toContain("срок раньше условия");
});

test("closes workflow-owned mark only at proven removing commit, gap is not proof", () => {
  const r = run([mark()]);
  const present = item(id, { from: "ci-marks", note: action(r)!.fields.note as string });
  const gap = plan(report([], c, b), [present], r.next, now);
  expect(action(gap)?.fields.state).not.toBe("done");
  const removed = plan(report([], b, a), [present], r.next, now);
  expect(action(removed)!.fields).toMatchObject({ state: "done" });
  expect(action(removed)!.fields.note).toContain(b);
  expect(removed.next.metrics.completed[0].size).toBe("M");
  expect(plan(report([], b, a), [item(id, { state: "done", from: "ci-marks" })], removed.next, now).actions).toEqual([]);
});

test("two date moves ask exactly once; malformed or duplicate rows cannot close items", () => {
  const r = run([mark({ moved: 2 })]);
  expect(action(r)!.fields.question).toMatchObject({ options: ["Сделать сейчас", "Отложить ещё", "Отказаться"] });
  const present = item(id, { from: "ci-marks", note: action(r)!.fields.note as string });
  const again = run([mark({ moved: 2 })], [present], r.next);
  expect(again.actions).toEqual([]);
  const invalid = plan(report([mark({ problems: ["bad"] })], b, a), [present], r.next, now);
  expect(action(invalid)?.fields.state).not.toBe("done");
  expect(invalid.diagnostics.length).toBeGreaterThan(0);
});

test("direction measure shows marks, lines, uses; absent direction and duplicate reports do not invent goals", () => {
  const m = mark({ parent: "one-harness-interface", kind: "no-new-use", count: 47 });
  const r = run([m, mark({ id: "second", parent: "one-harness-interface", uses_left: 5 })], [item("one-harness-interface", { level: "direction" })]);
  expect(action(r, "one-harness-interface")!.fields.measure).toMatchObject({ now: "Меток: 2; строк: 40; использований: 52" });
  expect(action(run([m]), "one-harness-interface")).toBeUndefined();
});

test("planner has no dependency on Date in the deterministic workflow VM", () => {
  vi.stubGlobal("Date", undefined);
  try {
    expect(action(run([mark({ by: "2027-01-03" })]))!.fields.note).toContain("Срочно");
  } finally { vi.unstubAllGlobals(); }
});

const scannedRuleReports = (): Report[] => JSON.parse(execFileSync("python3", ["-c", `
from datetime import date
import json
import sys
sys.path.insert(0, "scripts")
from ci_marks import collect_marks, scan_report

tree = {
    "AGENTS.md": "- Use the legacy gate.",
    "AGENTS.md.reasons.toml": """
[[rule]]
line = "- Use the legacy gate."
why = "The gate prevents losing pending jobs."
source = "issue #12"
retire = "remove old-wire size=S to=native-gate when=gone:legacy.toml"
""",
    "legacy.toml": None,
}
reports = []
for commit, parent in [("a" * 40, None), ("b" * 40, "a" * 40)]:
    marks, _ = collect_marks(tree)
    reports.append(dict(scan_report("agent-herder", commit, tree, marks, date(2027, 1, 2)), parent=parent))
    tree.pop("legacy.toml", None)
print(json.dumps(reports))
`], { encoding: "utf8" }));

test("an owner-authored rule asks one question, without assigning removal", () => {
  const m = mark({ rule: "Owner's rule", who: "owner", rule_source: "Owner's message",
    when: "gone:legacy.toml", when_true: true });
  const first = run([m]);
  const fields = action(first)!.fields;
  expect(fields.question).toMatchObject({ options: ["Разрешаю проверить и снять", "Оставить правило"] });
  expect(fields).not.toHaveProperty("size");
  const present = item(id, { from: "ci-marks", note: fields.note as string });
  expect(run([m], [present], first.next).actions).toEqual([]);
});

test.each(["code", "rule"])("saved workflow tracks %s without duplicate goal_set effects", async (kind) => {
  const [unfired, fired] = kind === "rule" ? scannedRuleReports() : [];
  let snapshot = unfired ?? report([mark()]), revision = 0, writes = 0;
  let stored: unknown = null;
  const items = new Map<string, Item>();
  vi.stubGlobal("now", async () => now);
  vi.stubGlobal("sleep", async () => {});
  vi.stubGlobal("state", {
    get: async () => ({ repos: [{ repository: "megamen32/agent-herder", topic: "agent-herder", branch: "main" }] }),
    list: async () => stored ? [{ key: "repo/megamen32/agent-herder", value: stored, revision }] : [],
    set: async (_key: string, value: unknown, options: { expectedRevision: number }) => {
      expect(options.expectedRevision).toBe(revision); stored = value; return { revision: ++revision };
    },
  });
  const reader = vi.fn(async () => ({ exitCode: 0, stdout: JSON.stringify(snapshot), timedOut: false, truncated: false }));
  vi.stubGlobal("exec", reader);
  vi.stubGlobal("herder", async (tool: string, fields: Record<string, unknown>) => {
    if (tool === "goal_list") return { tasks: [...items.values()] };
    expect(tool).toBe("goal_set"); writes++;
    const key = String(fields.id), old = items.get(key) ?? item(key, { from: "ci-marks" });
    const updated = { ...old, ...fields } as Item; items.set(key, updated);
    return { task: updated, changed: true };
  });
  try {
    expect(await main({ source: "github", event: "push", payload: { ref: "refs/heads/other" } })).toEqual({ skipped: "not main" });
    expect(reader).not.toHaveBeenCalled();
    if (fired) {
      await main();
      expect(writes).toBe(0);
      snapshot = fired;
    }
    await main();
    expect(items.get(id)?.state).toBe("open");
    expect(writes).toBe(1);
    await main();
    expect(writes).toBe(1);
    if (fired) {
      expect(items.get(id)).toMatchObject({
        text: expect.stringContaining("The gate prevents losing pending jobs."),
        check: expect.stringContaining("исходный вред не вернулся"),
        note: expect.stringContaining("gone:legacy.toml"),
      });
      snapshot = { ...report([], c, b), rule_problems: ["broken reasons"] };
      await main();
      expect(writes).toBe(1);
    }
    const removed = fired ? c : b;
    snapshot = report([], removed, fired ? b : a);
    await main();
    expect(items.get(id)?.state).toBe(fired ? "open" : "done");
    expect(items.get(id)?.note).toContain(removed);
    expect(writes).toBe(2);
  } finally { vi.unstubAllGlobals(); }
});

test("policy counters deduplicate exact evidence and keep absent data unknown", () => {
  const withEvidence = { ...report([mark({ moved: 1 })]), policy: [{ id: "run:1", rule: "R1", outcome: "red" as const }] };
  const first = plan(withEvidence, [], emptyState(), now);
  const second = plan(withEvidence, [], first.next, now);
  expect(Object.keys(second.next.metrics.policy)).toEqual(["run:1"]);
  expect(second.next.metrics.moved).toEqual({ "old-wire": 1 });
  expect(plan(report([]), [], emptyState(), now).next.metrics.policy).toEqual({});
});
test("repo mark cannot run its own probe command; only registered settings authorize a probe", async () => {
  const snapshot = { ...report([mark({ when: "probe:quiet" })]), probes: { quiet: true } };
  let revision = 0, saved: unknown = null;
  const items = new Map<string, Item>();
  vi.stubGlobal("now", async () => now);
  vi.stubGlobal("sleep", async () => {});
  vi.stubGlobal("state", {
    get: async () => ({ repos: [{ repository: "megamen32/agent-herder", topic: "agent-herder", branch: "main" }] }),
    list: async () => saved ? [{ key: "repo/megamen32/agent-herder", value: saved, revision }] : [],
    set: async (_key: string, value: unknown) => { saved = value; return { revision: ++revision }; },
  });
  const reader = vi.fn(async () => ({ exitCode: 0, stdout: JSON.stringify(snapshot), timedOut: false, truncated: false }));
  vi.stubGlobal("exec", reader);
  vi.stubGlobal("herder", async (tool: string, fields: Record<string, unknown>) => {
    if (tool === "goal_list") return { tasks: [...items.values()] };
    const key = String(fields.id), updated = { ...item(key, { from: "ci-marks" }), ...fields } as Item;
    items.set(key, updated); return { task: updated, changed: true };
  });
  try {
    await main();
    expect(reader).toHaveBeenCalledTimes(1);
    expect(items.get(id)?.until).toContain("probe:quiet");
  } finally { vi.unstubAllGlobals(); }
});

test("a missing parent is not invented and is linked once the direction exists", () => {
  const m = mark({ parent: "direction" });
  const first = run([m]);
  expect(action(first)!.fields).not.toHaveProperty("parent");
  const persisted = item(id, { from: "ci-marks", note: action(first)!.fields.note as string });
  const next = run([m], [persisted, item("direction", { level: "direction" })], first.next);
  expect(action(next)!.fields.parent).toBe("direction");
});
