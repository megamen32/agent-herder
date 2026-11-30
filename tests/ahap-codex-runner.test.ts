import { PassThrough } from "node:stream";
import { expect, it, vi } from "vitest";
import { CodexQuotaBlockedError, type QuotaDecision } from "../src/codex-quota-guard.js";
import { CodexAppServerAdapter } from "../src/adapters/codex-app-server.js";
import { codexRunnerConfig, makeConfiguredAdapter, serveCodexAhap } from "../src/ahap-codex-runner.js";
const rpc = (id:number,method:string,params={}) => ({jsonrpc:"2.0",id,method,params});
async function run(adapter:any,calls:any[], model?:string, allowed?:string[]) {
  const input=new PassThrough(),output=new PassThrough();let text="";output.on("data",c=>{text+=c;});
  const serving=serveCodexAhap(adapter,input,output,model,allowed);
  input.end([rpc(1,"initialize",{harness:"codex",ahapVersion:"0.1"}),...calls].map(x=>JSON.stringify(x)).join("\n")+"\n");
  await serving;return text.trim().split("\n").map(x=>JSON.parse(x));
}
it("requires explicit single transport and owner HOME/cwd without inherited socket fallback",()=>{
  const env={HOME:"/tmp/owner",AHAP_CODEX_CWD:"/tmp/project",CODEX_APP_SERVER_SOCKET:"/wrong.sock"};
  expect(()=>codexRunnerConfig(env)).toThrow(/exactly one/);
  expect(codexRunnerConfig({...env,AHAP_CODEX_BIN:"/opt/codex"})).toEqual({socketPath:"",codexBin:"/opt/codex",cwd:"/tmp/project",codexDir:"/tmp/owner/.codex"});
  expect(codexRunnerConfig({...env,AHAP_CODEX_SOCKET:"/tmp/exact.sock",CODEX_HOME:"/tmp/data"})).toMatchObject({socketPath:"/tmp/exact.sock",codexDir:"/tmp/data"});
  expect(()=>codexRunnerConfig({...env,AHAP_CODEX_SOCKET:"/tmp/exact.sock",AHAP_CODEX_BIN:"/opt/codex"})).toThrow(/exactly one/);
  expect(()=>codexRunnerConfig({...env,HOME:"relative",AHAP_CODEX_BIN:"/opt/codex"})).toThrow(/absolute/);
});
it("constructs the existing adapter without starting it",async()=>{
  vi.stubEnv("AHAP_CODEX_SOCKET","/tmp/ahap-test-unconnected.sock");vi.stubEnv("AHAP_CODEX_BIN",undefined);vi.stubEnv("AHAP_CODEX_CWD","/tmp");
  try {const adapter=makeConfiguredAdapter();expect(adapter).toBeInstanceOf(CodexAppServerAdapter);await adapter.dispose();} finally {vi.unstubAllEnvs();}
});
it("forwards existing-session delivery modes and native turn receipts verbatim",async()=>{
  const receipt={ok:true,admitted:true,inputId:"caller-17",turnId:"native-turn-9"};
  const adapter={sendMessage:vi.fn(async()=>receipt),dispose:vi.fn()};
  const options={message:"exact",queue:false,steer:true,inputId:"caller-17",activeTurnOnly:true,origin:"automation"};
  const replies=await run(adapter,[rpc(2,"sendMessage",{id:"existing",options}),rpc(3,"shutdown")]);
  expect(adapter.sendMessage).toHaveBeenCalledExactlyOnceWith("existing",options);
  expect(replies[1].result).toEqual(receipt);expect(replies[1].result.nativeInputMessageId).toBeUndefined();
  expect(adapter.dispose).toHaveBeenCalledTimes(1);
});
it("exposes legacy discovery/raw bytes and does not claim unavailable projects",async()=>{
  const raw={bytes:new Uint8Array([0,255,10]),complete:true,source:{kind:"native-file",location:"fixture",format:"jsonl"},timestampCoverage:"native"};
  const adapter={listSessions:vi.fn(async()=>[]),getRawTranscript:vi.fn(async()=>raw)};
  const replies=await run(adapter,[rpc(2,"listSessions",{options:{limit:3}}),rpc(3,"getRawTranscript",{id:"existing"})]);
  expect(replies[0].result.capabilities.methods).toContain("getRawTranscript");expect(replies[0].result.capabilities.methods).not.toContain("listProjects");
  expect(adapter.listSessions).toHaveBeenCalledWith({limit:3});expect(replies[2].result).toEqual({bytes_base64:"AP8K",complete:true,source:raw.source,timestampCoverage:"native"});
});
it("sanitizes mutation exception with corrective context and never automatically retries",async()=>{
  const adapter={sendMessage:vi.fn(async()=>{throw new Error("Bearer SECRET https://private/?token=secret");})};
  const replies=await run(adapter,[rpc(2,"sendMessage",{id:"existing",options:{message:"one",queue:true,inputId:"stable"}})]);
  expect(adapter.sendMessage).toHaveBeenCalledTimes(1);expect(replies[1].error.data).toMatchObject({outcome:"unknown",retryable:false,method:"sendMessage"});
  expect(replies[1].error.data.correctiveAction).toContain("Do not repeat");expect(JSON.stringify(replies)).not.toContain("SECRET");
});

