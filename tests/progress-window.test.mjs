// The page of `progress_show`: its pure part decides what is shown.
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";

const html = ["progress.html", "progress_draw.html"]
  .map(name => readFileSync(new URL(`../crates/herder/src/mcp/transport/${name}`, import.meta.url), "utf8")).join("");
/* Названия дел (plainTitle) живут в продолжении страницы: строки её зовут. */
const titleFn = "/*" + readFileSync(new URL("../crates/herder/src/mcp/transport/progress-activity.html", import.meta.url), "utf8")
  .split("/* title:start")[1].split("/* title:end */")[0];
const progressPure = html.split("/* pure:start")[1].split("/* pure:end */")[0].replace(/^[^\n]*\n/, "");
const pure = titleFn + progressPure;
const page = new Function(`${pure};return{view,headline,doneToday,plural,ago,hostsOf,dataOf,once,about,trouble}`)();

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
    task("put-off", { assignee: "dot", standing: "later", deferredBy: "owner" }), task("broken", { state: "blocked", assignee: "dot" })];
  const seen = page.view(tasks, [], [], [], now, "");
  assert.deepEqual(seen.rest.map(r => [r.id, r.why]), [["offered", "предложено dot"], ["put-off", "отложено · отложил владелец"]]);
  assert.deepEqual(seen.work.map(r => r.id), ["mine"]);
  assert.deepEqual(seen.stuck.map(r => r.id), ["broken"]);
  assert.equal(page.headline(seen), "1 дело в работе, 1 застряло");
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
  // Branches are shown in the plan only.
  assert.deepEqual([seen.rest, seen.stuck, seen.queue], [[], [], []]);
});

const tree = new Function(`${pure};return{plan,statusOf,measureText,countsText,titleOf,firstLine}`)();
const node = (id, more) => task(id, { standing: "branch", need: "moving", ...more });
const strip = n => [n.id, n.status, n.kids.map(strip)].filter((x, i) => i < 2 || x.length);

test("a topic without branches has no plan", () => {
  assert.equal(tree.plan([task("a", { size: "S" }), task("b")], "t"), null);
  assert.equal(tree.plan([], ""), null);
});

test("the plan: goal on top, directions under it, items and subitems at any depth", () => {
  const tasks = [
    node("goal", { level: "goal", title: "Пастух ведёт планы сам", measure: { what: "планов без напоминаний", start: "0", now: "2", target: "10" },
      children: { open: 3, active: 2, stuck: 0, done: 7 }, note: "Решено: начать с доски\nподробности" }),
    node("board", { level: "direction", parent: "goal", need: "owner", needsOwner: true, question: { text: "Как?" }, path: ["goal"] }),
    node("planner", { level: "direction", parent: "goal", need: "decide", reason: "nothing under it yet", path: ["goal"] }),
    node("remind", { level: "direction", parent: "goal", need: "later", due: "2027-01-05T09:00:00+03:00", path: ["goal"] }),
    node("core", { level: "direction", parent: "goal", path: ["goal"] }),
    task("view", { parent: "core", size: "M", state: "active", assignee: "herder-hands-1", path: ["goal", "core"] }),
    task("view-test", { parent: "view", size: "S", path: ["goal", "core", "view"] }),
    task("loose", { size: "S" }),
  ];
  const [goal, ...more] = tree.plan(tasks, "t");
  assert.equal(more.length, 0);
  assert.deepEqual(strip(goal), ["goal", "движется", [
    ["core", "движется", [["view", "в работе", [["view-test", "в очереди"]]]]], ["board", "ждёт вас"], ["planner", "решается следующий шаг"],
    ["remind", "отложено до 05.01.2027"]]]);
  assert.equal(goal.title, "Пастух ведёт планы сам");
  assert.equal(goal.measure, "планов без напоминаний: было 0, сейчас 2, цель 10");
  assert.equal(goal.counts, "в работе 2, в очереди 3, готово 7");
  assert.equal(goal.note, "Решено: начать с доски");
  assert.equal(goal.kids[0].kids[0].title, "view");
  assert.ok(!JSON.stringify(goal).includes("%"), "never a percentage");
  // Items stay in their sections and only name the direction they serve.
  const seen = page.view(tasks, [], [], [], now, "t");
  assert.deepEqual(seen.work.map(r => [r.id, r.serves]), [["view", "core"]]);
  assert.deepEqual(seen.queue.map(r => [r.id, r.serves]), [["view-test", "view"], ["loose", ""]]);
  assert.deepEqual(seen.rest.map(r => r.id), [], "branches are in the plan, not in the sections");
  assert.deepEqual(seen.asks.map(r => r.id), ["board"], "the question of a branch stays where the owner answers");
});

