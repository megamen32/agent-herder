import { afterEach, expect, test, vi } from "vitest";
import main, { complete, defaultPeople, number, report, turnPrompt, type Args, type Complaint, type Person, type Problem, type Result } from "../crates/herder/workflows/focus-group.js";
import { atHome, mayPass, readable, wholePage } from "../crates/herder/workflows/focus-group-browser.mjs";

afterEach(() => vi.unstubAllGlobals());

test.each([
  [{ method: "GET", url: "https://example.com/api" }, [], true],
  [{ method: "POST", url: "https://example.com/api" }, [], false],
  [{ method: "POST", url: "https://example.com/api" }, ["POST ^/api$"], true],
  [{ method: "GET", url: "https://example.com/logout" }, [], false],
] as const)("request %j passes only when safe or allowed", (request, allow, expected) => {
  expect(mayPass(request, [...allow])).toBe(expected);
});

test.each([
  ["https://app.example.com/page", "https://example.com", true],
  ["https://login.example.com", "https://app.example.com", true],
  ["https://evil.example.net", "https://example.com", false],
  ["https://evil.co.uk", "https://example.co.uk", false],
  ["about:blank", "https://example.com", true],
] as const)("%s is at home under %s", (url, home, expected) => expect(atHome(url, home)).toBe(expected));

const early = () => { throw Error("Frame for this navigation request is not available"); };
test.each([
  ["a page in its window", true, () => ({ parentFrame: () => null }), true],
  ["a frame inside a page", true, () => ({ parentFrame: () => ({}) }), false],
  ["a link that opens a new window", true, early, true],
  ["a picture", false, early, false],
] as const)("%s", (_name, navigation, frame, expected) =>
  expect(wholePage({ isNavigationRequest: () => navigation, frame })).toBe(expected));

test("readable removes cursor noise, trims repeated controls and long text", () => {
  expect(readable('button "Save" [cursor=pointer]\ngeneric', 100)).toBe('button "Save"');
  expect(readable("x".repeat(500), 30)).toBe(`${"x".repeat(30)}\n… the page goes on, 371 more characters`);
});

const person: Person = { name: "boss", who: "owner", route: [] };
const args: Args = { url: "https://example.com", about: "магазин" };
test("turn prompt includes visitor context and the page as data", () => {
  const prompt = turnPrompt(person, args, { url: args.url, title: "Store", text: "button Buy", shot: "a.png", news: [] }, [], 2);
  expect(prompt).toContain("know only this: магазин");
  expect(prompt).toContain('Address: https://example.com');
  expect(prompt).toContain("button Buy");
  expect(prompt).toContain("2 answers left");
});

const complaint = (what: string, by = "boss", weight: 2): Complaint & { by: string; id?: number } => ({ what, where: "button Buy", weight, by });
test("numbers complaints in result order", () => {
  const results = [{ by: "boss", complaints: [complaint("slow")] }, { by: "phone", complaints: [complaint("small")] }] as Result[];
  expect(number(results)).toMatchObject([{ id: 1, what: "slow", by: "boss" }, { id: 2, what: "small", by: "phone" }]);
});

test("completion keeps only valid unique references and restores omitted complaints", () => {
  const said = [{ ...complaint("slow"), id: 1 }, { ...complaint("tiny", "phone", 1), id: 2 }];
  const joined: Problem[] = [{ title: "Slow", why: "wait", fix: "show progress", weight: 2, from: [1, 1, 99] }];
  expect(complete(joined, said)).toEqual([
    { title: "Slow", why: "wait", fix: "show progress", weight: 2, from: [1] },
    { title: "tiny", why: "button Buy", fix: "", weight: 1, from: [2] },
  ]);
});

test("report names testers and findings", () => {
  const results = [{ by: "boss", task: "buy tea.", state: "reached", opinion: "fine", complaints: [] }] as Result[];
  const said = [{ ...complaint("slow"), id: 1, shot: "boss-1.png" }];
  expect(report(args, results, [{ title: "Slow", why: "wait", fix: "show progress", weight: 2, from: [1] }], said, "/runs/r1"))
    .toContain("**Slow** (раздражает; boss)");
  expect(report(args, results, [], said, "/runs/r1")).toContain("Жалоб нет.");
});

