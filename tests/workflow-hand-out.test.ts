import { afterEach, beforeEach, expect, test, vi } from "vitest";
import main, { advance, currentPlaces, deadRunNote, keptPlaces, parts, quotaAnswer } from "../crates/herder/workflows/hand-out.js";

afterEach(() => vi.unstubAllGlobals());
beforeEach(() => vi.stubGlobal("log", async () => {}));

const pr = "https://github.com/team/project/pull/8";
const done = { outcome: "done", result: "pushed", pr };
const empty = { state: "OPEN", conflict: false, base: "main", checks: { passed: 0, failed: [], pending: [] } };
const bad = { ...empty, checks: { ...empty.checks, failed: [{ name: "build", detailsUrl: "https://example.org/build" }] } };
const good = { ...empty, checks: { ...empty.checks, passed: 1 } };
const neutral = { ...empty, checks: { ...empty.checks, passed: 0, failed: [], pending: [] } };
const failure = "build: https://example.org/build";
const day = 24 * 3600000;
const base = { deadlineMs: day, delayMs: 300000, errors: 0, repairs: 0, base: `pushed\n${pr}\n` };
test.each([
  [{}, { kind: "woke", nowMs: 600000 }, { move: "read", next: base }],
  [{}, { kind: "woke", nowMs: 5400000 }, { move: "read", next: base }],
  [{}, { kind: "woke", nowMs: day }, { move: "read", next: { ...base, last: true } }],
  [{ last: true }, { kind: "read", pull: { ...empty, checks: { ...empty.checks, pending: ["lint"] } } }, { move: "finish", outcome: "not_done", result: `pushed\n${pr}\nthe checks never finished: still pending after 24 hours` }],
  [{ last: true }, { kind: "read", pull: empty }, { move: "finish", outcome: "not_done", result: `pushed\n${pr}\nthe checks never finished: still pending after 24 hours` }],
  [{ last: true }, { kind: "read", pull: { ...empty, conflict: null } }, { move: "finish", outcome: "not_done", result: `pushed\n${pr}\nthe checks never finished: still pending after 24 hours` }],
  [{ last: true }, { kind: "read", error: "offline" }, { move: "finish", outcome: "not_done", result: `pushed\n${pr}\nthe checks never finished: still pending after 24 hours` }],
  [{ last: true }, { kind: "read", pull: good }, { move: "finish", outcome: "done", result: `pushed\n${pr}\nall checks green` }],
  [{ last: true }, { kind: "read", pull: { ...empty, state: "MERGED" } }, { move: "finish", outcome: "done", result: `pushed\n${pr}\nall checks green` }],
  [{ last: true }, { kind: "read", pull: { ...empty, state: "CLOSED" } }, { move: "finish", outcome: "done", result: `pushed\n${pr}\nthe PR was closed` }],
  [{ last: true }, { kind: "read", pull: bad }, { move: "finish", outcome: "not_done", result: `pushed\n${pr}\nFailed checks:\n${failure}` }],
  [{ last: true }, { kind: "read", pull: { ...good, conflict: true, base: "main" } }, { move: "finish", outcome: "not_done", result: `pushed\n${pr}\nPR conflicts with main` }],
  [{}, { kind: "read", error: "not found" }, { move: "sleep", next: { ...base, errors: 1, delayMs: 180000 } }],
  [{ errors: 2 }, { kind: "read", error: "HTTP 403" }, { move: "finish", outcome: "done", result: `pushed\n${pr}\nchecks were not followed: HTTP 403` }],
  [{}, { kind: "read", pull: empty }, { move: "sleep", next: { ...base, delayMs: 600000 } }],
  [{ delayMs: 2400000 }, { kind: "read", pull: empty }, { move: "sleep", next: { ...base, delayMs: 3600000 } }],
  [{ delayMs: 3600000 }, { kind: "read", pull: empty }, { move: "sleep", next: { ...base, delayMs: 3600000 } }],
  [{}, { kind: "read", pull: { ...bad, state: "MERGED" } }, { move: "finish", outcome: "done", result: `pushed\n${pr}\nall checks green` }],
  [{}, { kind: "read", pull: { ...empty, state: "CLOSED" } }, { move: "finish", outcome: "done", result: `pushed\n${pr}\nthe PR was closed` }],
  [{}, { kind: "read", pull: bad }, { move: "repair", note: failure, next: base }],
  [{}, { kind: "read", pull: { ...empty, conflict: true, base: "main" } }, { move: "repair", note: "The PR conflicts with main: merge origin/main into the branch, keep both sides, push", next: base }],
  [{}, { kind: "read", pull: { ...good, conflict: true, base: "main" } }, { move: "repair", note: "The PR conflicts with main: merge origin/main into the branch, keep both sides, push", next: base }],
  [{}, { kind: "read", pull: { ...empty, conflict: null, base: "main" } }, { move: "sleep", next: { ...base, delayMs: 180000 } }],
  [{ repairs: 2 }, { kind: "read", pull: { ...empty, conflict: true, base: "main" } }, { move: "finish", outcome: "not_done", result: `pushed\n${pr}\nPR conflicts with main` }],
  [{}, { kind: "read", pull: { ...neutral, conflict: true, base: "main" } }, { move: "repair", note: "The PR conflicts with main: merge origin/main into the branch, keep both sides, push", next: base }],
  [{}, { kind: "read", pull: neutral }, { move: "sleep", next: { ...base, delayMs: 600000 } }],
  [{}, { kind: "read", pull: { ...neutral, checks: { ...neutral.checks, passed: 1 } } }, { move: "finish", outcome: "done", result: `pushed\n${pr}\nall checks green` }],
  [{ repairs: 2 }, { kind: "read", pull: bad }, { move: "finish", outcome: "not_done", result: `pushed\n${pr}\nFailed checks:\n${failure}` }],
  [{}, { kind: "repaired", outcome: "not_done", result: "tests fail" }, { move: "finish", outcome: "not_done", result: "tests fail" }],
  [{}, { kind: "repaired", outcome: "done", result: "again" }, { move: "sleep", next: { ...base, repairs: 1, delayMs: 180000 } }],
] as [Partial<typeof base>, any, any][])("what the follower decides %#", (over, seen, expected) => {
  expect(advance({ ...base, ...over }, seen)).toEqual(expected);
});
async function follow(looks: unknown[], answers = [done], over: RunOptions = {}) {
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
  const { sets, asked } = await run(["a"], answers, undefined, [], {}, over);
  return { answer: sets[sets.length - 1].answer, asked, sleep, git, sets };
}

