import assert from "node:assert/strict";
import { test } from "node:test";
import run, { nextSleep, on } from "../crates/herder/workflows/skill-review.ts";

// No servers, process workers or notifications. The real Rust planner has
// separate tests; here the fake adapter returns plans and checks the I/O.
const copy = value => structuredClone(value);
const day = 86_400_000, poll = 600_000, first = Date.UTC(2027, 0, 3, 7);
const destination = {target:"fixture-target",instance_ref:"fixture-instance"};
const choices = ["Сделать всё предложенное","Посмотрю сам на странице «Скиллы»","Не сейчас"];
const proposals = [
  {id:"off",skills:["fixture-a"],do:"off",project:null,chats:0,lastUsedMs:0,reason:"fixture"},
  {id:"project",skills:["fixture-b"],do:"project",project:"/fixture/project",chats:2,lastUsedMs:40,reason:"fixture"},
];
const event = at => ({source:"cron",event:"schedule",automation_ref:"fixture",payload:{scheduled_at_ms:at}});
const questionFor = id => ({
  id, state:"open", title:"Лишние скиллы: 2 предложения",
  question:{text:"Выключить один скилл и оставить второй только в одном проекте?",options:choices},
});
const execResult = value => ({exitCode:0,stdout:JSON.stringify(value),stderr:"",truncated:false});