test("a circle and an orphan hold nothing, and the filter keeps to one project", () => {
  const tasks = [node("a", { level: "direction", parent: "b" }), node("b", { level: "direction", parent: "a" }),
    node("lost", { level: "direction", parent: "gone" }), task("stray", { parent: "gone", size: "S" }),
    node("x", { topic: "u", level: "goal" })];
  assert.deepEqual(tree.plan(tasks, "t").map(n => [n.id, n.kids.length]), [["a", 0], ["b", 0], ["lost", 0]]);
  assert.deepEqual(tree.plan(tasks, "u").map(n => n.id), ["x"]);
  assert.equal(tree.plan(tasks, "").length, 4);
});

test("statuses, measures and counts in plain Russian", () => {
  assert.equal(tree.statusOf(node("d", { state: "done", need: "closed" })), "цель достигнута");
  assert.equal(tree.statusOf(node("l", { need: "later" })), "отложено");
  assert.equal(tree.statusOf(task("o", { needsOwner: true })), "ждёт вас");
  assert.equal(tree.statusOf(task("s", { state: "blocked" })), "застряло");
  assert.equal(tree.measureText({ what: "время ответа", now: "3 мин" }), "время ответа: было ?, сейчас 3 мин, цель ?");
  assert.equal(tree.measureText({ start: "10", now: "10", target: "0" }), "сейчас 10, цель 0");
  assert.equal(tree.measureText(undefined), "");
  assert.equal(tree.countsText({ open: 0, active: 1, stuck: 2, done: 0 }), "в работе 1, застряло 2", "no zeros");
  assert.equal(tree.countsText(undefined), "");
  assert.equal(tree.titleOf(task("t", { text: "Goal: сделать\nподробно" })), "сделать");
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

test("session-held active items are counted in work regardless of assignee", () => {
  const item = task("session-held", { state: "active", assignee: "codex", size: "M", session_id: "sess-1" });
  const seen = page.view([item], [], [], [], now, "");
  assert.equal(seen.work.length, 1);
  assert.equal(seen.work[0].who, "codex · sess-1");
  assert.equal(page.headline(seen), "1 дело в работе");
});

const drawn = new Function(`${pure};return{plan,numberOf,gauge,kindOf,dotsOf,brief,rankOf,filterPlan,filterRows,legendCounts,readHidden}`)();

test("work ranks ahead of queue, including branches that contain work", () => {
  assert.ok(drawn.rankOf("в работе") < drawn.rankOf("в очереди"));
  const roots = tree.plan([node("queue-branch", { level: "direction", title: "Queue" }),
    node("work-branch", { level: "direction", title: "Work" }),
    task("q", { parent: "queue-branch", size: "S" }),
    task("w", { parent: "work-branch", state: "active", assignee: "codex" })], "t");
  assert.deepEqual(roots.map(r => r.id), ["work-branch", "queue-branch"]);
  assert.deepEqual(drawn.dotsOf(roots[0]).rest, ["active"]);
});
test("beside a question stands no English text written for the workers", () => {
  assert.equal(page.about({ topic: "t", id: "pr-54", what: "PR #54 no longer merges", age: "6 ч" }), "t · pr-54 · ждёт 6 ч");
  assert.equal(page.about({ topic: "t", id: "voice", what: "Проверить голос", age: "1 ч" }), "t · Проверить голос · ждёт 1 ч");
  assert.equal(page.about({ topic: "t", id: "voice", title: "Голос", what: "", age: "1 ч" }), "t · ждёт 1 ч");
});

test("a measure becomes a place on the way to its target, or no bar at all", () => {
  const at = (start, now, target) => drawn.gauge({ start, now, target })?.at;
  assert.equal(at("620 (29.12)", "385", "до 150"), 0.5);
  assert.equal(at("6 из 10", "6 из 10 (135 из 223, 23–29.12)", "9 из 10"), 0);
  assert.equal(at("1 из 10", "3 из 40", "до 1 из 20").toFixed(2), "0.50", "a share that must fall");
  assert.equal(at("10 %", "1 из 2", "90%"), 0.5);
  assert.equal(at("1 200 мс", "2 000 мс", "100 мс"), 0, "worse than at the start");
  assert.equal(at("5", "12", "10"), 1, "better than the target");
  for (const [start, now, target] of [["32", "32", "только удаление"], ["6 из 10", "6 из 10", "10"], ["3", "3", "3"], [undefined, "3", "5"]]) assert.equal(at(start, now, target), null);
  assert.equal(drawn.numberOf("примерно 8–9 из 10").value, 0.85);
  assert.equal(drawn.gauge(undefined), null);
  assert.deepEqual(["3,0 ч, из них 1,3 ч", "19 из 27, обычно 5 минут", "только удаление, траты и ключи", "620 (29.12)"].map(drawn.brief),
    ["3,0 ч", "19 из 27", "только удаление, траты и ключи", "620"]);
});

test("the plan stands in a row on a wide screen until the owner chooses", () => {
  const { viewOf } = new Function(`${pure};return{viewOf}`)();
  assert.deepEqual([viewOf("", 1200), viewOf("", 390), viewOf("down", 1200), viewOf("row", 390), viewOf("x", 390)], ["row", "down", "down", "row", "down"]);
});

test("every item under a branch is one dot, finished ones first, and the legend counts them", () => {
  const tasks = [node("goal", { level: "goal" }), node("a", { level: "direction", parent: "goal", children: { done: 2 } }),
    task("w", { parent: "a", state: "active", assignee: "herder-hands-1" }), task("s", { parent: "w", state: "blocked" }),
    task("q", { parent: "a" }), task("l", { parent: "a", standing: "later" }), node("b", { level: "direction", parent: "goal", children: { done: 1 } })];
  const [goal] = drawn.plan(tasks, "t");
  assert.deepEqual(drawn.dotsOf(goal.kids.find(k => k.id === "a")), { did: 2, rest: ["stuck", "active", "open", "later"] });
  assert.deepEqual(drawn.legendCounts(tasks, "t", page.view(tasks, [], [], [], now, "t"), [goal]),
    { ask: 0, stuck: 1, active: 1, open: 1, later: 1, pull: 0, done: 3 });
  assert.deepEqual(["ждёт вас", "решается следующий шаг", "отложено до 05.01.2027", "в очереди"].map(drawn.kindOf), ["ask", "think", "later", "open"]);
});

test("a pressed answer leaves the waiting list at once and can be changed when herder knows it", () => {
  const { settle } = new Function(`${pure};return{settle}`)();
  const question = { text: "Удалить?", options: ["Да", "Нет"] }, key = JSON.stringify(["t", "x", "Удалить?"]);
  const shown = (tasks, picks) => settle(page.view(tasks, [], [], [], now, ""), new Map(picks));
  const waiting = [task("x", { needsOwner: true, question })];
  assert.deepEqual([shown(waiting, []).asks.length, shown(waiting, []).answered.length], [1, 0]);
  const pressed = shown(waiting, [[key, { answer: "Да", at }]]);
  assert.deepEqual([pressed.asks.length, pressed.answered.map(r => [r.answer, r.known])], [0, [["Да", undefined]]]);
  assert.equal(page.headline(pressed), "0 дел в работе", "the number follows at once");
  const later = "2026-12-28T17:50:00Z";
  assert.equal(shown([{ ...waiting[0], at: later }], [[key, { answer: "Да", at }]]).asks.length, 1, "asked again later, it waits again");
  const known = shown([task("x", { size: "S", at: later, answered: { ...question, answer: "Да" } })], [[key, { answer: "Да", at }]]);
  assert.deepEqual(known.answered.map(r => [r.answer, r.known]), [["Да", true]]);
});

test("a long decision line is cut whole, between words", () => {
  const long = "Решили: " + "слово ".repeat(40) + "хвост\nподробности по-английски";
  const line = tree.firstLine(long);
  assert.ok(line.includes("Решили:") && !line.includes("подробности"), "only the first line: " + line);
  assert.ok(line.length <= 220, "kept short: " + line.length);
  assert.ok(line.endsWith("слово"), "cut falls between words, not inside one: …" + line.slice(-20));
  assert.equal(tree.firstLine("Решили: ждать\ndetails"), "Решили: ждать");
});

test("one missed read stays quiet, old data is named in plain words", () => {
  assert.equal(page.trouble("", now, now), "");
  assert.equal(page.trouble("Owner read exceeded its response deadline", now - 60000, now), "");
  assert.match(page.trouble("Owner reads are cooling down", now - 7 * 60000, now), /^Пастух не отвечает уже 7 минут\./);
  assert.match(page.trouble("отказ", 0, now), /^Пастух пока не отвечает\./);
});

const { pass } = new Function(`${pure};return{pass}`)();

test("the plan is shown as soon as the list is read, before the slow runs", async () => {
  const seen = [];
  let finishRuns;
  const slow = new Promise(done => { finishRuns = done; });
  const going = pass(async () => seen.push("list"), async () => { await slow; seen.push("runs"); }, () => seen.push("show"));
  await new Promise(done => setImmediate(done));
  assert.deepEqual(seen, ["list", "show"]);
  finishRuns();
  await going;
  assert.deepEqual(seen, ["list", "show", "runs", "show"]);
});

const activityHtml = readFileSync(new URL("../crates/herder/src/mcp/transport/progress-activity.html", import.meta.url), "utf8");
const activityPure = activityHtml.split("/* pure:start")[1].split("/* pure:end */")[0].replace(/^[^\n]*\n/, "");
const people = new Function(`${progressPure}${activityPure};return{activity,chatOf,crew,shortLine,plainTitle}`)();
test("the across-project activity board separates Dot threads and folds recent proof", () => {
  const personal = (thread, more) => ({ topic: "t", from: "pro100-dot", thread,
    text: "Implement the API\nKeep this exact text", at, since: at, state: "active", ...more });
  const a = personal("aaaa", { todos: [{ state: "completed" }, { state: "pending" }, { state: "cancelled" }] });
  const b = personal("bbbb", { topic: "other", state: "blocked", note: "Waiting for CI" });
  const silent = personal("cccc", { from: "maha-dot-vk", at: new Date(now - 4 * 3600000).toISOString() });
  const done = personal("dddd", { state: "done", note: "PR #123" });
  const old = personal("eeee", { state: "done", at: new Date(now - 25 * 3600000).toISOString() });
  const shared = task("mirror", { assignee: a.from, state: "active", text: a.text });
  const unrelated = task("solo", { assignee: "other-dot", state: "active" });
  const rows = people.activity([a, b, silent, done, old], [shared, unrelated], now);
  assert.deepEqual(rows.live.map(r => [r.from, r.thread, r.status]), [
    ["pro100-dot", "aaaa", "active"], ["other-dot", undefined, "active"],
    ["pro100-dot", "bbbb", "blocked"], ["maha-dot-vk", "cccc", "quiet"],
  ]);
  assert.equal(rows.live[0].text, a.text);
  assert.deepEqual(rows.live[0].progress, [1, 2]);
  assert.equal(rows.live[2].note, b.note);
  assert.deepEqual(rows.done.map(r => r.note), ["PR #123"]);
  assert.deepEqual([...rows.mirrored], [JSON.stringify(["t", "mirror"])]);
});

test("chat addresses only use recognised session references", () => {
  assert.equal(people.chatOf("codex:abc"), "https://agent.bezrabotnyi.com/#/session/codex%3Aabc");
  assert.equal(people.chatOf("claude-web:chan_01A"), "https://claude.ai/duet/chan_01A");
  assert.equal(people.chatOf("session:abc"), "https://agent.bezrabotnyi.com/#/session/session%3Aabc");
  assert.equal(people.chatOf("javascript:alert(1)"), "");
});

test("blocked handoff tells the owner who handles it, not machine names or raw notes", () => {
  const blocked = (id, kind, more) => task(id, { state: "blocked", blockedHandler: { kind, name: "internal-session-id" },
    title: "Проверить поиск", note: "session_not_found", ...more });
  const seen = page.view([
    blocked("f", "follower"), blocked("p", "planner", { level: "direction" }),
    blocked("c", "coordinator", { needsOwner: true, question: { text: "Не хватает вариантов?" } }),
    blocked("o", "owner", { needsOwner: true, question: { text: "Продолжать перенос?", options: ["Продолжить", "Отложить"] } }),
  ], [], [], [], now, "t");
  assert.deepEqual(seen.asks.map(r => [r.question, r.options]), [["Продолжать перенос?", ["Продолжить", "Отложить"]]]);
  assert.deepEqual(seen.stuck.map(r => [r.why, r.note, r.plain]), [
    ["Разбирает агент, который следит за делом. С вас ничего не нужно.", "", true],
    ["Разбирает планировщик направления. С вас ничего не нужно.", "", true],
    ["Разбирает координатор проекта. С вас ничего не нужно.", "", true],
  ]);
});

test("a finished PR awaiting merge is not stuck; deferral names its author, not its assignee", () => {
  const pr = "https://github.com/o/r/pull/42";
  const waiting = task("pr", { state: "blocked", size: "S", pullWait: { url: pr, stage: "merge" } });
  const seen = page.view([waiting], [], [], [], now, "");
  assert.equal(tree.statusOf(waiting), "ждёт слияния PR");
  assert.deepEqual(seen.stuck, []);
  assert.equal(seen.queue[0].pr, pr);
  for (const [by, label] of [["owner", "владелец"], ["herder", "пастух"], ["planner", "агент planner"]]) {
    const off = task("off", { standing: "later", due: "2027-01-06", deferredBy: by, assignee: "worker" });
    assert.equal(tree.statusOf(off), `отложено до 06.01.2027 · отложил ${label}`);
  }
});

test("delivery labels separate the written backlog, merged PRs and live acceptance", () => {
  const snapshot = JSON.parse(readFileSync(new URL("../crates/herder/tests/fixtures/delivery-20261230-31.json", import.meta.url), "utf8"));
  const old = snapshot.map(row => {
    const delivery = { url: row.url, stage: row.mergeStateStatus === "DIRTY" ? "repair" : "merge" };
    return task(row.id, { topic: row.topic, size: "S", delivery, ...(delivery.stage === "merge" ? { pullWait: delivery } : {}) });
  });
  const pr = "https://github.com/o/r/pull/42";
  const jam = "В проекте 40 написанных PR ещё не слиты или не выложены.";
  const view = page.view([...old,
    task("merging-complete", { delivery: { url: pr, stage: "rollout" }, pullWait: { url: pr, stage: "rollout" } }),
    task("live", { size: "S", delivery: { url: pr, stage: "live" } }),
    task("feature", { size: "S", notStarted: jam, deliveryJam: jam }),
  ], [], [], [], now, "");
  assert.equal(view.queue.filter(row => row.why.startsWith("написано")).length, 42);
  assert.match(view.queue.find(row => row.id === "merging-complete").why, /^слито · ждёт выкладки/);
  assert.match(view.queue.find(row => row.id === "live").why, /^выложено · нужна проверка/);
  assert.equal(view.queue.find(row => row.id === "feature").why, jam);
  assert.deepEqual(view.stuck, []);
  assert.deepEqual(page.doneToday([
    task("proved", { state: "done", delivery: { url: pr, stage: "proved" } }),
    task("no-rollout", { state: "done", delivery: { url: pr, stage: "merged", noRollout: true } }),
  ], now - 864e5).map(row => [row.pr, row.delivery]), [
    [pr, "проверено на рабочем пути"], [pr, "слито · без выкладки"],
  ]);
});

test("legend switches hide only their states, keeping ancestors of visible work", () => {
  const fixtures = [
    node("goal", { level: "goal" }), node("mixed", { parent: "goal", level: "direction", need: "moving" }),
    node("queue-only", { parent: "goal", level: "direction", need: "moving" }),
    task("work", { parent: "mixed", state: "active", assignee: "codex" }),
    task("done", { parent: "mixed", state: "done" }), task("wait", { parent: "mixed", needsOwner: true }),
    task("queue", { parent: "queue-only", size: "S" }),
  ];
  const roots = tree.plan(fixtures, "t");
  const rows = page.view(fixtures, [], [], [], now, "t");
  const hidden = drawn.readHidden('["open","done","invalid"]');
  assert.deepEqual([...hidden], ["open", "done"]);
  assert.deepEqual([...drawn.readHidden("invalid")], []);
  assert.deepEqual([...drawn.readHidden('"open"')], []);
  const [shown] = drawn.filterPlan(roots, hidden);
  assert.deepEqual(shown.kids.map(k => [k.id, k.kids.map(k => k.id)]), [["mixed", ["work", "wait"]]]);
  const filtered = drawn.filterRows(rows, hidden);
  assert.deepEqual(filtered.work.map(r => r.id), ["work"]);
  assert.deepEqual(filtered.queue, []);
  assert.equal(drawn.legendCounts(fixtures, "t", rows, roots).done, 1);
  assert.equal(drawn.legendCounts(fixtures, "t", rows, roots).active, rows.work.length);
  assert.deepEqual(drawn.filterPlan(roots, new Set(["open", "done", "active", "ask"])), []);
});

test("a session is not an interrupted hand-out, and an item without a holder is not work", () => {
  const fixtures = [task("external", { state: "active", assignee: "dot", session_id: "s" }),
    task("unclaimed", { state: "active", size: "M" }),
    node("planner", { state: "active", assignee: "codex", level: "direction", need: "decide" })];
  const seen = page.view(fixtures, [], [], [], now, "t");
  assert.deepEqual(seen.work.map(r => [r.id, r.who, r.warn]), [["external", "dot · s", false], ["planner", "codex", false]]);
  assert.deepEqual(seen.rest.map(r => [r.id, r.kind, r.why]), [["unclaimed", "open", "исполнителя нет"]]);
});

test("a row title stops before English instructions and keeps the full text in details", () => {
  const text = "Проверить и собрать всё вместе. Verify Xray-only routing.\nMore instructions.";
  const [row] = page.view([task("mixed", { size: "S", text })], [], [], [], now, "t").queue;
  assert.equal(row.what, "Проверить и собрать всё вместе.");
  assert.equal(row.detail, text);
  const value = "значение " + "я".repeat(60) + " хвост".repeat(9);
  assert.equal(drawn.gauge({ now: value }).now, value);
});

// Execute the actual card renderers with a tiny DOM surface. The RPC/choice
// boundary is inert: these tests exercise visible text, not owner actions.
function renderedCards() {
  const document = { createElement: tag => ({
    tag, textContent: "", children: [],
    append(...children) { this.children.push(...children); },
  }) };
  const make = html.match(/^const el = .*;$/m)[0];
  const line = html.slice(html.indexOf("\nconst line = (r, right) =>"), html.indexOf("\nconst link = url =>"));
  const decide = html.slice(html.indexOf("\nconst decide = r =>"), html.indexOf("\nconst told = r =>"));
  return new Function("document", "about", `${make};const forms=new Map(), choices=()=>{};${line}${decide};return{line,decide}`)(document, page.about);
}
const visible = node => [node.textContent, ...node.children.flatMap(visible)].filter(Boolean);

test("rendered titled ordinary and blocked cards show the task ID by the project", () => {
  const render = renderedCards();
  const titled = task("ordinary-id", { title: "Обычное дело", text: "private worker text", size: "S" });
  const blocked = task("blocked-id", { title: "Застряло дело", text: "private worker text", state: "blocked",
    note: "internal error", blockedHandler: { kind: "coordinator", name: "internal-session-id" } });
  const seen = page.view([titled, blocked], [], [], [], now, "t");
  assert.deepEqual(visible(render.line(seen.queue[0], "t").children[0]), ["Обычное дело", "t · ordinary-id"]);
  assert.deepEqual(visible(render.line(seen.stuck[0], "t · 30 мин")), ["Застряло дело", "t · 30 мин · blocked-id"]);
});

test("rendered titled owner question retains its ID without showing worker text", () => {
  const render = renderedCards();
  const question = { text: "Продолжать?", options: ["Да", "Нет"] };
  const titled = task("decision-id", { title: "Выбор владельца", text: "private worker text", state: "blocked",
    note: "internal error", needsOwner: true, blockedHandler: { kind: "owner", name: "internal-session-id" }, question });
  const row = page.view([titled], [], [], [], now, "t").asks[0];
  assert.deepEqual(visible(render.decide(row)), ["Выбор владельца", "t · decision-id · ждёт " + row.age, "Продолжать?"]);
});

test("rendered untitled task leads with its title and keeps instructions in details", () => {
  const render = renderedCards();
  const [ordinary] = page.view([task("legacy-id", { size: "S", text: "Короткий заголовок\nOld worker text" })], [], [], [], now, "t").queue;
  const card = render.line(ordinary, "t");
  assert.deepEqual(visible(card.children[0]), ["Короткий заголовок", "t"]);
  assert.equal(card.children[1].tag, "details");
  assert.deepEqual(visible(card.children[1]), ["Подробнее", "Короткий заголовок\nOld worker text"]);
  const question = { id: "legacy-question", topic: "t", what: "Old worker text", age: "1 ч", question: "Продолжать?", options: ["Да", "Нет"] };
  assert.deepEqual(visible(render.decide(question)), ["Продолжать?", "t · legacy-question · ждёт 1 ч"]);
});

test("paired wait snapshots render only after both sources update", async () => {
  const seen = [];
  let finishRuns;
  const slow = new Promise(done => { finishRuns = done; });
  const going = pass(async () => seen.push("list"), async () => { await slow; seen.push("runs"); }, () => seen.push("show"), true);
  await new Promise(done => setImmediate(done));
  assert.deepEqual(seen, ["list"]);
  finishRuns();
  await going;
  assert.deepEqual(seen, ["list", "runs", "show"]);
});

test("an unavailable owner scope review distinguishes delivered evidence from missing coverage", () => {
  const t = task("scope-unknown", {state:"blocked", standing:"waits", gain:"owner",
    blockedHandler:{kind:"coordinator"}, deliveryReview:{status:"unavailable"},
    delivery:{stage:"proved",url:"https://github.com/o/r/pull/42"}});
  const seen = page.view([t], [], [], [], now, "");
  assert.equal(seen.work.length, 0);
  assert.equal(seen.queue.length, 0);
  assert.equal(seen.stuck.length, 1);
  assert.match(seen.stuck[0].why, /охват просьбы владельца не проверен/);
  assert.match(seen.stuck[0].why, /проверено на рабочем пути/);
});

test("delivery verification is independently visible and filterable", () => {
  const pr = "https://github.com/o/r/pull/42";
  const fixtures = [task("checking", { size: "S", standing: "pull",
    delivery: { url: pr, stage: "verify" }, pullWait: { url: pr, stage: "verify" } })];
  const rows = page.view(fixtures, [], [], [], now, "t");
  assert.equal(rows.queue[0].kind, "pull");
  assert.match(page.headline(rows), /ждёт доставки/);
  assert.equal(drawn.filterRows(rows, new Set(["open"])).queue.length, 1);
  assert.equal(drawn.filterRows(rows, new Set(["pull"])).queue.length, 0);
});

test("unsized delivery keeps the PR and stage beside its assigned verifier", () => {
  const pr = "https://github.com/o/r/pull/42";
  const rows = page.view([task("manual", { assignee: "coordinator",
    delivery: { url: pr, stage: "live" } })], [], [], [], now, "t");
  assert.match(rows.rest[0].why, /выложено · нужна проверка/);
  assert.equal(rows.rest[0].pr, pr);
});

test("every persisted delivery filter has an actual toggle", () => {
  const source = html.slice(html.indexOf("const filtersOf = counts"), html.indexOf('$("filters").addEventListener("click"'));
  const buttons = [];
  const bar = { replaceChildren(...children) { buttons.push(...children); }, querySelector() {} };
  const button = () => ({ dataset: {}, setAttribute() {}, append() {} });
  const filters = new Function("$", "document", "el", "mark", "WORDS", "hidden",
    source + ";return filtersOf")( () => bar, {}, button, () => "", {}, drawn.readHidden('["pull"]'));
  filters({ pull: 1 });
  assert(buttons.some(b => b.dataset.state === "pull"));
});

test("executors form one node each, however many there are, one-off workers together and last", () => {
  const row = (from, status, text = "Чиню поиск") => ({ topic: "t", from, status, text });
  const nodes = people.crew([
    row("herder-hands-job-0123456789abcdef0123", "active"), row("herder-hands-job-fedcba9876543210fedc", "active"),
    row("herder-hands-job-00000000000000000000", "active"), row("maha-dot~44523ee0", "blocked"),
    row("pro100-dot", "active"), row("pro100-dot", "active"),
  ], []);
  assert.deepEqual(nodes.map(n => [n.name, n.rows.length]), [["pro100-dot", 2], ["maha-dot", 1], ["Разовые исполнители", 3]]);
  assert.deepEqual(nodes[1].counts, { active: 0, blocked: 1, quiet: 0 });
  assert.deepEqual(people.crew([], []), []);
});

test("a branch line is short: the Russian title, else the first sentence of the goal", () => {
  const goal = { topic: "t", item: "x", text: "Переношу Notice Place в K3s. Потом проверю вход и звонки." };
  assert.equal(people.shortLine(goal, "Перенести Notice Place"), "Перенести Notice Place");
  assert.equal(people.shortLine(goal, "Move the service"), "Переношу Notice Place в K3s");
  assert.equal(people.shortLine(goal), "Переношу Notice Place в K3s");
  const long = people.shortLine({ text: "слово ".repeat(60) });
  assert.ok(long.length <= 91 && long.endsWith("…"));
  assert.equal(people.shortLine({ text: "", item: "bez-cases" }), "bez-cases");
});

test("threads of a Dot stand under it, Dots come first, owner-quote preambles are dropped", () => {
  const row = (from, status = "active") => ({ topic: "t", from, status, text: "Чиню" });
  const nodes = people.crew([row("claude-x"), row("claude-x"), row("maha-dot/hidden_chats"), row("maha-dot-vk"), row("maha-dot~1f/review")], []);
  assert.deepEqual(nodes.map(n => [n.name, n.rows.length]), [["maha-dot", 3], ["claude-x", 2]]);
  assert.equal(people.shortLine({ text: "Слова владельца 31.12 16:01 МСК про relay: «Чтобы он нигде не был прямым»" }), "Чтобы он нигде не был прямым");
  assert.equal(people.shortLine({ text: "gptadmin-oauth-503" }, "Repair OAuth 503"), "Repair OAuth 503");
});

const { plainTitle } = people;

test("a long or machine title becomes one short line, the full text stays in details", () => {
  assert.equal(plainTitle("This pull request is finished but cannot be merged: https://github.com/o/agent-herder/pull/2098"), "PR не сливается: agent-herder #2098");
  assert.equal(plainTitle('The check "Publish image" of o/addons fails on the branch main: https://github.com/o/addons/actions/runs/52492711875'), "addons: проверка «Publish image» падает на main");
  assert.equal(plainTitle("Короткое дело."), "Короткое дело.");
  const long = "Вход в GPT Admin временами отвечает 503 или не отвечает. Владелец поймал это 25.12 в 04:49 МСК, потом прошло само.";
  assert.equal(plainTitle(long), "Вход в GPT Admin временами отвечает 503 или не отвечает");
  const [row] = page.view([task("long", { size: "S", title: long, text: "worker text" })], [], [], [], now, "t").queue;
  assert.equal(row.title, "Вход в GPT Admin временами отвечает 503 или не отвечает");
  assert.ok(row.detail.includes(long) && row.detail.includes("worker text"));
});

test("a shared item without a personal goal is named by its title", () => {
  const [node] = people.crew([{ topic: "t", id: "board", from: "pro100-dot", status: "active", title: "Починить доску", text: "Fix board and verify it" }],
    [{ topic: "t", id: "board", title: "Починить доску" }]);
  assert.equal(node.rows[0].brief, "Починить доску");
});
