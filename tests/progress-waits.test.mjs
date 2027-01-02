// «Кто кого ждёт»: waiting map of the progress page.
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";

const htmlOf = name => readFileSync(new URL(`../crates/herder/src/mcp/transport/${name}`, import.meta.url), "utf8");
const pureOf = name => htmlOf(name)
  .split("/* pure:start")[1].split("/* pure:end */")[0].replace(/^[^\n]*\n/, "");
const titleFn = "/*" + readFileSync(new URL("../crates/herder/src/mcp/transport/progress-activity.html", import.meta.url), "utf8")
  .split("/* title:start")[1].split("/* title:end */")[0];
const page = new Function(`${titleFn}${pureOf("progress.html")}${pureOf("waits.html")};return{waitItems,waitGraph,waitMap,placeWaits,waitWay,goingOf,filteredWaitMap}`)();

const now = Date.parse("2026-12-30T02:00:00Z"), at = "2026-12-30T01:30:00Z";
const task = (id, more) => ({ id, topic: "t", text: id, title: id, at, state: "open", ...more });
const items = (tasks, going = [], lost = new Set()) => page.waitItems(tasks, going, lost, now);
const names = b => b.items.map(i => i.id).join("+");
const shape = clusters => clusters.map(c => c.boxes.map(b => [names(b), b.col, b.holds]).sort((a, b) => a[1] - b[1] || a[0].localeCompare(b[0])));

test("what holds stands left, equal waits are one pile, a wait said twice is one line", () => {
  const [c] = page.waitGraph(items([task("a", { state: "active" }), task("b", { after: ["a"] }), task("c", { after: ["a"] }), task("d", { after: ["a", "b", "c"] })]));
  assert.deepEqual(shape([c]), [[["a", 0, 3], ["b+c", 1, 1], ["d", 2, 0]]]);
  assert.deepEqual(c.boxes.find(b => names(b) === "a").to.length, 1);
});

test("free items are not on the map, closed blockers do not hold", () => {
  assert.deepEqual(page.waitGraph(items([task("free"), task("late", { after: ["finished"] }), task("done", { state: "done" }), task("x", { after: ["done"] })])), []);
});

test("the greatest blocker comes first and another project is reached by its full name", () => {
  const { chains } = page.waitMap(items([
    task("small", { title: "Малая правка" }), task("s1", { after: ["small"] }),
    task("deep", { title: "Длинная цепочка" }), task("d1", { after: ["deep"] }), task("d2", { after: ["d1"] }),
    task("big", { topic: "u", title: "Проверка прав" }),
    ...["b1", "b2", "b3"].map(id => task(id, { after: ["u/big"] }))
  ]), "");
  assert.deepEqual(chains.map(c => [c.holder.items[0].title, c.holds]), [
    ["Проверка прав", 3], ["Длинная цепочка", 2], ["Малая правка", 1]
  ]);
});

test("a wait in words belongs to the item its holder follows", () => {
  const [c] = page.waitGraph(items([task("release", { topic: "u", state: "active", followers: ["me"] }), task("start", { assignee: "me", standing: "later", until: "the release is out" }),
    task("accept", { topic: "t", after: ["start"], followers: ["me"] })]));
  assert.deepEqual(shape([c]), [[["release", 0, 2], ["start", 1, 1], ["accept", 2, 0]]]);
});

test("a circle is cut and marked, not followed for ever", () => {
  const [c] = page.waitGraph(items([task("a", { after: ["b"] }), task("b", { after: ["a"] })]));
  assert.deepEqual(c.boxes.flatMap(b => b.items.map(i => i.loop)), [true, true]);
});

test("items whose PR is in GitHub's checks wait for the queue", () => {
  const going = page.goingOf([{ updated_at_ms: 2, result: { waiting: { "checks are running": ["o/t#7", "o/u#8"] } } }, { updated_at_ms: 3 }, { updated_at_ms: 1, result: { waiting: {} } }]);
  assert.deepEqual(going, ["o/t#7", "o/u#8"]);
  const held = { state: "active" };
  const [c] = page.waitGraph(items([task("mine", { ...held, note: "PR 7 is ready" }), task("full", { ...held, note: "https://github.com/o/u/pull/8" }), task("not", { ...held, note: "#8 of another project" }), task("next", { after: ["mine"] })], going));
  assert.equal(c.holds, 3);
  assert.equal(c.boxes.find(b => !b.from.length).items[0].said, "На проверке: 2 изменения");
});

