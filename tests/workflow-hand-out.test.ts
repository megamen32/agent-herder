import { afterEach, beforeEach, expect, test, vi } from "vitest";
import main, { advance, isoTime, afterLook, currentPlaces, deadRunNote, failure, keptPlaces, parts, quotaAnswer, verdict } from "../crates/herder/workflows/hand-out.js";

afterEach(() => vi.unstubAllGlobals());
beforeEach(() => {
  vi.stubGlobal("log", async () => {});
  vi.stubGlobal("now", async () => 0);
});

const pr = "https://github.com/team/project/pull/8";
const done = { outcome: "done", result: "pushed", pr };
const minutes = 60000;
const wait = { deadlineMs: 100 * minutes, delayMs: 5 * minutes, errors: 0 };
test.each([
  [{}, { nowMs: 1, state: "MERGED" }, { note: "The PR is merged." }],
  [{}, { nowMs: 1, state: "CLOSED" }, { note: "The PR was closed without a merge." }],
  [{}, { nowMs: 1, state: "OPEN" }, { ...wait, delayMs: 10 * minutes }],
  [{ delayMs: 10 * minutes, errors: 2 }, { nowMs: 1, state: "OPEN" }, { ...wait, delayMs: 15 * minutes }],
  [{}, { nowMs: 1, error: "offline" }, { ...wait, errors: 1, delayMs: 10 * minutes }],
  [{ errors: 2 }, { nowMs: 1, error: "HTTP 403" }, { note: "The PR could not be read, so nobody knows whether it is merged: HTTP 403" }],
  [{}, { nowMs: wait.deadlineMs, state: "OPEN" }, { note: "The PR is not merged after three days: begin from its branch." }],
  [{}, { nowMs: wait.deadlineMs, state: "MERGED" }, { note: "The PR is merged." }],
] as [Partial<typeof wait>, any, any][])("how the wait for the merge goes on %#", (over, look, expected) => {
  expect(afterLook({ ...wait, ...over }, look)).toEqual(expected);
});