test("two looks use one worker and one pull read each", async () => {
  const { answer, asked, git, sleep } = await follow([empty, good]);
  expect(asked).toHaveLength(1);
  expect(sleep.mock.calls).toEqual([[300000], [600000]]);
  expect(git).toHaveBeenCalledTimes(2);
  expect(git).toHaveBeenCalledWith({ op: "pull", url: pr });
  expect(answer).toMatchObject({ outcome: "done", result: expect.stringContaining("all checks green") });
});

test("repair the same PR and follow the new head", async () => {
  const { answer, asked } = await follow([bad, good], [done, done]);
  expect(asked).toHaveLength(2);
  for (const text of ["do a", pr, failure, "same branch"]) expect(asked[1].prompt).toContain(text);
  expect(answer.result).toContain("all checks green");
});

test("repair a conflict and finish after the fake GitHub reports green", async () => {
  const conflict = { ...neutral, conflict: true, base: "main" };
  const green = { ...good, conflict: false, base: "main" };
  const { answer, asked, git } = await follow([conflict, green], [done, done]);
  expect(asked).toHaveLength(2);
  expect(asked[1].prompt).toContain("The PR conflicts with main");
  expect(git).toHaveBeenCalledTimes(2);
  expect(answer).toMatchObject({ outcome: "done", result: expect.stringContaining("all checks green") });
});

test("stop after two repairs", async () => {
  const { answer, asked } = await follow(Array(3).fill(bad), [done, done, done]);
  expect(asked).toHaveLength(3);
  expect(answer).toMatchObject({ outcome: "not_done", result: expect.stringContaining(failure), again: 2 });
});

test("three consecutive read failures leave the item done", async () => {
  const { answer, git } = await follow([new Error("offline"), empty, new Error("offline"), new Error("not found"), new Error("HTTP 403")]);
  expect(git).toHaveBeenCalledTimes(5);
  expect(answer).toMatchObject({ outcome: "done", result: expect.stringContaining("checks were not followed: HTTP 403") });
});

const queued = { ...empty, checks: { ...empty.checks, pending: ["lint"] } };

