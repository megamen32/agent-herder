import { afterEach, expect, test, vi } from "vitest";
import main, { decideChecks } from "../crates/herder/workflows/hand-out.js";

afterEach(() => vi.unstubAllGlobals());

const pr = "https://github.com/team/project/pull/8";
const done = { outcome: "done", result: "pushed", pr };
const bad = { id: 1, name: "build", status: "completed", conclusion: "failure", details_url: "https://example.org/build" };
const good = { ...bad, id: 2, conclusion: "success" };
const failure = "build: https://example.org/build";
test.each([
  [[], "wait"],
  [[bad, { ...good, name: "lint", status: "queued" }], "wait"],
  [[good, bad], "green"],
  [[bad, good], "green"],
  [[good, { ...good, name: "lint", conclusion: "neutral" }, { ...good, name: "docs", conclusion: "skipped" }], "green"],
  [[bad, { ...good, name: "lint" }], failure],
] as [typeof bad[], string][]) ("decide checks %#", (runs, expected) => {
  expect(decideChecks(runs)).toBe(expected);
});

const page = (...check_runs: typeof bad[]) => ({ status: 200, json: { check_runs } });
async function follow(looks: unknown[], answers = [done]) {
  let time = 0;
  vi.stubGlobal("now", async () => time);
  const sleep = vi.fn(async (ms: number) => { time += ms; });
  const http = vi.fn(async () => {
    const look = looks.shift();
    if (look instanceof Error) throw look;
    return look;
  });
  vi.stubGlobal("sleep", sleep);
  vi.stubGlobal("http", http);
  const { sets, asked } = await run(["a"], answers);
  return { answer: sets[1].answer, asked, sleep, http };
}

test("two looks use one worker and one GET each", async () => {
  const { answer, asked, http, sleep } = await follow([page(), page(good)]);
  expect(asked).toHaveLength(1);
  expect(sleep.mock.calls).toEqual([[600000], [300000]]);
  expect(http).toHaveBeenCalledTimes(2);
  expect(http).toHaveBeenCalledWith(expect.objectContaining({ method: "GET", url: "https://api.github.com/repos/team/project/commits/refs%2Fpull%2F8%2Fhead/check-runs?per_page=100" }));
  expect(answer).toMatchObject({ outcome: "done", result: expect.stringContaining("all checks green") });
});

test("repair the same PR and follow the new head", async () => {
  const { answer, asked } = await follow([page(bad), page(good)], [done, done]);
  expect(asked).toHaveLength(2);
  for (const text of ["do a", pr, failure, "same branch"]) expect(asked[1].prompt).toContain(text);
  expect(answer.result).toContain("all checks green");
});

test("stop after two repairs", async () => {
  const { answer, asked } = await follow(Array(3).fill(page(bad)), [done, done, done]);
  expect(asked).toHaveLength(3);
  expect(answer).toMatchObject({ outcome: "not_done", result: expect.stringContaining(failure) });
});

test("three consecutive read failures leave the item done", async () => {
  const { answer, http } = await follow([{ status: 404 }, page(), new Error("offline"), { status: 404 }, { status: 403 }]);
  expect(http).toHaveBeenCalledTimes(5);
  expect(answer).toMatchObject({ outcome: "done", result: expect.stringContaining("checks were not followed: HTTP 403") });
});

test("pending checks time out after 90 minutes", async () => {
  const { answer, sleep } = await follow(Array(18).fill(page()));
  expect(sleep.mock.calls.reduce((sum, [ms]) => sum + ms, 0)).toBe(5400000);
  expect(answer.result).toContain("checks were not followed: 90 minutes");
});

test("without a PR the original answer passes straight through", async () => {
  const answer = { outcome: "done", result: "checked" };
  expect((await run(["a"], [answer])).sets[1].answer).toEqual(answer);
});

/** Runs the workflow on one topic; `answers` are what the models say, an Error is an ask that failed. */
async function run(ids: string[], answers: Array<Record<string, string> | Error>, heldBy?: string) {
  const sets: any[] = [];
  const asked: any[] = [];
  const start = ids.map((id) => ({ id, me: "herder-hands-1", prompt: `do ${id}`, route: [{ instance: "oc", model: "glm" }], folder: "/srv/p" }));
  vi.stubGlobal("state", { get: async () => ({ enabled: true, topics: ["p"] }) });
  vi.stubGlobal("retry", (_: number, fn: (attempt: number) => unknown) => fn(1));
  vi.stubGlobal("herder", async (tool: string, args: any) => {
    if (tool === "goal_list") return { start };
    sets.push(args);
    return { heldBy: heldBy ?? null };
  });
  vi.stubGlobal("ask", async (prompt: string, options: any) => {
    asked.push({ prompt, route: options.route });
    const answer = answers.shift();
    if (answer instanceof Error) throw answer;
    return answer;
  });
  return { result: await main(), sets, asked };
}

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