const empty = { state: "OPEN", conflict: false, base: "main", checks: { passed: 0, failed: [], pending: [] } };
const bad = { ...empty, checks: { ...empty.checks, failed: [{ name: "build", detailsUrl: "https://example.org/build" }] } };
const good = { ...empty, checks: { ...empty.checks, passed: 1 } };
const neutral = { ...empty, checks: { ...empty.checks, passed: 0, failed: [], pending: [] } };
const failingCheck = "build: https://example.org/build";
const day = 24 * 3600000;
const base = { deadlineMs: day, delayMs: 300000, errors: 0, repairs: 0, base: `pushed\n${pr}\n` };
test.each([
  [{}, { kind: "woke", nowMs: 600000 }, { move: "read", next: base }],
  [{}, { kind: "woke", nowMs: 5400000 }, { move: "read", next: base }],
  [{}, { kind: "woke", nowMs: day }, { move: "read", next: { ...base, last: true } }],
  [{ last: true }, { kind: "read", pull: { ...empty, checks: { ...empty.checks, pending: ["lint"] } } }, { move: "finish", outcome: "not_done", result: `pushed\n${pr}\nthe checks never finished: still pending after 24 hours` }],
  [{ last: true }, { kind: "read", pull: empty }, { move: "finish", outcome: "done", result: `pushed\n${pr}\nno checks run on this PR` }],
  [{ last: true }, { kind: "read", pull: { ...empty, conflict: null } }, { move: "finish", outcome: "not_done", result: `pushed\n${pr}\nthe checks never finished: still pending after 24 hours` }],
  [{ last: true }, { kind: "read", error: "offline" }, { move: "finish", outcome: "not_done", result: `pushed\n${pr}\nthe checks never finished: still pending after 24 hours` }],
  [{ last: true }, { kind: "read", pull: good }, { move: "finish", outcome: "done", result: `pushed\n${pr}\nall checks green` }],
  [{ last: true }, { kind: "read", pull: { ...empty, state: "MERGED" } }, { move: "finish", outcome: "done", result: `pushed\n${pr}\nall checks green` }],
  [{ last: true }, { kind: "read", pull: { ...empty, state: "CLOSED" } }, { move: "finish", outcome: "done", result: `pushed\n${pr}\nthe PR was closed` }],
  [{ last: true }, { kind: "read", pull: bad }, { move: "finish", outcome: "not_done", result: `pushed\n${pr}\nFailed checks:\n${failingCheck}` }],
  [{ last: true }, { kind: "read", pull: { ...good, conflict: true, base: "main" } }, { move: "finish", outcome: "not_done", result: `pushed\n${pr}\nPR conflicts with main` }],
  [{}, { kind: "read", error: "not found" }, { move: "sleep", next: { ...base, errors: 1, delayMs: 180000 } }],
  [{ errors: 2 }, { kind: "read", error: "HTTP 403" }, { move: "finish", outcome: "done", result: `pushed\n${pr}\nchecks were not followed: HTTP 403` }],
  [{}, { kind: "read", pull: empty }, { move: "sleep", next: { ...base, plain: 1, delayMs: 180000 } }],
  [{ delayMs: 2400000 }, { kind: "read", pull: empty }, { move: "sleep", next: { ...base, plain: 1, delayMs: 180000 } }],
  [{ delayMs: 3600000 }, { kind: "read", pull: empty }, { move: "sleep", next: { ...base, plain: 1, delayMs: 180000 } }],
  [{}, { kind: "read", pull: { ...bad, state: "MERGED" } }, { move: "finish", outcome: "done", result: `pushed\n${pr}\nall checks green` }],
  [{}, { kind: "read", pull: { ...empty, state: "CLOSED" } }, { move: "finish", outcome: "done", result: `pushed\n${pr}\nthe PR was closed` }],
  [{}, { kind: "read", pull: bad }, { move: "repair", note: failingCheck, next: base }],
  [{}, { kind: "read", pull: { ...empty, conflict: true, base: "main" } }, { move: "repair", note: "The PR conflicts with main: merge origin/main into the branch, keep both sides, push", next: base }],
  [{}, { kind: "read", pull: { ...good, conflict: true, base: "main" } }, { move: "repair", note: "The PR conflicts with main: merge origin/main into the branch, keep both sides, push", next: base }],
  [{ plain: 1 }, { kind: "read", pull: { ...empty, conflict: null, base: "main" } }, { move: "sleep", next: { ...base, errors: 0, delayMs: 180000 } }],
  [{ repairs: 2 }, { kind: "read", pull: { ...empty, conflict: true, base: "main" } }, { move: "finish", outcome: "not_done", result: `pushed\n${pr}\nPR conflicts with main` }],
  [{}, { kind: "read", pull: { ...neutral, conflict: true, base: "main" } }, { move: "repair", note: "The PR conflicts with main: merge origin/main into the branch, keep both sides, push", next: base }],
  [{}, { kind: "read", pull: neutral }, { move: "sleep", next: { ...base, plain: 1, delayMs: 180000 } }],
  [{}, { kind: "read", pull: { ...neutral, checks: { ...neutral.checks, passed: 1 } } }, { move: "finish", outcome: "done", result: `pushed\n${pr}\nall checks green` }],
  [{ repairs: 2 }, { kind: "read", pull: bad }, { move: "finish", outcome: "not_done", result: `pushed\n${pr}\nFailed checks:\n${failingCheck}` }],
  [{}, { kind: "repaired", outcome: "not_done", result: "tests fail" }, { move: "finish", outcome: "not_done", result: "tests fail" }],
  [{}, { kind: "repaired", outcome: "done", result: "again" }, { move: "sleep", next: { ...base, repairs: 1, delayMs: 180000 } }],
] as [Partial<typeof base> & { plain?: number; last?: boolean }, any, any][])("what the follower decides %#", (over, seen, expected) => {
  expect(advance({ ...base, ...over }, seen)).toEqual(expected);
});
/** An item whose worker answers with a PR; `looks` are the states GitHub shows. */
async function follow(looks: unknown[], awaited: boolean, answers: any[] = [done]) {
  let time = 0;
  vi.stubGlobal("now", async () => time);
  const sleep = vi.fn(async (ms: number) => { time += ms; });
  const git = vi.fn(async () => {
    const look = looks.shift();
    if (look instanceof Error) throw look;
    return look;
  });
  vi.stubGlobal("sleep", sleep);
  vi.stubGlobal("git", git);
  const { sets, asked } = await run(["a"], answers, undefined, [], {}, { awaited });
  return { answer: sets[sets.length - 1].answer, asked, sleep, git, sets };
}

// Owner, 30.12: a worker is finished once its PR is pushed; what breaks later goes to a fresh one.
test("a pushed PR ends the item at once, whatever its checks say", async () => {
  const { answer, asked, git, sleep } = await follow([], false);
  expect([asked.length, git.mock.calls.length, sleep.mock.calls.length]).toEqual([1, 0, 0]);
  expect(answer).toEqual({ outcome: "done", result: `pushed\n${pr}`, again: 0 });
});

// PR 1955 was handed in with "tests are left to GitHub" and did not compile.
const checks = (passed: number, failed: string[] = [], pending: string[] = []) =>
  ({ state: "OPEN", conflict: false, checks: { passed, failed: failed.map(name => ({ name, detailsUrl: "https://x/1" })), pending } });
test.each([
  ["tests", [], 0, "done", ""],
  ["no_code", [], 0, "done", ""],
  ["nothing", [checks(0, [], ["fast"]), checks(2)], 1, "done", "marked ready"],
  ["nothing", [checks(0, ["fast"]), checks(0, ["fast"])], 0, "broken", "fast: https://x/1"],
  ["nothing", [checks(0), checks(0)], 0, "unchecked", "no answer"],
])("a PR of which %s ran, %#", async (checked, looks, readied, outcome, note) => {
  const exec = vi.fn(async () => ({ exitCode: 0, stderr: "", stdout: "" }));
  vi.stubGlobal("exec", exec);
  const { answer, asked, sets } = await follow([...looks], false, [{ ...done, checked }]);
  expect([answer.outcome, exec.mock.calls.length, asked.length]).toEqual([outcome, readied, 1]);
  expect(answer.result).toContain(note);
  // While GitHub compiles, the item takes no place of the hand-out.
  expect(sets.some(set => set.state === "open" && set.assignee === "" && set.due)).toBe(checked === "nothing");
});

