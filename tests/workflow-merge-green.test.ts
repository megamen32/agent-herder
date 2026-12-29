import { afterEach, expect, test, vi } from "vitest";
import main, { apart, banned, keyOf, look, on, over, readyNow, repairStep, repairText, requested, serious, taken, useless, type Pull, type Thread } from "../crates/herder/workflows/merge-green.js";

afterEach(() => vi.unstubAllGlobals());

const hour = 3600000, time = 1000 * 24 * hour;
const green = { name: "test", app: "github-actions", state: "SUCCESS", run: 5 };
const red = { ...green, state: "FAILURE" };
const pull: Pull = { repo: "megamen32/App", number: 9, title: "Add a page", labels: [], author: "megamen32", fork: false, draft: false,
  head: "abc", branch: "feature", base: "main", mergeable: "MERGEABLE", merge: "CLEAN", rollup: "SUCCESS",
  committedMs: time - 3 * hour, updatedMs: time - 2 * hour, checkedMs: time - 2 * hour, checks: [green] };
const conflict = { ...pull, mergeable: "CONFLICTING" }, broken = { ...pull, checks: [red] };

test.each([
  ["a finished PR", {}, "ready"],
  ["a stranger's PR", { author: "someone" }, "not the owner's"],
  ["a PR from a fork", { fork: true }, "not the owner's"],
  ["a draft", { draft: true }, "draft"],
  ["a ban in the title", { title: "[trial, do not merge] x" }, "do not merge"],
  ["a ban in Russian", { title: "Проба, не сливать" }, "do not merge"],
  ["a ban as a label", { labels: ["do-not-merge"] }, "do not merge"],
  ["a word that only looks like a ban", { title: "Hold the store lock for every read" }, "ready"],
  ["the label hold", { labels: ["owner-hold"] }, "do not merge"],
  ["a repair of ci-repair", { branch: "ci-repair/5" }, "ci-repair merges it"],
  ["a repository that is off", { repo: "megamen32/Off" }, "repository is off"],
  ["an old head", { committedMs: time - 100 * hour }, "old"],
  ["a conflict", { mergeable: "CONFLICTING" }, "conflict"],
  ["a fresh conflict", { mergeable: "CONFLICTING", updatedMs: time - 60000 }, "settling"],
  ["a red check", { checks: [green, red] }, "red"],
  ["a running check beside a red one", { checks: [red, { ...green, state: "QUEUED" }] }, "checks are running"],
  ["everything skipped", { checks: [] }, "no checks"],
  ["only the review bot is content", { checks: [{ ...green, app: "status" }] }, "no checks"],
  ["GitHub does not know about conflicts yet", { mergeable: "UNKNOWN" }, "GitHub is still counting"],
  ["a required check is missing", { merge: "BLOCKED" }, "blocked by the branch rules"],
  ["reviewers get a few minutes", { checkedMs: time - 60000 }, "settling"],
] as [string, Partial<Pull>, string][])("%s", (_, over, said) => {
  expect(look({ ...pull, ...over }, [], ["megamen32/Off"], time)).toBe(said);
});

test("a PR built on another PR waits for it", () => {
  expect(look({ ...pull, base: "below" }, [{ ...pull, number: 8, branch: "below" }], [], time)).toBe("waits for the PR below it");
});

const remark: Thread = { resolved: false, outdated: false, author: "chatgpt-codex-connector", last: "chatgpt-codex-connector",
  url: "https://github.com/x", body: "![P1 Badge](x) Use the actual run" };
test.each([
  [{}, 1], [{ resolved: true }, 0], [{ outdated: true }, 0], [{ last: "megamen32" }, 0],
  [{ body: "![P2 Badge](x) nit" }, 0], [{ author: "coderabbitai", body: "_🟠 Major_ breaks" }, 1],
] as [Partial<Thread>, number][])("review remark %j holds %d", (over, count) => expect(serious([{ ...remark, ...over }])).toHaveLength(count));

test("only a line that begins with the ban counts", () => {
  expect(banned("Text\n**Do not merge before the rollout**")).toBe(true);
  expect(banned("PRs titled do not merge are left alone")).toBe(false);
});