it("AHAP uses the real legacy Unix socket transport and its receipt journal without replay", async () => {
  const {createServer}=await import("node:http");
  const {WebSocketServer}=await import("ws");
  const {mkdtemp,rm}=await import("node:fs/promises");
  const {tmpdir}=await import("node:os");
  const {join}=await import("node:path");
  const root=await mkdtemp(join(tmpdir(),"ahap-codex-wire-"));
  const server=createServer(), sockets=new WebSocketServer({server});
  const wire:Array<{method:string;params:any}>=[];
  sockets.on("connection",socket=>socket.on("message",data=>{
    const request=JSON.parse(data.toString());wire.push(request);
    const reply=(result:unknown)=>{if(request.id!==undefined)socket.send(JSON.stringify({id:request.id,result}));};
    if(request.method==="initialize")return reply({userAgent:"fixture"});
    if(request.method==="thread/read")return reply({thread:{id:"existing",cwd:root,name:"exact",modelProvider:"openai",status:{type:"active",activeFlags:[]}}});
    if(request.method==="thread/turns/list")return reply({data:[{id:"native-turn-exact",status:"inProgress"}],nextCursor:null});
    if(request.method==="turn/steer")return reply({turnId:"native-turn-exact"});
    reply({});
  }));
  await new Promise<void>(resolve=>server.listen(join(root,"control.sock"),resolve));
  const adapter=new CodexAppServerAdapter({socketPath:join(root,"control.sock"),codexBin:"/must-not-spawn",codexDir:root,requestTimeoutMs:500,quotaReader:async()=>({rateLimits:{primary:{usedPercent:0}}})});
  // Isolate the optional local archive enrichment; every native request still
  // traverses the real adapter and a real Unix WebSocket connection.
  vi.spyOn((adapter as any).rawTranscriptAdapter,"getSessionObservation").mockResolvedValue(null);
  try {
    const options={message:"second input",queue:false,steer:true,activeTurnOnly:true,inputId:"stable-wire-input",origin:"human"};
    const replies=await run(adapter,[rpc(2,"init"),rpc(3,"sendMessage",{id:"existing",options}),rpc(4,"sendMessage",{id:"existing",options}),rpc(5,"shutdown")]);
    expect(replies[2].result).toEqual({ok:true,admitted:true,turnId:"native-turn-exact",inputId:"stable-wire-input"});
    expect(replies[3].result).toEqual(replies[2].result);
    expect(wire.filter(r=>r.method==="turn/steer")).toEqual([expect.objectContaining({params:{threadId:"existing",expectedTurnId:"native-turn-exact",input:[{type:"text",text:"second input"}]}})]);
    expect(wire.some(r=>r.method==="turn/start")).toBe(false);
  } finally {
    await adapter.dispose();for(const socket of sockets.clients)socket.terminate();
    await new Promise<void>(resolve=>sockets.close(()=>resolve()));
    await new Promise<void>(resolve=>server.close(()=>resolve()));
    await rm(root,{recursive:true,force:true});
  }
});