test("a draft with no checks releases the item after one confirming read", async () => {
  const { answer, asked, git, sleep } = await follow([checks(0), checks(0)], false, [{ ...done, checked: "nothing" }]);
  expect(git).toHaveBeenCalledTimes(2);
  expect(sleep.mock.calls.map(([ms]) => ms / minutes)).toEqual([5, 10]);
  expect(asked).toHaveLength(1);
  expect(answer).toMatchObject({ outcome: "unchecked", result: expect.stringContaining("no answer") });
});

test("an item that others wait for ends with the merge, without a model", async () => {
  const open = { state: "OPEN" };
  const { answer, asked, git, sleep } = await follow([open, new Error("offline"), open, { state: "MERGED" }], true);
  expect(asked).toHaveLength(1);
  expect(git).toHaveBeenCalledWith({ op: "pull", url: pr });
  expect(sleep.mock.calls.map(([ms]) => ms / minutes)).toEqual([5, 10, 15, 15]);
  expect(answer).toEqual({ outcome: "done", result: `pushed\n${pr}\nThe PR is merged.`, again: 0 });
});

test("a PR nobody merges frees the waiting items after three days", async () => {
  const { answer } = await follow(Array(400).fill({ state: "OPEN" }), true);
  expect(answer).toMatchObject({ outcome: "done", result: expect.stringContaining("not merged after three days") });
});

test("without a PR the original answer passes straight through", async () => {
  const answer = { outcome: "done", result: "checked" };
  expect((await run(["a"], [answer])).sets[1].answer).toEqual({ ...answer, again: 0 });
});

test("an item goes up the steps from the same beginning until one solves it", async () => {
  const place = (model: string) => ({ instance: "i", model });
  const over = { route: ["low", "max", "big"].map(place), steps: [[place("low")], [place("max")]] };
  const no = { outcome: "not_done", result: "stuck on X" }, yes = { outcome: "done", result: "ok" };
  for (const [answers, models] of [
    [[no, yes], ["low", "max"]],
    [[no, no, yes], ["low", "max", "big"]],
  ] as const) {
    const { asked, sets } = await run(["a"], [...answers], undefined, [], {}, over);
    expect(asked.map(a => a.route.map((p: any) => p.model).join())).toEqual(models);
    expect(asked[0].prompt).toMatch(/^do a\n\nYou already run/);
    expect(asked[1].prompt).toMatch(/Begin anew/);
    expect(asked.some(a => a.prompt.includes("stuck on X"))).toBe(false);
    expect(sets.at(-1).answer.outcome).toBe("done");
  }
});

test("a native incident takes the rated route once and returns the first report with its exact session", async () => {
  const place = (model: string) => ({ instance: "i", model });
  const result = JSON.stringify({ outcome: "not_done", summary: "Проверка не прошла.", options: [] });
  const named: Array<{ name: string; route: any[]; onlyUnsent: boolean }> = [];
  vi.stubGlobal("step", async (name: string, f: (ops: unknown) => Promise<unknown>) => f({
    ask: async (_: string, { route, onlyUnsent }: any) => {
      named.push({ name, route, onlyUnsent });
      return { outcome: "not_done", result };
    },
  }));
  const statuses = { "1": { named_ask_sessions: { "native-incident": "oc:repair" } } };
  const over = { native_only: true, route: [place("rated"), place("next")], steps: [[place("rated")]] };
  const { asked, sets } = await run(["incident"], [], undefined, [], statuses, over);
  expect(asked).toEqual([]);
  expect(named).toEqual([{ name: "native-incident", onlyUnsent: true, route: [
    { ...place("rated"), cwd: "/srv/p", retries: 2 },
    { ...place("next"), cwd: "/srv/p", retries: 2 },
  ] }]);
  expect(sets.at(-1)).toMatchObject({ answer: { outcome: "not_done", result, again: 0 }, session: "oc:repair" });
});

test.each([
  ["MERGED", 0, 1, 0, "green"], ["OPEN", 3, 0, 0, "green"], ["OPEN", 3, 1, 1, "red"],
  ["OPEN", 3, 0, 1, undefined], ["OPEN", 0, 0, 0, undefined], ["CLOSED", 0, 0, 0, "red"],
] as const)("the checks of a %s PR with %i passed, %i failed, %i pending say %s", (state, passed, failed, pending, said) => {
  const list = (n: number) => Array.from({ length: n }, () => ({ name: "x", detailsUrl: null }));
  expect(verdict({ state, checks: { passed, failed: list(failed), pending: list(pending).map(c => c.name) } })).toBe(said);
});

test("a planner's refusal is recorded without an immediate retry", async () => {
  const { asked, sets } = await run(["direction"], [{ outcome: "not_done", result: "missing reading" }], undefined, [], {}, { planner: true });
  expect(asked).toHaveLength(1);
  expect(sets[1].answer.outcome).toBe("not_done");
});
type RunOptions = Record<string, unknown> & { routeReads?: (Record<string, unknown> | Error)[] };