function installWorld(failAll = false) {
  const calls: any[] = [], steps: string[] = [], artifacts: any[] = [], goals: any[] = [];
  vi.stubGlobal("now", async () => 123);
  vi.stubGlobal("exec", async ({ argv, stdin }: any) => {
    const script = argv[2];
    if (script.endsWith('printf %s "$HOME"')) return { exitCode: 0, stdout: "/home/fixture", stderr: "", timedOut: false };
    const endpoint = argv.at(-1);
    if (endpoint === "open") {
      const input = JSON.parse(stdin);
      if (input.id === "broken") throw Error("page failed");
      return { exitCode: 0, stdout: JSON.stringify({ url: args.url, title: "Store", text: "Buy", shot: "boss-1.png", news: [] }), stderr: "", timedOut: false };
    }
    if (endpoint === "act") return { exitCode: 0, stdout: "{}", stderr: "", timedOut: false };
    return { exitCode: 0, stdout: "", stderr: "", timedOut: false };
  });
  vi.stubGlobal("ask", async (prompt: string, options: any) => {
    calls.push({ prompt, route: options.route });
    if (prompt.startsWith("Several people")) throw Error("merge model unavailable");
    return { task: "buy tea", actions: [], complaints: [complaint("buy button unclear")], opinion: "okay", state: "reached" };
  });
  vi.stubGlobal("step", async (name: string, fn: (s: any) => unknown) => { steps.push(name); return fn({ exec: globalThis.exec, ask: globalThis.ask }); });
  vi.stubGlobal("artifact", async (...args: any[]) => artifacts.push(args));
  vi.stubGlobal("herder", async (...args: any[]) => goals.push(args));
  return { calls, steps, artifacts, goals, failAll };
}

test("one failed tester and failed merge still produce report and an L item", async () => {
  const world = installWorld();
  const result = await main({ ...args, topic: "focus-group", people: [person, { ...person, name: "broken" }] });
  expect(world.steps).toEqual(["tester-boss", "tester-broken"]);
  expect(world.artifacts).toHaveLength(1);
  expect(world.goals).toMatchObject([["goal_set", { topic: "focus-group", size: "L", state: "open" }]]);
  expect(result.dir).toBe("/home/fixture/agents-projects/focus-group/runs/r123");
  expect(result.complaints).toBe(1);
});

test("focus group uses the configured routes for screenshots and the final report", async () => {
  const world = installWorld();
  const route = [{ instance: "test-reviewer", model: "test-model" }];
  const people = defaultPeople(route, route).filter(tester => tester.name === "phone");
  await main({ ...args, people, textRoute: route, visualRoute: route });
  expect(world.calls).toHaveLength(3);
  expect(world.calls[1].prompt).toContain("Open these screenshots");
  expect(world.calls[2].prompt).toContain("Several people tried");
  for (const { route } of world.calls) {
    expect(route.find((place: any) => place.model)).toMatchObject({
      instance: "test-reviewer", model: "test-model",
    });
  }
});

test("all testers failing throws", async () => {
  vi.stubGlobal("now", async () => 123);
  vi.stubGlobal("exec", async ({ argv }: any) => argv.at(-1) === "open"
    ? { exitCode: 0, stdout: JSON.stringify({ error: "browser unavailable" }), stderr: "", timedOut: false }
    : { exitCode: 0, stdout: "", stderr: "", timedOut: false });
  vi.stubGlobal("step", async (_name: string, fn: (s: any) => unknown) => fn({ exec: globalThis.exec, ask: globalThis.ask }));
  vi.stubGlobal("ask", async () => ({}));
  await expect(main({ ...args, people: [person, { ...person, name: "phone" }] })).rejects.toThrow("no tester got through");
});