it.each([false, true])("idle Codex queue with activeTurnOnly=%s uses the legacy socket semantics without duplicate effects", async (activeTurnOnly) => {
  const { createServer } = await import("node:http");
  const { WebSocketServer } = await import("ws");
  const { mkdtemp, rm } = await import("node:fs/promises");
  const { tmpdir } = await import("node:os");
  const { join } = await import("node:path");
  const root = await mkdtemp(join(tmpdir(), "ahap-codex-idle-"));
  const server = createServer();
  const sockets = new WebSocketServer({ server });
  const wire: Array<{ method: string; params: any }> = [];
  let starts = 0;
  const idleThread = { id: "existing-idle", cwd: root, name: "idle fixture", modelProvider: "openai", status: { type: "idle" } };
  sockets.on("connection", socket => socket.on("message", data => {
    const request = JSON.parse(data.toString());
    wire.push(request);
    const reply = (result: unknown) => {
      if (request.id !== undefined) socket.send(JSON.stringify({ id: request.id, result }));
    };
    if (request.method === "initialize") return reply({ userAgent: "isolated-idle-fixture" });
    if (request.method === "initialized") return;
    if (request.method === "thread/read" || request.method === "thread/resume") return reply({ thread: idleThread });
    if (request.method === "thread/turns/list") return reply({ data: [], nextCursor: null });
    if (request.method === "turn/start") {
      starts++;
      return reply({ turn: { id: `idle-native-turn-${starts}`, status: "inProgress" } });
    }
    // No permissive fallback can silently approve an unexpected native mutation.
    if (request.id !== undefined) socket.send(JSON.stringify({ id: request.id, error: { code: -32601, message: "Unexpected fixture method" } }));
  }));
  await new Promise<void>(resolve => server.listen(join(root, "control.sock"), resolve));
  const adapter = new CodexAppServerAdapter({
    socketPath: join(root, "control.sock"), codexBin: "/must-not-spawn",
    codexDir: root, requestTimeoutMs: 500,
    quotaReader: async () => ({ rateLimits: { primary: { usedPercent: 0 } } }),
  });
  // Only archive enrichment is stubbed. Native init/read/resume/start and the
  // durable inputId receipt journal are the real legacy implementation.
  vi.spyOn((adapter as any).rawTranscriptAdapter, "getSessionObservation").mockResolvedValue(null);
  try {
    const options = { message: "start this idle session once", queue: true, activeTurnOnly, inputId: "stable-idle-input", origin: "automation" };
    const replies = await run(adapter, [
      rpc(2, "init"),
      rpc(3, "sendMessage", { id: idleThread.id, options }),
      rpc(4, "sendMessage", { id: idleThread.id, options }),
      rpc(5, "shutdown"),
    ]);
    expect(replies[1].result).toBeNull();
    expect(replies[3].result).toEqual(replies[2].result);
    expect(replies[4].result).toBeNull();
    expect(wire.some(request => request.method === "turn/steer")).toBe(false);
    if (activeTurnOnly) {
      expect(replies[2].result).toMatchObject({ ok: false, notSubmitted: true, nonRetryable: true });
      expect(replies[2].result.error).toContain("skipped_inactive");
      expect(starts).toBe(0);
      expect(wire.some(request => request.method === "thread/resume")).toBe(false);
    } else {
      expect(replies[2].result).toMatchObject({ ok: true, admitted: true, turnId: "idle-native-turn-1", inputId: options.inputId,
        settingsDecision: { taskClass: "edit", serviceTier: "normal" } });
      expect(starts).toBe(1);
      expect(wire.filter(request => request.method === "thread/resume")).toEqual([
        expect.objectContaining({ params: { threadId: idleThread.id, excludeTurns: true, modelProvider: "openai" } }),
      ]);
      expect(wire.filter(request => request.method === "turn/start")).toEqual([
        expect.objectContaining({ params: { threadId: idleThread.id, input: [{ type: "text", text: options.message }], model: null, serviceTierForTurn: "default" } }),
      ]);
    }
  } finally {
    await adapter.dispose();
    for (const socket of sockets.clients) socket.terminate();
    await new Promise<void>(resolve => sockets.close(() => resolve()));
    await new Promise<void>(resolve => server.close(() => resolve()));
    await rm(root, { recursive: true, force: true });
  }
});