/** Runs the workflow on one topic; `answers` are what the models say, an Error is an ask that failed. */
async function run(ids: string[], answers: Array<Record<string, string> | Error>, heldBy?: string, holders: any[] = [], statuses: Record<string, any> = {}, { routeReads, ...over }: RunOptions = {}) {
  const sets: any[] = [];
  const asked: any[] = [];
  const start = ids.map((id) => ({ id, planner: false, topic: "p", me: "herder-hands-1", prompt: `do ${id}`, route: [{ instance: "oc", model: "glm" }], folder: "/srv/p", ...over }));
  vi.stubGlobal("retry", (_: number, fn: (attempt: number) => unknown) => fn(1));
  vi.stubGlobal("herder", async (tool: string, args: any) => {
    if (tool === "goal_list") return { start, held: holders };
    if (tool === "workflow_status") {
      const status = statuses[args.run_id];
      if (status instanceof Error) throw status;
      return { run: status };
    }
    sets.push(args);
    if (tool === "goal_set" && args.state === "active" && asked.length) {
      const current = routeReads?.shift();
      if (current instanceof Error) throw current;
      if (current) return current;
    }
    return { heldBy: heldBy ?? null };
  });
  vi.stubGlobal("ask", async (prompt: string, options: any) => {
    asked.push({ prompt, route: options.route, releaseLongQuota: options.releaseLongQuota });
    const answer = answers.shift();
    if (answer instanceof Error) throw answer;
    return answer;
  });
  return { result: await main(), sets, asked };
}

const place = (instance: string, model = "glm") => ({ instance, model });
const atRoute = (...route: Parameters<typeof currentPlaces>[0]) => ({ task: { state: "active", route } });

test("currentPlaces keeps old order and account choices, ignoring mail and new models", () => {
  const a = place("a"), b = place("b"), old = place("old", "gpt");
  const chat = { instance: "chat" }, moved = place("new", "gpt");
  expect(currentPlaces([a, old, chat, b, place("gone", "missing")], atRoute(
    { members: ["dot"] }, b, moved, chat, a, place("extra", "unrequested"),
  ))).toEqual([a, moved, chat, b]);
  expect(currentPlaces([a, b], atRoute(b, place("new")))).toEqual([place("new"), b]);
  expect(currentPlaces([a, b], atRoute(b, place("new"), place("other")))).toEqual([b]);
});

test("currentPlaces keeps the previous places when there is no usable route", () => {
  const old = [place("old")];
  for (const receipt of [{}, { ...atRoute(place("new")), heldBy: "someone" }, atRoute(), atRoute(place("other", "different"))]) {
    expect(currentPlaces(old, receipt)).toBe(old);
  }
});

test.each([
  ["uses the new instance after a move", atRoute(place("fast-agent-local")), "fast-agent-local"],
  ["keeps the previous instance when the read fails", new Error("route read failed"), "old"],
] as const)("a follow-up ask %s", async (_case, receipt, expected) => {
  const { asked, sets } = await run(["a"], [{ outcome: "not_done", result: "first" }, { outcome: "done", result: "fixed" }], undefined, [], {}, {
    route: [place("old")], routeReads: [receipt],
  });
  expect(asked.map(one => one.route[0].instance)).toEqual(["old", expected]);
  const take = { topic: "p", me: "herder-hands-1", id: "a", state: "active" };
  expect(sets.slice(0, -1)).toEqual([take, take]);
});

test("a failed hand-out names what every tried place answered", () => {
  const error = (tried?: string[]) => Object.assign(new Error("last"), { tried });
  expect(failure(error())).toBe("Error: last");
  expect(failure(error(["i/a: last"]))).toBe("Error: last\nPlaces tried:\n- i/a: last");
  expect(failure(error(["i/a: refused", "i/b: last"]))).toBe("Error: last\nPlaces tried:\n- i/a: refused\n- i/b: last");
});

test("next pass reopens only a failed hand-out run and records its error and PR", async () => {
  const held = [
    { topic: "p", id: "dead", me: "herder-hands-dead-run", run_id: "dead-run" },
    { topic: "p", id: "live", me: "herder-hands-live-run", run_id: "live-run" },
    { topic: "p", id: "person", me: "owner", run_id: "someone" },
  ];
  const { sets } = await run([], [], undefined, held, {
    "dead-run": { state: "failed", error: "workflow read broke", result: "https://github.com/team/project/pull/8" },
    "live-run": { state: "running" },
  });
  expect(sets).toEqual([{
    topic: "p", id: "dead", me: "herder-hands-dead-run", state: "open",
    note: "Hand-out run dead-run ended failed: workflow read broke; PR https://github.com/team/project/pull/8",
  }]);
});

test("an unknown holder status does not stop the pass or release that item", async () => {
  const order: string[] = [];
  vi.stubGlobal("retry", (_: number, fn: (attempt: number) => unknown) => fn(1));
  vi.stubGlobal("herder", async (tool: string, args: any) => {
    if (tool === "goal_list") return { start: [{ id: "new", topic: "p", me: "herder-hands-current", prompt: "do new", route: [{ instance: "oc", model: "glm" }], folder: "/srv/p" }], held: [
      { topic: "p", id: "unknown", me: "herder-hands-no-record", run_id: "no-record" },
      { topic: "p", id: "dead", me: "herder-hands-dead", run_id: "dead" },
    ] };
    if (tool === "goal_set") { order.push(`set:${args.id}:${args.state}`); return { heldBy: null }; }
    if (tool === "workflow_status") {
      order.push(`status:${args.run_id}`);
      if (args.run_id === "no-record") throw new Error("unknown run id");
      return { run: { state: "failed", error: "worker stopped" } };
    }
    throw new Error(`unexpected ${tool}`);
  });
  vi.stubGlobal("ask", async () => ({ outcome: "done", result: "finished" }));
  await main();
  expect(order).toEqual(["set:new:active", "status:no-record", "status:dead", "set:dead:open", "set:new:undefined"]);
});

