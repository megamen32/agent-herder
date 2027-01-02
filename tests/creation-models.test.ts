import { describe, it, expect } from "vitest";
import { FleetClientError } from "../src/web-ui/fleet/client.js";
import { creationModels } from "../src/web-ui/creation-models.js";
import { queueTrouble, creationPreset, projectName, agentLabel, availableHosts, creationHost, creationSummary, recentProjects, startFailure, whyNotStart } from '../src/web-ui/composer-queue.js';
it('labels known and negotiated harness IDs without prototype leakage',()=>{
  expect(agentLabel('opencode')).toBe('OpenCode');
  expect(agentLabel('unseen-worker.v2')).toBe('unseen-worker.v2');
  expect(agentLabel('constructor')).toBe('constructor');
});
it('offers only live machines with creation and shows a human-readable preset',()=>{
  const host={hostId:'roomhacker-server-100',label:'local',state:'ready' as const,expiresAt:12,createHarnesses:['opencode' as const],fetchedAt:1,generation:null};
  expect(availableHosts([{...host,state:'offline'},{...host,expiresAt:10},{...host,createHarnesses:[]},host],10)).toEqual([host]);
  expect(creationSummary(host,'opencode','/projects/example')).toBe('OpenCode · Сервер 100 · example');
});
it('uses only available agents and remembers an explicit project',()=>{
  expect(creationPreset(['opencode','codex'],['/work/a','/work/b'],{harness:'codex',cwd:'/work/b'})).toEqual({harness:'codex',cwd:'/work/b'});
  expect(creationPreset(['opencode'],['/work/a'],{harness:'codex',cwd:'/gone'})).toEqual({harness:'opencode',cwd:'/work/a'});
  expect(creationPreset([],[]).harness).toBeUndefined();
  expect(creationPreset(['zcode','codex','opencode'],[]).harness).toBe('codex');
  expect(creationPreset(['codex','opencode','zcode'],[]).harness).toBe('codex');
  expect(projectName('/work/a/')).toBe('a');
});
it('starts on the machine the person just picked, then the remembered one, then the default one',()=>{
  const at=(hostId:string)=>({hostId,label:hostId,state:'ready' as const,expiresAt:12,createHarnesses:['opencode' as const],fetchedAt:1,generation:null});
  const hosts=[at('first'),at('default'),at('saved'),at('picked')];
  expect(creationHost(hosts,{picked:'picked',saved:'saved',fallback:'default'})?.hostId).toBe('picked');
  expect(creationHost(hosts,{picked:'gone',saved:'saved',fallback:'default'})?.hostId).toBe('saved');
  expect(creationHost(hosts,{saved:'gone',fallback:'default'})?.hostId).toBe('default');
  expect(creationHost(hosts,{})?.hostId).toBe('first');
  expect(creationHost([],{picked:'picked'})).toBeUndefined();
});
it('offers the real folders of one machine, the last used first, without scratch copies',()=>{
  const chats=[{cwd:'/home/me/site/',hostId:'a'},{cwd:null,hostId:'a'},{cwd:'/home/me/.cache/run',hostId:'a'},{cwd:'/home/me/trial-worktrees/x',hostId:'a'},{cwd:'/home/me/herder-artifacts/run/home',hostId:'a'},{cwd:'/home/me/shop',hostId:'b'},{cwd:'/home/me/app'},{cwd:'/home/me/site',hostId:'a'}];
  expect(recentProjects(chats,'a','a')).toEqual(['/home/me/site','/home/me/app']);
  expect(recentProjects(chats,'b','a')).toEqual(['/home/me/shop']);
  expect(recentProjects([{cwd:'/home/me/site'}],'b','a')).toEqual([]);
});
it('says beside a grey button what is still missing, one thing at a time',()=>{
  const ready={loading:false,host:true,cwd:'/work/a',task:'x',busy:false};
  expect(whyNotStart(ready)).toBeUndefined();
  expect(whyNotStart({...ready,cwd:'',task:''})).toContain('Выберите проект');
  expect(whyNotStart({...ready,cwd:'',browser:true})).toBeUndefined();
  expect(whyNotStart({...ready,task:'  '})).toBe('Напишите, что нужно сделать.');
  expect(whyNotStart({...ready,host:false,loading:true})).toBe('Ищу свободного агента…');
  expect(whyNotStart({...ready,host:false})).toBeUndefined();
  expect(whyNotStart({...ready,cwd:'',busy:true})).toBeUndefined();
});
it('tells a refused start from an answer that never came, and never asks to copy the text',()=>{
  expect(startFailure(new FleetClientError('forbidden',403))).toMatch(/^Чат не создан, задача не начата\./);
  for(const problem of [new FleetClientError('x',502),new TypeError('Failed to fetch')]) expect(startFailure(problem)).toMatch(/^Ответ не пришёл, задача не отправлена\./);
});
describe("native new-session model choices", () => {
  it("offers the required ZCode reasoning selection instead of its rejected alias", () => {
    const base = "account:zai-individual-coding-plan/GLM-5.3";
    expect(creationModels([base, "minimax/MiniMax-M3", `${base}$max`], true)).toEqual([`${base}$max`, "minimax/MiniMax-M3"]);
  });
  it("preserves explicit variants and models without variants for every other harness", () => {
    const models = ["provider/model", "provider/model$high", "provider/other"];
    expect(creationModels(models, false)).toEqual(models);
    expect(creationModels(models, true)).toEqual(["provider/model$high", "provider/other"]);
  });
});

