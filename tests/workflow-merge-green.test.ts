import { afterEach, expect, test, vi } from "vitest";
import main, { apart, banned, checkRecovery, inherited, keyOf, look, on, over, readyNow, repairStep, repairText, requested, serious, taken, useless, type Pull, type Thread } from "../crates/herder/workflows/merge-green.js";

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

function world(pulls: Pull[], { threads = [] as Thread[], body = "Requested: item app/page", update = "Updating pull request branch.", tasks = [] as any[], refuse = "", files = { ours: [] as string[], theirs: [] as string[] } as any, seen = true, mode = "", touches = {} as { [number: string]: string[] }, baseRed = [] as string[], requireReserved = false, pins = [] as [number, string][], standing = [] as number[] } = {}) {
  let hiccups = 1; // GitHub answers a heavy list with an error page now and then
  const saved = new Map<string, any>(), calls: string[][] = [], sets: any[] = [], searchScripts: string[] = [];
  if (seen) saved.set("seen", Object.fromEntries(pulls.map(p => [keyOf(p), p.head]))); // the look before found them ready too
  const decide = vi.fn(async () => standing);
  vi.stubGlobal("decide", decide);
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
      searchScripts.push(script);
      if (hiccups-- > 0) return done("", 1);
      const from = Number(argv[4] || 0), next = from + 2 < pulls.length ? String(from + 2) : null;
      return done([{ next }, ...pulls.slice(from, from + 2)].map(line => JSON.stringify(line)).join("\n"));
    }
    if (script.includes("reviewThreads")) return done(JSON.stringify({ body, threads }));
    if (script.includes("--paginate")) return done((touches[argv[5]] ?? []).join("\n"));
    if (script.includes("# base\n")) return done(baseRed.join("\n"));
    if (script.includes("/compare/")) return files ? done(JSON.stringify(files)) : done("", 1);
    if (script.includes("standing-integration.py") && argv[4] === "mode") return done(mode);
    if (script.includes("branches/integration")) return done(JSON.stringify(pins));
    if (script.includes(".head.repo.full_name]|@tsv")) {
      const p = pulls.find(row => row.repo === argv[4] && row.number === Number(argv[5]))!;
      return done(["open", p.head, p.draft, p.repo].join("\t"));
    }
    if (script.includes(".head_sha,.status,.conclusion")) {
      const p = pulls.find(row => row.repo === argv[4] && row.checks.some(c => c.run === Number(argv[5])))!;
      return done([p.head, "completed", "cancelled"].join("\t"));
    }
    if (script.includes("actions/workflows/pr-short-recovery.yml")) return done("");

    const verb = ["standing-integration.py", "/merge", "update-branch", "gh run rerun", "gh workflow run", "refs/heads"].find(part => script.includes(part))!;
    if (requireReserved && verb === "gh run rerun") expect(saved.get("reruns")?.["megamen32/App#9@abc"]).toBe(time);
    calls.push([verb, ...argv.slice(4)]);
    if (verb === refuse) return done("", 1);
    return done(verb === "update-branch" ? update : "");
  });
  return { saved, calls, sets, searchScripts, decide };
}

test("legacy batch without a parseable joins line is never squash merged", async () => {
  const { calls } = world([{ ...pull, title: "Batch of 6 PRs: #1 #2 #3 #4 #5 #6", branch: "merge-batch/fixture" }]);
  await main();
  expect(calls[0]).toEqual(["/merge", "megamen32/App", "9", "abc", "merge"]);
});

test("standing dispatcher leaves an existing temporary batch to its owner", async () => {
  const { calls } = world([{ ...pull, title: "Batch of 8 PRs: #1 #2", branch: "merge-batch/fixture" }], { mode: "merge" });
  await main();
  expect(calls).toEqual([]);
});