const quotaDecision = (reason: string): QuotaDecision => ({ allowed: false, reason, remainingPercent: null, windows: [], checkedAt: "2026-11-08T00:00:00Z" });
for (const reason of ["provider_denied", "below_reserve", "quota_snapshot_expired", "quota_unknown", "quota_policy_unavailable"]) {
  it(`FIXQ classifies typed createSession thread/start refusal with allowlisted reason ${reason}`, async () => {
    const cause = new CodexQuotaBlockedError(quotaDecision(reason), "thread/start");
    cause.message = "PRIVATE raw exception payload";
    const createSession = vi.fn(async () => { throw cause; });
    const replies = await run({ createSession }, [rpc(2, "createSession", { options: { name: "quota-fixture", cwd: "/tmp" } })]);
    expect(createSession).toHaveBeenCalledTimes(1);
    expect(replies[1].error.code).toBe(-32000);
    expect(replies[1].error.data).toEqual({ outcome: "not_submitted", admitted: false, notSubmitted: true, retryable: false,
      code: "codex_quota_guard", method: "createSession", operation: "thread/start", reason });
    expect(JSON.stringify(replies)).not.toContain("PRIVATE");
  });
}
for (const [label, method, cause] of [
  ["ordinary error", "createSession", new Error("PRIVATE raw error")],
  ["duck type", "createSession", { name: "CodexQuotaBlockedError", code: "codex_quota_guard", notSubmitted: true, admitted: false, operation: "thread/start", decision: quotaDecision("below_reserve") }],
  ["other operation", "createSession", new CodexQuotaBlockedError(quotaDecision("below_reserve"), "turn/start")],
  ["other mutation", "sendMessage", new CodexQuotaBlockedError(quotaDecision("below_reserve"), "thread/start")],
  ["unrecognized reason", "createSession", new CodexQuotaBlockedError(quotaDecision("PRIVATE invented reason"), "thread/start")],
] as const) {
  it(`FIXQ keeps ${label} UNKNOWN without replay or raw text`, async () => {
    const call = vi.fn(async () => { throw cause; });
    const params = method === "createSession" ? { options: { name: "quota-fixture", cwd: "/tmp" } }
      : { id: "fixture-only", options: { message: "fixture", queue: true, inputId: "fixture-only" } };
    const replies = await run({ [method]: call }, [rpc(2, method, params)]);
    expect(call).toHaveBeenCalledTimes(1);
    expect(replies[1].error).toMatchObject({ code: -32000, data: { outcome: "unknown", retryable: false, method } });
    expect(replies[1].error.data.notSubmitted).toBeUndefined();
    expect(JSON.stringify(replies)).not.toContain("PRIVATE");
  });
}

it("advertises and forwards archive only when the adapter supports it", async () => {
  const archiveSession = vi.fn(async (id:string) => ({ok:true,sessionId:id}));
  const replies = await run({archiveSession}, [rpc(2,"archiveSession",{id:"owned-fixture"}), rpc(3,"archiveSession",{id:" "})]);
  expect(replies[0].result.capabilities.methods).toContain("archiveSession");
  expect(replies[1].result).toEqual({ok:true,sessionId:"owned-fixture"});
  expect(replies[2].error.code).toBe(-32602);
  expect(archiveSession).toHaveBeenCalledExactlyOnceWith("owned-fixture");
  const unsupported = await run({}, [rpc(2,"archiveSession",{id:"fixture"})]);
  expect(unsupported[0].result.capabilities.methods).not.toContain("archiveSession");
  expect(unsupported[1].error.code).toBe(-32601);
});

it("preserves archive rejection and never retries an ambiguous exception", async () => {
  const denied = vi.fn(async () => ({ok:false,error:"active",sessionId:"owned"}));
  const replies = await run({archiveSession:denied}, [rpc(2,"archiveSession",{id:"owned"})]);
  expect(replies[1].result).toEqual({ok:false,error:"active",sessionId:"owned"});
  const uncertain=vi.fn(async()=>{throw new Error("sensitive");});
  const failed=await run({archiveSession:uncertain},[rpc(2,"archiveSession",{id:"owned"})]);
  expect(uncertain).toHaveBeenCalledTimes(1);
  expect(failed[1].error.data).toMatchObject({outcome:"unknown",retryable:false});
  expect(JSON.stringify(failed)).not.toContain("sensitive");
});

