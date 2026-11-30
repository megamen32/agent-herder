import { Client, InMemoryTransport } from "@modelcontextprotocol/client";
import { McpServer } from "@modelcontextprotocol/server";
import { registerFleetNodeTools } from "../src/mesh/fleet-node.js";
import { FleetCreateJournal } from "../src/mesh/fleet-create-journal.js";
import { describe, expect, it, vi } from "vitest";
import { decideCodexHealth, healthError, probeCodexHealth, readCodexHealth } from "../src/mesh/fleet-codex-health.js";
import { lastModelTurn, observedModel } from "../src/mesh/codex-model-observation.js";
import { createServer } from "node:http";
import { mkdir, mkdtemp, rm, writeFile } from "node:fs/promises";
import { CodexAppServerAdapter } from "../src/adapters/codex-app-server.js";
import { tmpdir } from "node:os";
import { join } from "node:path";

const ready = {node:"node88", version:"0.172.0", providerHost:"proxy.example:8443", status:200, authPresent:true};

describe("fleet Codex readiness", () => {
  it("admits a configured, reachable provider", () => {
    expect(decideCodexHealth(ready)).toMatchObject({can_run:true, reasons:[], fixes:[]});
  });
  it("maps 502 to an actionable pre-admission error", () => {
    const failure = healthError(decideCodexHealth({...ready,status:502}));
    expect(failure).toMatch(/codex_provider_unreachable.*node88.*proxy.example:8443.*502.*relay/i);
  });
  it("reports all missing prerequisites", () => {
    expect(decideCodexHealth({...ready,version:null,binaryMissing:true,providerHost:null,status:null,authPresent:false}).reasons)
      .toEqual(["codex_binary_unavailable","codex_auth_env_missing","codex_provider_unconfigured"]);
  });
  it("leaves missing configuration and failed probes inconclusive", async () => {
    const health = await probeCodexHealth("node",process.execPath,join(tmpdir(),"nonexistent-config"),{});
    expect(health.can_run).toBeNull();
    expect(healthError(health)).toBeUndefined();
    const thrown = await readCodexHealth(() => { throw new Error("private detail"); });
    expect(thrown.can_run).toBeNull();
    expect(JSON.stringify(thrown)).not.toContain("private detail");
    const missing = await probeCodexHealth("node",join(tmpdir(),"nonexistent-codex-cli"),tmpdir(),{});
    expect(missing.can_run).toBe(false);
    expect(healthError(missing)).toContain("codex_binary_unavailable");
  });
  it("creates a native thread when the injected probe throws", async () => {
    const dir = await mkdtemp(join(tmpdir(),"herder-probe-throws-"));
    const probe = vi.fn(async () => { throw new Error("private probe detail"); });
    const adapter = new CodexAppServerAdapter({
      codexBin: process.execPath, args:[join(process.cwd(),"tests/fixtures/fake-codex-app-server.mjs")],
      cwd:dir, codexDir:dir, fleetCodexHealth:probe,
      quotaReader:async () => ({rateLimits:{primary:{usedPercent:0}}})
    });
    try {
      const thread = await adapter.createSession({name:"unknown-probe",cwd:dir});
      expect(thread.id).toMatch(/^thread-created-/);
      expect(probe).toHaveBeenCalledOnce();
    } finally { await adapter.dispose(); await rm(dir,{recursive:true,force:true}); }
  });
  it("refuses native create and delivery before the app-server starts", async () => {
    const adapter = new CodexAppServerAdapter({
      codexBin: "/missing/must-never-start",
      fleetCodexHealth: async () => decideCodexHealth({...ready,status:502})
    });
    try {
      await expect(adapter.createSession({name:"preflight",cwd:tmpdir()})).rejects.toThrow(/codex_provider_unreachable.*502/);
      await expect(adapter.sendMessage("thread",{message:"ping"})).resolves.toMatchObject({
        ok:false, admitted:false, notSubmitted:true, error:expect.stringContaining("502")
      });
      expect(adapter.isReady()).toBe(false);
    } finally {
      await adapter.dispose();
    }
  });
  it("reports node health and preserves a retryable fleet-create refusal over MCP", async () => {
    const dir = await mkdtemp(join(tmpdir(),"herder-preflight-"));
    const server = new McpServer({name:"fleet",version:"test"});
    const client = new Client({name:"caller",version:"test"});
    const adapter = new CodexAppServerAdapter({
      fleetCodexHealth:async () => decideCodexHealth({...ready,status:502})
    });
    const lookup = vi.spyOn(adapter,"findNamedSessions").mockResolvedValue([]);
    registerFleetNodeTools(server,{
      adapters:new Map([["codex",adapter]]),
      ownerJournal:new FleetCreateJournal(join(dir,"receipts.json"),{profileId:"test",userId:"test"})
    });
    const [caller,owner] = InMemoryTransport.createLinkedPair();
    try {
      await server.connect(owner);
      await client.connect(caller);
      const info = await client.callTool({name:"fleet_node_info",arguments:{harness:"codex"}});
      expect(info.structuredContent).toMatchObject({health:{can_run:false,status:502}});
      const args = {name:"qa",cwd:dir,inputId:"a".repeat(64),harness:"codex"};
      const create = () => client.callTool({name:"fleet_create_session",arguments:args});
      const refused = {created:false,state:"not_attempted",retryable:true,reason:expect.stringContaining("HTTP 502")};
      expect((await create()).structuredContent).toMatchObject(refused);
      lookup.mockRejectedValueOnce(new Error("native lookup failed"));
      expect((await create()).structuredContent).toMatchObject(refused);
      expect(lookup).toHaveBeenCalledTimes(2);
    } finally {
      await client.close();
      await server.close();
      await adapter.dispose();
      await rm(dir,{recursive:true,force:true});
    }
  });
  it("probes without credentials or redirects and suppresses unsafe config details", async () => {
    const dir = await mkdtemp(join(tmpdir(),"herder-health-"));
    const requests: Array<[unknown,unknown]> = [];
    const server = createServer((req,res) => {
      requests.push([req.url,req.headers.authorization]);
      res.writeHead(302,{location:"/redirect"}).end();
    });
    await new Promise<void>(resolve=>server.listen(0,"127.0.0.1",resolve));
    try {
      const address = server.address();
      if (!address || typeof address === "string") throw Error("missing port");
      const url = "http://127.0.0.1:"+address.port;
      const config = (base:string) => writeFile(join(dir,"config.toml"),`model_provider="custom"
[model_providers.custom]
base_url="${base}"
env_key="PRIVATE_TEST_NAME"`);
      await config(url+"/v1");
      const probe = () => probeCodexHealth("node",process.execPath,dir,{PRIVATE_TEST_NAME:"private-test-value"});
      const result = await probe();
      expect(result.can_run).toBeNull();
      expect(requests).toEqual([["/health",undefined]]);
      expect(JSON.stringify(result)).not.toMatch(/PRIVATE_TEST_NAME|private-test-value/);
      await config(url+"/v1?access_token=secret-fixture");
      expect((await probe()).reasons).toContain("codex_provider_unconfigured");
      expect(requests).toHaveLength(1);
    } finally {
      server.close();
      await rm(dir,{recursive:true,force:true});
    }
  });
});