test("stuck, lost, silent and dead waits are marked", () => {
  const old = "2026-12-29T01:00:00Z";
  const seen = Object.fromEntries(items([task("blocked", { state: "blocked", at: old }), task("lost", { state: "active" }), task("dead", { standing: "after", after: ["nothing"] }),
    task("put-off", { standing: "later", due: "2027-01-14" }), task("yours", { state: "blocked", needsOwner: true })], [], new Set(["t/lost"])).map(i => [i.id, [i.kind, i.said || i.still]]));
  assert.deepEqual(seen, { blocked: ["stuck", "без новостей 25 ч"], lost: ["stuck", "работа оборвалась"], dead: ["stuck", "ждёт дела, которого нет"], "put-off": ["later", "отложено до 14.01.2027"], yours: ["ask", ""] });
});

test("waiting for a branch names it without marking the wait stuck; missing ids remain stuck", () => {
  const rows = items([
    task("waiter", { standing: "after", after: ["branch-id"] }),
    task("branch-id", { standing: "branch", title: "Переход без имён" }),
    task("missing", { standing: "after", after: ["not-here"] }),
  ]);
  const byId = Object.fromEntries(rows.map(item => [item.id, item]));
  assert.equal(byId.waiter.said, "ждёт ветку «Переход без имён»");
  assert.equal(byId.waiter.kind, "open");
  assert.equal(byId.missing.said, "ждёт дела, которого нет");
  assert.equal(byId.missing.kind, "stuck");
});

test("a project shows its clusters, questions and stuck items", () => {
  const all = items([task("a"), task("b", { after: ["a"] }), task("c", { topic: "u" }), task("d", { topic: "u", after: ["c"] }), task("q", { needsOwner: true }), task("s", { topic: "u", state: "blocked" })]);
  const only = page.waitMap(all, "u");
  assert.deepEqual([only.chains.length, only.asks.length, only.stuck.length, only.waiting], [1, 0, 1, 1]);
  assert.equal(page.waitMap(all, "").waiting, 2);
});

test("expanded wait cards distinguish tasks with the same title by project and assignee", () => {
  const script = htmlOf("waits.html").split("<script>")[1].split("</script>")[0];
  const drawWaits = new Function(`${titleFn}${pureOf("progress.html")}${script};return drawWaits`)();
  const el = (tag, cls, text = "") => ({
    cls, children: [], classList: { toggle() {} }, dataset: {},
    get textContent() { return text + this.children.map(child => child.textContent ?? child).join(""); },
    append(...children) { this.children.push(...children); },
    addEventListener(event, callback) { this[event] = callback; },
    setAttribute() {},
  });
  const map = { loose: [], ...page.waitMap(items([
    task("check", { topic: "alpha", title: "Проверка", assignee: "dot", state: "blocked" }),
    task("check", { topic: "beta", title: "Проверка", assignee: "sonnet", state: "blocked" }),
  ]), "") };
  const box = el("div");
  drawWaits(box, map, { el, mark: () => el("span"), opened: new Set() });
  const grid = box.children.find(child => child.cls === "asks");
  const ownership = grid.children.map(({ children: [button, details] }) => {
    assert.equal(details.hidden, true);
    button.click();
    assert.equal(details.hidden, false);
    return details.children[0].children.slice(0, 2).map(line => line.textContent);
  }).sort((a, b) => a[0].localeCompare(b[0]));
  assert.deepEqual(ownership, [["alpha", "dot"], ["beta", "sonnet"]]);
});

