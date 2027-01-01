import { execFileSync, spawnSync } from "node:child_process";
import { chmodSync, copyFileSync, existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterEach, expect, test, vi } from "vitest";
import main, { answerOf, applied, countedInstances, itemText, moscowDay, on, options, packOf, projectsOf, questionText, receipt, skillsOf, summary, title, tool, unseen, waiting, type Proposal } from "../crates/herder/workflows/skill-review.js";

afterEach(() => vi.unstubAllGlobals());

const day = 86400000, start = Date.parse("2027-01-03T07:00:00Z"); // a Sunday, 10:00 Moscow
const root = existsSync("/tmp/opencode") ? "/tmp/opencode" : tmpdir();
const proposal = (id: string, over: Partial<Proposal> = {}): Proposal =>
  ({ id, skills: [`${id}-skill`], do: "off", project: null, chats: 0, lastUsedMs: 0, reason: "За 35 дней не понадобился ни разу", ...over });
const report = (proposals: Proposal[], read: any = { opencode: 3, codex: 1, skippedReviews: 0, failed: [] }) =>
  ({ window: { from: start - 35 * day, to: start }, read, proposals, kept: [] });

// One real path: the counting script and a stand for the release binary in a folder of its own; herder, the switch and the owner are fakes.
function world(over: { report?: any; fail?: string; answer?: string; breakAt?: number; refuse?: { skill: string; code: string }; broken?: boolean; item?: any; pollFailsOnce?: boolean; switchUnavailable?: string } = {}) {
  const home = mkdtempSync(join(root, "skill-review-")), stand = join(home, "herder-http");
  writeFileSync(stand, over.broken
    ? `#!/bin/sh\necho boom >&2\nexit 1\n`
    : `#!/bin/sh\ncat > "${join(home, "request.json")}"\ncat "${join(home, "report.json")}"\n`);
  chmodSync(stand, 0o755);
  writeFileSync(join(home, "report.json"), JSON.stringify(over.report ?? report([])));
  const saved = new Map<string, any>(), items: any[] = [], switches: any[] = [], slept: number[] = [], done = new Set<string>();
  let time = start, item: any = over.item ?? null, checkpoints = 0, reads = 0, pollFailed = false;
  vi.stubGlobal("now", async () => time);
  vi.stubGlobal("state", {
    get: async (key: string) => structuredClone(saved.get(key) ?? null),
    set: async (key: string, value: any) => {
      if (key === "pending" && value?.outcomes?.length && ++checkpoints === over.breakAt) throw Error("herder stopped");
      saved.set(key, structuredClone(value));
    },
    list: async () => [...saved].map(([key, value]) => ({ key, value: structuredClone(value), revision: 1 })),
  });
  vi.stubGlobal("sleep", async (ms: number) => { slept.push(ms); time += ms; });
  vi.stubGlobal("report", async () => null);
  vi.stubGlobal("exec", async ({ argv, stdin }: any) => {
    const r = spawnSync(argv[0], [...argv.slice(1, 5), stand], { input: stdin, encoding: "utf8" });
    return { exitCode: r.status, stdout: r.stdout, stderr: r.stderr, timedOut: false, truncated: false };
  });
  vi.stubGlobal("mcp", async (_: string, name: string, args: any) => {
    switches.push({ name, args });
    if (args.instance_ref === over.switchUnavailable) throw Error("source_unavailable");
    // Only the OpenCode instance has these skills; the others answer as the harnesses without them do.
    const mine = args.instance_ref === "opencode-noticeplace-local";
    const results = args.names.map((skill: string) => {
      if (mine && over.refuse?.skill === skill) return { name: skill, code: over.refuse.code, effect: "none", changed: false };
      if (!mine) return { name: skill, code: "not_present", effect: "none", changed: false };
      const key = `${args.change}:${args.project ?? ""}:${skill}`, changed = !done.has(key);
      done.add(key);
      return { name: skill, changed, outcome: "disabled", status: "disabled" };
    });
    return { instance_ref: args.instance_ref, harness: args.instance_ref === "codex-local" ? "codex" : "opencode", results };
  });
  vi.stubGlobal("herder", async (name: string, args: any) => {
    if (name === over.fail) throw Error(`herder ${name} was refused: source_unavailable`);
    if (name === "discover_instances") return { complete: true, instances: [
      { instance_ref: "opencode-noticeplace-local", harness: "opencode", node_ref: "n" },
      { instance_ref: "codex-local", harness: "codex", node_ref: "n" },
      { instance_ref: "chatgpt-pro100-srv", harness: "chatgpt", node_ref: "n" },
      { instance_ref: "remote-codex", harness: "codex", node_ref: "remote" }] };
    if (name === "extension_list" && args.instance_ref === "opencode-noticeplace-local") return { instance_ref: args.instance_ref, harness: "opencode", complete: true, extensions: [
      { kind: "skill", name: "alpha", status: "installed", description: "d", source: "/home/u/.claude/plugins/pack/skills/alpha/SKILL.md" },
      { kind: "skill", name: "beta", status: "disabled", description: null, source: "/home/u/.agents/skills/beta" },
      { kind: "mcp", name: "grepmesh", status: "configured" }] };
    if (name === "extension_list" && args.instance_ref === "codex-local") return { instance_ref: args.instance_ref, harness: "codex", complete: true, extensions: [
      { kind: "skill", name: "alpha", status: "installed", description: "d", source: "/home/u/.codex/skills/alpha/SKILL.md" },
      { kind: "skill", name: "gamma", status: "installed", description: "g", source: "/home/u/.codex/skills/gamma" }] };
    if (name === "discover_projects") return { complete: false, projects: [
      { project_ref: "/home/u/agents-projects/agent-herder", source: "authorized_native_session" }, { project_ref: "/tmp/x", source: "authorized_native_session" }] };
    if (name === "goal_set") {
      items.push(args);
      item = args.state === "done" ? { ...item, state: "done", question: undefined, note: args.note } : { id: args.id, state: "open", question: args.question };
      return { changed: true, task: structuredClone(item) };
    }
    if (name === "goal_list") {
      if (!item || item.id !== args.id) throw Error("herder goal_list was refused: task_not_found");
      if (over.pollFailsOnce && item.question && reads === 1 && !pollFailed) {
        pollFailed = true;
        throw Error("source_unavailable");
      }
      // The owner answers in the inbox between two reads.
      if (over.answer && ++reads === 2) item = { id: item.id, state: "open", answered: { answer: over.answer }, note: `The owner's answer: ${over.answer} (asked: ${item.question.text})` };
      return { item: structuredClone(item) };
    }
    throw Error(`unexpected ${name}`);
  });
  return { saved, items, switches, slept, now: () => time, advance: (ms: number) => { time += ms; },
    request: () => JSON.parse(readFileSync(join(home, "request.json"), "utf8")), end: () => rmSync(home, { recursive: true, force: true }) };
}