describe("passive model availability", () => {
  const model = "gpt-6.1-terra";
  const row = (type: string, payload: object, second = 0) => JSON.stringify({
    type, timestamp: new Date(1000 * second).toISOString(), payload: {turn_id:"turn-a", ...payload}
  });
  const context = row("turn_context", {model});
  const failure = row("event_msg", {type:"task_complete",error:{message:"unexpected status 503 Service Unavailable: private detail"}}, 1);
  const success = row("event_msg", {type:"task_complete",last_agent_message:"private answer"}, 2);
  it("reports the native 503 without disclosing provider prose or classifying it as quota", () => {
    expect(lastModelTurn([context,failure].join("\n"), model)).toEqual({
      at:new Date(1000).toISOString(), outcome:"model_unavailable", httpStatus:503
    });
  });
  it("uses the newer answer and requires matching native model and turn identity", () => {
    const lines = [context,success,failure].join("\n");
    expect(lastModelTurn(lines,model)).toEqual({at:new Date(2000).toISOString(),outcome:"answered"});
    expect(lastModelTurn(lines,"other")).toBeUndefined();
    expect(lastModelTurn([context,success.replace("turn-a","turn-b")].join("\n"),model)).toBeUndefined();
  });
  it("queries only this provider and model and ignores paths outside the rollout roots", async () => {
    const home = await mkdtemp(join(tmpdir(),"herder-native-observations-"));
    try {
      const { DatabaseSync } = await import("node:sqlite");
      const db = new DatabaseSync(join(home,"state_5.sqlite"));
      const sessions = join(home,"sessions");
      await mkdir(sessions);
      const matched = join(sessions,"matched.jsonl");
      const other = join(sessions,"other.jsonl");
      const outside = join(home,"outside.jsonl");
      try {
        db.exec("CREATE TABLE threads (model TEXT, model_provider TEXT, rollout_path TEXT, updated_at INTEGER)");
        const add = db.prepare("INSERT INTO threads VALUES (?,?,?,?)");
        add.run(model,"opencodex",matched,1);
        add.run(model,"opencodex",outside,2);
        add.run(model,"other",other,3);
        await writeFile(matched,[context,failure].join("\n"));
        await writeFile(other,[context,success].join("\n"));
        await writeFile(outside,[context,success].join("\n"));
      } finally { db.close(); }
      expect(await observedModel(home,"opencodex",model)).toMatchObject({model,lastObserved:{outcome:"model_unavailable",httpStatus:503}});
    } finally { await rm(home,{recursive:true,force:true}); }
  });
  it("returns unknown when native state is missing", async () => {
    expect(await observedModel("/missing-codex-home","opencodex",model)).toEqual({model,lastObserved:null});
  });
});