test("long cards and open details do not overlap any other placed card", () => {
  const long = id => ({ title: id.repeat(100), note: id.repeat(400) });
  const [c] = page.waitGraph(items([task("r", long("корень")), ...["a", "b", "c", "d"].flatMap(x => [
    task(x, { ...long(x), after: ["r"] }), task(x + "1", { ...long(x + "1"), after: [x] })
  ])]));
  const size = b => 25 + b.items[0].title.length / 5;
  for (const width of [150, 210]) for (const open of ["", "b", "b1"]) {
    const high = b => size(b) + (names(b) === open ? b.items[0].note.length / 3 : 0);
    const { bounds, height } = page.placeWaits(c.boxes, high, width, 28);
    assert.equal(bounds.size, c.boxes.length);
    for (const [b, a] of bounds) {
      assert.equal(a.height, high(b));
      assert.ok(a.y >= 0 && a.y + a.height <= height);
      for (const [other, z] of bounds) {
        if (b === other) continue;
        assert.ok(a.x + a.width <= z.x || z.x + z.width <= a.x ||
          a.y + a.height <= z.y || z.y + z.height <= a.y,
        `${names(b)} overlaps ${names(other)} when ${open || "nothing"} is open`);
      }
    }
  }
});

test("the way includes the card, its ancestors and its descendants, not side branches", () => {
  const [c] = page.waitGraph(items([
    task("start"), task("prepare", { after: ["start"] }), task("check", { after: ["prepare"] }),
    task("ship", { after: ["check", "other"] }), task("announce", { after: ["ship"] }),
    task("side", { after: ["prepare"] }), task("other"), task("more", { after: ["start"] }),
  ]));
  const b = c.boxes.find(b => names(b) === "check");
  const way = page.waitWay(c.boxes, b.id);
  assert.deepEqual(c.boxes.filter(b => way.has(b.id)).map(names).sort(),
    ["announce", "check", "prepare", "ship", "start"]);
  assert.deepEqual(page.waitWay(c.boxes, null), new Set());
});

test("all members of a cross-project cycle are marked, not its downstream dependents", () => {
  const tasks = [task("a", { after: ["u/b"] }), task("b", { topic: "u", after: ["v/c"] }),
    task("c", { topic: "v", after: ["t/a"] }), task("next", { after: ["a"] })];
  const nodes = page.waitGraph(items(tasks)).flatMap(c => c.boxes.flatMap(b => b.items));
  assert.deepEqual(nodes.filter(i => i.loop).map(i => i.key).sort(), ["t/a", "u/b", "v/c"]);
  assert.equal(nodes.find(i => i.key === "t/next").loop, undefined);
  assert.equal(page.waitMap(items(tasks), "").waiting, 4);
});

test("a self-wait stays visible as a marked cycle", () => {
  const [cluster] = page.waitGraph(items([task("self", { after: ["self"] })]));
  assert.equal(cluster.boxes.length, 1);
  assert.equal(cluster.boxes[0].items[0].loop, true);
  assert.equal(cluster.boxes[0].holds, 0);
  assert.deepEqual(cluster.boxes[0].from, []);
  assert.deepEqual(cluster.boxes[0].to, []);
  assert.equal(page.waitMap(items([task("self", { after: ["self"] })]), "").waiting, 1);
});

test("equivalent reorderings of visible tasks and references yield the same graph", () => {
  const tasks = [task("a", { after: ["u/b"] }), task("b", { topic: "u", after: ["v/c"] }),
    task("c", { topic: "v", after: ["t/a"] }), task("d", { after: ["u/b", "a"] }),
    task("e", { after: ["u/b", "a"] }), task("x", { topic: "w" }), task("y", { topic: "w", after: ["x"] }),
    task("missing", { standing: "after", after: ["unlisted/opaque"] })];
  const shapeOf = list => page.waitGraph(items(list)).map(c => ({holds:c.holds, boxes:c.boxes.map(b => ({
    id:b.id, col:b.col, holds:b.holds, from:b.from, to:b.to, items:b.items.map(i => [i.key, !!i.loop])
  }))}));
  const reversed = [...tasks].reverse().map(t => ({...t, after:[...(t.after || [])].reverse()}));
  assert.deepEqual(shapeOf(tasks), shapeOf(reversed));
  const map = page.waitMap(items(tasks), "");
  assert.ok(map.stuck.some(i => i.key === "t/missing"));
  assert.ok(!JSON.stringify(shapeOf(tasks)).includes("unlisted/opaque"));
});

