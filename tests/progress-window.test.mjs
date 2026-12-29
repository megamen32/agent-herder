// The page of `progress_show`: its pure part decides what is shown.
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";

const html = readFileSync(new URL("../crates/herder/src/mcp/transport/progress.html", import.meta.url), "utf8");
const pure = html.split("/* pure:start")[1].split("/* pure:end */")[0].replace(/^[^\n]*\n/, "");
const page = new Function(`${pure};return{view,headline,doneToday,plural,ago,hostsOf,dataOf,once}`)();

const now = Date.parse("2026-12-28T18:00:00Z");
const at = "2026-12-28T17:30:00Z";
const task = (id, more) => ({ id, topic: "t", text: `Goal: ${id}`, at, state: "open", ...more });
const held = id => task(id, { state: "active", assignee: "herder-hands-1" });
const run = (id, workflow_name, pending = []) => ({ id, created_at_ms: now - 6e5, updated_at_ms: now - 6e5, metadata: { workflow_name, pending } });
const ask = (id, tail = "") => ({ kind: "agent.ask", args: { model: "opus", prompt: `${id}: you do this one item of the shared list "t".\n\nGoal${tail}` } });
const sleep = { kind: "sleep", args: {} };

test("a running planner is attached to its branch", () => {
  const planner = ask("plan");
  planner.args.prompt = 'plan: you decide the next step of this one branch of the shared list "t"';
  const seen = page.view([{ ...held("plan"), standing: "branch" }], [run("a", "hand-out", [planner])], [], [], now, "");
  assert.equal(seen.work[0].model, "opus");
});

test("an item stands at the step its run is at", () => {
  const repair = "\n\nhttps://github.com/o/r/pull/7\nFailed checks:\nci";
  const seen = page.view([held("writes"), held("repairs"), held("checked")],
    [run("a", "hand-out", [ask("writes"), ask("repairs", repair), sleep]), run("b", "nightly")], [], [], now, "");
  assert.deepEqual(seen.work.map(r => [r.id, r.step, r.pr]),
    [["writes", 1, ""], ["repairs", 1, "https://github.com/o/r/pull/7"], ["checked", 2, ""]]);
  assert.deepEqual(seen.others.map(r => r.name), ["nightly"]);
  assert.equal(page.headline(seen), "3 дела в работе");
});

test("a held item without any run is shown as broken off", () => {
  const [row] = page.view([held("lost")], [], [], [], now, "").work;
  assert.equal(row.warn, true);
});

test("queue, stuck items and the project filter", () => {
  const tasks = [task("next", { size: "S" }), task("later", { size: "S", after: ["next"] }),
    task("owner", { needsOwner: true, question: { text: "Удалить?", options: ["Да", "Нет"], by: "a" } }), task("unclear", { needsOwner: true }), task("back", { size: "M", state: "blocked" }), task("chat"), task("other", { topic: "u", size: "S" })];
  const seen = page.view(tasks, [], [], [], now, "t");
  assert.deepEqual(seen.queue.map(r => [r.id, r.why]), [["next", "следующее свободное место"], ["later", "после: next"]]);
  assert.deepEqual(seen.asks.map(r => [r.id, r.question, r.options]), [["owner", "Удалить?", ["Да", "Нет"]]]);
  assert.deepEqual(seen.stuck.map(r => [r.id, r.why]), [["unclear", "разбирает координатор проекта"], ["back", "вернулось без результата"]]);
  assert.equal(page.headline(seen), "1 решение за вами, 0 дел в работе, 2 в очереди, 2 застряли");
  assert.deepEqual(seen.rest.map(r => [r.id, r.why]), [["chat", "исполнителя нет"]]);
  assert.deepEqual(seen.topics, ["t", "u"]);
});

test("items that agents lead without a hand-out are named apart, and a stuck one is stuck", () => {
  const tasks = [task("mine", { state: "active", assignee: "dot" }), task("offered", { assignee: "dot" }),
    task("put-off", { assignee: "dot", standing: "later" }), task("broken", { state: "blocked", assignee: "dot" })];
  const seen = page.view(tasks, [], [], [], now, "");
  assert.deepEqual(seen.rest.map(r => [r.id, r.why]), [["mine", "делает dot"], ["offered", "предложено dot"], ["put-off", "отложил dot"]]);
  assert.deepEqual(seen.stuck.map(r => r.id), ["broken"]);
  assert.equal(page.headline(seen), "0 дел в работе, 1 застряло");
});

test("only what was finished today is listed, the newest first", () => {
  const done = (id, time) => task(id, { state: "done", at: time, note: "https://github.com/o/r/pull/9" });
  const rows = page.doneToday([done("old", "2026-12-27T10:00:00Z"), done("one", "2026-12-28T10:00:00Z"), done("two", at)], Date.parse("2026-12-27T21:00:00Z"));
  assert.deepEqual(rows.map(r => r.id), ["two", "one"]);
});

test("answers are read from the structure or its text, and a refusal names the hosts", () => {
  const refusal = { code: "instance_or_session_required", candidates: [{ instance_ref: "a" }, { instance_ref: "b" }] };
  assert.deepEqual(page.hostsOf(page.dataOf({ isError: true, content: [{ type: "text", text: JSON.stringify(refusal) }] })), ["a", "b"]);
  assert.deepEqual(page.hostsOf(page.dataOf({ structuredContent: { runs: [] } })), []);
  assert.deepEqual(page.dataOf({ content: [{ type: "text", text: "plain" }] }), { message: "plain" });
  assert.equal(page.view(null, null, null, null, now, "").work.length, 0);
});

test("a run named by two hosts is one run", () => {
  assert.deepEqual(page.once([run("a", "x"), run("b", "y"), run("a", "x")]).map(r => r.id), ["a", "b"]);
});

test("numbers agree with their nouns", () => {
  assert.deepEqual([1, 2, 5, 11, 21].map(n => page.plural(n, "дело", "дела", "дел")), ["1 дело", "2 дела", "5 дел", "11 дел", "21 дело"]);
});

test("a branch of the plan is never stuck and an item under a cancelled one is not shown", () => {
  const tasks = [task("plan", { level: "goal", state: "blocked", standing: "branch", need: "moving" }),
    task("idle", { level: "direction", standing: "decide", need: "decide" }), task("off", { standing: "closed", size: "S" })];
  const seen = page.view(tasks, [], [], [], now, "t");
  assert.deepEqual(seen.rest.map(r => [r.id, r.why]), [["plan", "план"], ["idle", "нужно решение"]]);
  assert.deepEqual([seen.stuck, seen.queue], [[], []]);
});

test("Russian titles replace the worker text on the board, old items keep their first line", () => {
  const titled = task("new", { title: "Починить доску", text: "Fix board\nDetails", size: "S" });
  const legacy = task("old", { text: "Old goal\nDetails", size: "S" });
  const rows = page.view([titled, legacy], [], [], [], now, "").queue;
  assert.deepEqual(rows.map(r => [r.id, r.topic, r.title, r.what]),
    [["new", "t", "Починить доску", ""], ["old", "t", undefined, "Old goal"]]);
  const done = page.doneToday([{ ...titled, state: "done" }, { ...legacy, state: "done" }], now - 864e5);
  assert.deepEqual(done.map(r => [r.title, r.what]), [["Починить доску", ""], [undefined, "Old goal"]]);
});
