import { afterEach, expect, test, vi } from "vitest";
import main, { advance, deadRunNote } from "../crates/herder/workflows/hand-out.js";

afterEach(() => vi.unstubAllGlobals());

const pr = "https://github.com/team/project/pull/8";
const done = { outcome: "done", result: "pushed", pr };
const empty = { state: "OPEN", conflict: false, base: "main", checks: { passed: 0, failed: [], pending: [] } };
const bad = { ...empty, checks: { ...empty.checks, failed: [{ name: "build", detailsUrl: "https://example.org/build" }] } };
const good = { ...empty, checks: { ...empty.checks, passed: 1 } };
const neutral = { ...empty, checks: { ...empty.checks, passed: 0, failed: [], pending: [] } };
const failure = "build: https://example.org/build";
const base = { deadlineMs: 5400000, delayMs: 300000, errors: 0, repairs: 0, base: `pushed\n${pr}\n` };
test.each([
  [{}, { kind: "woke", nowMs: 600000 }, { move: "read", next: base }],
  [{}, { kind: "woke", nowMs: 5400000 }, { move: "finish", outcome: "done", result: `pushed\n${pr}\nchecks were not followed: 90 minutes elapsed` }],
  [{}, { kind: "read", error: "not found" }, { move: "sleep", next: { ...base, errors: 1, delayMs: 180000 } }],
  [{ errors: 2 }, { kind: "read", error: "HTTP 403" }, { move: "finish", outcome: "done", result: `pushed\n${pr}\nchecks were not followed: HTTP 403` }],
  [{}, { kind: "read", pull: empty }, { move: "sleep", next: { ...base, delayMs: 180000 } }],
  [{}, { kind: "read", pull: { ...bad, state: "MERGED" } }, { move: "finish", outcome: "done", result: `pushed\n${pr}\nall checks green` }],
  [{}, { kind: "read", pull: { ...empty, state: "CLOSED" } }, { move: "finish", outcome: "done", result: `pushed\n${pr}\nthe PR was closed` }],
  [{}, { kind: "read", pull: bad }, { move: "repair", note: failure, next: base }],
  [{}, { kind: "read", pull: { ...empty, conflict: true, base: "main" } }, { move: "repair", note: "The PR conflicts with main: merge origin/main into the branch, keep both sides, push", next: base }],
  [{}, { kind: "read", pull: { ...good, conflict: true, base: "main" } }, { move: "repair", note: "The PR conflicts with main: merge origin/main into the branch, keep both sides, push", next: base }],
  [{}, { kind: "read", pull: { ...empty, conflict: null, base: "main" } }, { move: "sleep", next: { ...base, delayMs: 180000 } }],
  [{ repairs: 2 }, { kind: "read", pull: { ...empty, conflict: true, base: "main" } }, { move: "finish", outcome: "not_done", result: `pushed\n${pr}\nPR conflicts with main` }],
  [{}, { kind: "read", pull: { ...neutral, conflict: true, base: "main" } }, { move: "repair", note: "The PR conflicts with main: merge origin/main into the branch, keep both sides, push", next: base }],
  [{}, { kind: "read", pull: neutral }, { move: "sleep", next: { ...base, delayMs: 180000 } }],
  [{}, { kind: "read", pull: { ...neutral, checks: { ...neutral.checks, passed: 1 } } }, { move: "finish", outcome: "done", result: `pushed\n${pr}\nall checks green` }],
  [{ repairs: 2 }, { kind: "read", pull: bad }, { move: "finish", outcome: "not_done", result: `pushed\n${pr}\nFailed checks:\n${failure}` }],
  [{}, { kind: "repaired", outcome: "not_done", result: "tests fail" }, { move: "finish", outcome: "not_done", result: "tests fail" }],
  [{}, { kind: "repaired", outcome: "done", result: "again" }, { move: "sleep", next: { ...base, repairs: 1, delayMs: 180000 } }],
] as [Partial<typeof base>, any, any][])("what the follower decides %#", (over, seen, expected) => {
  expect(advance({ ...base, ...over }, seen)).toEqual(expected);
});
async function follow(looks: unknown[], answers = [done]) {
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
  const { sets, asked } = await run(["a"], answers);
  return { answer: sets[1].answer, asked, sleep, git };
}

test("two looks use one worker and one pull read each", async () => {
  const { answer, asked, git, sleep } = await follow([empty, good]);
  expect(asked).toHaveLength(1);
  expect(sleep.mock.calls).toEqual([[300000], [180000]]);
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
  expect(answer).toMatchObject({ outcome: "not_done", result: expect.stringContaining(failure) });
});

test("three consecutive read failures leave the item done", async () => {
  const { answer, git } = await follow([new Error("offline"), empty, new Error("offline"), new Error("not found"), new Error("HTTP 403")]);
  expect(git).toHaveBeenCalledTimes(5);
  expect(answer).toMatchObject({ outcome: "done", result: expect.stringContaining("checks were not followed: HTTP 403") });
});

test("pending checks time out after 90 minutes", async () => {
  const { answer, sleep } = await follow(Array(30).fill({ state: "OPEN", checks: { ...bad.checks, pending: ["lint"] } }));
  expect(sleep.mock.calls.reduce((sum, [ms]) => sum + ms, 0)).toBe(5400000);
  expect(answer.result).toContain("checks were not followed: 90 minutes");
});

test("without a PR the original answer passes straight through", async () => {
  const answer = { outcome: "done", result: "checked" };
  expect((await run(["a"], [answer])).sets[1].answer).toEqual(answer);
});

/** Runs the workflow on one topic; `answers` are what the models say, an Error is an ask that failed. */
async function run(ids: string[], answers: Array<Record<string, string> | Error>, heldBy?: string, holders: any[] = [], statuses: Record<string, any> = {}) {
  const sets: any[] = [];
  const asked: any[] = [];
  const lists: any[] = [];
  const start = ids.map((id) => ({ id, topic: "p", me: "herder-hands-1", prompt: `do ${id}`, route: [{ instance: "oc", model: "glm" }], folder: "/srv/p" }));
  vi.stubGlobal("retry", (_: number, fn: (attempt: number) => unknown) => fn(1));
  vi.stubGlobal("herder", async (tool: string, args: any) => {
    if (tool === "goal_list") { lists.push(args); return { start, held: holders }; }
    if (tool === "workflow_status") return { run: statuses[args.run_id] };
    sets.push(args);
    return { heldBy: heldBy ?? null };
  });
  vi.stubGlobal("ask", async (prompt: string, options: any) => {
    asked.push({ prompt, route: options.route });
    const answer = answers.shift();
    if (answer instanceof Error) throw answer;
    return answer;
  });
  return { result: await main(), sets, asked, lists };
}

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

test("an item is taken, tried twice in its folder and answered", async () => {
  const { result, sets, asked } = await run(["a"], [{ outcome: "not_done", result: "tests fail" }, { outcome: "done", result: "PR 8" }]);
  expect(result).toEqual([{ id: "a", outcome: "done" }]);
  expect(asked[0].route).toEqual([{ instance: "oc", model: "glm", cwd: "/srv/p", retries: 2 }]);
  expect(asked[1].prompt).toContain("tests fail");
  expect(sets).toEqual([
    { topic: "p", me: "herder-hands-1", id: "a", state: "active" },
    { topic: "p", me: "herder-hands-1", id: "a", answer: { outcome: "done", result: "PR 8" } },
  ]);
});

test("a worker that may still be running is not started again", async () => {
  const { sets, asked } = await run(["a"], [new Error("prompt delivery outcome unknown, not sent again")]);
  expect(asked).toHaveLength(1);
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