test("the callback listing adds only pending scoped edges to the global map", () => {
  const edge = (waiter, target, queued, in_flight) => ({ waiter, target, queued, in_flight });
  const graph = (session_ref, edges, scope = "authorized_child_instance") => ({ session_ref, callback_wait_graph: {scope, complete: true, edges} });
  const rows = [
    graph("child", [edge("parent","child",1,1),edge("parent","child",1,0),edge("done","child",0,0),edge("wrong","other",1,0)]),
    graph("foreign-child", [edge("foreign-parent","foreign-child",1,0)], "foreign"),
  ];
  const map = page.waitMap(page.waitItems([], [], new Set(), now, rows), "");
  assert.equal(map.waiting, 1);
  assert.deepEqual(shape(map.chains), [[["child",0,1],["parent",1,0]]]);
  assert.equal(map.chains[0].boxes.find(b => names(b) === "child").to.length, 1);
});

test("scoped registered callbacks and armed waits appear once, with distinct source labels", () => {
  const row = (session_ref, edges, scope = "authorized_child_instance") => ({session_ref, callback_wait_graph:{scope,complete:true,edges}});
  const edge = (waiter, target, more = {}) => ({waiter,target,queued:0,in_flight:0,...more});
  const rows = [row("child", [edge("parent","child",{registered:1}),edge("parent","child",{armed:1}),edge("parent","child",{queued:1}),edge("bad","child",{armed:-1}),edge("bad2","child",{registered:"1"}),edge("bad3","child",{registered:null,queued:1}),edge("done","child",{registered:0,armed:0}),edge("wrong","other",{armed:1})]), row("other", [edge("explicit","other",{armed:1})]), row("foreign",[edge("evil","foreign",{registered:1})],"foreign")];
  const actual = page.waitItems([], [], new Set(), now, rows);
  const byId = Object.fromEntries(actual.map(i => [i.id,i]));
  assert.deepEqual(Object.keys(byId).sort(), ["child","explicit","other","parent"]);
  assert.deepEqual(byId.parent.after, [byId.child.key]);
  assert.match(byId.parent.said, /callback/);
  assert.match(byId.parent.said, /завершен/);
  assert.equal(byId.explicit.said, "ожидает завершения сессии");
  assert.equal(page.waitMap(actual, "").waiting, 2);
});

test("wait nodes show authorized human labels and do not display opaque session references", () => {
  const edge = (waiter, target, more = {}) => ({waiter,target,queued:1,in_flight:0,...more});
  const rows = [
    {session_ref:"opaque:target",label:{project:"agent-herder",purpose:"Review release"},callback_wait_graph:{scope:"authorized_child_instance",complete:true,edges:[
      edge("opaque:waiter","opaque:target",{waiter_label:{project:"UserIO",purpose:"Check adapter"}}),
      edge("opaque:unknown","opaque:target",{waiter_label:{project:"/private/path",purpose:"bad\nlabel"}})]}}
  ];
  const byId = Object.fromEntries(page.waitItems([], [], new Set(), now, rows).map(i => [i.id,i]));
  assert.deepEqual([byId["opaque:target"].title,byId["opaque:target"].topic],["Review release","agent-herder"]);
  assert.deepEqual([byId["opaque:waiter"].title,byId["opaque:waiter"].topic],["Check adapter","UserIO"]);
  assert.deepEqual([byId["opaque:unknown"].title,byId["opaque:unknown"].topic],["Сессия без названия",""]);
  assert.ok(Object.values(byId).every(i => !i.title.includes("opaque:")));
});

