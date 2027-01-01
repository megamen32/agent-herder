import assert from "node:assert/strict";
import { test } from "node:test";
import { pathToFileURL } from "node:url";
import { resolve } from "node:path";

// Only the saved recipe's I/O seam is faked here. The actual Rust decision
// adapter and registered extension mutation have their own integration tests.
const source = process.env.SKILL_REVIEW_SOURCE
  ? pathToFileURL(resolve(process.env.SKILL_REVIEW_SOURCE))
  : new URL("../crates/herder/workflows/skill-review.ts", import.meta.url);
const { default: run, on } = await import(source);
test("weekly skill review ships disabled until the owner enables it", () => {
  assert.deepEqual(on, {cron:"0 7 * * 0", enabled:false});
});
const clone = value => structuredClone(value);
const day = 86_400_000;
const first = 1_798_761_600_000;
const destination = {target:"fixture-target",instance_ref:"fixture-instance"};
const approved = [
  {id:"pack",skills:["fixture-a","fixture-b"],do:"off",project:null,chats:0,lastUsedMs:0,reason:"fixture"},
  {id:"later",skills:["fixture-c"],do:"project",project:"/fixture/project",chats:2,lastUsedMs:40,reason:"fixture"},
];
const fresh = {id:"new",skills:["fixture-new"],do:"off",project:null,chats:0,lastUsedMs:0,reason:"fixture"};
const choices = ["Сделать всё предложенное","Посмотрю сам на странице «Скиллы»","Не сейчас"];

test("saved recipe preserves the approved snapshot, reconciles the weekly answer, and retries unconfirmed receipts", async () => {
  let at=first, task=null, scans=0, asks=0, closed=0, changed=false;
  const mutations=[];
  const entries=new Map([["destination",{key:"destination",value:destination,revision:1}]]);
  const state={
    get: async key => clone(entries.get(key)?.value ?? null),
    list: async () => clone([...entries.values()]),
    set: async (key,value,options={}) => {
      const current=entries.get(key)?.revision ?? 0;
      if ("expectedRevision" in options) assert.equal(options.expectedRevision,current);
      const entry={key,value:clone(value),revision:current+1};
      entries.set(key,entry);
      return clone(entry);
    },
  };
  const makePlan=(at,proposals,stored={}) => {
    const id="skill-review-"+at;
    const text="fixture question for "+proposals.length;
    return {
      stored:{seen:stored.seen ?? {},kept:stored.kept ?? {},pending:{id,proposals,destination,note:null}},
      question:{id,state:"open",title:"fixture",text,question:{text,options:choices}},
    };
  };
  const mutation=(proposal) => ({
    target:destination.target,tool:"extension_set",
    args:{instance_ref:destination.instance_ref,kind:"skill",names:proposal.skills,
      change:proposal.do==="off"?"disable":"project_only",project:proposal.project},
  });
  const result=value => ({exitCode:0,truncated:false,stderr:"",stdout:JSON.stringify(value)});
  const originals=Object.fromEntries(["state","now","exec","mcp","herder"].map(key=>[key,globalThis[key]]));
  Object.assign(globalThis,{
    state,
    now: async () => at,
    herder: async (name,args) => {
      // Legacy read shapes let the baseline reach the real missing-snapshot failure.
      if (name==="extension_list") return {skills:[]};
      if (name==="discover_projects") return {projects:[]};
      if (name==="goal_list") return args.id ? {item:clone(task)} : {tasks:task?[clone(task)]:[]};
      assert.equal(name,"goal_set");
      const pending=(await state.get("review"))?.pending;
      assert(pending,"question opened before its exact proposal snapshot was durable");
      assert.equal(args.id,pending.id);
      if (args.state==="open") {
        asks++;
        task={id:args.id,state:"open",question:clone(args.question)};
        return {task:clone(task)};
      }
      assert.equal(args.state,"done");
      assert.equal(pending.note,"fixture: not all applied");
      assert.deepEqual((await state.get("review")).seen,{pack:"confirmed"});
      closed++;
      task={id:args.id,state:"done"};
      return {task:clone(task)};
    },
    mcp: async (target,name,args,options) => {
      assert.equal(target,destination.target);
      assert.equal(options.onCut,"repeat");
      if (name==="extension_list") return {instance_ref:destination.instance_ref,extensions:[]};
      if (name==="discover_instances") return {projects:[]};
      assert.equal(name,"extension_set");
      mutations.push(clone(args));
      return args.names.length===2 ? {results:[{name:"fixture-a"},{name:"fixture-b"}]} : {code:"fixture-refusal"};
    },
    exec: async request => {
      const input=JSON.parse(request.stdin);
      if (request.argv.includes("--skill-review") || request.argv.some(arg=>arg.includes('--skill-review "$1"'))) {
        scans++;
        return result({proposals:changed?[approved[0],approved[1],fresh]:approved,read:[],window:{}});
      }
      assert(request.argv.includes("--skill-review-step"));
      if (input.step==="prepare") {
        assert.deepEqual(input.destination,destination);
        const plan=makePlan(input.now,changed?[approved[1],fresh]:approved,input.stored);
        return result(plan);
      }
      assert.deepEqual(input.stored.pending.proposals,approved,"must apply the original snapshot, not the next scan");
      assert.deepEqual(input.task,task);
      if (input.step==="resume") {
        if (input.task.answered.text==="a changed question") return result({action:"wait"});
        return result({action:"apply",mutations:approved.map(mutation)});
      }
      assert.equal(input.step,"finish");
      assert.deepEqual(input.receipts,[{results:[{name:"fixture-a"},{name:"fixture-b"}]},{code:"fixture-refusal"}]);
      return result({stored:{...input.stored,seen:{pack:"confirmed"},
        pending:{...input.stored.pending,note:"fixture: not all applied"}},
        note:"fixture: not all applied",failed:[{id:"later"}]});
    },
  });
  try {
    await run({manual:true});
    assert.equal(asks,0);
    assert.equal(await state.get("review"),null);
    assert.equal(mutations.length,0);

    const opened=await run({});
    assert.equal(opened.waiting,true);
    assert.equal(asks,1);
    const pending=clone((await state.get("review")).pending);
    assert.deepEqual(pending.proposals,approved);
    assert.equal(scans,2);

    at+=7*day;
    changed=true;
    task.answered={text:"a changed question",answer:choices[0]};
    assert.equal((await run({})).waiting,true);
    assert.equal(scans,2);
    assert.equal(mutations.length,0);
    assert.deepEqual((await state.get("review")).pending,pending);

    task.answered={text:task.question.text,answer:choices[0]};
    const finished=await run({});
    assert.deepEqual(mutations,approved.map(proposal=>mutation(proposal).args));
    assert.deepEqual(finished.failed,[{id:"later"}]);
    assert.equal(closed,1);
    assert.equal(scans,2,"no new inventory may replace the approved snapshot");
    assert.equal((await state.get("review")).pending,null);
    assert.deepEqual((await state.get("review")).seen,{pack:"confirmed"});

    at+=7*day;
    assert.equal((await run({})).waiting,true);
    assert.equal(asks,2);
    assert.deepEqual((await state.get("review")).pending.proposals,[approved[1],fresh]);
  } finally {
    for (const [key,value] of Object.entries(originals)) {
      if (value===undefined) delete globalThis[key]; else globalThis[key]=value;
    }
  }
});