test.each([
  ["red: run it again for free first", broken, [], {}, {}, "rerun"],
  ["still red after the rerun", broken, [], {}, { "megamen32/App#9@abc": 1 }, "repair"],
  ["a conflict needs no rerun", conflict, [], {}, {}, "repair"],
  ["somebody is at it", conflict, [{ id: "pr-app-9", state: "active" }], {}, {}, "leave"],
  ["the first repair was not enough", conflict, [{ id: "pr-app-9", state: "done" }], { "megamen32/App#9": 1 }, {}, "repair"],
  ["two repairs did not help", conflict, [], { "megamen32/App#9": 2 }, {}, "stuck"],
  ["already told", conflict, [{ id: "pr-app-9-stuck", state: "cancelled" }], { "megamen32/App#9": 2 }, {}, "leave"],
] as [string, Pull, any[], any, any, string][])("%s", (_, p, items, tries, reruns, step) => {
  expect(repairStep(p, items, tries, reruns)).toBe(step);
});

test.each([
  [{ note: "Repair https://github.com/megamen32/App/pull/9" }, true], [{ topic: "App", text: "PR #9 is red" }, true],
  [{ topic: "App", text: "PR #90 is red" }, false], [{ topic: "Other", text: "PR #9" }, false],
  [{ topic: "App", text: "PR #9", state: "done" }, false], [{ topic: "App", text: "PR #9", from: "merge-green" }, false],
] as [any, boolean][])("item %j has the PR: %s", (item, is) => expect(Boolean(taken(pull, [{ id: "x", state: "open", ...item }]))).toBe(is));

test("items of PRs that are gone close, those in work and of others stay", () => {
  const item = (id: string, state = "open", from = "merge-green") => ({ id, state, from });
  expect(over([item("pr-app-9"), item("pr-app-8"), item("pr-app-7", "active"), item("pr-app-6", "open", "x"), item("pr-app-9-stuck")], [pull])).toEqual(["pr-app-8"]);
});

test("the worker learns the reason and the limits", () => {
  expect(repairText(pull, "It conflicts with main.")).toMatch(/pull\/9\nIt conflicts with main\.[\s\S]*never merge/);
});

function world(pulls: Pull[], { threads = [] as Thread[], body = "Requested: item app/page", update = "Updating pull request branch.", tasks = [] as any[], refuse = "", files = { ours: [] as string[], theirs: [] as string[] } as any, seen = true } = {}) {
  let hiccups = 1; // GitHub answers a heavy list with an error page now and then
  const saved = new Map<string, any>(), calls: string[][] = [], sets: any[] = [];
  if (seen) saved.set("seen", Object.fromEntries(pulls.map(p => [keyOf(p), p.head]))); // the look before found them ready too
  vi.stubGlobal("now", async () => time);
  vi.stubGlobal("state", { get: async (k: string) => saved.get(k) ?? null, set: async (k: string, v: any) => saved.set(k, v) });
  vi.stubGlobal("retry", async (times: number, act: () => Promise<any>) => {
    for (let n = 1; ; n++) try { return await act(); } catch (error) { if (n === times) throw error; }
  });
  vi.stubGlobal("ask", () => { throw Error("no model is asked"); });
  vi.stubGlobal("herder", async (tool: string, args: any) => { if (tool === "goal_list") return { tasks }; sets.push(args); return {}; });
  vi.stubGlobal("exec", async ({ argv, maxOutputBytes = 0 }: any) => {
    if (maxOutputBytes > 65536) throw Error("native execution arguments exceed or violate trusted policy");
    const script: string = argv[2], done = (stdout: string, exitCode = 0) => ({ exitCode, stdout, stderr: "HTTP 405", timedOut: false, truncated: false });
    expect(script).toMatch(/^export HOME=~\n/);
    if (script.includes("search(")) { // two PRs a page
      if (hiccups-- > 0) return done("", 1);
      const from = Number(argv[4] || 0), next = from + 2 < pulls.length ? String(from + 2) : null;
      return done([{ next }, ...pulls.slice(from, from + 2)].map(line => JSON.stringify(line)).join("\n"));
    }
    if (script.includes("reviewThreads")) return done(JSON.stringify({ body, threads }));
    if (script.includes("/compare/")) return files ? done(JSON.stringify(files)) : done("", 1);
    const verb = ["/merge", "update-branch", "gh run rerun", "refs/heads"].find(part => script.includes(part))!;
    calls.push([verb, ...argv.slice(4)]);
    if (verb === refuse) return done("", 1);
    return done(verb === "update-branch" ? update : "");
  });
  return { saved, calls, sets };
}