function fixture(t) {
  const values = {
    at:first, task:null, proposals, choices, choice:undefined, clock:[], asks:[], closes:[],
    calls:[], changed:[], sources:[], failed:[], readFailures:0, finishCuts:0, changedQuestion:false,
  };
  const entries = new Map([["destination",{key:"destination",value:destination,revision:1}]]);
  const state = {
    get: key => copy(entries.get(key)?.value ?? null),
    list: async () => copy([...entries.values()]),
    set: async (key,value,options={}) => {
      const current = entries.get(key)?.revision ?? 0;
      if ("expectedRevision" in options) assert.equal(options.expectedRevision,current);
      const entry = {key,value:copy(value),revision:current+1};
      entries.set(key,entry);
      return copy(entry);
    },
  };
  const effects = {
    now: async () => values.at,
    sleep: async duration => {
      assert(duration > 0 && duration <= poll);
      values.clock.push(duration);
      values.at += duration;
      if (values.clock.length === 1 && values.choice !== undefined) {
        values.task.answered = {
          answer:choices[values.choice], text:values.changedQuestion ? "Другой вопрос" : values.task.question.text,
        };
      }
    },
    state,
    herder: async (name,args,options) => {
      if (name === "extension_list") {
        assert.deepEqual(args,{instance_ref:destination.instance_ref,kind:"skill"});
        values.sources.push(name);
        return {instance_ref:destination.instance_ref,support:{skill:{supported:true}},extensions:[]};
      }
      if (name === "discover_instances") {
        assert.deepEqual(args,{instance_ref:destination.instance_ref,kind:"projects"});
        values.sources.push(name);
        return {projects:[]};
      }
      assert.equal(args.topic,"agent-herder");
      if (name === "goal_list") {
        assert(options.select.item.answered);
        if (values.task && values.readFailures-- > 0) throw Error("temporary fixture read failure");
        if (!values.task) throw Error("herder goal_list was refused: task_not_found");
        assert.equal(args.id,values.task.id);
        return {item:copy(values.task)};
      }
      assert.equal(name,"goal_set");
      assert.equal(state.get("review").pending.id,args.id,"question must have a durable snapshot");
      if (args.state === "done") {
        values.closes.push(args.note);
        values.task = {...values.task,state:"done",question:undefined,answered:undefined};
      } else {
        assert.deepEqual(args.question.options,choices);
        values.asks.push(copy(args));
        values.task = copy(args);
      }
      return {task:copy(values.task)};
    },
    mcp: async (target,tool,args,options) => {
      assert.equal(target,destination.target);
      assert.equal(tool,"extension_set");
      assert.equal(options.onCut,"repeat");
      assert.equal(values.task.answered.answer,choices[0],"mutation requires approval");
      assert.equal(values.task.answered.text,values.task.question.text);
      values.calls.push(copy(args));
      const [name] = args.names;
      if (values.finishCuts && name === "fixture-b") throw Error("second call was cut");
      if (values.failed.includes(name)) throw Error("fixture refusal");
      const changed = !values.changed.includes(name);
      if (changed) values.changed.push(name);
      return {name,changed};
    },
    exec: async request => {
      const input = JSON.parse(request.stdin);
      if (request.argv.includes("--skill-review")) {
        assert.equal(request.argv.at(-1),"35");
        assert.equal(input.instance_ref,destination.instance_ref);
        assert.deepEqual(input.kept,state.get("review")?.kept ?? {});
        return execResult({proposals:values.proposals,read:{failed:["codex"]},
          window:{from:input.now-35*day,to:input.now}});
      }
      assert(request.argv.includes("--skill-review-step"));
      const pending = input.stored.pending;
      if (input.step === "prepare") {
        assert.deepEqual(input.destination,destination);
        const fresh = input.proposals.filter(p => !input.stored.seen?.[p.id] &&
          !(input.stored.deferred?.[p.id] > input.now));
        if (!fresh.length) return execResult({});
        const id = `skill-review-${new Date(input.now).toISOString().slice(0,10)}`;
        return execResult({stored:{...input.stored,pending:{id,proposals:fresh,deadline:input.slot+7*day}},
          question:questionFor(id)});
      }
      if (input.step === "resume") {
        if (!input.task) return execResult({action:"ask",question:questionFor(pending.id)});
        const answer = input.task.answered;
        if (answer.text !== values.task.question.text) return execResult({action:"wait"});
        if (answer.answer === choices[1]) return execResult({action:"keep"});
        if (answer.answer === choices[2]) return execResult({action:"later"});
        assert.equal(answer.answer,choices[0]);
        return execResult({action:"apply",mutations:pending.proposals.map(p => ({
          target:destination.target,tool:"extension_set",
          args:{instance_ref:destination.instance_ref,kind:"skill",names:p.skills,
            change:p.do === "off" ? "disable" : "project_only",project:p.project},
        }))});
      }
      let note, failed = [], stored = input.stored;
      if (input.step === "expire") {
        note = pending.note ?? "Ответа не было семь дней.";
      } else {
        assert.equal(input.step,"finish");
        if (values.finishCuts) {
          values.finishCuts--;
          throw Error("fixture: process stopped before saving the second switch");
        }
        if (input.task.answered.answer === choices[0]) {
          failed = pending.proposals.flatMap((p,index) => input.receipts[index]?.error ? p.skills : []);
          const confirmed = input.receipts.filter(r => !r.error).map(r => r.name);
          note = `Подтверждено: ${confirmed.join(", ")}. Не получилось: ${failed.join(", ")}.`;
        } else {
          assert.deepEqual(input.receipts,[]);
          note = input.task.answered.answer === choices[1] ? "Ничего не переключено." : "Отложено на 30 дней.";
        }
      }
      const later = input.task?.answered?.answer === choices[2];
      const key = later ? "deferred" : "seen", value = later ? input.now+30*day : "fixture";
      stored = {...stored,[key]:{...stored[key],...Object.fromEntries(pending.proposals.map(p => [p.id,value]))},
        pending:{...pending,note}};
      return execResult({stored,note,failed});
    },
  };
  const originals = Object.fromEntries(Object.keys(effects).map(key => [key,globalThis[key]]));
  Object.assign(globalThis,effects);
  t.after(() => {
    for (const [key,value] of Object.entries(originals)) {
      if (value === undefined) delete globalThis[key]; else globalThis[key] = value;
    }
  });
  return {values,state};
}