test("the schedule is Sunday 10:00 Moscow and ships switched off", () => {
  expect(on).toEqual({ cron: "0 7 * * 0", enabled: false });
  expect(moscowDay(start)).toBe("2027-01-03");
  for (const at of ["1970-01-01T00:00:00.000Z", "2000-02-29T23:59:59.999Z", "2026-12-31T21:00:00.007Z", "2027-01-01T00:00:00.000Z", "2028-02-29T06:05:04.030Z", "2100-03-01T12:00:00.000Z"])
    expect(moscowDay(Date.parse(at))).toBe(new Date(Date.parse(at) + 10800000).toISOString().slice(0, 10));
});

test("the counting gets the skills of the harness, the projects and the kept skills that still count", async () => {
  const w = world();
  try {
    w.saved.set("kept", { old: start - day, fresh: start + day });
    await main({ source: "cron" });
    expect(w.request()).toEqual({ now: start, skills: [
      { name: "alpha", harness: "opencode", description: "d", source: "/home/u/.claude/plugins/pack/skills/alpha/SKILL.md", pack: "pack", enabled: true },
      { name: "beta", harness: "opencode", description: null, source: "/home/u/.agents/skills/beta", pack: null, enabled: false },
      { name: "alpha", harness: "codex", description: "d", source: "/home/u/.codex/skills/alpha/SKILL.md", pack: null, enabled: true },
      { name: "gamma", harness: "codex", description: "g", source: "/home/u/.codex/skills/gamma", pack: null, enabled: true }],
      projects: [{ name: "agent-herder", folder: "/home/u/agents-projects/agent-herder" }, { name: "x", folder: "/tmp/x" }], kept: { fresh: start + day } });
    expect(w.items).toEqual([]);
    expect(w.saved.get("last")).toEqual({ at: start, window: { from: start - 35 * day, to: start }, proposals: [], failed: [] });
  } finally { w.end(); }
});