test("an item is taken, tried twice in its folder and answered", async () => {
  const { result, sets, asked } = await run(["a"], [{ outcome: "not_done", result: "tests fail" }, { outcome: "done", result: "PR 8" }]);
  expect(result).toMatchObject([{ id: "a", outcome: "done" }]);
  expect(asked[0].route).toEqual([{ instance: "oc", model: "glm", cwd: "/srv/p", retries: 2 }]);
  expect(asked[1].prompt).toContain("tests fail");
  expect(sets).toEqual([
    { topic: "p", me: "herder-hands-1", id: "a", state: "active" },
    { topic: "p", me: "herder-hands-1", id: "a", state: "active" },
    { topic: "p", me: "herder-hands-1", id: "a", answer: { outcome: "done", result: "PR 8", again: 1 } },
  ]);
});

test("an item that only waits is put off for hours, not tried again at once", async () => {
  vi.stubGlobal("now", async () => Date.parse("2026-12-30T10:00:00Z"));
  const { result, sets, asked } = await run(["a"], [{ outcome: "waits", result: "PR 8 waits for its checks" }]);
  expect(result).toEqual([{ id: "a", outcome: "waits" }]);
  expect(asked).toHaveLength(1);
  expect(asked[0].prompt).toContain("outcome waits");
  expect(sets[1]).toEqual({ topic: "p", me: "herder-hands-1", id: "a", state: "open", assignee: "",
    due: "2026-12-30T16:00:00Z", note: "Waits, nothing to do until then: PR 8 waits for its checks" });
});

test("a GPT cyber_policy refusal moves the item at once to the places that are not GPT", async () => {
  const route = [{ instance: "oc", model: "openai/luna" }, { instance: "codex-maha", model: "luna" }, { instance: "oc", model: "zai/glm" }];
  const away = [{ instance: "oc", model: "zai/glm" }];
  const refusal = new Error(`Codex turn reported an error: {"class":"cyber_policy","message":"flagged"}`);
  const { sets, asked } = await run(["a"], [refusal, { outcome: "done", result: "fixed" }], undefined, [], {}, {
    route, away, routeReads: [atRoute(...route.slice(0, 2), place("fast-agent-local", "zai/glm"))],
  });
  expect(asked.map(a => a.route.map((p: any) => p.model))).toEqual([["openai/luna", "luna", "zai/glm"], ["zai/glm"]]);
  expect(asked[1].route[0].instance).toBe("fast-agent-local");
  expect(asked[1].prompt).toContain("cyber_policy");
  expect(sets.at(-1)?.answer).toEqual({ outcome: "done", result: "fixed", again: 1, gptRefused: true });
});

test("the free router keeps security away from GPT and leaves plain work on GPT", async () => {
  const starts = [
    { id: "security", topic: "p", me: "herder-hands-1", prompt: "do security", route: [{ instance: "gpt", model: "gpt" }, { instance: "oc", model: "glm" }], folder: "/srv/p", router: { models: [{ instance: "free", model: "judge" }], prompt: "security?", by: "Free" } },
    { id: "plain", topic: "p", me: "herder-hands-2", prompt: "do plain", route: [{ instance: "gpt", model: "side/gpt" }, { instance: "gpt", model: "gpt" }, { instance: "oc", model: "glm" }], folder: "/srv/p", router: { models: [{ instance: "free", model: "judge" }], prompt: "plain?", by: "Free" } },
  ];
  const asked: any[] = [];
  const sets: any[] = [];
  vi.stubGlobal("retry", (_: number, fn: (attempt: number) => unknown) => fn(1));
  vi.stubGlobal("herder", async (tool: string, args: any) => {
    if (tool === "goal_list") return { start: starts, held: [] };
    if (tool === "goal_set") {
      sets.push(args);
      return args.kindAnswer ? { heldBy: null, task: { kind: "security", route: args.id === "security" ? [starts[0].route[1]] : [starts[1].route[1], starts[1].route[0], starts[1].route[2]] } } : { heldBy: null };
    }
    throw new Error(`unexpected ${tool}`);
  });
  vi.stubGlobal("ask", async (prompt: string, options: any) => {
    asked.push({ prompt, route: options.route });
    return prompt === "security?" ? { kind: "security", reason: "access and keys" } : prompt === "plain?" ? { kind: "none", reason: "ordinary work" } : { outcome: "done", result: "fixed" };
  });
  await main();
  const worker = asked.filter((call) => call.prompt !== "security?" && call.prompt !== "plain?");
  // The start chose the account by its limits; the answer to the kind does not know them.
  expect(worker.map((call) => call.route.map((place: any) => place.model))).toEqual([["glm"], ["side/gpt", "gpt", "glm"]]);
  expect(sets.filter((set) => set.kindAnswer).map((set) => set.kindBy)).toEqual(["Free", "Free"]);
});