test("a finished PR is merged at the judged head without a model, PRs above it move to its base", async () => {
  expect(on.cron).toBe("*/5 * * * *");
  const { calls, sets } = world([pull, { ...pull, number: 10, base: "feature", branch: "above" }]);
  expect((await main()).told).toEqual({ "megamen32/App#9": "merged", "megamen32/App CI mode": "legacy" });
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
  expect((await main()).told).toEqual({ "bezrabot/exmanager-core#6": "merged", "bezrabot/exmanager-core CI mode": "legacy" });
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
  expect((await main()).told).toEqual({ "megamen32/App#9": "merged", "megamen32/App CI mode": "legacy" });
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
  expect((await main()).told).toEqual({ "megamen32/App#9": "merged", "megamen32/App CI mode": "legacy" });
  expect(calls[0]).toEqual(["/merge", "megamen32/App", "9", "abc", "merge"]);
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


test("an opted-in repository sends ready heads, not GitHub runs, to the builder", async () => {
  const urgent = { ...nine[1], labels: ["urgent-ci"] };
  const draft = { ...nine[2], draft: true };
  const fork = { ...nine[3], fork: true };
  const { calls } = world([nine[0], urgent, draft, fork], { mode: "merge", standing: [1, 2] });
  await main();
  expect(calls).toEqual([["standing-integration.py", pull.repo,
    JSON.stringify([[[1, "h1"], [2, "h2"]], [[2, "h2"]]])]]);
});

test("an isolated head gets a repair, never a GitHub per-PR rerun", async () => {
  const failed = { ...nine[0], checks: [
    { ...red, name: "integration / batch", app: "status", run: null },
    red,
  ] };
  const { calls, sets } = world([failed, nine[1]], { mode: "merge", standing: [1, 2] });
  await main();
  expect(sets[0].id).toBe("pr-app-1");
  expect(calls).toEqual([["standing-integration.py", pull.repo, JSON.stringify([[[2, "h2"]], []])]]);
});

test('legacy cancelled newest head restarts once without handing a repair to a model', async () => {
  const list = [{ ...pull, checks: [{ ...red, state: "CANCELLED" }] }];
  const { calls, sets, saved } = world(list);
  await main();
  expect(calls).toEqual([["gh run rerun", "megamen32/App", "5"]]);
  expect(saved.get("reruns")).toEqual({ "megamen32/App#9@abc": time });
  await main();
  expect(calls).toHaveLength(1);
  list[0] = { ...list[0], head: "new", checks: [{ ...red, state: "CANCELLED", run: 6 }] };
  await main();
  expect(calls).toHaveLength(2);
  expect(sets).toEqual([]);
});

test('a cancelled PR in an open batch or standing integration is not rerun alone', async () => {
  const cancelled = { ...pull, checks: [{ ...red, state: "CANCELLED" }] };
  const joined = { ...pull, number: 10, branch: "batch", joins: [9], draft: true, checks: [] };
  const batch = world([cancelled, joined]);
  await main();
  expect(batch.calls).toEqual([]);
  const integration = world([{ ...cancelled, base: "parent-branch" }], { mode: "merge", pins: [[9, "abc"]] });
  await main();
  expect(integration.calls.every(call => call[0] !== "gh run rerun")).toBe(true);
});

// GitHub snapshot, 2027-01-01. The list adapter omits neutral/skipped contexts;
// the remaining contexts on these heads were all cancelled, and neither PR was held.
test.each(["", "merge"])("queue clean-up incident: repair conflict, recover stack once, leave batch pin (%s)", async mode => {
  const lower: Pull = { ...pull, repo: "megamen32/agent-herder", number: 2099,
    head: "6f4dc4e0f06d215e93cce910a56b9bf09c34861c", branch: "work/workflow-engine-in-core",
    mergeable: "CONFLICTING", merge: "DIRTY", rollup: "FAILURE",
    checks: [{ ...red, state: "CANCELLED", run: 52993577233 }] };
  const above: Pull = { ...lower, number: 2158, head: "ed34b93f383f73c8efa4791243b17aef0994583a",
    branch: "work/workflow-engine-in-core-ahap", base: lower.branch, mergeable: "MERGEABLE",
    merge: "UNSTABLE", checks: [{ ...red, state: "CANCELLED", run: 53017876920 }] };
  const pinned: Pull = { ...above, number: 2200, head: "pinned" };
  const batch: Pull = { ...pull, repo: lower.repo, number: 2201, branch: "merge-batch/fixture",
    batchHeads: { [pinned.number]: pinned.head }, checks: [], draft: true };
  const tasks: any[] = [];
  const { calls, sets } = world([lower, above, pinned, batch], { mode, tasks, standing: [lower.number] });
  await main();
  tasks.push(...sets);
  await main();
  expect(sets).toEqual([expect.objectContaining({
    id: "pr-agent-herder-2099", text: expect.stringContaining("It conflicts with main."),
  })]);
  expect(calls.filter(([verb]) => verb === "gh workflow run")).toEqual([
    ["gh workflow run", above.repo, String(above.number), above.head],
  ]);
});

const recoveryDraft: Pull = { ...pull, repo: "megamen32/agent-herder", draft: true,
  checks: [{ ...red, name: "Rust affected crates (fast, draft)", state: "CANCELLED" }] };

test.each([
  ["cancelled outside any batch", recoveryDraft, [], [], {}, "short"],
  ["in an open standing batch", recoveryDraft, [], [[9, "abc"]], {}, "leave"],
  ["standing batch has the previous head", recoveryDraft, [], [[9, "older"]], {}, "short"],
  ["legacy batch pins this head", recoveryDraft, [{ ...recoveryDraft, number: 10, branch: "merge-batch/test", batchHeads: { 9: "abc" } }], [], {}, "leave"],
  ["already restarted this head", recoveryDraft, [], [], { "megamen32/agent-herder#9@abc": time }, "leave"],
  ["already restarted another head", recoveryDraft, [], [], { "megamen32/agent-herder#9@previous": time }, "short"],
  ["no checks", { ...recoveryDraft, checks: [] }, [], [], {}, "short"],
  ["a queued check", { ...recoveryDraft, checks: [{ ...green, state: "QUEUED" }] }, [], [], {}, "leave"],
  ["a completed failure", { ...recoveryDraft, checks: [red] }, [], [], {}, "leave"],
  ["a completed success", { ...recoveryDraft, checks: [green] }, [], [], {}, "leave"],
  ["our check already reported", { ...recoveryDraft, checks: [{ ...green, app: "status", name: "PR short CI / recovery" }] },
    [], [], {}, "leave"],
  ["a different repo cannot replay full CI for a draft", { ...recoveryDraft, repo: "megamen32/Other" }, [], [], {}, "leave"],
] as [string, Pull, Pull[], [number, string][], Record<string, number>, string][])("check recovery: %s", (_, pr, open, pins, runs, want) => {
  expect(checkRecovery(pr, open, pins, [], runs, time)).toBe(want);
});

test("an unbatched draft gets only the short dispatch, even in integration mode and with full-ci set", async () => {
  const { calls, sets } = world([{ ...recoveryDraft, labels: ["full-ci"] }], { mode: "merge" });
  await main();
  await main();
  expect(calls).toEqual([["gh workflow run", recoveryDraft.repo, "9", "abc"]]);
  expect(sets).toEqual([]);
});

test('an uncertain cancellation replay is reserved once per head before the provider call', async () => {
  const cancelled = { ...pull, checks: [{ ...red, state: "CANCELLED" }] };
  const { calls, sets, saved } = world([cancelled], { refuse: "gh run rerun", requireReserved: true });
  await main();
  await main();
  expect(calls).toHaveLength(1);
  expect(saved.get("reruns")).toEqual({ "megamen32/App#9@abc": time });
  expect(sets).toEqual([]);
});

test.each(["merge", "check"])("ready own PRs use only the standing lane (%s), even while it has no reservation", async mode => {
  const absent = { ...recoveryDraft, draft: false, checks: [] };
  const cancelled = { ...recoveryDraft, draft: false, number: 10, head: "cancelled-head" };
  const { calls, sets, saved, decide } = world([absent, cancelled], { mode, standing: [9, 10] });
  await main();
  await main();
  expect(decide).toHaveBeenCalledWith("merge-green.standing", { mode, off: false, pulls: [
    { number: 9, own: true, base: "main", branch: absent.branch, legacy: false, withdrawn: false, joins: [] },
    { number: 10, own: true, base: "main", branch: cancelled.branch, legacy: false, withdrawn: false, joins: [] },
  ] });
  const admitted = JSON.stringify([[[9, "abc"], [10, "cancelled-head"]], []]);
  expect(calls).toEqual([
    ["standing-integration.py", recoveryDraft.repo, admitted],
    ["standing-integration.py", recoveryDraft.repo, admitted],
  ]);
  expect(saved.get("reruns")).toEqual({});
  expect(sets).toEqual([]);
});

test.each(["merge", "check"])("a ready PR outside standing lane's base still recovers (%s)", async mode => {
  const stacked = { ...recoveryDraft, draft: false, base: "parent-branch" };
  const { calls } = world([stacked], { mode });
  await main();
  expect(calls).toEqual([["gh workflow run", stacked.repo, "9", "abc"]]);
});

test("ready own PRs still recover when the standing lane is disabled", async () => {
  const cancelled = { ...recoveryDraft, draft: false };
  const { calls } = world([cancelled], { mode: "off" });
  await main();
  expect(calls).toEqual([["gh workflow run", cancelled.repo, "9", "abc"]]);
});

test.each(["merge", "check"])("other repositories do not replay cancelled ready PRs beside standing CI (%s)", async mode => {
  const cancelled = { ...pull, checks: [{ ...red, state: "CANCELLED" }] };
  const { calls } = world([cancelled], { mode, standing: [cancelled.number] });
  await main();
  expect(calls).toEqual([["standing-integration.py", cancelled.repo, JSON.stringify([[[9, "abc"]], []])]]);
});

test("checkRecovery leaves a head covered by the standing admission decision", () => {
  const ready = { ...recoveryDraft, draft: false };
  for (const pr of [ready, { ...ready, checks: [] }]) {
    expect(checkRecovery(pr, [pr], [], [], {}, time, true)).toBe("leave");
    expect(checkRecovery(pr, [pr], [], [], {}, time, false)).toBe("short");
  }
});