test("the wait map uses unanswered question rows and shares the holder node across directions", () => {
  const questions = [
    {topic:"t",seq:1,from:"alice",to:["bob"],at:"2026-01-02T00:00:00Z",question:"Can you check?"},
    {topic:"t",seq:2,from:"bob",to:["charlie"],at:"2026-01-02T00:00:00Z",question:"Can you merge?"},
    {topic:"t",seq:3,from:"unknown",to:[],at:null,question:"Anybody?"},
    {topic:"t",seq:4,from:"bad",to:["bob"],question:"bad\ncontinuation"},
  ];
  const map = page.waitMap(page.waitItems([], [], new Set(), now, [], questions), "");
  assert.equal(map.waiting, 3);
  const chain = map.chains.find(c => c.boxes.some(b => names(b) === "charlie"));
  assert.deepEqual(shape([chain]), [[["charlie",0,2],["bob",1,1],["alice",2,0]]]);
  assert.ok(JSON.stringify(map).includes("Can you check?"));
  assert.ok(!JSON.stringify(map).includes("continuation"));
});

test("resource queues share exact callback nodes, hide opaque ids and disappear when free", () => {
  const callbacks = [{session_ref:"opaque:holder",label:{project:"herder",purpose:"Release worker"},
    callback_wait_graph:{scope:"authorized_child_instance",complete:true,edges:[{waiter:"opaque:callback-waiter",target:"opaque:holder",queued:1,in_flight:0}]}}];
  const resources = [{resource:"release",holder:"opaque:holder",queue:["opaque:resource-waiter","opaque:resource-waiter"],unavailable:false},
    {resource:"unknown",holder:null,queue:["opaque:other"],unavailable:true},
    {resource:"free",holder:"opaque:free",queue:[],unavailable:false}];
  const items = page.waitItems([], [], new Set(), now, callbacks, [], resources), byId = Object.fromEntries(items.map(i => [i.id,i]));
  assert.equal(items.filter(i => i.id === "opaque:holder").length,1);
  assert.equal(byId["opaque:holder"].title,"Release worker");
  assert.ok(byId["opaque:resource-waiter"].after.includes(byId.release.key));
  assert.deepEqual(byId.release.after,[byId["opaque:holder"].key]);
  assert.equal(byId.unknown.kind,"stuck");
  assert.ok(!byId["opaque:free"]);
  assert.ok(items.every(i => !i.title.includes("opaque:")));
  assert.ok(!page.waitItems([], [], new Set(), now, callbacks, [], []).some(i => i.id === "release"));
});

test("observed chat title wins over declared purpose without displaying raw session identities", () => {
  const edge = (waiter,target,waiter_label) => ({waiter,target,queued:1,in_flight:0,waiter_label});
  const rows = [
    {session_ref:"opaque:child",label:{project:"herder",purpose:"Declared goal",title:"Actual release chat"},
      callback_wait_graph:{scope:"authorized_child_instance",complete:true,edges:[edge("opaque:parent","opaque:child",{title:"opaque:parent",purpose:"Parent purpose"})]}},
    {session_ref:"opaque:other",label:{purpose:"opaque:other",project:"opaque:other"},callback_wait_graph:{scope:"authorized_child_instance",complete:true,edges:[edge("opaque:child","opaque:other",{purpose:"Declared goal"})]}}
  ];
  const byId = Object.fromEntries(page.waitItems([], [], new Set(), now, rows).map(i => [i.id,i]));
  assert.equal(byId["opaque:child"].title,"Actual release chat");
  assert.equal(byId["opaque:child"].topic,"herder");
  assert.equal(byId["opaque:parent"].title,"Parent purpose");
  assert.ok(Object.values(byId).every(i => !i.title.includes("opaque:")));
});