test("nothing new asks nothing", async () => {
  const w = world({ report: report([proposal("a")]) });
  try {
    w.saved.set("seen", ["a"]);
    const result = await main({ source: "cron" });
    expect(result.asked).toBe(0);
    expect(w.items).toEqual([]);
    expect(w.switches).toEqual([]);
  } finally { w.end(); }
});

test("new proposals make exactly one question, and «Посмотрю сам» switches nothing", async () => {
  const w = world({ report: report([proposal("a"), proposal("b", { do: "project", project: "/home/u/p" })]), answer: options[1] });
  try {
    const result = await main({ source: "cron" });
    expect(result.asked).toBe(2);
    const asked = w.items.filter(one => one.question);
    expect(asked).toHaveLength(1);
    expect(asked[0]).toMatchObject({ topic: "agent-herder", me: "skill-review", id: "skill-review-2027-01-03", state: "open", gain: "owner",
      title: "Лишние скиллы: 2 предложения",
      question: { text: "За 35 дней нашлось 2 лишних скилла: выключить 1, оставить только в одном проекте 1 — сделать всё предложенное?", options } });
    expect(w.slept).toEqual([600000]);
    expect(w.items.filter(one => one.state === "done")).toEqual([expect.objectContaining({ id: "skill-review-2027-01-03", needsOwner: false,
      note: "Владелец посмотрит сам на странице «Скиллы», ничего не переключено." })]);
    expect(w.switches).toEqual([]);
    expect(w.saved.get("seen")).toEqual(["a", "b"]);
    expect(w.saved.get("pending")).toBeNull();
    expect(w.saved.get("last").proposals).toHaveLength(2);
  } finally { w.end(); }
});

test("«Сделать всё предложенное» switches every proposal and closes the item by name", async () => {
  const w = world({ report: report([proposal("a", { skills: ["a1", "a2"] }), proposal("b", { do: "project", project: "/home/u/agents-projects/agent-herder" }),
    proposal("c", { skills: ["c1"] })]), answer: options[0], refuse: { skill: "c1", code: "skill_state_not_effective" } });
  try {
    await main({ source: "cron" });
    expect(w.switches).toHaveLength(6);
    expect(w.switches.filter(one => one.args.instance_ref === "opencode-noticeplace-local").map(one => one.args)).toEqual([
      { instance_ref: "opencode-noticeplace-local", change: "disable", kind: "skill", names: ["a1", "a2"] },
      { instance_ref: "opencode-noticeplace-local", change: "project_only", kind: "skill", names: ["b-skill"], project: "/home/u/agents-projects/agent-herder" },
      { instance_ref: "opencode-noticeplace-local", change: "disable", kind: "skill", names: ["c1"] }]);
    expect(w.switches.filter(one => one.args.instance_ref !== "opencode-noticeplace-local").map(one => one.args.instance_ref))
      .toEqual(["codex-local", "codex-local", "codex-local"]);
    expect(w.items.at(-1)).toMatchObject({ state: "done",
      note: "Выключены: a1, a2\nОставлены только в своём проекте: b-skill (agent-herder)\nНе получилось: c1 (opencode-noticeplace-local)" });
  } finally { w.end(); }
});

test("a failed question read does not discard the pending question", async () => {
  const w = world({ report: report([proposal("a")]), pollFailsOnce: true, answer: options[0] });
  try {
    await main({ source: "cron" });
    expect(w.slept).toEqual([600000, 600000]);
    expect(w.items.filter(one => one.question)).toHaveLength(1);
    expect(w.items.at(-1)).toMatchObject({ state: "done", note: "Выключены: a-skill" });
  } finally { w.end(); }
});