it('pins the configured Codex model for create and delivery and rejects conflicting requests',async()=>{
 const input=new PassThrough(),output=new PassThrough();let text='';output.on('data',c=>{text+=c;});const calls:any[]=[];
 const adapter={async createSession(options:any){calls.push(['create',options]);return {id:'native-thread'};},async sendMessage(_id:string,options:any){calls.push(['send',options]);return {ok:true,admitted:true,turnId:'turn-1'};}};
 const serving=serveCodexAhap(adapter as any,input,output,'gpt-6.1-terra');
 input.end([rpc(1,'initialize',{harness:'codex',ahapVersion:'0.1'}),rpc(2,'createSession',{options:{name:'worker',cwd:'/tmp'}}),rpc(3,'sendMessage',{id:'thread',options:{message:'work',queue:true,inputId:'once'}}),rpc(4,'createSession',{options:{name:'worker',cwd:'/tmp',model:'gpt-6.1-luna'}}),rpc(5,'sendMessage',{id:'thread',options:{message:'bad',queue:true,inputId:'other',model:'gpt-6.1-luna'}})].map(x=>JSON.stringify(x)).join('\n')+'\n');await serving;
 const replies=text.trim().split('\n').map(x=>JSON.parse(x));expect(calls).toHaveLength(2);expect(calls[0][1].model).toBe('gpt-6.1-terra');expect(calls[1][1].model).toBe('gpt-6.1-terra');expect(replies[3].error.code).toBe(-32602);expect(replies[4].error.code).toBe(-32602);
});

it("validates the requested directory on the executor before passing Codex settings to create", async () => {
  const {mkdtemp, mkdir, symlink, rm, realpath} = await import("node:fs/promises");
  const {tmpdir} = await import("node:os");
  const {join} = await import("node:path");
  const root = await realpath(await mkdtemp(join(tmpdir(),"ahap-owner-cwd-")));
  try {
    const cwd = join(root,"Airlock");
    await mkdir(cwd);
    await symlink(cwd,join(root,"alias"));
    const options = {name:"qa", cwd, reasoningEffort:"low", serviceTier:"normal"};
    const adapter = {createSession:vi.fn(async () => ({id:"qa",cwd,harness:"codex"}))};
    const replies = await run(adapter,[
      rpc(2,"createSessionWithOptions",{options:{...options,cwd:join(root,"missing")}}),
      rpc(3,"createSessionWithOptions",{options:{...options,cwd:join(root,"alias")}}),
      rpc(4,"createSessionWithOptions",{options})
    ]);
    expect(replies[0].result.capabilities.methods).toContain("createSessionWithOptions");
    expect(replies.slice(1,3).map(r=>r.error.code)).toEqual([-32602,-32602]);
    expect(adapter.createSession).toHaveBeenCalledExactlyOnceWith({...options,fullAccess:false});
    expect(replies[3].result.cwd).toBe(cwd);
  } finally { await rm(root,{recursive:true,force:true}); }
});

it("preserves the protected native session model across runner processes", async () => {
  const models = ["gpt-6.1-terra", "gpt-6.2-sol", "gpt-6.2-astra"];
  const adapter = {createSession: vi.fn(), sendMessage: vi.fn(), getSessionSettings: vi.fn().mockResolvedValue({model: models[1]})};
  const options = {name: "fixture", cwd: "/tmp", model: models[1], reasoningEffort: "low"};
  const send = {message: "fixture", queue: true, inputId: "one"};
  const created = await run(adapter, [rpc(2,"createSessionWithOptions",{options})], models[0], models);
  expect(created[1].error).toBeUndefined();
  await run(adapter, [rpc(2,"sendMessage",{id:"thread",options:send})], models[0], models);
  expect(adapter.sendMessage).toHaveBeenCalledExactlyOnceWith("thread",{...send,model:models[1]});
  await run(adapter, [rpc(2,"sendMessage",{id:"thread",options:{...send,model:models[2]}}),
    rpc(3,"createSessionWithOptions",{options:{...options,model:"outside"}})], models[0], models);
  expect(adapter.sendMessage).toHaveBeenCalledTimes(1);
  expect(adapter.createSession).toHaveBeenCalledExactlyOnceWith({...options,fullAccess:false});
});
