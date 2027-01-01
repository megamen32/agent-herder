import { afterEach, expect, test, vi } from "vitest";
import main, { apart, banned, batches, halves, inherited, keyOf, look, members, on, over, readyNow, repairStep, repairText, requested, serious, taken, useless, type Pull, type Thread } from "../crates/herder/workflows/merge-green.js";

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
  ["checks that somebody cancelled two hours ago", { checks: [green, { ...red, state: "CANCELLED" }] }, "its checks were cancelled"],
  ["cancelled and nobody came back for it", { committedMs: time - 5 * hour, updatedMs: time - 4 * hour, checkedMs: time - 4 * hour, checks: [{ ...red, state: "CANCELLED" }] }, "red"],
  ["a real failure beside a cancelled one", { checks: [red, { ...red, state: "CANCELLED" }] }, "red"],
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
  ["cancelled: a run costs nothing", { ...pull, checks: [{ ...red, state: "CANCELLED" }] }, [], {}, {}, "rerun"],
  ["cancelled again: there is nothing to repair", { ...pull, checks: [{ ...red, state: "CANCELLED" }] }, [], {}, { "megamen32/App#9@abc": 1 }, "leave"],
  ["a conflict needs no rerun", conflict, [], {}, {}, "repair"],
  ["somebody is at it", conflict, [{ id: "pr-app-9", state: "active" }], {}, {}, "leave"],
  ["its worker was lost just now and may still be at it", conflict, [{ id: "pr-app-9", state: "blocked", at: new Date(time - hour).toISOString() }], {}, {}, "leave"],
  ["its worker was lost hours ago", conflict, [{ id: "pr-app-9", state: "blocked", at: new Date(time - 3 * hour).toISOString() }], { "megamen32/App#9": 1 }, {}, "repair"],
  ["the first repair was not enough", conflict, [{ id: "pr-app-9", state: "done" }], { "megamen32/App#9": 1 }, {}, "repair"],
  ["two repairs did not help", conflict, [], { "megamen32/App#9": 2 }, {}, "stuck"],
  ["already told", conflict, [{ id: "pr-app-9-stuck", state: "cancelled" }], { "megamen32/App#9": 2 }, {}, "leave"],
] as [string, Pull, any[], any, any, string][])("%s", (_, p, items, tries, reruns, step) => {
  expect(repairStep(p, items, tries, reruns, time)).toBe(step);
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

function world(pulls: Pull[], { threads = [] as Thread[], body = "Requested: item app/page", update = "Updating pull request branch.", tasks = [] as any[], refuse = "", files = { ours: [] as string[], theirs: [] as string[] } as any, seen = true, conflicts = [] as string[], touches = {} as { [number: string]: string[] }, baseRed = [] as string[], queuedRuns = ["500", "500", "500", "stopped"] as string[], integrated = [] as string[], initialReruns = {}, jointScopes = {} } = {}) {
  let hiccups = 1; // GitHub answers a heavy list with an error page now and then
  const saved = new Map<string, any>(), calls: string[][] = [], sets: any[] = [], searchScripts: string[] = [];
  saved.set("reruns", initialReruns);
  saved.set("jointScopes", jointScopes);
  if (seen) saved.set("seen", Object.fromEntries(pulls.map(p => [keyOf(p), p.head]))); // the look before found them ready too
  vi.stubGlobal("now", async () => time);
  vi.stubGlobal("state", { get: async (k: string) => saved.get(k) ?? null, set: async (k: string, v: any) => saved.set(k, v) });
  vi.stubGlobal("retry", async (times: number, act: () => Promise<any>) => {
    for (let n = 1; ; n++) try { return await act(); } catch (error) { if (n === times) throw error; }
  });
  vi.stubGlobal("ask", () => { throw Error("no model is asked"); });
  vi.stubGlobal("herder", async (tool: string, args: any) => { if (tool === "goal_list") return { tasks }; sets.push(args); return {}; });
  vi.stubGlobal("exec", async ({ argv, maxOutputBytes = 0 }: any) => {
    if (maxOutputBytes > 65536 || argv.length > 256) throw Error("native execution arguments exceed or violate trusted policy");
    const script: string = argv[2], done = (stdout: string, exitCode = 0) => ({ exitCode, stdout, stderr: "HTTP 405", timedOut: false, truncated: false });
    expect(script).toMatch(/^export HOME=~\n/);
    expect(script).not.toContain("${deleteRef}");
    if (script.includes("search(")) { // two PRs a page
      searchScripts.push(script);
      if (hiccups-- > 0) return done("", 1);
      const from = Number(argv[4] || 0), next = from + 2 < pulls.length ? String(from + 2) : null;
      return done([{ next }, ...pulls.slice(from, from + 2)].map(line => JSON.stringify(line)).join("\n"));
    }
    if (script.includes("reviewThreads")) return done(JSON.stringify({ body, threads }));
    if (script.includes("/pulls/$2/files") && script.includes("--paginate")) return done((touches[argv[5]] ?? []).join("\n"));
    if (script.includes("# base\n")) return done(baseRed.join("\n"));
    if (script.startsWith("export HOME=~\nours=")) return files ? done(JSON.stringify(files)) : done("", 1);
    const verb = /# (batch|open|cancel|landed|close|queued|integrated|drop ref)\n/.exec(script)?.[1] ?? ["/merge", "update-branch", "gh run rerun", "refs/heads"].find(part => script.includes(part))!;
    calls.push([verb, ...argv.slice(4)]);
    if (verb === refuse) return done("", 1);
    if (verb === "batch") return done(argv.slice(8).map((one: string) => {
      const n = one.split(":")[0];
      return conflicts.includes(n) ? `conflict:${n}` : n;
    }).join("\n"));
    if (verb === "queued") return done(queuedRuns.shift() ?? "");
    if (verb === "open") return done("51\n");
    if (verb === "integrated") return done(argv.slice(6).filter((head: string) => integrated.includes(head)).join("\n"));
    return done(verb === "update-branch" ? update : "");
  });
  return { saved, calls, sets, searchScripts };
}

test("a finished PR is merged at the judged head without a model, PRs above it move to its base", async () => {
  expect(on.cron).toBe("*/5 * * * *");
  const { calls, sets } = world([pull, { ...pull, number: 10, base: "feature", branch: "above" }]);
  expect((await main()).told).toEqual({ "megamen32/App#9": "merged" });
  expect(calls).toEqual([["/merge", "megamen32/App", "9", "abc", "squash"], ["refs/heads", "megamen32/App", "main", "feature", "10"]]);
  expect(sets).toEqual([]);
});

// Live 30.12: with `(user:a OR user:b)` the ISSUE search answers 0 pull requests and nothing was ever merged.
// Several `user:` qualifiers side by side already mean either of them.
test("the owner scan names both owners side by side, with no boolean operator", async () => {
  const { searchScripts } = world([pull]);
  await main();
  expect(searchScripts.some(script => script.includes('search(query:"is:pr is:open user:megamen32 user:bezrabot archived:false"'))).toBe(true);
});

test("a green PR in the second owner repository is merged the same way", async () => {
  const { calls } = world([{ ...pull, repo: "bezrabot/exmanager-core", number: 6, branch: "occasion-store" }]);
  expect((await main()).told).toEqual({ "bezrabot/exmanager-core#6": "merged" });
  expect(calls[0]).toEqual(["/merge", "bezrabot/exmanager-core", "6", "abc", "squash"]);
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
  ["only texts", ["docs/a.md", "AGENTS.md"], ["docs/b.md", "AGENTS.md"], true], ["nothing new", ["a/x.ts"], [], true],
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
  expect(sets[0].text).toContain('goal_list with {"topic":"app"}');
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

// More than eight PRs that wait for a machine go through the checks together.
const queued = { ...green, state: "QUEUED", run: 7 };
const waitingPull = (number: number): Pull => ({ ...pull, number, branch: `b${number}`, head: `h${number}`, checks: [{ ...queued, run: number }] });
const nine = Array.from({ length: 9 }, (_, i) => waitingPull(i + 1));
const batch: Pull = { ...pull, number: 50, title: "Batch of 4 PRs: #1 #2 #3 #4", branch: "merge-batch/1", head: "hb" };

test("members: only a branch of ours names them", () => {
  expect(members(batch)).toEqual([1, 2, 3, 4]);
  expect(members({ ...batch, branch: "feature" })).toEqual([]);
});

test("a member is left alone while its batch is open", () => {
  expect(look(nine[0], [...nine, batch], [], time)).toBe("in a batch");
  expect(look({ ...nine[0], checks: [{ ...queued, state: "CANCELLED" }] }, [...nine, batch], [], time)).toBe("in a batch");
  expect(look({ ...nine[0], repo: "megamen32/Other" }, [batch], [], time)).toBe("checks are running");
});

test.each([
  ["nine that wait", nine, {}, [1, 2, 3, 4, 5, 6, 7, 8, 9]],
  ["two are enough (owner, 30.12.2026)", nine.slice(7), {}, [8, 9]],
  ["a single one goes on alone", nine.slice(8), {}, null],
  ["one that still waits for a machine joins, whatever runs already", [nine[1], { ...nine[0], checks: [queued, { ...queued, state: "IN_PROGRESS" }] }], {}, [2, 1]],
  ["one whose last check runs goes on alone", [nine[1], { ...nine[0], checks: [{ ...queued, state: "IN_PROGRESS" }] }], {}, null],
  ["an old cancellation does not hide a new waiter", [nine[1], { ...nine[0], checks: [queued, { ...red, state: "CANCELLED" }] }], {}, [2, 1]],
  ["a red one is no candidate", [nine[1], { ...nine[0], checks: [queued, red] }], {}, null],
  ["a fresh push is no candidate", [nine[1], { ...nine[0], committedMs: time - 60000 }], {}, null],
  ["one that a batch gave back proves itself alone", nine.slice(0, 2), { "megamen32/App#1@alone@h1": 1 }, null],
  ["one successor gathers everyone beside a started batch", [...nine, { ...batch, title: "Batch of 2 PRs: #20 #21" }], {}, [1, 2, 3, 4, 5, 6, 7, 8, 9]],
  ["two bases are two queues", [nine[0], { ...nine[1], base: "release" }], {}, null],
])("batches: %s", (_, pulls, reruns, found) =>
  expect(batches(pulls as Pull[], [], time, reruns as any).map(plan => plan.incoming.map(p => p.number))).toEqual(found ? [found] : []));

test("the sole queued batch takes every newcomer, without the old size cap", () => {
  const prior = { ...batch, checks: [queued] };
  const incoming = Array.from({ length: 25 }, (_, i) => waitingPull(i + 10));
  expect(batches([...incoming, prior, ...nine.slice(0, 4)], [], time, {}))
    .toEqual([{ extend: prior, incoming }]);
});

test("a successor gathers the last waiter once the front batch started", () => {
  const prior = { ...batch, checks: [queued, { ...queued, state: "IN_PROGRESS" }] };
  expect(batches([prior, nine[8]], [], time, {})).toEqual([{ incoming: [nine[8]] }]);
});

test("a batch with no Actions receipt is not rebuilt while GitHub registers it", () => {
  expect(batches([{ ...batch, checks: [] }, ...nine], [], time, {})).toEqual([]);
});

test("joint conflicts are held for repair until the candidate head changes", () => {
  const held = { "megamen32/App#1@joint@h1": time };
  expect(batches(nine.slice(0, 2), [], time, held)).toEqual([]);
  const repaired = { ...nine[0], head: "repaired" };
  expect(batches([repaired, nine[1]], [], time, held)).toEqual([{ incoming: [repaired, nine[1]] }]);
});

test("a PR that joins others by hand (#1887) holds its members, even as a draft", () => {
  const joined = { ...pull, number: 60, branch: "joined", joins: [1, 2] };
  expect(look(nine[0], [...nine, joined], [], time)).toBe("in a batch");
  expect(look(nine[1], [...nine, { ...joined, draft: true }], [], time)).toBe("in a batch");
  expect(look(nine[2], [...nine, joined], [], time)).toBe("checks are running");
  expect(look(nine[0], [...nine, { ...joined, author: "somebody" }], [], time)).toBe("checks are running");
  expect(look(joined, [...nine, joined], [], time)).toBe("ready");
});

test("a PR that joins others is merged with its history, so that GitHub closes the members", async () => {
  const { calls } = world([{ ...pull, joins: [1, 2] }]);
  expect((await main()).told).toEqual({ "megamen32/App#9": "merged" });
  expect(calls[0]).toEqual(["/merge", "megamen32/App", "9", "abc", "merge"]);
});

test("halves", () => {
  expect(halves([1, 2, 3])).toEqual([[1, 2], [3]]);
  expect(halves([1, 2])).toEqual([[1], [2]]);
});

const script = (calls: string[][], verb: string) => calls.filter(call => call[0] === verb).map(call => call.slice(1));

test("nine waiting PRs become one batch and give their places in the queue back", async () => {
  const { calls } = world(nine, { conflicts: ["3"] });
  const { told } = await main();
  expect(script(calls, "batch")[0].slice(0, 2)).toEqual(["megamen32/App", "main"]);
  expect(script(calls, "batch")[0].slice(4)).toEqual(nine.map(p => `${p.number}:${p.head}`));
  expect(script(calls, "open")[0]).toContain("Batch of 8 PRs: #1 #2 #4 #5 #6 #7 #8 #9");
  expect(script(calls, "cancel")).toEqual([["megamen32/App", "1:h1", "2:h2", "4:h4", "5:h5", "6:h6", "7:h7", "8:h8", "9:h9"]]);
  expect(told["megamen32/App batch"]).toContain("#9");
});

test("growing a queued batch publishes all compatible heads before freeing any slots", async () => {
  const prior = { ...batch, checks: [queued], batchHeads: { 1: "h1", 2: "h2", 3: "h3", 4: "h4" } };
  const { calls, sets } = world([prior, ...nine.slice(0, 4).map(cancelled), ...nine.slice(4)], { conflicts: ["6"] });
  await main();
  expect(script(calls, "batch")[0].slice(3)).toEqual(["hb", ...nine.slice(4).map(p => `${p.number}:${p.head}`)]);
  expect(script(calls, "open")[0]).toContain("Batch of 8 PRs: #1 #2 #3 #4 #5 #7 #8 #9");
  expect(script(calls, "open")[0][4]).toContain("Replaces batch: #50");
  expect(calls.map(call => call[0])).toEqual(["queued", "batch", "queued", "open", "queued", "cancel", "queued", "close", "cancel"]);
  expect(script(calls, "cancel")).toEqual([["megamen32/App", "500:hb"], ["megamen32/App", "5:h5", "7:h7", "8:h8", "9:h9"]]);
  expect(sets).toMatchObject([{ id: "pr-app-6", text: expect.stringContaining("It conflicts with the joined changes for main") }]);
});

test("if the old check starts during the build no published batch or cancellation replaces it", async () => {
  const prior = { ...batch, checks: [queued], batchHeads: { 1: "h1", 2: "h2", 3: "h3", 4: "h4" } };
  const { calls } = world([prior, ...nine.slice(0, 4).map(cancelled), ...nine.slice(4)], { queuedRuns: ["500", ""] });
  await main();
  expect(calls.map(call => call[0])).toEqual(["queued", "batch", "queued", "drop ref"]);
});

test("a published successor is reconciled on the next look if the old batch has not started", async () => {
  const prior = { ...batch, checks: [queued], batchHeads: { 1: "h1", 2: "h2", 3: "h3", 4: "h4" } };
  const successor = { ...prior, branch: "merge-batch/new", number: 51, replaces: 50, batchHeads: { ...prior.batchHeads, 5: "h5" } };
  const { calls } = world([prior, successor, ...nine.slice(0, 4).map(cancelled), nine[4]], { queuedRuns: ["stopped"] });
  await main();
  expect(calls.map(call => call[0])).toEqual(["queued", "close", "cancel"]);
  expect(script(calls, "cancel")).toEqual([["megamen32/App", "5:h5"]]);
});

test("a predecessor starting after publication leaves only the original batch and member jobs", async () => {
  const prior = { ...batch, checks: [queued], batchHeads: { 1: "h1", 2: "h2", 3: "h3", 4: "h4" } };
  const pulls = [prior, ...nine.slice(0, 4).map(cancelled), ...nine.slice(4)];
  const { calls } = world(pulls, { queuedRuns: ["500", "500", ""] });
  await main();
  expect(script(calls, "close")).toEqual([["megamen32/App", "51", expect.stringContaining("merge-batch/")]]);
  expect(script(calls, "cancel")).toEqual([]);
});

test("reconciliation drops a duplicate when the predecessor has started", async () => {
  const prior = { ...batch, checks: [queued], batchHeads: { 1: "h1", 2: "h2", 3: "h3", 4: "h4" } };
  const successor = { ...prior, branch: "merge-batch/new", number: 51, replaces: 50, batchHeads: { ...prior.batchHeads, 5: "h5" } };
  const { calls } = world([prior, successor, ...nine.slice(0, 4).map(cancelled), nine[4]], { queuedRuns: [""] });
  await main();
  expect(script(calls, "close")).toEqual([["megamen32/App", "51", "merge-batch/new"]]);
  expect(script(calls, "cancel")).toEqual([]);
});

test("large joins and cancellations fit the native argument cap without limiting the batch", async () => {
  const waiters = Array.from({ length: 270 }, (_, i) => waitingPull(i + 100));
  const { calls } = world(waiters);
  await main();
  expect(script(calls, "batch").flatMap(call => call.slice(4))).toEqual(waiters.map(p => `${p.number}:${p.head}`));
  expect(script(calls, "open")).toHaveLength(1);
  expect(script(calls, "cancel").flatMap(call => call.slice(1))).toEqual(waiters.map(p => `${p.number}:${p.head}`));
});

test("a failed rebuild returns cancelled member checks to their PRs", async () => {
  const prior = { ...batch, mergeable: "CONFLICTING" };
  const { calls } = world([prior, ...nine.slice(0, 4).map(cancelled)], { refuse: "batch" });
  await main();
  expect(script(calls, "open")).toEqual([]);
  expect(script(calls, "gh run rerun")).toHaveLength(4);
});

test.each([true, false])("a missing member is counted only if its exact head is on the base (%s)", async alreadyMerged => {
  const successor = { ...batch, batchHeads: { 4: "h4", 5: "h5" } };
  const { calls } = world([successor, cancelled(nine[4])], { integrated: alreadyMerged ? ["h4"] : [] });
  await main();
  expect(script(calls, "/merge")).toHaveLength(alreadyMerged ? 1 : 0);
});

test("a finished joint repair cannot pin the same head forever", async () => {
  const p = { ...pull, number: 71 };
  const { calls, saved } = world([p], {
    tasks: [{ id: "pr-app-71", state: "done" }],
    initialReruns: { "megamen32/App#71@joint@abc": time - 60000 },
  });
  await main();
  expect(script(calls, "/merge")).toHaveLength(1);
  expect(saved.get("reruns")["megamen32/App#71@joint@abc"]).toBeUndefined();
});

test.each([true, false])("an active repair holds the same head only while its conflict scope is open (%s)", async batchOpen => {
  const p = { ...pull, number: 71 };
  const joined = { ...pull, number: 51, checks: [queued] };
  const key = "megamen32/App#71@joint@abc";
  const { calls, saved } = world(batchOpen ? [p, joined] : [p], {
    tasks: [{ id: "pr-app-71", state: "active" }],
    initialReruns: { [key]: time - 60000 },
    jointScopes: { [key]: { [keyOf(joined)]: "" } },
  });
  await main();
  expect(script(calls, "/merge")).toHaveLength(batchOpen ? 0 : 1);
  expect(Boolean(saved.get("reruns")[key])).toBe(batchOpen);
});

test("a PR with an unanswered P1 stays out of the batch", async () => {
  const { calls } = world(nine, { threads: [remark] });
  await main();
  expect(calls).toEqual([]);
});

test("a green batch is merged with its history, so that GitHub closes the members", async () => {
  const { calls } = world([batch, ...nine.slice(0, 4)]);
  expect((await main()).told[keyOf(batch)]).toBe("merged 4 PRs");
  expect(script(calls, "/merge")).toEqual([["megamen32/App", "50", "hb", "merge"]]);
  expect(script(calls, "landed")[0].slice(0, 3)).toEqual(["megamen32/App", "main", "merge-batch/1"]);
  expect(script(calls, "landed")[0].slice(3)).toEqual(["1:b1:", "2:b2:", "3:b3:", "4:b4:"]);
});

test("a green batch with a withdrawn member is built again without it", async () => {
  const { calls } = world([batch, ...nine.slice(0, 3), { ...nine[3], draft: true }]);
  await main();
  expect(script(calls, "/merge")).toEqual([]);
  expect(script(calls, "close")).toEqual([["megamen32/App", "50", "merge-batch/1"]]);
  expect(script(calls, "open")[0]).toContain("Batch of 3 PRs: #1 #2 #3");
});

test("a red batch whose culprit was made a draft goes on at once and whole without it", async () => {
  const { calls } = world([{ ...batch, checks: [red] }, ...nine.slice(0, 3), { ...nine[3], draft: true }]);
  await main();
  expect(script(calls, "gh run rerun")).toEqual([]);
  expect(script(calls, "open").map(call => call[3])).toEqual(["Batch of 3 PRs: #1 #2 #3"]);
});

test("a PR joined by hand holds others back from its files only while it is on its way", async () => {
  const joined = { ...pull, number: 60, branch: "joined", joins: [1, 2], checks: [queued] }, one = { ...pull, number: 20, branch: "b20" };
  const touches = { 60: ["src/b.ts"], 20: ["src/b.ts"] };
  const going = world([joined, one], { touches });
  expect((await main()).told["megamen32/App#20"]).toBe("waits for the batch #60, which changes the same files");
  expect(going.calls).toEqual([]);
  world([{ ...joined, checks: [red] }, one], { touches });
  expect((await main()).told["megamen32/App#20"]).toBe("merged");
});

const cancelled = (p: Pull) => ({ ...p, checks: [{ ...p.checks[0], state: "CANCELLED" }] });

test("a red batch runs once more, then goes on in halves; a single one gets its own checks back", async () => {
  const list = [{ ...batch, title: "Batch of 3 PRs: #1 #2 #3", checks: [red] }, ...nine.slice(0, 3).map(cancelled)];
  const { calls, saved, sets } = world(list);
  expect((await main()).told[keyOf(batch)]).toBe("rerun");
  calls.length = 0;
  await main();
  expect(script(calls, "close")).toEqual([["megamen32/App", "50", "merge-batch/1"]]);
  expect(script(calls, "open").map(call => call[3])).toEqual(["Batch of 2 PRs: #1 #2"]);
  expect(script(calls, "gh run rerun")).toEqual([["megamen32/App", "3"]]);
  expect(saved.get("reruns")["megamen32/App#3@alone@h3"]).toBe(time);
  expect(sets).toEqual([]); // no repair item
});

test("a batch that conflicts with its base is built again whole", async () => {
  const { calls } = world([{ ...batch, mergeable: "CONFLICTING" }, ...nine.slice(0, 4).map(cancelled)], { conflicts: ["2"] });
  await main();
  expect(script(calls, "open")[0]).toContain("Batch of 3 PRs: #1 #3 #4");
  expect(script(calls, "gh run rerun")).toEqual([["megamen32/App", "2"]]);
});

test("a repository without merge commits gets no batch", async () => {
  const { calls } = world(nine, { refuse: "batch" });
  await main();
  expect(script(calls, "open")).toEqual([]);
  expect(script(calls, "cancel")).toEqual([]);
});

test("while a batch is open, a finished PR with the same files waits for it, another one goes on", async () => {
  const list = [batch, ...nine.slice(0, 4), { ...pull, number: 20, branch: "b20" }].map((p, i) => i ? p : { ...p, checks: [queued] });
  const same = world(list, { touches: { 50: ["src/a.ts", "src/b.ts"], 20: ["src/b.ts"] } });
  expect((await main()).told["megamen32/App#20"]).toBe("waits for the batch #50, which changes the same files");
  expect(same.calls).toEqual([]);
  const other = world(list, { touches: { 50: ["src/a.ts"], 20: ["src/b.ts"] } });
  expect((await main()).told["megamen32/App#20"]).toBe("merged");
  expect(script(other.calls, "/merge")).toHaveLength(1);
});

test.each([
  [["test"], ["test"], true], [["Browser fixture"], ["Browser (full tier) / Browser fixture"], true],
  [["test", "lint"], ["test"], false], [["test"], [], false], [[], ["test"], false],
] as [string[], string[], boolean][])("red %j on a base with %j red is the base's own: %s", (red, base, is) => expect(inherited(red, base)).toBe(is));

test("main itself is red: nobody is blamed, and afterwards the PR comes up to the whole main", async () => {
  const sick = world([broken], { baseRed: ["CI / test"] });
  expect((await main()).waiting).toEqual({ "main itself is red": ["megamen32/App#9"] });
  expect([sick.calls, sick.sets]).toEqual([[], []]);
  const whole = world([broken]);
  whole.saved.set("reruns", sick.saved.get("reruns"));
  expect((await main()).told["megamen32/App#9"]).toBe("main is whole again: brought up to date");
  expect(whole.calls.map(call => call[0])).toEqual(["update-branch"]);
  expect(whole.saved.get("reruns")).toEqual({});
});

test("a batch over a red main is built again whole, not halved, once main is whole", async () => {
  const { calls, saved } = world([{ ...batch, title: "Batch of 3 PRs: #1 #2 #3", checks: [red] }, ...nine.slice(0, 3).map(cancelled)]);
  saved.set("reruns", { [`${keyOf(batch)}@base`]: time });
  await main();
  expect(script(calls, "open").map(call => call[3])).toEqual(["Batch of 3 PRs: #1 #2 #3"]);
});