test("a silent free router fails open and a saved kind is judged only once", async () => {
  const start = { id: "a", topic: "p", me: "herder-hands-1", prompt: "do a", route: [{ instance: "gpt", model: "gpt" }], folder: "/srv/p", router: { models: [{ instance: "free", model: "judge" }], prompt: "judge", by: "Free" } };
  let pass = 0;
  let judgeCalls = 0;
  const workerRoutes: any[] = [];
  vi.stubGlobal("retry", (_: number, fn: (attempt: number) => unknown) => fn(1));
  vi.stubGlobal("herder", async (tool: string, args: any) => {
    if (tool === "goal_list") return { start: [{ ...start, router: pass === 0 ? start.router : undefined }], held: [] };
    if (tool === "goal_set") return { heldBy: null, task: { route: start.route } };
    throw new Error(`unexpected ${tool}`);
  });
  vi.stubGlobal("ask", async (_prompt: string, options: any) => {
    if (options.schema.required.includes("kind")) { judgeCalls += 1; throw new Error("free judge offline"); }
    workerRoutes.push(options.route);
    return { outcome: "done", result: "fixed" };
  });
  await main();
  pass = 1;
  await main();
  expect(judgeCalls).toBe(1);
  expect(workerRoutes).toHaveLength(2);
  expect(workerRoutes[0][0].model).toBe("gpt");
  expect(workerRoutes[1][0].model).toBe("gpt");
});

test("a refused item with no place but GPT waits and is not asked on GPT again", async () => {
  const route = [{ instance: "oc", model: "openai/luna" }, { instance: "codex-maha", model: "luna" }];
  const refusal = new Error("workflow ask failed: code cyber_policy");
  const { sets, asked } = await run(["a"], [refusal, { outcome: "done", result: "must not be asked" }], undefined, [], {}, { route, away: [] });
  expect(asked).toHaveLength(1);
  expect(sets[1].answer).toMatchObject({ outcome: "refused", gptRefused: true, result: expect.stringContaining("cyber_policy") });
});

test("a worker that may still be running is not started again", async () => {
  const { sets, asked } = await run(["a"], [new Error("prompt delivery outcome unknown, not sent again")]);
  expect(asked).toHaveLength(1);
  expect(sets[1].answer.outcome).toBe("lost");
});

test("a start the node kept refusing as busy goes back to the list, a merely unsent one does not", async () => {
  const busy = Object.assign(new Error("code: node_busy"), { unsent: true, busy: true });
  expect((await run(["a"], [busy])).sets[1].answer.outcome).toBe("unsent");
  const unreachable = Object.assign(new Error("workflow child instance is unreachable"), { unsent: true });
  expect((await run(["a"], [unreachable])).sets[1].answer.outcome).toBe("lost");
});

const until = Date.parse("2027-01-05T02:06:22.000Z");
test.each([
  [{ resetsAt: until }, [{ model: "opus" }, { members: ["dot"] }, { model: "glm" }], undefined, { outcome: "quota", result: "opus, glm", until }],
  [{ resetsAt: until }, [{ members: ["dot"] }], undefined, { outcome: "quota", result: "the configured route", until }],
  [{ resetsAt: until }, [{ model: "glm" }], { result: "half" }, { outcome: "quota", result: "glm. Work was begun: half", until }],
  [{ resetsAt: until }, [{ model: "glm" }], done, { outcome: "quota", result: `glm. Work was begun: pushed Its PR is open, go on with it: ${pr}`, until }],
  [{ resetsAt: "2027-01-05" }, [], undefined, undefined],
  [{ resetsAt: 1.5 }, [], undefined, undefined],
  [{ resetsAt: 2 ** 60 }, [], undefined, undefined],
  [new Error("usage limit"), [], undefined, undefined],
  [undefined, [], undefined, undefined],
])("the quota answer for %j on %j after %j", (error, route, before, expected) => expect(quotaAnswer(error, route, before)).toEqual(expected));

test("a long quota wait is an answer, so herder checks who holds the item", async () => {
  const { result, sets } = await run(["a"], [Object.assign(new Error("quota"), { resetsAt: until })]);
  expect(result).toEqual([{ id: "a", outcome: "quota" }]);
  expect(sets[1]).toEqual({ topic: "p", me: "herder-hands-1", id: "a", answer: { outcome: "quota", result: "glm", again: 0, until } });
});

// Any change of a branch counts as its planner's decision, so a planner waits for the reset inside its run.
test.each([[false, true], [true, false]])("planner %s: a long quota wait gives the item back: %s", async (planner, releases) => {
  const { asked } = await run(["a"], [{ outcome: "done", result: "ok" }], undefined, [], {}, { planner });
  expect(asked[0].releaseLongQuota).toBe(releases);
});

test("a second try that meets the limit keeps the PR for the next worker", async () => {
  const { answer } = await follow([], false, [{ ...done, outcome: "not_done" }, Object.assign(new Error("quota"), { resetsAt: until })]);
  expect(answer).toMatchObject({ outcome: "quota", until, result: expect.stringContaining(pr) });
});

test("without the engine reset field a quota-looking error follows the normal lost path", async () => {
  const { result, sets } = await run(["a"], [new Error("weekly usage limit")]);
  expect(result).toEqual([{ id: "a", outcome: "lost" }]);
  expect(sets[1].answer.outcome).toBe("lost");
});