test("admitted external waits have typed non-session targets and no payloads", () => {
  const edge={waiter:"opaque:owner",target:"opaque:child",queued:1,in_flight:0,waiter_label:{title:"Actual owner chat"}};
  const rows=[{session_ref:"opaque:child",callback_wait_graph:{scope:"authorized_child_instance",complete:true,edges:[edge]}}];
  const timer={kind:"timer",waiter:"opaque:owner",target_ref:"opaque:target",due_unix_ms:now+3600000,raw:"private-canary"};
  const workflow={kind:"workflow_run",waiter:"opaque:owner",target_ref:"opaque:target",private:"private-canary"};
  const other={kind:"workflow_run",waiter:"opaque:other",target_ref:"opaque:target",waiter_label:{title:"Second chat",project:"test"}};
  const graph=page.waitItems([],[],new Set(),now,rows,[],[],[timer,timer,workflow,other,
    {...timer,kind:"process"}, {...timer,due_unix_ms:"bad"}, {...workflow,target_ref:""}, {...workflow,waiter:""}]);
  const owner=graph.find(i=>i.id==="opaque:owner"), second=graph.find(i=>i.id==="opaque:other");
  const targets=graph.filter(i=>i.key.startsWith("external-wait/"));
  assert.equal(targets.length,2);
  assert.equal(graph.filter(i=>i.key.startsWith("callback-session/")).length,3);
  assert.equal(owner.title,"Actual owner chat");
  assert.equal(second.title,"Second chat");
  assert.equal(second.topic,"test");
  assert.equal(owner.after.length,3);
  assert.equal(second.after.length,1);
  assert.equal(targets.filter(i=>i.title==="Таймер").length,1);
  assert.equal(targets.filter(i=>i.title==="Выполнение workflow").length,1);
  assert.ok(targets.find(i=>i.title==="Таймер").note.length>0);
  assert.ok(targets.every(i=>i.kind==="later"||i.kind==="open"));
  assert.ok(!JSON.stringify(graph).includes("private-canary"));
  assert.ok(!targets.some(i=>i.title.includes("opaque:")));
});

test("a confirmed ended or expired process wait is marked stale without inventing state", () => {
  const base={waiter:"opaque:owner",kind:"process",waiter_label:{title:"Actual owner chat"}};
  const rows=[
    {...base,target_ref:"exec-ended",status:"ended",raw:"private"},
    {...base,target_ref:"exec-overdue",status:"running",deadline_unix_ms:now-1,expired:true},
    {...base,target_ref:"exec-unknown",status:"unknown"},
    {...base,target_ref:"exec-pending",status:"pending",deadline_unix_ms:now+1000,expired:false},
    {...base,target_ref:"exec-bad",status:"invented"},
    {...base,target_ref:"exec-bad2",status:"running",expired:true}
  ];
  const byId=Object.fromEntries(page.waitItems([], [], new Set(), now, [], [], [], rows).map(i=>[i.id,i]));
  assert.equal(byId["exec-ended"]?.kind,"stuck");
  assert.equal(byId["exec-overdue"]?.kind,"stuck");
  assert.equal(byId["exec-unknown"]?.kind,"open");
  assert.equal(byId["exec-pending"]?.kind,"open");
  assert.ok(byId["exec-ended"].said.includes("завершён"));
  assert.ok(byId["exec-overdue"].said.includes("срок"));
  assert.ok(!byId["exec-bad"] && !byId["exec-bad2"]);
  assert.equal(byId["opaque:owner"].after.length,4);
  assert.ok(!JSON.stringify(byId).includes("private"));
});

test("armed timer past its observed due is overdue, not completed or failed", () => {
  const timer={kind:"timer",waiter:"opaque:owner"};
  const graph=page.waitItems([], [], new Set(), now, [], [], [], [
    {...timer,target_ref:"past",due_unix_ms:now-1},
    {...timer,target_ref:"boundary",due_unix_ms:now},
    {...timer,target_ref:"future",due_unix_ms:now+1},
    {...timer,target_ref:"missing"}
  ]);
  const byId=Object.fromEntries(graph.map(i=>[i.id,i]));
  assert.equal(byId.past.kind,"stuck");
  assert.match(byId.past.said,/срок истёк/i);
  assert.match(byId.past.said,/ожидание зарегистрировано/i);
  assert.doesNotMatch(byId.past.said,/завершён|сбой|ошибка/i);
  assert.equal(byId.boundary.kind,"later");
  assert.equal(byId.future.kind,"later");
  assert.ok(!byId.missing);
  assert.equal(byId["opaque:owner"].kind,"open");
  assert.equal(byId["opaque:owner"].after.length,3);
  assert.equal(page.waitMap(graph,"").chains.length,1);
});