test("queued checks keep the item in work for up to 24 hours, read less and less often, then say they never finished", async () => {
  const { answer, sleep, git, asked, sets } = await follow(Array(60).fill(queued));
  const waits = sleep.mock.calls.map(([ms]) => ms);
  expect(waits.reduce((sum, ms) => sum + ms, 0)).toBe(day);
  for (let n = 1; n < waits.length - 1; n++) expect(waits[n]).toBeGreaterThanOrEqual(waits[n - 1]);
  expect(Math.max(...waits)).toBe(3600000);
  expect(git.mock.calls.length).toBeLessThan(30);
  // One answer of the worker and no other ask: herder sees an answered ask, so the item takes no place.
  expect(asked).toHaveLength(1);
  expect(sets).toHaveLength(2);
  expect(answer.outcome).toBe("not_done");
  expect(answer.result).toContain("the checks never finished: still pending after 24 hours");
  expect(answer.result).not.toContain("90 minutes");
});

// Looks at 5, 15, 35 minutes, then every hour from 75 minutes: the 26th is at 23 h 15 min, the 27th at the deadline.
test("checks that turn green after the last hourly look are read once more at the deadline and end done", async () => {
  const { answer, git, sleep, asked } = await follow([...Array(26).fill(queued), good]);
  expect(sleep.mock.calls.slice(0, 26).reduce((sum, [ms]) => sum + ms, 0)).toBe(23 * 3600000 + 15 * 60000);
  expect(sleep.mock.calls.reduce((sum, [ms]) => sum + ms, 0)).toBe(day);
  expect(git).toHaveBeenCalledTimes(27);
  expect(asked).toHaveLength(1);
  expect(answer).toMatchObject({ outcome: "done", result: expect.stringContaining("all checks green") });
});

test("a PR merged after the last hourly look ends done at the deadline", async () => {
  const { answer, git } = await follow([...Array(26).fill(queued), { ...queued, state: "MERGED" }]);
  expect(git).toHaveBeenCalledTimes(27);
  expect(answer).toMatchObject({ outcome: "done", result: expect.stringContaining("all checks green") });
});

test("checks still pending at the deadline end not_done after exactly one more read", async () => {
  const { answer, git, sleep } = await follow(Array(40).fill(queued));
  expect(git).toHaveBeenCalledTimes(27);
  expect(sleep.mock.calls.reduce((sum, [ms]) => sum + ms, 0)).toBe(day);
  expect(answer).toMatchObject({ outcome: "not_done", result: expect.stringContaining("the checks never finished: still pending after 24 hours") });
});

test("after hours of queued checks a red check sends the item back to repair", async () => {
  const { answer, asked, sleep } = await follow([...Array(8).fill(queued), bad, good], [done, done]);
  expect(sleep.mock.calls.slice(0, 9).reduce((sum, [ms]) => sum + ms, 0)).toBeGreaterThan(5400000);
  expect(asked).toHaveLength(2);
  expect(asked[1].prompt).toContain(failure);
  expect(answer).toMatchObject({ outcome: "done", result: expect.stringContaining("all checks green") });
});

test("after hours of queued checks a merge finishes the item done", async () => {
  const { answer, asked, sleep } = await follow([...Array(8).fill(queued), { ...queued, state: "MERGED" }]);
  expect(sleep.mock.calls.reduce((sum, [ms]) => sum + ms, 0)).toBeGreaterThan(5400000);
  expect(asked).toHaveLength(1);
  expect(answer).toMatchObject({ outcome: "done", result: expect.stringContaining("all checks green") });
});