test("weekly automation ships disabled, and polling never extends past the deadline", () => {
  assert.deepEqual(on,{cron:"0 7 * * 0",enabled:false});
  assert.equal(nextSleep(first,first+7*day),poll);
  assert.equal(nextSleep(first,first+1),1);
  assert.equal(nextSleep(first+1,first),0);
});

test("manual args {} is read-only and names a failed source in last", async t => {
  const {values,state} = fixture(t);
  const result = await run({});
  assert.equal(values.asks.length,0);
  assert.equal(values.calls.length,0);
  assert.deepEqual(values.sources,["extension_list","discover_instances"]);
  assert.deepEqual(state.get("last"),result);
  assert.deepEqual(result.failed,["codex"]);
  assert.equal(result.time,first);
  assert.deepEqual(result.window,{from:first-35*day,to:first});
  assert.deepEqual(result.proposals,proposals);
});

test("nothing new means no question", async t => {
  const {values,state} = fixture(t);
  await state.set("review",{seen:{off:"seen",project:"seen"}});
  await run(event(first));
  assert.equal(values.asks.length,0);
  assert.equal(values.clock.length,0);
});

test("only one question; approval applies both switches and names the failed one", async t => {
  const {values,state} = fixture(t);
  values.choice = 0;
  values.readFailures = 1;
  values.failed = ["fixture-b"];
  const result = await run(event(first));
  assert.equal(values.asks.length,1);
  assert.deepEqual(values.clock,[poll,poll]);
  assert.deepEqual(values.calls.map(call => call.change),["disable","project_only"]);
  assert.deepEqual(result.failed,["fixture-b"]);
  assert.deepEqual(values.closes,["Подтверждено: fixture-a. Не получилось: fixture-b."]);
  assert.equal(state.get("review").pending,null);
});

test("I will look myself closes without switching or asking again", async t => {
  const {values,state} = fixture(t);
  values.choice = 1;
  await run(event(first));
  values.at += 7*day;
  await run(event(values.at));
  assert.equal(values.asks.length,1);
  assert.equal(values.calls.length,0);
  assert.deepEqual(values.closes,["Ничего не переключено."]);
  assert.deepEqual(state.get("last").proposals,proposals);
});

test("not now closes without switching and suppresses the same IDs for 30 days", async t => {
  const {values,state} = fixture(t);
  values.choice = 2;
  await run(event(first));
  values.at += 7*day;
  await run(event(values.at));
  assert.equal(values.asks.length,1);
  assert.equal(values.calls.length,0);
  assert.deepEqual(values.closes,["Отложено на 30 дней."]);
  assert.equal(state.get("review").deferred.off,first+poll+30*day);
  assert.deepEqual(state.get("last").proposals,proposals);
});

test("restart after half the switches reads the original answer and completes the rest", async t => {
  const {values,state} = fixture(t);
  values.choice = 0;
  values.finishCuts = 1;
  await assert.rejects(run(event(first)),/fixture: process stopped/);
  assert.deepEqual(values.changed,["fixture-a"]);
  assert.deepEqual(state.get("review").pending.proposals,proposals);
  // A page run during recovery neither creates a question nor applies the saved answer.
  values.proposals = [];
  await run({});
  assert.deepEqual(values.changed,["fixture-a"]);
  await run(event(first));
  assert.deepEqual(values.changed,["fixture-a","fixture-b"]);
  assert.equal(values.asks.length,1);
  assert.deepEqual(values.closes,["Подтверждено: fixture-a, fixture-b. Не получилось: ."]);
  assert.equal(state.get("review").pending,null);
});

test("an answer to a different question never switches; the open item expires after seven days", async t => {
  const {values,state} = fixture(t);
  values.choice = 0;
  values.changedQuestion = true;
  await run(event(first));
  assert.equal(values.at,first+7*day);
  assert.equal(values.clock.length,7*day/poll);
  assert.equal(values.asks.length,1);
  assert.equal(values.calls.length,0);
  assert.deepEqual(values.closes,["Ответа не было семь дней."]);
  assert.deepEqual(state.get("last").proposals,proposals);
});