test("one unavailable switch target does not prevent other changes", async () => {
  const w = world({ report: report([proposal("a"), proposal("b")]), switchUnavailable: "codex-local", answer: options[0] });
  try {
    await main({ source: "cron" });
    expect(w.switches.map(one => one.args.instance_ref)).toEqual(["opencode-noticeplace-local", "codex-local", "opencode-noticeplace-local", "codex-local"]);
    expect(w.items.at(-1)).toMatchObject({ state: "done",
      note: "Выключены: a-skill, b-skill\nНе получилось: a-skill (codex-local), b-skill (codex-local)" });
    expect(w.saved.get("seen")).toEqual([]);
  } finally { w.end(); }
});

test("«Не сейчас» closes the item and keeps the same proposals quiet for 30 days", async () => {
  const w = world({ report: report([proposal("a"), proposal("b")]), answer: options[2] });
  try {
    await main({ source: "cron" });
    expect(w.switches).toEqual([]);
    expect(w.items.at(-1)).toMatchObject({ state: "done", note: "Отложено на 30 дней, ничего не переключено." });
    expect(w.saved.get("quiet")).toEqual({ a: w.now() + 30 * day, b: w.now() + 30 * day });
    expect(w.saved.get("seen")).toBeUndefined();
    w.advance(7 * day);
    await main({ source: "cron" });
    expect(w.items.filter(one => one.question)).toHaveLength(1);
    expect(w.saved.get("last").proposals).toHaveLength(2);
    w.advance(24 * day);
    await main({ source: "cron" });
    expect(w.request().kept).toEqual({});
    expect(w.items.filter(one => one.question)).toHaveLength(2);
  } finally { w.end(); }
});

test("without an answer the item is closed after 7 days and nothing is switched", async () => {
  const w = world({ report: report([proposal("a")]) });
  try {
    await main({ source: "cron" });
    expect(w.slept).toHaveLength(7 * 24 * 6);
    expect(w.switches).toEqual([]);
    expect(w.items.at(-1)).toMatchObject({ state: "done", note: "Ответа не было 7 дней, ничего не переключено. Предложения остались на странице «Скиллы»." });
    expect(w.saved.get("last").proposals).toHaveLength(1);
  } finally { w.end(); }
});

test("a restart after half of the switches finishes the rest", async () => {
  const w = world({ report: report([proposal("a"), proposal("b"), proposal("c")]), answer: options[0], breakAt: 2 });
  try {
    await expect(main({ source: "cron" })).rejects.toThrow("herder stopped");
    expect(w.saved.get("pending")).toMatchObject({ id: "skill-review-2027-01-03" });
    expect(w.items.filter(one => one.state === "done")).toEqual([]);
    await main({ source: "cron" });
    expect(w.switches.filter(one => one.args.instance_ref === "opencode-noticeplace-local").map(one => one.args.names)).toEqual([["a-skill"], ["b-skill"], ["b-skill"], ["c-skill"]]);
    expect(w.items.filter(one => one.question)).toHaveLength(1);
    expect(w.items.at(-1).note).toBe("Выключены: a-skill, c-skill\nУже так: b-skill");
    expect(w.saved.get("pending")).toBeNull();
  } finally { w.end(); }
});

test("a question that never reached the list is asked again", async () => {
  const w = world({ report: report([proposal("a")]), answer: options[1] });
  try {
    w.saved.set("pending", { id: "skill-review-2026-12-27", proposals: [proposal("a")], until: start });
    await main({ source: "cron" });
    expect(w.items.filter(one => one.question).map(one => one.id)).toEqual(["skill-review-2027-01-03"]);
    expect(w.saved.get("seen")).toEqual(["a"]);
    expect(w.saved.get("pending")).toBeNull();
  } finally { w.end(); }
});

