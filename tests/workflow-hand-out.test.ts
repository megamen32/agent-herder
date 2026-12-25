import { afterEach, expect, test, vi } from "vitest";
import main, { brief, outcome, startable, type Item } from "../docs/workflows/hand-out.js";

const item = (id: string, patch: Partial<Item> = {}): Item => ({ id, from: "lead", text: `do ${id}`, state: "open", standing: "free", size: "S", folder: "/srv/p", route: [{ instance: "oc", model: "glm" }], ...patch });

afterEach(() => vi.unstubAllGlobals());

test("only sized items with a place and a folder start, those others wait for first", () => {
  const tasks = [
    item("alone"), item("first"), item("next", { after: ["FIRST"], standing: "after" }), item("lead's", { size: undefined }),
    item("no place", { route: [] }), item("no folder", { folder: null }), item("asked", { standing: "asked" }),
    item("running", { standing: "held", assignee: "herder-hands" }),
  ];
  expect(startable(tasks, 9).map((task) => task.id)).toEqual(["first", "alone"]);
  expect(startable(tasks, 2).map((task) => task.id)).toEqual(["first"]);
  expect(startable(tasks, 1)).toEqual([]);
});

test("the brief carries the results of the items before", () => {
  const text = brief("p", item("ui", { after: ["api"], check: "page opens" }), [item("api", { note: "PR 7" }), item("other", { note: "secret" })], "no access");
  for (const part of ["do ui", "Done when: page opens", "- api: PR 7", "did not finish it: no access"]) expect(text).toContain(part);
  expect(text).not.toContain("secret");
});

test("an unfinished item goes to stronger models, the strongest leave it to the author", () => {
  expect(outcome(item("a"), { done: true, result: "PR 1" })).toEqual({ state: "done", note: "PR 1" });
  expect(outcome(item("a"), { done: false, result: "x" })).toMatchObject({ state: "open", size: "M" });
  expect(outcome(item("a", { size: "L" }), { done: false, result: "x" })).toMatchObject({ state: "blocked", assignee: "lead" });
});

test("a run takes an item, asks its models in the folder and closes it with the answer", async () => {
  const calls: any[] = [];
  const asked: any[] = [];
  const answers = [{ done: false, result: "tests fail" }, { done: true, result: "PR 8" }];
  vi.stubGlobal("state", { get: async () => ({ enabled: true, target: "t", topics: ["p"] }) });
  vi.stubGlobal("retry", (_: number, fn: (attempt: number) => unknown) => fn(1));
  vi.stubGlobal("mcp", async (_: string, tool: string, args: any) => {
    if (tool === "goal_list") return JSON.stringify({ tasks: [item("a"), item("taken")] });
    calls.push(args);
    return args.id === "taken" ? { heldBy: "dot" } : {};
  });
  vi.stubGlobal("ask", async (prompt: string, options: any) => { asked.push({ prompt, options }); return answers.shift(); });
  const result = await main();
  expect(result).toEqual([{ id: "a", state: "done", note: "PR 8" }, { id: "taken", heldBy: "dot" }]);
  expect(asked[0].options.route).toEqual([{ instance: "oc", model: "glm", cwd: "/srv/p", retries: 2 }]);
  expect(asked[1].prompt).toContain("tests fail");
  expect(calls.filter((args) => args.id === "a").map((args) => args.state)).toEqual(["active", "done"]);
});