test("a finished PR is merged at the judged head without a model, PRs above it move to its base", async () => {
  expect(on.cron).toBe("*/5 * * * *");
  const { calls, sets } = world([pull, { ...pull, number: 10, base: "feature", branch: "above" }]);
  expect((await main()).told).toEqual({ "megamen32/App#9": "merged" });
  expect(calls).toEqual([["/merge", "megamen32/App", "9", "abc"], ["refs/heads", "megamen32/App", "main", "feature", "10"]]);
  expect(sets).toEqual([]);
});

test("one merge a repository in one look, the oldest first", async () => {
  const { calls } = world([pull, { ...pull, number: 8, branch: "b", committedMs: pull.committedMs - 1 }, { ...pull, repo: "megamen32/B" }]);
  expect((await main()).waiting).toEqual({ "next look": ["megamen32/App#9"] });
  expect(calls.filter(call => call[0] === "/merge").map(call => call.slice(1, 3))).toEqual([["megamen32/App", "8"], ["megamen32/B", "9"]]);
});

test("a refused merge leaves the branch alone", async () => {
  const { calls } = world([pull], { refuse: "/merge" });
  expect((await main()).told["megamen32/App#9"]).toContain("HTTP 405");
  expect(calls).toHaveLength(1);
});

test("day-old checks run again on the present base before the merge", async () => {
  const aged = { ...pull, committedMs: time - 30 * hour, updatedMs: time - 30 * hour, checkedMs: time - 30 * hour };
  const first = world([aged]);
  await main();
  expect(first.calls.map(call => call[0])).toEqual(["update-branch"]);
  const second = world([aged], { update: "There are no new commits on the base branch. (HTTP 422)" });
  await main();
  expect(second.calls.map(call => call[0])).toEqual(["update-branch", "/merge", "refs/heads"]);
});

test.each([
  ["the same folder", ["crates/a/x.ts"], ["crates/a/list.txt"], false], ["other folders", ["crates/a/x.ts"], ["crates/b/y.ts"], true],
  ["only texts", ["docs/a.md", "WISHES.md"], ["docs/b.md", "WISHES.md"], true], ["nothing new", ["a/x.ts"], [], true],
] as [string, string[], string[], boolean][])("main changed %s: apart", (_, ours, theirs, is) => expect(apart(ours, theirs)).toBe(is));

test("green apart, red together: main changed the same folder, so the checks run once more on top of it", async () => {
  const { calls } = world([pull], { files: { ours: ["flows/new.ts"], theirs: ["flows/list.txt"] } });
  expect((await main()).told["megamen32/App#9"]).toContain("checks run again");
  expect(calls.map(call => call[0])).toEqual(["update-branch"]);
  await main(); // main went on meanwhile: once is enough, else a busy repository never merges
  expect(calls.map(call => call[0])).toEqual(["update-branch", "/merge", "refs/heads"]);
});

test("an update that GitHub refused is tried again, not taken for done", async () => {
  const { calls } = world([pull], { files: { ours: ["flows/new.ts"], theirs: ["flows/list.txt"] }, update: "Server Error (HTTP 502)" });
  await main();
  await main();
  expect(calls.map(call => call[0])).toEqual(["update-branch", "update-branch"]);
});

test("GitHub does not tell the changed files: the merge goes on", async () => {
  const { calls } = world([pull], { files: null });
  await main();
  expect(calls[0][0]).toBe("/merge");
});

test("an unanswered P1 holds a green PR and goes to a cheap worker, the next PR is merged", async () => {
  const { calls, sets, saved } = world([pull], { threads: [remark] });
  await main();
  expect(calls).toEqual([]);
  expect(sets).toMatchObject([{ topic: "ci-repair", id: "pr-app-9", size: "S", text: expect.stringContaining(remark.url) }]);
  expect(saved.get("tries")).toEqual({ "megamen32/App#9": 1 });
});

test("a PR that another item repairs is left to it", async () => {
  const { sets } = world([conflict], { tasks: [{ id: "x", state: "active", topic: "App", note: "Repair PR #9" }] });
  expect((await main()).waiting).toEqual({ "another item repairs it": ["megamen32/App#9"] });
  expect(sets).toEqual([]);
});