// A missing list or harness narrows the review, so the owner is still asked; without the projects or the counting nothing is asked.
test.each([
  ["discover_instances", ["discover_instances: herder discover_instances was refused: source_unavailable"], 0],
  ["discover_projects", ["discover_projects: herder discover_projects was refused: source_unavailable"], 0],
  ["extension_list", ["extension_list opencode-noticeplace-local: herder extension_list was refused: source_unavailable",
    "extension_list codex-local: herder extension_list was refused: source_unavailable"], 0],
])("a failed %s is named", async (source, failed, questions) => {
  const w = world({ report: report([proposal("a")]), fail: source, answer: options[1] });
  try {
    const result = await main({ source: "cron" });
    expect(result.failed).toEqual(failed);
    expect(w.saved.get("last").failed).toEqual(failed);
    expect(w.items.filter(one => one.question)).toHaveLength(questions);
    expect(w.switches).toEqual([]);
  } finally { w.end(); }
});

test("a harness whose chats were not read is named", async () => {
  const w = world({ report: report([proposal("a")], { opencode: 2, codex: 0, skippedReviews: 0, failed: ["codex"] }), answer: options[1] });
  try {
    const result = await main({ source: "cron" });
    expect(result.failed).toEqual(["codex"]);
    expect(w.saved.get("last").failed).toEqual(["codex"]);
    expect(w.items.filter(one => one.question)).toHaveLength(1);
    expect(w.switches).toEqual([]);
  } finally { w.end(); }
});

test("a counting that fails is named", async () => {
  const w = world({ broken: true });
  try {
    const result = await main({ source: "cron" });
    expect(result.failed).toEqual(["count: exit 1: boom"]);
    expect(w.items).toEqual([]);
  } finally { w.end(); }
});

test("the approved snapshot resumes even when instance discovery is temporarily unavailable", async () => {
  const id = "skill-review-2026-12-27";
  const w = world({ fail: "discover_instances", item: { id, state: "open", answered: { answer: options[0] } } });
  try {
    w.saved.set("pending", { id, proposals: [proposal("a")], until: start, instances: ["opencode-noticeplace-local"], outcomes: [] });
    const result = await main({ source: "cron" });
    expect(w.switches.map(one => one.args.instance_ref)).toEqual(["opencode-noticeplace-local"]);
    expect(w.items.at(-1)).toMatchObject({ state: "done", id, note: "Выключены: a-skill" });
    expect(w.saved.get("pending")).toBeNull();
    expect(result.failed[0]).toContain("discover_instances");
  } finally { w.end(); }
});

test("a run from the page asks nothing", async () => {
  const w = world({ report: report([proposal("a")]), item: { id: "another-run", state: "open", answered: { answer: options[0] } } });
  try {
    w.saved.set("pending", { id: "another-run", proposals: [proposal("a")], until: start + day, instances: ["codex-local"], outcomes: [] });
    const result = await main({});
    expect(result.asked).toBe(0);
    expect(w.items).toEqual([]);
    expect(w.saved.get("last").proposals).toHaveLength(1);
    expect(w.switches).toEqual([]);
  } finally { w.end(); }
});

