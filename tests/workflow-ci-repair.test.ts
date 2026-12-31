import { execFileSync } from "node:child_process";
import { chmodSync, mkdirSync, mkdtempSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterEach, expect, test, vi } from "vitest";
import main, { decide, on, prefix, pullOf, pullStep, recovered, repairText, withPulls, type Run } from "../crates/herder/workflows/ci-repair.js";

afterEach(() => vi.unstubAllGlobals());

const day = 86400000, time = 100 * day;
const run: Run = { repo: "me/App", branch: "main", workflow: 7, name: "CI", run: 55, attempt: 2, event: "push",
  status: "completed", conclusion: "failure", endedMs: time - 3600000, url: "https://github.com/me/App/actions/runs/55" };
const item = (id: string, state: string, more = {}) => ({ id, state, from: "ci-repair", ...more });

test.each([
  ["the first failure is only run again", { attempt: 1 }, [], {}, "rerun"],
  ["a manual run is not repeated", { attempt: 1, event: "workflow_dispatch" }, [], {}, "repair"],
  ["a broken workflow file cannot be run again", { attempt: 1, conclusion: "startup_failure" }, [], {}, "repair"],
  ["red after the rerun", {}, [], {}, "repair"],
  ["a newer run is still going", { status: "in_progress", conclusion: null }, [], {}, "leave"],
  ["the author gets half an hour", { endedMs: time - 60000 }, [], {}, "leave"],
  ["old failures stay", { endedMs: time - 15 * day }, [], {}, "leave"],
  ["somebody is at it, from an older run", {}, [item("ci-app-7-50", "active")], {}, "leave"],
  ["this run had its repair", {}, [item("ci-app-7-55.2", "done")], {}, "leave"],
  ["the same run failed once more", { attempt: 3 }, [item("ci-app-7-55.2", "done")], {}, "repair"],
  ["a new run after a repair", {}, [item("ci-app-7-50", "done")], { "ci-app-7-": [time - day] }, "repair"],
  ["another workflow does not count", {}, [item("ci-app-77-50", "active")], {}, "repair"],
  ["two repairs did not help", {}, [], { "ci-app-7-": [time - day, time - 2 * day] }, "stuck"],
  ["old repairs are forgotten", {}, [], { "ci-app-7-": [time - 4 * day, time - 5 * day] }, "repair"],
] as [string, Partial<Run>, any[], any, string][])("%s", (_, over, items, tries, step) => {
  expect(decide({ ...run, ...over }, items, tries, {}, time)).toBe(step);
});

test("a schedule that keeps failing is repaired, not rerun for ever", () => {
  const next = { ...run, run: 56, attempt: 1, event: "schedule" };
  expect(decide(next, [], {}, { "ci-app-7-": [time - 7200000] }, time)).toBe("repair");
  expect(decide(next, [], {}, { "ci-app-7-": [time - 4 * day] }, time)).toBe("rerun");
});

test("a new red run waits while the repair is not merged", () => {
  const url = "https://github.com/me/App/pull/9", done = [item("ci-app-7-50.2", "done", { note: url })];
  expect(decide(run, withPulls(done, []), {}, {}, time)).toBe("leave");
  expect(decide(run, withPulls(done, [url]), {}, {}, time)).toBe("repair");
});

test("only waiting items of readable repositories close when green", () => {
  const items = [item("ci-app-7-1", "open"), item("ci-app-8-1", "blocked"), item("ci-app-9-1", "active"),
    item("ci-app-web-3-1", "open"), item("ci-gone-1-1", "open"), item("ci-app-6-1", "open", { from: "someone" })];
  expect(recovered(items, [run], ["me/App"])).toEqual(["ci-app-8-1"]);
});

test("a finished repair names its own PR", () => {
  const note = "see https://github.com/x/other/pull/1\nhttps://github.com/me/App/pull/9\nall checks green";
  expect(pullOf(item("ci-app-7-55", "done", { note }))).toBe("https://github.com/me/App/pull/9");
  expect(pullOf(item("ci-app-7-55", "active", { note }))).toBeNull();
  expect(pullOf(item("ci-app-7-55", "done", { note: "nothing to do" }))).toBeNull();
});

const pull = { state: "OPEN", draft: false, branch: "ci-repair/55", conflict: false, base: "main", checks: { passed: 1, failed: [], pending: [] } };
test.each([
  [{}, "review"], [{ state: "MERGED" }, "over"], [{ branch: "feature" }, "over"], [{ conflict: true }, "again"],
  [{ conflict: null }, "wait"], [{ draft: true }, "wait"],
  [{ checks: { passed: 1, failed: [{ name: "a", detailsUrl: null }], pending: [] } }, "again"],
  [{ checks: { passed: 1, failed: [], pending: ["a"] } }, "wait"],
] as [any, string][])("PR %j: %s", (over, step) => expect(pullStep({ ...pull, ...over })).toBe(step));

test("the worker gets the finding and the limits", () => {
  const text = repairText(run, { kind: "code", cause: "typo", fix: "rename" });
  expect(text).toContain("Cause: typo");
  expect(text).toContain("ci-repair/55");
  expect(repairText(run, null)).not.toContain("Cause:");
});