test.each([
  ["Requested: item app/page, filed by lead", true], ["_Requested by **h** · [project thread](x)_", true],
  ["## По чьей просьбе\n\nВладелец: «сделай»", true], ["## По чьей просьбе\n\n<!-- Слова владельца -->\n\n## Что", false], ["Fix a bug", false],
] as [string, boolean][])("description %j tells by whose request: %s", (body, is) => expect(requested(body)).toBe(is));

test("a missing request is told and holds nothing", async () => {
  const { calls } = world([pull], { body: "Fix" });
  expect((await main()).told["megamen32/App#9"]).toContain("by whose request");
  expect(calls[0][0]).toBe("/merge");
});

test("a cheap worker only proposes to close, the stronger look is asked once", async () => {
  const item = { id: "pr-app-9", state: "done", from: "merge-green", note: "Looked.\nUSELESS: main has it since abc" };
  expect([useless(item), useless({ ...item, state: "open" }), useless(undefined)]).toEqual(["USELESS: main has it since abc", null, null]);
  const { sets, calls } = world([conflict], { tasks: [item] });
  await main();
  await main();
  expect(sets).toMatchObject([{ topic: "pr-second-look", id: "close-pr-app-9", size: "S", text: expect.stringContaining("main has it since abc") }]);
  expect(calls).toEqual([]);
});

test("a ban in the description is obeyed", async () => {
  const { calls, sets } = world([pull], { body: "Do not merge before Monday" });
  await main();
  expect([calls, sets]).toEqual([[], []]);
});

test("a red PR is run again once, then handed out; two new repairs a look at most", async () => {
  const { calls, sets, saved } = world([broken]);
  await main();
  expect(calls).toEqual([["gh run rerun", "megamen32/App", "5"]]);
  await main();
  expect(calls).toHaveLength(1);
  expect(sets).toMatchObject([{ id: "pr-app-9", text: expect.stringContaining("Failed checks: test.") }]);
  expect(saved.get("reruns")).toEqual({ "megamen32/App#9@abc": time });
  const many = world([1, 2, 3].map(number => ({ ...conflict, number })));
  await main();
  expect(many.sets).toHaveLength(2);
});

test("a switched-off repository is left alone, the saved list replaces the default", async () => {
  const live = { ...pull, repo: "megamen32/ServersAdministartion" };
  const { calls, saved } = world([live]);
  await main();
  expect(calls).toEqual([]);
  saved.set("off", []);
  await main();
  await main(); // it takes two looks
  expect(calls[0][0]).toBe("/merge");
});

test("a PR is touched only when two looks in a row find the same head ready", async () => {
  const { calls, saved } = world([pull], { seen: false });
  expect((await main()).waiting).toEqual({ "ready, one more look": ["megamen32/App#9"] });
  expect(calls).toEqual([]);
  expect(saved.get("seen")).toEqual({ "megamen32/App#9": "abc" });
  expect((await main()).told).toEqual({ "megamen32/App#9": "merged" });
});

// While a job is run again GitHub drops its old check for some seconds: #1716 looked green without its cancelled one.
test("a failed check that is missing for one look does not make the PR ready", async () => {
  const list = [{ ...pull, updatedMs: time - 1000, checks: [green, red] }];
  const { calls, saved } = world(list, { seen: false });
  await main();
  list[0] = pull;
  await main();
  list[0] = { ...pull, checks: [green, { ...green, state: "QUEUED" }] };
  await main();
  expect(calls).toEqual([]);
  expect(saved.get("seen")).toEqual({});
});

test.each([
  ["a ready one with its head", [pull], [], time, { "megamen32/App#9": "abc" }],
  ["a pushed commit gives a new head", [{ ...pull, head: "def" }], [], time, { "megamen32/App#9": "def" }],
  ["the same number in two repositories", [pull, { ...pull, repo: "megamen32/Other" }], [], time, { "megamen32/App#9": "abc", "megamen32/Other#9": "abc" }],
  ["a repository that is off", [pull], ["megamen32/App"], time, {}],
  ["checks still running", [{ ...pull, checks: [{ ...green, state: "QUEUED" }] }], [], time, {}],
  ["red", [broken], [], time, {}],
  ["changed a second ago", [{ ...pull, updatedMs: time }], [], time + 1000, {}],
  ["none", [], [], time, {}],
])("readyNow: %s", (_, pulls, off, now, found) => expect(readyNow(pulls, off, now)).toEqual(found));