test("pure pieces", () => {
  expect([packOf("/h/.claude/plugins/pack/skills/x/SKILL.md"), packOf("/h/.claude/plugins/pack/2.1.0/skills/x"), packOf("/h/.agents/skills/x"), packOf("/h/skills/x"), packOf(null)])
    .toEqual(["pack", "pack", null, null, null]);
  expect(skillsOf({ harness: "codex", extensions: [{ kind: "mcp", name: "m" }, { kind: "skill", name: "s", status: "disabled" }] }))
    .toEqual([{ name: "s", harness: "codex", description: null, source: null, pack: null, enabled: false }]);
  expect(projectsOf({ projects: [{ project_ref: "relative" }, { project_ref: "/h/p/" }] })).toEqual([{ name: "p", folder: "/h/p/" }]);
  expect(unseen([proposal("a"), proposal("b")], ["a"]).map(one => one.id)).toEqual(["b"]);
  const local = [{ instance_ref: "opencode-noticeplace-local", harness: "opencode", node_ref: "server" },
    { instance_ref: "local-codex", harness: "codex", node_ref: "server" }];
  expect(countedInstances([...local, { harness: "codex", node_ref: "other" }, { harness: "chatgpt", node_ref: "server" }, {}])).toEqual(local);
  expect(countedInstances([])).toEqual([]);
  expect([title([proposal("a")]), title([proposal("a"), proposal("b")]), title([proposal("a"), proposal("b"), proposal("c"), proposal("d"), proposal("e")])])
    .toEqual(["Лишние скиллы: 1 предложение", "Лишние скиллы: 2 предложения", "Лишние скиллы: 5 предложений"]);
  expect(questionText([proposal("a"), proposal("b", { do: "project", project: "/h/p" })])).toBe("За 35 дней нашлось 2 лишних скилла: выключить 1, оставить только в одном проекте 1 — сделать всё предложенное?");
  expect(questionText([proposal("a", { skills: ["x", "y", "z"] })])).toBe("За 35 дней нашлось 3 лишних скилла: выключить 3 — сделать всё предложенное?");
  expect(itemText([proposal("a")])).toContain("Без ответа владельца");
  expect(answerOf({ answered: { answer: " Не сейчас " } })).toBe("Не сейчас");
  expect(answerOf({ note: "The owner's answer: Сделать всё предложенное (asked: За 35 дней нашлось 1 лишний скилл: выключить 1 — сделать всё предложенное?)" })).toBe("");
  expect([waiting({ question: { text: "?" } }), waiting({ question: { text: "?" }, answered: { answer: "Не сейчас" } }), waiting({ note: "The coordinator settled it" })]).toEqual([true, false, false]);
  for (const [row, said] of [[{ changed: true }, "done"], [{ changed: false }, "same"], [{ code: "not_present", changed: false }, "none"],
    [{ error: "project_skill_edited_copy_kept", changed: true }, "failed"], [{ outcome: "not_confirmed", changed: true }, "failed"], [{ effect: "pending", code: "retry_same_state" }, "failed"]] as [any, string][])
    expect(receipt(row)).toBe(said);
  expect(applied(proposal("a"), { instances: [{ error: "source_unavailable" }] }).failed).toEqual([["a-skill", "source_unavailable"]]);
  expect(applied(proposal("a"), { instances: [
    { instance_ref: "ok", results: [{ name: "a-skill", changed: true }] },
    { instance_ref: "offline", error: "source_unavailable" },
  ])).toMatchObject({ done: ["a-skill"], failed: [["a-skill", "source_unavailable"]] });
  expect(applied(proposal("a"), { instances: [{ code: "invalid_instance", effect: "none" }] }).failed).toEqual([["a-skill", "invalid_instance"]]);
  expect(applied(proposal("a"), { instances: [{ results: [{ name: "a-skill", code: "not_present", changed: false }] }] }).same).toEqual(["a-skill"]);
  expect(summary([])).toBe("Ничего не изменилось: всё уже было так.");
});

// The lookup itself, without a stand: a worker binary named as in a release runs the script, which finds herder-http beside it.
test.skipIf(process.platform !== "linux")("the counting runs the herder-http that lies next to the worker", () => {
  const home = mkdtempSync(join(root, "skill-review-worker-"));
  try {
    const worker = join(home, "herder_process_worker");
    copyFileSync(execFileSync("bash", ["-c", "command -v bash"], { encoding: "utf8" }).trim(), worker);
    writeFileSync(join(home, "herder-http"), `#!/bin/sh\ncat > "${join(home, "request.json")}"\necho '{"window":{"from":1,"to":2},"read":{"failed":[]},"proposals":[],"kept":[]}'\n`);
    chmodSync(join(home, "herder-http"), 0o755);
    // Two commands, so the worker stays the parent of the script's own bash.
    const r = spawnSync(worker, ["-c", `bash -c "$1" skill-review 35 ""; exit $?`, "_", tool], { input: '{"now":1}', encoding: "utf8" });
    expect(r.stderr).toBe("");
    expect(r.status).toBe(0);
    expect(JSON.parse(r.stdout).window).toEqual({ from: 1, to: 2 });
    expect(readFileSync(join(home, "request.json"), "utf8")).toBe('{"now":1}');
  } finally { rmSync(home, { recursive: true, force: true }); }
});