test("callback snapshot admits only canonical scope and marks valid partial data without keeping stale rows", async () => {
  const html = readFileSync(new URL("../crates/herder/src/mcp/transport/waits.html", import.meta.url), "utf8");
  const source = html.slice(html.indexOf("async function readCallbacks(got, call) {"), html.indexOf("/* Сохраняем выбор"));
  const makeReader = new Function("got", "call", "arr", `${source};return () => readCallbacks(got, call);`);
  const callback = {session_ref:"opaque:owner",callback_wait_graph:{scope:"authorized_child_instance",edges:[]}};
  const external = {waiter:"opaque:owner",kind:"timer",target_ref:"timer",due_unix_ms:now};
  const page = {scope:"authorized_callback_waits",sessions:[callback],external_waits:[external],complete:true,next_cursor:null};
  const got = {};
  let answer = {data:page};
  const read = makeReader(got, async (tool,args) => {
    assert.equal(tool,"session_list");assert.deepEqual(args,{scope:"callback_waits"});return answer;
  }, value => Array.isArray(value)?value:[]);
  const complete = expected => assert.deepEqual(got,{callbacks:[callback],externalWaits:[external],callbacksComplete:expected});
  const empty = () => assert.deepEqual(got,{callbacks:[],externalWaits:[],callbacksComplete:false});
  await read();complete(true);
  answer = {data:{...page,complete:false}};await read();complete(false);
  answer = {data:{...page,next_cursor:"pending-page"}};await read();complete(false);
  answer = {data:{...page,external_waits:undefined}};await read();
  assert.deepEqual(got,{callbacks:[callback],externalWaits:[],callbacksComplete:false});
  for (const scope of [undefined,"configured_owner_instances","ordinary_sessions"]) {
    answer = {data:page};await read();complete(true);
    answer = {data:{...page,scope}};await read();empty();
  }
  answer = {failed:true,data:page};await read();empty();
});

test("map filters keep visible chains and neighbours of hidden cards", () => {
  const fixtures = items([task("working", { state: "active", assignee: "codex" }),
    task("queued", { after: ["working"] }), task("later", { after: ["queued"], standing: "later" }),
    task("another-later", { after: ["working"], standing: "later" })]);
  const map = page.filteredWaitMap(fixtures, "t", new Set(["open", "done"]));
  assert.deepEqual(map.loose.map(i => i.id), ["later"]);
  assert.deepEqual(shape(map.chains), [[["working", 0, 1], ["another-later", 1, 0]]]);
  assert.equal(map.chains[0].holder.items[0].id, "working");
});

test("a branch-only wait stays visible in the filtered wait map", () => {
  const fixtures = items([task("waiter", { standing: "after", after: ["branch-id"] }),
    task("branch-id", { standing: "branch", title: "Переход без имён" })]);
  const map = page.filteredWaitMap(fixtures, "t", new Set(["open", "done"]));
  assert.deepEqual(map.loose.map(i => i.id), ["waiter"]);
  assert.equal(map.loose[0].said, "ждёт ветку «Переход без имён»");
  assert.equal(map.waiting, 0);
});

test("question text accepts the server's 160 Unicode scalar limit", () => {
  const question = "x".repeat(159) + "😀";
  const rows = page.waitItems([], [], new Set(), now, [], [
    {topic:"t",seq:1,from:"alice",to:["bob"],question},
    {topic:"t",seq:2,from:"charlie",to:["bob"],question:question+"x"}
  ]);
  assert.equal(rows.find(row=>row.id === "alice")?.questions[0], question);
  assert.ok(!rows.some(row=>row.id === "charlie"));
});

test("waiting on a standing branch of the plan is not a wait on a missing item", () => {
  const seen = items([task("trunk", { standing: "branch" }), task("leaf", { standing: "after", after: ["trunk"] })]);
  assert.deepEqual(seen.map(i => [i.id, i.kind, i.said]), [["leaf", "open", ""]]);
});