describe("local session creation request", () => {
  const now="2026-01-02T03:04:05.000Z", uuid="abcd1234-1111-2222-3333-444455556666";
  it("preserves the native model, trimmed cwd, Codex tier and generated name", async () => {
    const {creationPayload}=await import("../src/web-ui/composer-queue.js");
    expect(creationPayload({harness:"unregistered-fixture",cwd:" /fixture ",model:" fixture/model ",serviceTier:"fast"},now,uuid,{serviceTier:true})).toEqual({
      harness:"unregistered-fixture",name:"unregistered-fixture-20260102030405-abcd1234",cwd:"/fixture",model:"fixture/model",serviceTier:"fast",
    });
    expect(creationPayload({harness:"fast-agent",cwd:"/a",model:"",serviceTier:"fast"},now,uuid)).toEqual({
      harness:"fast-agent",name:"fast-agent-20260102030405-abcd1234",cwd:"/a",model:undefined,
    });
  });
  it("keeps the browser draft contract and refuses a blank native cwd", async () => {
    const {creationPayload}=await import("../src/web-ui/composer-queue.js");
    for(const harness of ["chatgpt","zai"]){
      expect(creationPayload({harness,cwd:"",model:"not-sent",serviceTier:"normal"},now,uuid,{browser:true})).toEqual({
        harness,name:harness+"-20260102030405-abcd1234",cwd:"/",model:undefined,
      });
    }
    expect(creationPayload({harness:"codex",cwd:" ",model:"m",serviceTier:"normal"},now,uuid)).toBeUndefined();
  });
});

describe("a message that did not get through", () => {
  it("says so in the row, in plain words", () => {
    expect(queueTrouble({ status: "failed", error: "owner_sso_required" })).toBe("Не отправлено: писать в чаты может только владелец.");
    expect(queueTrouble({ status: "failed", error: "сессия занята" })).toBe("Не отправлено: сессия занята");
    expect(queueTrouble({ status: "failed", error: "HTTP 500" })).toBe("Не отправлено: сервер не принял сообщение.");
    expect(queueTrouble({ status: "unknown" })).toBe("Дошло ли сообщение, неизвестно.");
    expect(queueTrouble({ status: "delivered" })).toBeUndefined();
  });
});
