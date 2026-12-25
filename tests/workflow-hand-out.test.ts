import { afterEach, expect, test, vi } from "vitest";
import main from "../crates/herder/workflows/hand-out.js";

afterEach(() => vi.unstubAllGlobals());

/** Runs the workflow on one topic; `answers` are what the models say, an Error is an ask that failed. */
async function run(ids: string[], answers: Array<Record<string, string> | Error>, heldBy?: string) {
  const sets: any[] = [];
  const asked: any[] = [];
  const start = ids.map((id) => ({ id, me: "herder-hands-1", prompt: `do ${id}`, route: [{ instance: "oc", model: "glm" }], folder: "/srv/p" }));
  vi.stubGlobal("state", { get: async () => ({ enabled: true, target: "t", topics: ["p"] }) });
  vi.stubGlobal("retry", (_: number, fn: (attempt: number) => unknown) => fn(1));
  vi.stubGlobal("mcp", async (_: string, tool: string, args: any) => {
    if (tool === "goal_list") return JSON.stringify({ start });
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