test("without a PR the original answer passes straight through", async () => {
  const answer = { outcome: "done", result: "checked" };
  expect((await run(["a"], [answer])).sets[1].answer).toEqual({ ...answer, again: 0 });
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
  const lists: any[] = [];
  const start = ids.map((id) => ({ id, planner: false, topic: "p", me: "herder-hands-1", prompt: `do ${id}`, route: [{ instance: "oc", model: "glm" }], folder: "/srv/p", ...over }));
  vi.stubGlobal("retry", (_: number, fn: (attempt: number) => unknown) => fn(1));
  vi.stubGlobal("herder", async (tool: string, args: any) => {
    if (tool === "goal_list") { lists.push(args); return { start, held: holders }; }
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
  return { result: await main(), sets, asked, lists };
}

const place = (instance: string, model = "glm") => ({ instance, model });
const atRoute = (...route: object[]) => ({ task: { state: "active", route } });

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

test("a moved route is used for the second try", async () => {
  const { asked } = await run(["a"], [{ outcome: "not_done", result: "first" }, { outcome: "done", result: "fixed" }], undefined, [], {}, {
    route: [place("old")], routeReads: [atRoute(place("fast-agent-local"))],
  });
  expect(asked.map(one => one.route[0].instance)).toEqual(["old", "fast-agent-local"]);
});

test("a moved route is used for the repair ask", async () => {
  const { asked, sets } = await follow([bad, good], [done, done], {
    route: [place("old")], routeReads: [atRoute(place("fast-agent-local"))],
  });
  expect(asked.map(one => one.route[0].instance)).toEqual(["old", "fast-agent-local"]);
  const take = { topic: "p", me: "herder-hands-1", id: "a", state: "active" };
  expect(sets.slice(0, -1)).toEqual([take, take]);
});

test("a failed route read keeps the last known place for the repair ask", async () => {
  const { asked } = await follow([bad, bad, good], [done, done, done], {
    route: [place("old")], routeReads: [atRoute(place("fast-agent-local")), new Error("route read failed")],
  });
  expect(asked.map(one => one.route[0].instance)).toEqual(["old", "fast-agent-local", "fast-agent-local"]);
});

test("the saved workflow says that it follows checks itself", async () => {
  const { lists } = await run(["a"], [{ outcome: "not_done", result: "x" }, { outcome: "done", result: "PR 8" }]);
  expect(lists).toEqual([{ start: 100, followsChecks: true }]);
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

test("a GPT cyber_policy refusal moves the item at once to the places that are not GPT", async () => {
  const route = [{ instance: "oc", model: "openai/luna" }, { instance: "codex-maha", model: "luna" }, { instance: "oc", model: "zai/glm" }];
  const away = [{ instance: "oc", model: "zai/glm" }];
  const refusal = new Error(`Codex turn reported an error: {"class":"cyber_policy","message":"flagged"}`);
  const { sets, asked } = await run(["a"], [refusal, { outcome: "done", result: "fixed" }], undefined, [], {}, { route, away });
  expect(asked.map(a => a.route.map((p: any) => p.model))).toEqual([["openai/luna", "luna", "zai/glm"], ["zai/glm"]]);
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

test("a repair that meets the limit keeps the PR for the next worker", async () => {
  const { answer } = await follow([bad], [done, Object.assign(new Error("quota"), { resetsAt: until })]);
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
async function member(looks: any[], answers: any[] = []) {
  let time = 0;
  vi.stubGlobal("now", async () => time);
  vi.stubGlobal("sleep", async (ms: number) => { time += ms; });
  vi.stubGlobal("retry", (_: number, fn: (attempt: number) => unknown) => fn(1));
  const calls: any[] = [];
  const asked: any[] = [];
  const start = [{ id: "a", topic: "p", me: "herder-hands-1", prompt: "do a", folder: "/srv/p",
    route: [{ members: ["pro100-dot", "maha-dot"] }, { instance: "oc", model: "glm" }] }];
  vi.stubGlobal("herder", async (tool: string, args: any) => {
    calls.push([tool, args]);
    if (tool === "goal_list" && args.start) return { start };
    if (tool === "goal_list" && args.hand) return { hand: { seen: [{ id: "pro100-dot", topic: "roadmap", session: "chatgpt:x" }], pick: { id: "pro100-dot", topic: "roadmap", session: "chatgpt:x" }, letter: "Fix it\n\nHow to answer" } };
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

test("a Dot's PR is followed and its first repair goes back to it", async () => {
  vi.stubGlobal("git", async () => looks.shift());
  const looks: any[] = [bad, good];
  const { result, calls } = await member([{ step: "done", note: pr, pr }, { step: "done", note: `again ${pr}`, pr }]);
  expect(result).toEqual([{
    id: "a", outcome: "done", dotActionExports: ["dot-actions-p-a-pro100-dot-1", "dot-actions-p-a-pro100-dot-2"],
    dotActionExport: "dot-actions-p-a-pro100-dot-2", dotSession: "chatgpt:x",
  }]);
  const letters = calls.filter(([tool, args]) => tool === "mailbox_post" && args.tag === "important");
  expect(letters).toHaveLength(2);
  const hands = calls.filter(([tool, args]) => tool === "goal_list" && args.hand).map(([, args]) => args.hand);
  expect(hands.at(-1)).toMatchObject({ members: ["pro100-dot"], prompt: expect.stringContaining(failure) });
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