test("an item somebody took meanwhile is left alone", async () => {
  const { result, asked } = await run(["a"], [], "dot");
  expect([result, asked]).toEqual([[{ id: "a", heldBy: "dot" }], []]);
});
test.each([
  [{ topic: "p", id: "a", me: "herder-hands-run-1", run_id: "run-1" }, { state: "failed", error: "checks failed", result: "PR https://github.com/team/project/pull/8" }, "Hand-out run run-1 ended failed: checks failed; PR https://github.com/team/project/pull/8"],
  [{ topic: "p", id: "a", me: "herder-hands-run-1", run_id: "run-1" }, { state: "cancelled" }, "Hand-out run run-1 ended cancelled: no error recorded"],
  [{ topic: "p", id: "a", me: "herder-hands-run-1", run_id: "run-1" }, { state: "running" }, undefined],
  [{ topic: "p", id: "a", me: "person", run_id: "run-1" }, { state: "failed", error: "x" }, undefined],
  [{ topic: "p", id: "a", me: "other-agent", run_id: "run-1" }, { state: "failed", error: "x" }, undefined],
] as [any, any, string | undefined][]) ("only dead hand-out holders are released %#", (item, run, expected) => {
  expect(deadRunNote(item, run)).toBe(expected);
});

test.each([
  [[{ instance: "a" }, { instance: "b" }], [{ models: [{ instance: "a" }, { instance: "b" }] }]],
  [[{ members: ["d"] }, { instance: "a" }, { members: ["e"] }, { instance: "b" }],
    [{ members: ["d"] }, { models: [{ instance: "a" }, { instance: "b" }] }]],
] as [any[], any[]][])("the route in parts %#", (route, expected) => {
  expect(parts(route)).toEqual(expected);
});

/** A route of one Dot, then a model; `looks` are what herder says of the item given to the Dot. */
async function member(looks: any[], answers: any[] = [], over: Record<string, any> = {}, available = true) {
  let time = 0;
  vi.stubGlobal("now", async () => time);
  vi.stubGlobal("sleep", async (ms: number) => { time += ms; });
  vi.stubGlobal("retry", (_: number, fn: (attempt: number) => unknown) => fn(1));
  const calls: any[] = [];
  const asked: any[] = [];
  const start = [{ id: "a", topic: "p", me: "herder-hands-1", prompt: "do a", folder: "/srv/p",
    route: [{ members: ["pro100-dot", "maha-dot"] }, { instance: "oc", model: "glm" }], ...over }];
  vi.stubGlobal("herder", async (tool: string, args: any) => {
    calls.push([tool, args]);
    if (tool === "goal_list" && args.start) return { start };
    if (tool === "goal_list" && args.hand) return { hand: { seen: [{ id: "pro100-dot", topic: "roadmap", session: "chatgpt:x" }], pick: available ? { id: "pro100-dot", topic: "roadmap", session: "chatgpt:x" } : null, letter: "Fix it\n\nHow to answer" } };
    if (tool === "goal_list" && args.watch) return { watch: looks.shift() };
    if (tool === "session_messages") throw new Error("unreadable");
    if (tool === "mailbox_post") return { post: { seq: 4 } };
    return { heldBy: null };
  });
  vi.stubGlobal("artifact", async () => {});
  vi.stubGlobal("state", { list: async () => [], set: async () => {} });
  vi.stubGlobal("ask", async (prompt: string, options: any) => {
    if (options.schema.properties.exports) return { exports: [] };
    asked.push({ prompt, route: options.route });
    return answers.shift();
  });
  const result = await main({ lookMs: 1000 });
  return { result, calls, asked };
}

test("a quiet Dot gets one reminder and the next look remembers it", async () => {
  const text = "Finish a.\nAnswer done or blocked with what stops you.";
  const { calls } = await member([{ step: "remind", text }, { step: "wait" }, { step: "done", note: "fixed" }]);
  const posts = calls.filter(([tool]) => tool === "mailbox_post");
  expect(posts).toHaveLength(2);
  expect(posts[1][1]).toMatchObject({ text, tag: "important", to: ["pro100-dot"] });
  expect(calls.filter(([, args]) => args.watch).map(([, args]) => args.watch.reminded)).toEqual([false, true, true]);
});

test("a Dot takes the item by one letter and closes it", async () => {
  const { result, calls, asked } = await member([{ step: "wait" }, { step: "done", note: "checked" }]);
  expect(result).toMatchObject([{ id: "a", outcome: "done" }]);
  expect(result).toEqual([{
    id: "a", outcome: "done", dotActionExports: ["dot-actions-p-a-pro100-dot-1"],
    dotActionExport: "dot-actions-p-a-pro100-dot-1", dotSession: "chatgpt:x",
  }]);
  expect(asked).toEqual([]);
  const writes = calls.filter(([tool, args]) => tool === "goal_set" || tool === "mailbox_post").map(([tool, args]) => [tool, args]);
  expect(writes).toEqual([
    ["goal_set", { topic: "p", me: "herder-hands-1", id: "a", state: "active" }],
    ["goal_set", { topic: "p", me: "pro100-dot", id: "a", state: "open", assignee: "pro100-dot" }],
    ["mailbox_post", { topic: "roadmap", me: "herder-hands-1", to: ["pro100-dot"], tag: "important", text: "Fix it\n\nHow to answer", nonce: "a-0" }],
    ["goal_set", { topic: "p", me: "herder-hands-1", id: "a", state: "active", assignee: "herder-hands-1", note: "checked" }],
    ["goal_set", { topic: "p", me: "herder-hands-1", id: "a", answer: { outcome: "done", result: "checked", again: 0 } }],
  ]);
  const watch = calls.find(([tool, args]) => tool === "goal_list" && args.watch)[1].watch;
  expect(watch).toMatchObject({ member: "pro100-dot", givenMs: 0, letterTopic: "roadmap", letterSeq: 4 });
});