function world(runs: Run[], { answer, tasks = [] as any[] }: { answer: () => any; tasks?: any[] }) {
  const scans: string[] = [];
  const saved = new Map<string, any>(), commands: string[] = [], sets: any[] = [];
  vi.stubGlobal("now", async () => time);
  vi.stubGlobal("state", { get: async (k: string) => saved.get(k) ?? null, set: async (k: string, v: any) => saved.set(k, v) });
  vi.stubGlobal("git", async () => pull);
  const ask = vi.fn(async (..._: any[]) => answer());
  vi.stubGlobal("ask", ask);
  vi.stubGlobal("herder", async (tool: string, args: any) => { if (tool === "goal_list") return { tasks }; sets.push(args); return {}; });
  vi.stubGlobal("exec", async ({ argv }: any) => {
    const script: string = argv[2];
    expect(script).toMatch(/^export HOME=~\n/); // the engine starts a process without HOME
    (script.includes("user/repos") ? scans : commands).push(script);
    const stdout = script.includes("user/repos") ? [{ read: "me/App" }, ...runs].map(line => JSON.stringify(line)).join("\n")
      : script.includes("pr diff") ? "abc123\n+fix" : "error: typo";
    return { exitCode: 0, stdout, stderr: "", timedOut: false };
  });
  return { saved, commands, sets, ask, scans };
}

test("a first failure costs no model and files nothing", async () => {
  expect(on.cron).toBe("*/30 * * * *");
  const { sets, ask, commands } = world([{ ...run, attempt: 1 }], { answer: () => null });
  expect((await main()).told).toEqual({ "ci-app-7-55.1": "rerun" });
  expect(commands[0]).toContain("gh run rerun");
  expect(ask).not.toHaveBeenCalled();
  expect(sets).toEqual([]);
});

test("free ChatGPT reads the log, then a small item goes to the cheap models", async () => {
  const { sets, ask, saved } = world([run], { answer: () => ({ kind: "code", cause: "typo", fix: "rename" }) });
  await main({ reviewRoute: [{ instance: "fixture-reviewer" }] });
  expect(ask.mock.calls[0][1].route.map((step: any) => step.instance)).toEqual(["fixture-reviewer"]);
  expect(sets).toMatchObject([{ topic: "ci-repair", id: "ci-app-7-55.2", size: "S", text: expect.stringContaining("typo") }]);
  expect(saved.get("tries")).toEqual({ [prefix(run)]: [time] });
});

test("no answer from ChatGPT does not stop the repair, and one look starts two at most", async () => {
  const { sets } = world([run, { ...run, workflow: 8 }, { ...run, workflow: 9 }], { answer: () => { throw Error("busy"); } });
  await main();
  expect(sets.map(set => set.id)).toEqual(["ci-app-7-55.2", "ci-app-8-55.2"]);
});

test("what only the owner can cure starts no worker", async () => {
  const { sets } = world([run], { answer: () => ({ kind: "outside", cause: "key expired", fix: "renew" }) });
  await main();
  expect(sets[0]).toMatchObject({ needsOwner: true });
  expect(sets[0].size).toBeUndefined();
});

const finished = item("ci-app-7-55.2", "done", { note: "https://github.com/me/App/pull/9\nall checks green" });
test("a green repair is read once more and merged at the head that was read", async () => {
  const { commands, saved } = world([run], { answer: () => ({ ok: true, why: "fine" }), tasks: [finished] });
  await main();
  expect(commands.at(-1)).toContain("--match-head-commit");
  expect(saved.get("settled")).toEqual(["https://github.com/me/App/pull/9"]);
});

test("a repair that only silences the check goes back", async () => {
  const { commands, sets } = world([run], { answer: () => ({ ok: false, why: "test skipped" }), tasks: [finished] });
  await main();
  expect(commands.some(command => command.includes("pr merge"))).toBe(false);
  expect(sets).toMatchObject([{ id: "ci-app-7-55.2", state: "open", size: "M", note: expect.stringContaining("test skipped") }]);
});

test("an unchanged repository is asked for free and keeps its last answer", async () => {
  const { scans } = world([], { answer: () => null });
  await main();
  const home = mkdtempSync(join(tmpdir(), "ci-repair-")), bin = join(home, "bin");
  mkdirSync(bin);
  // Answers like GitHub: 304 without a body when the ETag is still the right one.
  writeFileSync(join(bin, "gh"), `#!/bin/bash
case "$*" in
  *user/repos*) echo "me/App main" ;;
  *'If-None-Match: W/"tag1"'*) printf 'HTTP/2.0 304 Not Modified\\r\\nEtag: W/"tag1"\\r\\n\\r\\n'; exit 1 ;;
  *) printf 'HTTP/2.0 200 OK\\r\\nEtag: W/"tag1"\\r\\n\\r\\n'; printf '{"read":"me/App"}\\n{"run":55}\\n' ;;
esac
`);
  chmodSync(join(bin, "gh"), 0o755);
  const script = scans[0].replace("export HOME=~", "");
  const look = () => execFileSync("bash", ["-c", script], { env: { HOME: home, PATH: `${bin}:${process.env.PATH}` }, encoding: "utf8" }).trim().split("\n");
  expect(look()).toEqual(['{"paid":1}', '{"read":"me/App"}', '{"run":55}']);
  expect(look()).toEqual(['{"read":"me/App"}', '{"run":55}']);
});