test("a silent Dot gives the item back and the model hears what it reported", async () => {
  const { result, calls, asked } = await member([{ step: "back", note: "pro100-dot did not take it within 10 minutes.", late: "went on" }],
    [{ outcome: "done", result: "fixed" }]);
  expect(result).toEqual([{ id: "a", outcome: "done", dotActionExports: ["dot-actions-p-a-pro100-dot-1"] }]);
  expect(asked).toHaveLength(1);
  expect(asked[0].route).toEqual([{ instance: "oc", model: "glm", cwd: "/srv/p", retries: 2 }]);
  expect(asked[0].prompt).toContain("pro100-dot did not take it within 10 minutes.");
  const late = calls.filter(([tool, args]) => tool === "mailbox_post" && args.tag === "log");
  expect(late).toEqual([["mailbox_post", { topic: "roadmap", me: "herder-hands-1", to: ["pro100-dot"], tag: "log", text: "went on", nonce: "a-0-late" }]]);
});

test("a head member has first refusal even with a measurement ladder", async () => {
  const ordinary = { instance: "oc", model: "glm" };
  const lower = { instance: "oc", model: "low" }, higher = { instance: "oc", model: "high" };
  const over = { route: [{ members: ["pro100-dot"] }, lower, higher, ordinary], steps: [[lower], [higher]] };
  const yes = { outcome: "done", result: "checked" };
  const finished = await member([{ step: "done", note: "member checked" }], [yes], over);
  expect(finished.calls.some(([tool, args]) => tool === "mailbox_post" && args.tag === "important")).toBe(true);
  expect(finished.asked).toHaveLength(0);
  expect(finished.result).toMatchObject([{ id: "a", outcome: "done" }]);

  const returned = await member([{ step: "back", note: "member unavailable", late: "went on" }], [yes], over);
  expect(returned.asked.map(call => call.route.map((p: any) => p.model))).toEqual([["low"]]);
  expect(returned.asked[0].prompt).toContain("member unavailable");
  expect(returned.result).toMatchObject([{ id: "a", outcome: "done" }]);

  const full = await member([], [yes], over, false);
  expect(full.calls.some(([tool, args]) => tool === "goal_list" && args.hand)).toBe(true);
  expect(full.asked.map(call => call.route.map((p: any) => p.model))).toEqual([["low"]]);
  expect(full.asked[0].prompt).toContain("No member");

  const no = { outcome: "not_done", result: "not finished" };
  const last = await member([], [no, no, yes], over, false);
  expect(last.asked.map(call => call.route.map((p: any) => p.model))).toEqual([["low"], ["high"], ["glm"]]);
  expect(last.calls.filter(([tool, args]) => tool === "goal_list" && args.hand)).toHaveLength(2);
});

test("a Dot's pushed PR ends the item as well", async () => {
  const { result, calls } = await member([{ step: "done", note: "ready", pr }]);
  expect(result).toMatchObject([{ id: "a", outcome: "done" }]);
  expect(calls.at(-1)).toEqual(["goal_set", { topic: "p", me: "herder-hands-1", id: "a", answer: { outcome: "done", result: `ready\n${pr}`, again: 0 } }]);
});

const maha = { instance: "fast", model: "gpt/maha" };
const pro = { instance: "fast", model: "gpt/pro" };
const dot = { members: ["dot"] };
test.each([
  ["the order of the start wins", [maha, pro], [pro, maha], [maha, pro]],
  ["a place the kind refuses is gone", [maha, dot, pro], [pro, dot], [dot, pro]],
  ["null fields equal missing ones", [dot], [{ instance: null, model: null, members: ["dot"] }], [dot]],
  ["other members are another place", [dot], [{ members: ["other"] }], []],
  ["a repeated place stays as often as the start has it", [maha, maha], [maha], [maha, maha]],
  ["nothing in common", [maha], [pro], []],
])("kept places: %s", (_name, route, judged, kept) => {
  expect(keptPlaces(route, judged)).toEqual(kept);
});

test.each([0, 951_827_696_000, 1_798_761_599_000, 4_102_444_800_000])("isoTime writes what Date would, %s", ms => {
  expect(isoTime(ms)).toBe(new Date(ms).toISOString().replace(".000Z", "Z"));
});

test("an open PR without checks has no verdict even when its conflict status is unknown", () => {
  const unknown = { ...checks(0), state: "OPEN" as const, conflict: null };
  expect(verdict(unknown)).toBeUndefined();
});

test("a stale completed run is released only after the grace period", () => {
  const item = { topic: "p", id: "a", me: "herder-hands-run-1", run_id: "run-1" };
  expect(deadRunNote(item, { state: "completed", updated_at_ms: 60000 }, 20 * 60000)).toBeUndefined();
  expect(deadRunNote(item, { state: "completed", updated_at_ms: 60000 }, 32 * 60000)).toBe("Hand-out run run-1 ended completed: ended without an answer for this item");
});
